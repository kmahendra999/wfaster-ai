//! A recording session: capture -> timeline-aligned WAV + chunker -> live transcription queue.
//! Plus the two background workers:
//!  - live worker: transcribes chunks in order, then hands finished meetings to the post worker
//!  - post worker: "Improve transcript" (second pass) and notes (summary, key points, homework)
use crate::audio::{self, Chunk, Chunker, Track};
use crate::db::Db;
use crate::engines::Engines;
use crate::{paths, summarize, AppState};
use anyhow::Result;
use serde_json::json;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc::UnboundedSender;

/// Chunks of each track (me, others) waiting for or in transcription: the caption bar shows "…" for a speaker
/// whose words are on the way.
static QUEUED: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

fn track_index(track: Track) -> usize {
    match track {
        Track::Me => 0,
        Track::Others => 1,
    }
}

fn chunk_done(track: Track) {
    let q = &QUEUED[track_index(track)];
    let mut n = q.load(Ordering::SeqCst);
    while n > 0 {
        match q.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(now) => n = now,
        }
    }
}

/// Loudness 0..1 for the caption bar's meters, from the RMS of a block of samples: -50 dB (room noise) is 0,
/// -10 dB is 1. On a decibel scale, because a call played at low volume reaches the loopback at -40 to -30 dB and
/// barely moved a linear meter (seen in testing).
pub(crate) fn meter_level(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 50.0) / 40.0).clamp(0.0, 1.0)
}

pub enum LiveJob {
    Chunk { meeting_id: i64, track: Track, chunk: Chunk },
    Finish { meeting_id: i64 },
}

pub enum PostJob {
    /// The meeting ended and its live transcript is complete.
    Finish { meeting_id: i64 },
    /// A meeting cut short by a quit or crash, finished at the next start (`refine`: rebuild the transcript from
    /// the recording, as the live queue was lost).
    Recover { meeting_id: i64, refine: bool },
    /// "Improve transcript".
    Refine { meeting_id: i64 },
    /// "Write summary" / "Rewrite notes".
    Notes { meeting_id: i64 },
}

impl PostJob {
    /// (meeting, improve the transcript first, write the summary). With automatic summaries off, a meeting that
    /// ends only gets its transcript; the summary waits until the user asks for it. "Improve transcript" rewrites
    /// a summary the meeting already has.
    pub(crate) fn plan(&self, auto_refine: bool, auto_summary: bool, has_notes: bool) -> (i64, bool, bool) {
        match *self {
            PostJob::Finish { meeting_id } => (meeting_id, auto_refine, auto_summary),
            PostJob::Recover { meeting_id, refine } => (meeting_id, refine, auto_summary),
            PostJob::Refine { meeting_id } => (meeting_id, true, auto_summary || has_notes),
            PostJob::Notes { meeting_id } => (meeting_id, false, true),
        }
    }

    fn meeting_id(&self) -> i64 {
        self.plan(false, false, false).0
    }
}

pub struct Session {
    pub meeting_id: i64,
    pub started_at: i64,
    pub source_app: Option<String>,
    /// The microphone is recorded ("You"); not for notes on a video.
    pub mic: bool,
    capture: audio::Capture,
    proc: JoinHandle<()>,
}

pub fn wav_path(app: &AppHandle, meeting_id: i64, track: Track) -> PathBuf {
    paths::recordings_dir(app).join(format!("{meeting_id}-{}.wav", track.key()))
}

type Wav = hound::WavWriter<BufWriter<std::fs::File>>;

struct TrackState {
    track: Track,
    chunker: Chunker,
    wav: Option<Wav>,
    last_audio: Instant,
}

impl TrackState {
    fn write(&mut self, samples: &[f32]) {
        if let Some(w) = self.wav.as_mut() {
            for &s in samples {
                let _ = w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
            }
        }
    }
    fn silence(&mut self, n: usize, out: &mut Vec<Chunk>) {
        if let Some(w) = self.wav.as_mut() {
            for _ in 0..n {
                let _ = w.write_sample(0i16);
            }
        }
        self.chunker.feed_silence(n, out);
    }
}

/// A WAV whose header was never finished (wfaster was closed, crashed or updated while recording) says it holds
/// less audio than the file does: fix the RIFF and data sizes from the file length. Returns false if the file is
/// not a WAV.
pub fn repair_wav(path: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom, Write};
    let Ok(mut f) = std::fs::OpenOptions::new().read(true).write(true).open(path) else { return false };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return false };
    let mut head = vec![0u8; 512.min(len as usize)];
    if f.read_exact(&mut head).is_err() || head.len() < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return false;
    }
    let mut off = 12usize;
    while off + 8 <= head.len() {
        let size = u32::from_le_bytes([head[off + 4], head[off + 5], head[off + 6], head[off + 7]]) as u64;
        if &head[off..off + 4] == b"data" {
            let data_start = off as u64 + 8;
            let actual = (len.saturating_sub(data_start) & !1).min(u32::MAX as u64);
            if actual == size {
                return true;
            }
            let riff = ((data_start + actual - 8).min(u32::MAX as u64) as u32).to_le_bytes();
            let ok = f.seek(SeekFrom::Start(4)).and_then(|_| f.write_all(&riff)).is_ok()
                && f.seek(SeekFrom::Start(off as u64 + 4)).and_then(|_| f.write_all(&(actual as u32).to_le_bytes())).is_ok();
            return ok && f.flush().is_ok();
        }
        off += 8 + size as usize + (size as usize & 1);
    }
    false
}

/// Length of the saved recording on the meeting timeline (the longer of the two tracks), in ms.
pub fn recorded_ms(app: &AppHandle, meeting_id: i64) -> Option<i64> {
    [Track::Me, Track::Others]
        .into_iter()
        .map(|t| wav_path(app, meeting_id, t))
        .filter(|p| p.is_file() && repair_wav(p))
        .filter_map(|p| hound::WavReader::open(p).ok())
        .map(|r| r.duration() as i64 / 16)
        .max()
}

/// Opens the track's WAV for writing. A resumed meeting (`offset_ms` > 0) continues the existing file, padded
/// with silence up to the resume point so both tracks stay on the same timeline as the transcript.
fn open_wav(path: &PathBuf, offset_ms: i64) -> Option<Wav> {
    let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let target = (offset_ms.max(0) as u64) * 16;
    let (mut w, have) = if offset_ms > 0 && path.is_file() && repair_wav(path) {
        let have = hound::WavReader::open(path).map(|r| r.duration() as u64).unwrap_or(0);
        (hound::WavWriter::append(path).ok()?, have)
    } else {
        (hound::WavWriter::create(path, spec).ok()?, 0)
    };
    for _ in have..target {
        let _ = w.write_sample(0i16);
    }
    Some(w)
}

impl Session {
    /// `offset_ms` is where this recording starts on the meeting timeline: 0 for a new meeting, the length
    /// recorded so far when resuming.
    pub fn start(
        app: &AppHandle,
        meeting_id: i64,
        started_at: i64,
        source_app: Option<String>,
        mic: bool,
        system_audio: bool,
        keep_audio: bool,
        offset_ms: i64,
    ) -> Result<(Self, Vec<String>)> {
        let (tx, rx) = mpsc::channel::<(Track, Vec<f32>)>();
        let (capture, warnings) = audio::start_capture(mic, system_audio, tx)?;
        let state = app.state::<AppState>();
        let live_tx = state.live_tx.clone();
        let backlog = state.backlog.clone();
        // Without the microphone (notes for a video) there is no "You" track: no silent recording, no lines.
        let mut tracks: Vec<TrackState> = [Track::Me, Track::Others]
            .into_iter()
            .filter(|t| mic || *t != Track::Me)
            .map(|t| TrackState {
                track: t,
                chunker: Chunker::default(),
                wav: if keep_audio { open_wav(&wav_path(app, meeting_id, t), offset_ms) } else { None },
                last_audio: Instant::now(),
            })
            .collect();
        let t0 = Instant::now();
        let app_h = app.clone();
        let proc = std::thread::Builder::new().name("recorder".into()).spawn(move || {
            let mut flushed = Instant::now();
            // Live activity for the caption bar and the meeting page: loudness, who is talking, words on the way.
            let mut peaks = [0f32; 2];
            let mut reported = Instant::now();
            let send = |track: Track, chunks: Vec<Chunk>| {
                for mut chunk in chunks {
                    chunk.start_ms += offset_ms;
                    backlog.fetch_add(1, Ordering::SeqCst);
                    QUEUED[track_index(track)].fetch_add(1, Ordering::SeqCst);
                    let _ = live_tx.send(LiveJob::Chunk { meeting_id, track, chunk });
                }
            };
            loop {
                let msg = rx.recv_timeout(Duration::from_millis(300));
                let now_samples = (t0.elapsed().as_millis() as u64) * 16;
                match msg {
                    Ok((track, samples)) => {
                        let rms = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32).sqrt();
                        let i = track_index(track);
                        peaks[i] = peaks[i].max(rms);
                        let Some(ts) = tracks.iter_mut().find(|t| t.track == track) else { continue };
                        let mut out = Vec::new();
                        // Keep every track on the wall clock: loopback sends nothing while the PC is silent.
                        let expected = now_samples.saturating_sub(samples.len() as u64);
                        let pos = ts.chunker.position();
                        if expected > pos + 4_800 {
                            ts.silence((expected - pos) as usize, &mut out);
                        }
                        ts.write(&samples);
                        ts.chunker.feed(&samples, &mut out);
                        ts.last_audio = Instant::now();
                        send(track, out);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                // Keep the WAV headers current, so a crash or forced close loses seconds, not the recording.
                if flushed.elapsed() >= Duration::from_secs(5) {
                    flushed = Instant::now();
                    for ts in tracks.iter_mut() {
                        if let Some(w) = ts.wav.as_mut() {
                            let _ = w.flush();
                        }
                    }
                }
                if reported.elapsed() >= Duration::from_millis(200) {
                    reported = Instant::now();
                    let info = |track: Track| {
                        let i = track_index(track);
                        let Some(ts) = tracks.iter().find(|t| t.track == track) else {
                            return json!({ "level": 0.0, "speaking": false, "pending": false });
                        };
                        json!({
                            "level": meter_level(peaks[i]),
                            "speaking": ts.chunker.speaking() && ts.last_audio.elapsed() < Duration::from_millis(600),
                            "pending": ts.chunker.pending() || QUEUED[i].load(Ordering::SeqCst) > 0,
                        })
                    };
                    let payload = json!({ "meetingId": meeting_id, "me": info(Track::Me), "others": info(Track::Others) });
                    peaks = [0.0; 2];
                    let _ = app_h.emit_to("captions", "meeting-activity", &payload);
                    let _ = app_h.emit_to("main", "meeting-activity", &payload);
                }
                // A track that went quiet: advance it with silence so pending speech gets emitted promptly.
                for ts in tracks.iter_mut() {
                    let pos = ts.chunker.position();
                    if ts.last_audio.elapsed() > Duration::from_millis(500) && now_samples > pos + 8_000 {
                        let mut out = Vec::new();
                        ts.silence((now_samples - pos) as usize, &mut out);
                        send(ts.track, out);
                    }
                }
            }
            for mut ts in tracks {
                let mut out = Vec::new();
                ts.chunker.flush(&mut out);
                send(ts.track, out);
                if let Some(w) = ts.wav.take() {
                    let _ = w.finalize();
                }
            }
            let _ = live_tx.send(LiveJob::Finish { meeting_id });
        })?;
        Ok((Session { meeting_id, started_at, source_app, mic, capture, proc }, warnings))
    }

    /// Stops capture and waits until the last audio has been queued for transcription.
    pub fn stop(self) {
        self.capture.stop();
        let _ = self.proc.join();
    }
}

// ---------------------------------------------------------------- transcript cleanup

/// Whisper invents these on silence/noise; drop them when the chunk had little speech.
pub(crate) fn clean_text(text: &str, speech_ms: u32) -> Option<String> {
    let mut t = text.to_string();
    for tag in ["[BLANK_AUDIO]", "[MUSIC]", "[Music]", "(music)", "[SOUND]", "[NOISE]", "[ Silence ]", "(silence)"] {
        t = t.replace(tag, " ");
    }
    let t = collapse_repeats(&t);
    let trimmed = t.trim_matches(|c: char| c == '[' || c == ']' || c == '(' || c == ')' || c.is_whitespace());
    if trimmed.is_empty() || ((t.starts_with('[') && t.ends_with(']')) || (t.starts_with('(') && t.ends_with(')'))) {
        return None;
    }
    // Stray vowel signs with no letters ("ू ू ू"): noise heard as Hindi.
    let tokens: Vec<&str> = t.split_whitespace().collect();
    if tokens.iter().filter(|w| w.chars().next().is_some_and(is_vowel_sign)).count() * 2 > tokens.len() {
        return None;
    }
    let norm: String = t.to_lowercase().chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect();
    let norm = norm.trim();
    const HALLUCINATIONS: &[&str] = &[
        "thank you", "thanks for watching", "thank you for watching", "thank you so much for watching",
        "please subscribe", "subscribe to my channel", "you", "bye", "okay", "subtitles by the amaraorg community",
        "thank you very much", "so", "uh", "um",
    ];
    if speech_ms < 2_500 && HALLUCINATIONS.contains(&norm) {
        return None;
    }
    Some(t)
}

/// A Devanagari (or generic combining) mark that can't start a word.
fn is_vowel_sign(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x0900..=0x0903 | 0x093A..=0x093C | 0x093E..=0x094F | 0x0951..=0x0957 | 0x0962..=0x0963)
}

/// Whisper sometimes loops: "a base base base base base." -> "a base.", "I think so I think so I think so" ->
/// "I think so". A word repeated 4+ times, or a phrase of up to 12 words 3+ times in a row, is kept once (its last
/// copy, which carries the punctuation). "very very good" and a phrase said twice are left alone.
fn collapse_repeats(text: &str) -> String {
    let toks: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = toks.iter().map(|t| t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()).collect();
    let mut out: Vec<&str> = Vec::with_capacity(toks.len());
    let mut i = 0;
    'next: while i < toks.len() {
        for n in 1..=12 {
            let pat = &norm[i..(i + n).min(toks.len())];
            if pat.len() < n || pat.iter().any(|w| w.is_empty()) {
                continue;
            }
            let mut reps = 1;
            while i + (reps + 1) * n <= toks.len() && norm[i + reps * n..i + (reps + 1) * n] == *pat {
                reps += 1;
            }
            if reps >= if n == 1 { 4 } else { 3 } {
                out.extend_from_slice(&toks[i + (reps - 1) * n..i + reps * n]);
                i += reps * n;
                continue 'next;
            }
        }
        out.push(toks[i]);
        i += 1;
    }
    out.join(" ")
}

// ---------------------------------------------------------------- echo removal
//
// On laptop speakers the microphone also hears the other participants, so their words show up twice:
// once from the computer audio ("Others") and once, a little later and fainter, from the mic ("You").
// A "You" line whose words mostly appear in an "Others" line from the same moment is that echo.

const ECHO_WINDOW_MS: i64 = 4_000;

/// The same words as the line before it on the same side (`previous`: the end of that line).
fn repeats_previous(text: &str, previous: &str) -> bool {
    let w = words(text);
    !w.is_empty() && w == words(previous)
}

pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 1)
        .map(str::to_string)
        .collect()
}

/// Is a mic ("me") line an echo of the computer audio? `others` are (start, end, words) of computer-audio
/// lines near it. Echo happens *while* the others talk and repeats (often garbled) their words; a real reply
/// usually comes after they stop.
pub fn is_echo(me_words: &[String], me_start: i64, me_end: i64, others: &[(i64, i64, &[String])]) -> bool {
    if me_words.is_empty() || others.is_empty() {
        return false;
    }
    let theirs: std::collections::HashSet<&str> = others.iter().flat_map(|o| o.2.iter().map(String::as_str)).collect();
    let hits = me_words.iter().filter(|w| theirs.contains(w.as_str())).count();
    let ratio = hits as f32 / me_words.len() as f32;
    let dur = (me_end - me_start).max(1) as f32;
    let covered: i64 = others.iter().map(|(s, e, _)| (me_end.min(*e) - me_start.max(*s)).max(0)).sum();
    let cover = (covered as f32 / dur).min(1.0);
    // Echo is heard at the same moment as the original, so some time overlap is always required;
    // a reply that merely reuses words ("Yes, I will send the release notes") comes afterwards.
    (cover >= 0.3 && me_words.len() >= 3 && ratio >= 0.6)
        || (cover >= 0.5 && me_words.len() < 3 && hits == me_words.len())
        || (cover >= 0.5 && ratio >= 0.35)
        || (cover >= 0.8 && me_words.len() <= 6)
}

struct Recent {
    id: i64,
    track: &'static str,
    start: i64,
    end: i64,
    words: Vec<String>,
}

fn near(r: &Recent, start: i64, end: i64) -> bool {
    r.start < end + ECHO_WINDOW_MS && r.end > start - ECHO_WINDOW_MS
}

/// Offline version for the "Improve transcript" pass: drops "me" segments that echo "others" ones.
fn drop_echoes(mut segs: Vec<(Track, i64, i64, String)>) -> Vec<(Track, i64, i64, String)> {
    segs.sort_by_key(|s| s.1);
    let others: Vec<(i64, i64, Vec<String>)> =
        segs.iter().filter(|s| s.0 == Track::Others).map(|s| (s.1, s.2, words(&s.3))).collect();
    segs.into_iter()
        .filter(|(track, start, end, text)| {
            if *track != Track::Me {
                return true;
            }
            let around: Vec<(i64, i64, &[String])> = others
                .iter()
                .filter(|(s, e, _)| *s < end + ECHO_WINDOW_MS && *e > start - ECHO_WINDOW_MS)
                .map(|(s, e, w)| (*s, *e, w.as_slice()))
                .collect();
            !is_echo(&words(text), *start, *end, &around)
        })
        .collect()
}

fn emit_meeting(app: &AppHandle, id: i64) {
    let _ = app.emit("meeting-updated", json!({ "id": id }));
}

// ---------------------------------------------------------------- workers

pub fn spawn_live_worker(app: AppHandle, mut rx: tokio::sync::mpsc::UnboundedReceiver<LiveJob>, post_tx: UnboundedSender<PostJob>) {
    tauri::async_runtime::spawn(async move {
        let mut context: std::collections::HashMap<(i64, &'static str), String> = Default::default();
        let mut recent: std::collections::HashMap<i64, std::collections::VecDeque<Recent>> = Default::default();
        while let Some(job) = rx.recv().await {
            let state = app.state::<AppState>();
            match job {
                LiveJob::Chunk { meeting_id, track, chunk } => {
                    let (model, lang, langs, words_list) = {
                        let s = state.settings.read().unwrap();
                        (s.live_model.clone(), s.language.clone(), s.my_languages.clone(), s.dictionary.clone())
                    };
                    let glossary = crate::vocab::whisper_prompt(&words_list);
                    let previous = context.get(&(meeting_id, track.key())).cloned().unwrap_or_default();
                    let prompt = format!("{glossary} {previous}").trim().to_string();
                    let res = state.engines.transcribe_checked(&model, &chunk.samples, &lang, &prompt, &langs).await;
                    state.backlog.fetch_sub(1, Ordering::SeqCst);
                    chunk_done(track);
                    match res {
                        Ok(text) => {
                            let text = text.filter(|t| !crate::vocab::echoes_prompt(t, &glossary)).unwrap_or_default();
                            let text = clean_text(&text, chunk.speech_ms).map(|t| crate::vocab::apply_words(&t, &words_list));
                            // Whisper is given the previous line as context and sometimes just repeats it.
                            let text = text.filter(|t| !repeats_previous(t, &previous));
                            if let Some(text) = text {
                                let end_ms = chunk.start_ms + (chunk.samples.len() / 16) as i64;
                                let start_ms = chunk.start_ms;
                                let w = words(&text);
                                let list = recent.entry(meeting_id).or_default();
                                let mut skip = false;
                                if track == Track::Me {
                                    let around: Vec<(i64, i64, &[String])> = list
                                        .iter()
                                        .filter(|r| r.track == "others" && near(r, start_ms, end_ms))
                                        .map(|r| (r.start, r.end, r.words.as_slice()))
                                        .collect();
                                    skip = is_echo(&w, start_ms, end_ms, &around);
                                } else {
                                    // The computer-audio line arrived after its echo: re-check the mic lines around it.
                                    let mut echoes = Vec::new();
                                    for r in list.iter().filter(|r| r.track == "me" && near(r, start_ms, end_ms)) {
                                        let mut around: Vec<(i64, i64, &[String])> = list
                                            .iter()
                                            .filter(|o| o.track == "others" && near(o, r.start, r.end))
                                            .map(|o| (o.start, o.end, o.words.as_slice()))
                                            .collect();
                                        around.push((start_ms, end_ms, w.as_slice()));
                                        if is_echo(&r.words, r.start, r.end, &around) {
                                            echoes.push(r.id);
                                        }
                                    }
                                    for id in &echoes {
                                        let _ = state.db.delete_segment(*id);
                                        let _ = app.emit("segment-removed", json!({ "meetingId": meeting_id, "id": id }));
                                    }
                                    list.retain(|r| !echoes.contains(&r.id));
                                }
                                if !skip {
                                    if let Ok(seg) = state.db.add_segment(meeting_id, track.key(), "live", start_ms, end_ms, &text) {
                                        list.push_back(Recent { id: seg.id, track: track.key(), start: start_ms, end: end_ms, words: w });
                                        if list.len() > 40 {
                                            list.pop_front();
                                        }
                                        let _ = app.emit("segment", &seg);
                                    }
                                }
                                let tail: String = text.chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect();
                                context.insert((meeting_id, track.key()), tail);
                            }
                        }
                        Err(e) => {
                            eprintln!("transcription failed: {e:#}");
                            let _ = app.emit("engine-error", format!("{e:#}"));
                        }
                    }
                    let _ = app.emit("backlog", state.backlog.load(Ordering::SeqCst));
                }
                LiveJob::Finish { meeting_id } => {
                    context.retain(|(id, _), _| *id != meeting_id);
                    recent.remove(&meeting_id);
                    let _ = post_tx.send(PostJob::Finish { meeting_id });
                }
            }
        }
    });
}

pub fn spawn_post_worker(app: AppHandle, mut rx: tokio::sync::mpsc::UnboundedReceiver<PostJob>) {
    tauri::async_runtime::spawn(async move {
        while let Some(job) = rx.recv().await {
            let state = app.state::<AppState>();
            let db = state.db.clone();
            let engines = state.engines.clone();
            let settings = state.settings.read().unwrap().clone();
            let id = job.meeting_id();
            let Some(meeting) = db.get_meeting(id).ok().flatten() else {
                continue; // deleted meanwhile
            };
            let (_, refine, summary) = job.plan(settings.auto_refine, settings.auto_summary, meeting.notes.is_some());
            // Email sorting may use the notes model at the same time: neither stops it under the other.
            let hold = engines.hold_notes();
            let exists = |db: &Arc<Db>| db.get_meeting(id).ok().flatten().is_some();
            if refine {
                let _ = db.set_status(id, "refining", None);
                emit_meeting(&app, id);
                if let Err(e) = refine_transcript(&app, &db, &engines, id, &settings).await {
                    eprintln!("refine failed: {e:#}");
                    let _ = app.emit("engine-error", format!("Improve transcript failed: {e:#}"));
                }
            }
            if !exists(&db) {
                continue; // deleted while its transcript was improved
            }
            if !summary {
                // Automatic summaries are off: the transcript is ready; "Write summary" writes the notes.
                let _ = db.set_status(id, "done", None);
                emit_meeting(&app, id);
                crate::notify_transcript_ready(&app, id);
                drop(hold);
                if rx.is_empty() {
                    engines.stop_llama().await; // started by an earlier job that had more work queued
                }
                continue;
            }
            let _ = db.set_status(id, "summarizing", None);
            emit_meeting(&app, id);
            match summarize::write_notes(&db, &engines, id, &settings.llm_model, &settings.notes_language).await {
                Ok(()) if !exists(&db) => continue, // deleted while the notes were written
                Ok(()) => {
                    let _ = db.set_status(id, "done", None);
                    crate::notify_notes_ready(&app, id);
                }
                Err(e) => {
                    let _ = db.set_status(id, "error", Some(&format!("{e:#}")));
                }
            }
            emit_meeting(&app, id);
            drop(hold);
            // Give the RAM back unless more work is queued.
            if rx.is_empty() {
                engines.stop_llama().await;
            }
        }
    });
}

fn read_wav(path: &PathBuf) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path)?;
    Ok(r.samples::<i16>().filter_map(|s| s.ok()).map(|s| s as f32 / i16::MAX as f32).collect())
}

/// Second pass over the saved recordings with the more accurate model; replaces the live transcript.
async fn refine_transcript(app: &AppHandle, db: &Arc<Db>, engines: &Arc<Engines>, id: i64, settings: &crate::settings::Settings) -> Result<()> {
    let (model, lang, langs, words_list) = (&settings.refine_model, &settings.language, &settings.my_languages, &settings.dictionary);
    let glossary = crate::vocab::whisper_prompt(words_list);
    let mut jobs: Vec<(Track, Chunk)> = Vec::new();
    for track in [Track::Me, Track::Others] {
        let path = wav_path(app, id, track);
        if !path.is_file() || !repair_wav(&path) {
            continue;
        }
        let samples = read_wav(&path)?;
        let mut c = Chunker::default();
        let mut out = Vec::new();
        for block in samples.chunks(16_000) {
            c.feed(block, &mut out);
        }
        c.flush(&mut out);
        jobs.extend(out.into_iter().map(|ch| (track, ch)));
    }
    if jobs.is_empty() {
        anyhow::bail!("No saved audio for this meeting (turn on \"Keep audio recordings\" in Settings).");
    }
    let total = jobs.len();
    let mut segs: Vec<(Track, i64, i64, String)> = Vec::new();
    let mut prompts: std::collections::HashMap<&'static str, String> = Default::default();
    for (i, (track, ch)) in jobs.into_iter().enumerate() {
        let previous = prompts.get(track.key()).cloned().unwrap_or_default();
        let prompt = format!("{glossary} {previous}").trim().to_string();
        let text = engines.transcribe_checked(model, &ch.samples, lang, &prompt, &langs).await?;
        let text = text.filter(|t| !crate::vocab::echoes_prompt(t, &glossary)).unwrap_or_default();
        if let Some(text) = clean_text(&text, ch.speech_ms).map(|t| crate::vocab::apply_words(&t, &words_list)) {
            let end = ch.start_ms + (ch.samples.len() / 16) as i64;
            prompts.insert(track.key(), text.chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect());
            segs.push((track, ch.start_ms, end, text));
        }
        let _ = app.emit("refine-progress", json!({ "id": id, "done": i + 1, "total": total }));
    }
    db.clear_segments(id, "refined")?;
    for (track, s, e, text) in drop_echoes(segs) {
        db.add_segment(id, track.key(), "refined", s, e, &text)?;
    }
    Ok(())
}

pub fn backlog_counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Found in review: a recording cut off by a crash kept a header saying "0 samples", so it could not be read
    /// and Resume wrote silence over it.
    #[test]
    fn a_wav_left_unfinished_by_a_crash_is_repaired() {
        let dir = std::env::temp_dir().join(format!("wfaster-repair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("1-me.wav");
        let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..16_000 {
            w.write_sample((i % 100) as i16).unwrap();
        }
        w.flush().unwrap(); // the last header update before the crash
        std::mem::forget(w); // a crash: no finalize
        let len_before = hound::WavReader::open(&path).unwrap().duration();
        assert_eq!(len_before, 16_000);
        // Simulate the audio that did reach the disk after the last header update.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(&[7u8, 0].repeat(8_000)).unwrap();
        }
        assert!(repair_wav(&path));
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 24_000);
        assert!(repair_wav(&path), "an intact file stays as it is");
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 24_000);
        assert!(!repair_wav(&dir.join("missing.wav")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Resume appends to the saved recording, padded with silence so it lines up with the transcript.
    #[test]
    fn resume_appends_to_wav_and_pads_to_the_resume_point() {
        let dir = std::env::temp_dir().join(format!("wfaster-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("1-me.wav");
        let mut w = open_wav(&path, 0).unwrap();
        for _ in 0..16_000 {
            w.write_sample(1000i16).unwrap(); // 1 s of audio
        }
        w.finalize().unwrap();

        let mut w = open_wav(&path, 3_000).unwrap(); // resume at 3 s
        for _ in 0..8_000 {
            w.write_sample(2000i16).unwrap(); // 0.5 s more
        }
        w.finalize().unwrap();

        let samples: Vec<i16> = hound::WavReader::open(&path).unwrap().samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len(), 3_500 * 16);
        assert_eq!(samples[0], 1000);
        assert!(samples[16_000..48_000].iter().all(|&s| s == 0), "gap is silence");
        assert_eq!(samples[48_000], 2000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cases taken from a real test recording on laptop speakers.
    #[test]
    fn detects_speaker_echo_but_keeps_real_replies() {
        let a = words("OK. Priya, can you follow up with the legal team and get the approval by Thursday?");
        let b = words("Yes, I will email legal today and confirm by Thursday.");
        let c = words("Good. We decided to move the launch date from Friday to next Monday, because testing is not complete.");
        let d = words("Agreed. Also, someone needs to update the release notes and the app store screenshots.");
        let e = words("I will update the release notes myself by Friday. Umit should prepare the new screenshots by Saturday.");
        let others: Vec<(i64, i64, &[String])> = vec![
            (24_990, 31_200, &a),
            (31_620, 35_520, &b),
            (35_910, 42_990, &c),
            (43_380, 49_770, &d),
            (50_280, 57_090, &e),
        ];
        // Close copy, garbled copy, and a mix, all while the others were talking.
        assert!(is_echo(&words("you follow up with the legal t-shirt and get the approval by June."), 27_750, 30_840, &others));
        assert!(is_echo(&words("There's something's going on."), 33_930, 36_960, &others));
        assert!(is_echo(&words("I will update you on these notes myself. Bye, brother."), 49_200, 53_430, &others));
        // Real replies after the other person finished speaking.
        assert!(!is_echo(&words("Sure, I will send the contract to finance tomorrow."), 57_500, 61_000, &others));
        assert!(!is_echo(&words("Yes I will send the release notes tonight"), 57_500, 60_000, &others));
        assert!(!is_echo(&words("Yes"), 57_300, 57_900, &others));
    }

    #[test]
    fn refine_pass_drops_echo_lines() {
        let segs = vec![
            (Track::Others, 1_000, 6_000, "Can you send the deck by Friday?".to_string()),
            (Track::Me, 1_500, 6_500, "can you send the deck by friday".to_string()),
            (Track::Me, 7_000, 9_000, "Sure, I will do it tonight.".to_string()),
        ];
        let kept = drop_echoes(segs);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1].3, "Sure, I will do it tonight.");
    }

    #[test]
    fn caption_meters_show_quiet_calls_and_not_room_noise() {
        assert_eq!(meter_level(0.0), 0.0);
        assert!(meter_level(0.002) < 0.08, "room noise stays dark");
        assert!(meter_level(0.012) > 0.2, "a quiet call lights two bars");
        assert!(meter_level(0.1) > 0.6, "normal speech lights all four");
        assert_eq!(meter_level(2.0), 1.0);
    }

    #[test]
    fn with_automatic_summaries_off_a_meeting_gets_its_transcript_and_waits_for_write_summary() {
        let ended = PostJob::Finish { meeting_id: 7 };
        assert_eq!(ended.plan(false, true, false), (7, false, true), "on: the summary is written when the call ends");
        assert_eq!(ended.plan(false, false, false), (7, false, false), "off: transcript only");
        assert_eq!(ended.plan(true, false, false), (7, true, false), "the transcript is still improved if asked");
        // Notes cut short by a crash follow the same choice.
        assert_eq!(PostJob::Recover { meeting_id: 7, refine: true }.plan(false, false, false), (7, true, false));
        assert_eq!(PostJob::Recover { meeting_id: 7, refine: false }.plan(false, true, false), (7, false, true));
        // Write summary always writes it.
        assert_eq!(PostJob::Notes { meeting_id: 7 }.plan(false, false, false), (7, false, true));
        // Improve transcript rewrites a summary the meeting has, and writes none it doesn't have.
        assert_eq!(PostJob::Refine { meeting_id: 7 }.plan(false, false, true), (7, true, true));
        assert_eq!(PostJob::Refine { meeting_id: 7 }.plan(false, false, false), (7, true, false));
    }

    /// Seen in a real lecture (NPTEL on YouTube): the live model looped on a word, repeated the line before, and
    /// wrote stray Hindi vowel signs for noise.
    #[test]
    fn cleans_whisper_loops_repeats_and_stray_vowel_signs() {
        let looped = "So, this is with a base base base base base base base base base base base base base base base.";
        assert_eq!(clean_text(looped, 5_000).as_deref(), Some("So, this is with a base."));
        assert_eq!(clean_text("I think so I think so I think so I think so", 5_000).as_deref(), Some("I think so"));
        assert_eq!(clean_text("This is very very good.", 3_000).as_deref(), Some("This is very very good."));
        let long_loop = "okay, so let us complete this list first and then, okay, so let us complete this list first and then, \
                         okay, so let us complete this list first and then, okay, so let us complete";
        assert_eq!(
            clean_text(long_loop, 8_000).as_deref(),
            Some("okay, so let us complete this list first and then, okay, so let us complete")
        );
        let asked_and_answered = "What is the difference between the two? The difference between the two is speed.";
        assert_eq!(clean_text(asked_and_answered, 5_000).as_deref(), Some(asked_and_answered), "said twice is speech");
        assert_eq!(clean_text("ू ू ू ू ू", 3_000), None);
        assert_eq!(clean_text("नमस्ते दोस्तों, आज हम पढ़ेंगे।", 3_000).as_deref(), Some("नमस्ते दोस्तों, आज हम पढ़ेंगे।"));
        assert!(repeats_previous("So, you have already read everything.", "So, you have already read everything."));
        assert!(!repeats_previous("So, you have already read everything.", "How the fluid flows."));
        assert!(!repeats_previous("Yes.", ""));
    }

    #[test]
    fn drops_whisper_hallucinations_on_short_audio() {
        assert_eq!(clean_text(" Thank you.", 800), None);
        assert_eq!(clean_text("[BLANK_AUDIO]", 3_000), None);
        assert_eq!(clean_text("(music)", 3_000), None);
        assert_eq!(clean_text("Thank you.", 4_000).as_deref(), Some("Thank you."));
        assert_eq!(clean_text("Send the report by Friday.", 900).as_deref(), Some("Send the report by Friday."));
    }
}
