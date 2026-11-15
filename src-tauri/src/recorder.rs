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

pub enum LiveJob {
    Chunk { meeting_id: i64, track: Track, chunk: Chunk },
    Finish { meeting_id: i64 },
}

pub enum PostJob {
    Finish { meeting_id: i64 },
    Refine { meeting_id: i64 },
    Notes { meeting_id: i64 },
}

pub struct Session {
    pub meeting_id: i64,
    pub started_at: i64,
    pub source_app: Option<String>,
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

/// Length of the saved recording on the meeting timeline (the longer of the two tracks), in ms.
pub fn recorded_ms(app: &AppHandle, meeting_id: i64) -> Option<i64> {
    [Track::Me, Track::Others]
        .into_iter()
        .filter_map(|t| hound::WavReader::open(wav_path(app, meeting_id, t)).ok())
        .map(|r| r.duration() as i64 / 16)
        .max()
}

/// Opens the track's WAV for writing. A resumed meeting (`offset_ms` > 0) continues the existing file, padded
/// with silence up to the resume point so both tracks stay on the same timeline as the transcript.
fn open_wav(path: &PathBuf, offset_ms: i64) -> Option<Wav> {
    let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let target = (offset_ms.max(0) as u64) * 16;
    let (mut w, have) = if offset_ms > 0 && path.is_file() {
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
        system_audio: bool,
        keep_audio: bool,
        offset_ms: i64,
    ) -> Result<(Self, Vec<String>)> {
        let (tx, rx) = mpsc::channel::<(Track, Vec<f32>)>();
        let (capture, warnings) = audio::start_capture(system_audio, tx)?;
        let state = app.state::<AppState>();
        let live_tx = state.live_tx.clone();
        let backlog = state.backlog.clone();
        let mut tracks: Vec<TrackState> = [Track::Me, Track::Others]
            .into_iter()
            .map(|t| TrackState {
                track: t,
                chunker: Chunker::default(),
                wav: if keep_audio { open_wav(&wav_path(app, meeting_id, t), offset_ms) } else { None },
                last_audio: Instant::now(),
            })
            .collect();
        let t0 = Instant::now();
        let proc = std::thread::Builder::new().name("recorder".into()).spawn(move || {
            let send = |track: Track, chunks: Vec<Chunk>| {
                for mut chunk in chunks {
                    chunk.start_ms += offset_ms;
                    backlog.fetch_add(1, Ordering::SeqCst);
                    let _ = live_tx.send(LiveJob::Chunk { meeting_id, track, chunk });
                }
            };
            loop {
                let msg = rx.recv_timeout(Duration::from_millis(300));
                let now_samples = (t0.elapsed().as_millis() as u64) * 16;
                match msg {
                    Ok((track, samples)) => {
                        let ts = tracks.iter_mut().find(|t| t.track == track).unwrap();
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
        Ok((Session { meeting_id, started_at, source_app, capture, proc }, warnings))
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
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = t.trim_matches(|c: char| c == '[' || c == ']' || c == '(' || c == ')' || c.is_whitespace());
    if trimmed.is_empty() || ((t.starts_with('[') && t.ends_with(']')) || (t.starts_with('(') && t.ends_with(')'))) {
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

// ---------------------------------------------------------------- echo removal
//
// On laptop speakers the microphone also hears the other participants, so their words show up twice:
// once from the computer audio ("Others") and once, a little later and fainter, from the mic ("You").
// A "You" line whose words mostly appear in an "Others" line from the same moment is that echo.

const ECHO_WINDOW_MS: i64 = 4_000;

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
                    let (model, lang) = {
                        let s = state.settings.read().unwrap();
                        (s.live_model.clone(), s.language.clone())
                    };
                    let prompt = context.get(&(meeting_id, track.key())).cloned().unwrap_or_default();
                    let res = state.engines.transcribe(&model, &chunk.samples, &lang, &prompt).await;
                    state.backlog.fetch_sub(1, Ordering::SeqCst);
                    match res {
                        Ok(text) => {
                            if let Some(text) = clean_text(&text, chunk.speech_ms) {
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
            let (id, refine) = match job {
                PostJob::Finish { meeting_id } => (meeting_id, settings.auto_refine),
                PostJob::Refine { meeting_id } => (meeting_id, true),
                PostJob::Notes { meeting_id } => (meeting_id, false),
            };
            if db.get_meeting(id).ok().flatten().is_none() {
                continue; // deleted meanwhile
            }
            if refine {
                let _ = db.set_status(id, "refining", None);
                emit_meeting(&app, id);
                if let Err(e) = refine_transcript(&app, &db, &engines, id, &settings.refine_model, &settings.language).await {
                    eprintln!("refine failed: {e:#}");
                    let _ = app.emit("engine-error", format!("Improve transcript failed: {e:#}"));
                }
            }
            let _ = db.set_status(id, "summarizing", None);
            emit_meeting(&app, id);
            match summarize::write_notes(&db, &engines, id, &settings.llm_model, &settings.notes_language).await {
                Ok(()) => {
                    let _ = db.set_status(id, "done", None);
                    crate::notify_notes_ready(&app, id);
                }
                Err(e) => {
                    let _ = db.set_status(id, "error", Some(&format!("{e:#}")));
                }
            }
            emit_meeting(&app, id);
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
async fn refine_transcript(app: &AppHandle, db: &Arc<Db>, engines: &Arc<Engines>, id: i64, model: &str, lang: &str) -> Result<()> {
    let mut jobs: Vec<(Track, Chunk)> = Vec::new();
    for track in [Track::Me, Track::Others] {
        let path = wav_path(app, id, track);
        if !path.is_file() {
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
        let prompt = prompts.get(track.key()).cloned().unwrap_or_default();
        let text = engines.transcribe(model, &ch.samples, lang, &prompt).await?;
        if let Some(text) = clean_text(&text, ch.speech_ms) {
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
    fn drops_whisper_hallucinations_on_short_audio() {
        assert_eq!(clean_text(" Thank you.", 800), None);
        assert_eq!(clean_text("[BLANK_AUDIO]", 3_000), None);
        assert_eq!(clean_text("(music)", 3_000), None);
        assert_eq!(clean_text("Thank you.", 4_000).as_deref(), Some("Thank you."));
        assert_eq!(clean_text("Send the report by Friday.", 900).as_deref(), Some("Send the report by Friday."));
    }
}
