//! Audio capture (microphone + computer audio via WASAPI loopback), resampling to 16 kHz mono,
//! and a simple energy-based chunker that cuts speech at natural pauses for transcription.
use anyhow::{anyhow, bail, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use std::sync::mpsc;
use std::thread::JoinHandle;

pub const RATE: usize = 16_000;
const FRAME: usize = 480; // 30 ms at 16 kHz

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Track {
    Me,
    Others,
}

impl Track {
    pub fn key(self) -> &'static str {
        match self {
            Track::Me => "me",
            Track::Others => "others",
        }
    }
}

// ---------------------------------------------------------------- capture

pub struct Capture {
    stop_tx: mpsc::Sender<()>,
    handle: Option<JoinHandle<()>>,
}

impl Capture {
    pub fn stop(mut self) {
        let _ = self.stop_tx.send(());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Starts capture on a dedicated thread (cpal streams are not Send). Returns warnings, e.g. when the
/// computer audio could not be opened but the microphone works.
/// Records the microphone (`mic`, as "You") and/or what the computer plays (`system_audio`, as "Others"). Notes for
/// a video record only the computer's sound: the room is not part of a lecture.
pub fn start_capture(mic: bool, system_audio: bool, tx: mpsc::Sender<(Track, Vec<f32>)>) -> Result<(Capture, Vec<String>)> {
    let (ready_tx, ready_rx) = mpsc::channel::<Result<Vec<String>, String>>();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let handle = std::thread::Builder::new().name("audio-capture".into()).spawn(move || {
        let host = cpal::default_host();
        let mut streams = Vec::new();
        let mut warnings = Vec::new();
        if mic {
            match host.default_input_device() {
                Some(dev) => match open_stream(&dev, true, Track::Me, tx.clone()) {
                    Ok(s) => streams.push(s),
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("Microphone could not be opened: {e}")));
                        return;
                    }
                },
                None => {
                    let _ = ready_tx.send(Err("No microphone found.".into()));
                    return;
                }
            }
        }
        if system_audio {
            let problem = match host.default_output_device() {
                Some(dev) => match open_stream(&dev, false, Track::Others, tx.clone()) {
                    Ok(s) => {
                        streams.push(s);
                        None
                    }
                    Err(e) => Some(format!("Computer audio could not be captured: {e}")),
                },
                None => Some("No speaker/headphone device found; only your microphone is recorded.".to_string()),
            };
            if let Some(p) = problem {
                if !mic {
                    let _ = ready_tx.send(Err(p));
                    return;
                }
                warnings.push(p);
            }
        }
        drop(tx);
        let _ = ready_tx.send(Ok(warnings));
        let _ = stop_rx.recv();
        drop(streams);
    })?;
    match ready_rx.recv() {
        Ok(Ok(w)) => Ok((Capture { stop_tx, handle: Some(handle) }, w)),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(anyhow!(e))
        }
        Err(_) => Err(anyhow!("audio thread ended unexpectedly")),
    }
}

/// `input = false` opens an input stream on an OUTPUT device, which WASAPI turns into loopback capture.
fn open_stream(dev: &cpal::Device, input: bool, track: Track, tx: mpsc::Sender<(Track, Vec<f32>)>) -> Result<cpal::Stream> {
    let cfg = if input { dev.default_input_config()? } else { dev.default_output_config()? };
    let channels = cfg.channels() as usize;
    let rate = cfg.sample_rate() as usize;
    let fmt = cfg.sample_format();
    let sc: cpal::StreamConfig = cfg.into();
    let stream = match fmt {
        SampleFormat::F32 => build::<f32>(dev, sc, channels, rate, track, tx)?,
        SampleFormat::I16 => build::<i16>(dev, sc, channels, rate, track, tx)?,
        SampleFormat::I32 => build::<i32>(dev, sc, channels, rate, track, tx)?,
        SampleFormat::U16 => build::<u16>(dev, sc, channels, rate, track, tx)?,
        SampleFormat::U8 => build::<u8>(dev, sc, channels, rate, track, tx)?,
        other => bail!("unsupported sample format {other}"),
    };
    stream.play()?;
    Ok(stream)
}

fn build<T>(
    dev: &cpal::Device,
    sc: cpal::StreamConfig,
    channels: usize,
    rate: usize,
    track: Track,
    tx: mpsc::Sender<(Track, Vec<f32>)>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut rs = Resampler::new(rate);
    let channels = channels.max(1);
    let stream = dev.build_input_stream::<T, _, _>(
        sc,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let mono: Vec<f32> = data
                .chunks(channels)
                .map(|f| f.iter().map(|&x| f32::from_sample(x)).sum::<f32>() / f.len() as f32)
                .collect();
            let out = rs.process(&mono);
            if !out.is_empty() {
                let _ = tx.send((track, out));
            }
        },
        move |e| eprintln!("audio stream error ({}): {e}", track.key()),
        None,
    )?;
    Ok(stream)
}

/// Box-filter + linear-interpolation resampler to 16 kHz. Good enough for speech recognition.
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
    width: usize,
    hist: Vec<f32>,
}

impl Resampler {
    pub fn new(in_rate: usize) -> Self {
        let ratio = in_rate as f64 / RATE as f64;
        Self { step: ratio, pos: 1.0, prev: 0.0, width: ratio.round().max(1.0) as usize, hist: Vec::new() }
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let mut filtered = Vec::with_capacity(input.len());
        for &x in input {
            self.hist.push(x);
            if self.hist.len() > self.width {
                self.hist.remove(0);
            }
            filtered.push(self.hist.iter().sum::<f32>() / self.hist.len() as f32);
        }
        let mut out = Vec::with_capacity((input.len() as f64 / self.step) as usize + 2);
        let n = filtered.len() as f64;
        while self.pos < n {
            let i = self.pos.floor() as usize;
            let frac = (self.pos - i as f64) as f32;
            let a = if i == 0 { self.prev } else { filtered[i - 1] };
            let b = filtered[i];
            out.push(a + (b - a) * frac);
            self.pos += self.step;
        }
        if let Some(&last) = filtered.last() {
            self.prev = last;
            self.pos -= n;
        }
        out
    }
}

// ---------------------------------------------------------------- chunker

pub struct Chunk {
    /// Position of the first sample on the meeting timeline, in ms.
    pub start_ms: i64,
    pub samples: Vec<f32>,
    pub speech_ms: u32,
}

/// Collects 16 kHz audio and emits a chunk at each natural pause (or every ~25 s during long monologues).
pub struct Chunker {
    pos: u64,        // samples fed so far
    partial: Vec<f32>,
    buf: Vec<f32>,
    buf_start: u64,
    speech_frames: u32,
    trailing_silence: u32,
    /// RMS of the last ~10 s of frames; the quietest one is the noise floor. Speech always has small
    /// gaps between words, so unlike a running average this does not drift up during long talks.
    recent_rms: std::collections::VecDeque<f32>,
}

const NOISE_WINDOW: usize = 333; // ~10 s of 30 ms frames

const PREROLL: usize = RATE * 3 / 10; // 300 ms kept before speech
const MIN_SPEECH_FRAMES: u32 = 10; // 300 ms
const PAUSE_FRAMES: u32 = 23; // ~700 ms of silence ends a phrase
// Whisper pays a fixed cost per request (the encoder always sees a 30 s window), so avoid tiny chunks:
// a 6 s chunk measured ~2-4 s on a 16-thread CPU, a 59 s file ~23 s.
const MIN_CHUNK: usize = RATE * 4; // 4 s
const MAX_CHUNK: usize = RATE * 25; // 25 s

impl Default for Chunker {
    fn default() -> Self {
        Self {
            pos: 0,
            partial: Vec::new(),
            buf: Vec::new(),
            buf_start: 0,
            speech_frames: 0,
            trailing_silence: 0,
            recent_rms: std::collections::VecDeque::with_capacity(NOISE_WINDOW + 1),
        }
    }
}

impl Chunker {
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Someone is talking on this track right now (speech in the last ~1 s).
    pub fn speaking(&self) -> bool {
        self.speech_frames >= 5 && self.trailing_silence < 34
    }

    /// Speech has been heard that is not yet in a chunk (it is sent at the next pause).
    pub fn pending(&self) -> bool {
        self.speech_frames >= MIN_SPEECH_FRAMES
    }

    pub fn feed(&mut self, samples: &[f32], out: &mut Vec<Chunk>) {
        self.partial.extend_from_slice(samples);
        let mut off = 0;
        while self.partial.len() - off >= FRAME {
            let frame: Vec<f32> = self.partial[off..off + FRAME].to_vec();
            off += FRAME;
            self.frame(&frame, out);
        }
        self.partial.drain(..off);
    }

    pub fn feed_silence(&mut self, n: usize, out: &mut Vec<Chunk>) {
        let zeros = vec![0.0f32; FRAME];
        let mut left = n;
        // Top up the partial frame first, then whole frames.
        while left > 0 {
            let take = left.min(FRAME);
            self.feed(&zeros[..take], out);
            left -= take;
            // Long gaps of pure silence: nothing pending, so just advance the clock.
            if self.buf.is_empty() && self.partial.is_empty() && left > FRAME * 4 {
                let skip = (left / FRAME) * FRAME;
                self.pos += skip as u64;
                left -= skip;
            }
        }
    }

    fn frame(&mut self, frame: &[f32], out: &mut Vec<Chunk>) {
        let frame_start = self.pos;
        self.pos += frame.len() as u64;
        let rms = (frame.iter().map(|x| x * x).sum::<f32>() / frame.len() as f32).sqrt();
        self.recent_rms.push_back(rms);
        if self.recent_rms.len() > NOISE_WINDOW {
            self.recent_rms.pop_front();
        }
        let noise = self.recent_rms.iter().copied().fold(f32::MAX, f32::min);
        let speech = rms > (noise * 3.0).max(0.006);

        if self.buf.is_empty() {
            self.buf_start = frame_start;
        }
        self.buf.extend_from_slice(frame);
        if speech {
            self.speech_frames += 1;
            self.trailing_silence = 0;
        } else {
            self.trailing_silence += 1;
        }

        if self.speech_frames == 0 && self.buf.len() > PREROLL {
            let drop = self.buf.len() - PREROLL;
            self.buf.drain(..drop);
            self.buf_start += drop as u64;
            self.trailing_silence = 0;
            return;
        }
        // A short blip followed by a long silence: discard it.
        if self.speech_frames < MIN_SPEECH_FRAMES && self.trailing_silence > 50 {
            self.reset_keep_preroll();
            return;
        }
        if self.speech_frames >= MIN_SPEECH_FRAMES && self.trailing_silence >= PAUSE_FRAMES && self.buf.len() >= MIN_CHUNK {
            let keep = self.buf.len() - (self.trailing_silence as usize).saturating_sub(10) * FRAME;
            self.emit(keep, out);
        } else if self.buf.len() >= MAX_CHUNK {
            // Cut at the quietest frame in the last 5 s so we don't split a word.
            let search_from = self.buf.len().saturating_sub(RATE * 5);
            let mut best = self.buf.len();
            let mut best_rms = f32::MAX;
            let mut i = search_from - search_from % FRAME;
            while i + FRAME <= self.buf.len() {
                let r = self.buf[i..i + FRAME].iter().map(|x| x * x).sum::<f32>();
                if r < best_rms {
                    best_rms = r;
                    best = i + FRAME;
                }
                i += FRAME;
            }
            // The speech after the cut stays in the buffer for the next chunk: count it as speech already, or the
            // "no speech yet" trim below would throw it away on the next quiet frame (up to 5 s of words lost).
            let threshold = (noise * 3.0).max(0.006);
            let tail_speech = self.buf[best.min(self.buf.len())..]
                .chunks(FRAME)
                .filter(|f| (f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32).sqrt() > threshold)
                .count() as u32;
            self.speech_frames = self.speech_frames.saturating_sub(tail_speech);
            self.emit(best, out);
            self.speech_frames = tail_speech;
        }
    }

    fn emit(&mut self, len: usize, out: &mut Vec<Chunk>) {
        let len = len.min(self.buf.len());
        let rest = self.buf.split_off(len);
        let samples = std::mem::replace(&mut self.buf, rest);
        let speech_ms = self.speech_frames * 30;
        let start = self.buf_start;
        self.buf_start += len as u64;
        self.speech_frames = 0;
        self.trailing_silence = 0;
        if speech_ms >= MIN_SPEECH_FRAMES * 30 {
            out.push(Chunk { start_ms: (start / 16) as i64, samples, speech_ms });
        }
    }

    fn reset_keep_preroll(&mut self) {
        let drop = self.buf.len().saturating_sub(PREROLL);
        self.buf.drain(..drop);
        self.buf_start += drop as u64;
        self.speech_frames = 0;
        self.trailing_silence = 0;
    }

    /// Emit whatever speech is pending (end of recording).
    pub fn flush(&mut self, out: &mut Vec<Chunk>) {
        if !self.partial.is_empty() {
            let pad = FRAME - self.partial.len();
            self.feed(&vec![0.0; pad], out);
        }
        if self.speech_frames >= MIN_SPEECH_FRAMES {
            let len = self.buf.len();
            self.emit(len, out);
        }
        self.buf.clear();
        self.speech_frames = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: usize, amp: f32) -> Vec<f32> {
        (0..ms * 16).map(|i| (i as f32 * 0.05).sin() * amp).collect()
    }

    #[test]
    fn resampler_48k_to_16k_length() {
        let mut r = Resampler::new(48_000);
        let out = r.process(&vec![0.1; 48_000]);
        assert!((out.len() as i64 - 16_000).abs() <= 2, "{}", out.len());
    }

    #[test]
    fn chunker_splits_on_pause() {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        c.feed(&vec![0.0; 16_000], &mut out); // 1 s silence
        c.feed(&tone(1_500, 0.2), &mut out); // 1.5 s speech
        c.feed(&vec![0.0; 16_000], &mut out); // pause, but chunk too short -> keep collecting
        assert!(out.is_empty());
        c.feed(&tone(3_000, 0.2), &mut out); // 3 s more speech
        c.feed(&vec![0.0; 16_000], &mut out); // pause -> emits
        assert_eq!(out.len(), 1);
        let ch = &out[0];
        assert!(ch.start_ms >= 600 && ch.start_ms <= 1_000, "start {}", ch.start_ms);
        assert!(ch.speech_ms >= 4_000);
        c.feed(&tone(1_000, 0.2), &mut out);
        c.flush(&mut out);
        assert_eq!(out.len(), 2);
    }

    /// The caption bar shows "…" for a speaker from the first word until their line is sent for transcription.
    #[test]
    fn chunker_says_when_someone_is_talking_and_words_are_waiting() {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        c.feed(&vec![0.0; 16_000], &mut out);
        assert!(!c.speaking() && !c.pending());
        c.feed(&tone(1_500, 0.2), &mut out);
        assert!(c.speaking() && c.pending(), "talking");
        c.feed(&vec![0.0; 24_000], &mut out); // 1.5 s pause: no longer talking, the short line is still held back
        assert!(!c.speaking() && c.pending());
        assert!(out.is_empty());
        c.feed(&tone(3_000, 0.2), &mut out);
        c.feed(&vec![0.0; 16_000], &mut out); // pause -> the line is sent
        assert_eq!(out.len(), 1);
        assert!(!c.speaking() && !c.pending(), "nothing left waiting");
    }

    #[test]
    fn chunker_ignores_silence_and_clicks() {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        c.feed(&vec![0.0; 160_000], &mut out);
        c.feed(&tone(90, 0.3), &mut out); // short click
        c.feed(&vec![0.0; 48_000], &mut out);
        c.flush(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn chunker_cuts_long_monologue() {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        // 40 s of "words" (400 ms) with short 100 ms gaps: no pause long enough to cut on.
        for _ in 0..80 {
            c.feed(&tone(400, 0.2), &mut out);
            c.feed(&vec![0.0; 1_600], &mut out);
        }
        assert!(!out.is_empty());
        assert!(out[0].samples.len() <= MAX_CHUNK);
        assert!(out[0].samples.len() >= RATE * 20, "cut too early: {}", out[0].samples.len());
    }

    /// Found in review: after a forced cut, the words already after the cut were dropped on the next quiet frame.
    #[test]
    fn chunker_keeps_every_word_across_forced_cuts() {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        c.feed(&vec![0.0; 16_000], &mut out);
        let total_ms = 120 * 500;
        for _ in 0..120 {
            c.feed(&tone(400, 0.2), &mut out);
            c.feed(&vec![0.0; 1_600], &mut out);
        }
        c.flush(&mut out);
        assert!(out.len() >= 2, "{}", out.len());
        // The chunks follow each other without holes (up to the 300 ms kept before speech).
        for w in out.windows(2) {
            let end = w[0].start_ms + (w[0].samples.len() / 16) as i64;
            assert!(w[1].start_ms - end <= 300, "hole of {} ms", w[1].start_ms - end);
        }
        let covered: usize = out.iter().map(|ch| ch.samples.len() / 16).sum();
        assert!(covered + 500 >= total_ms, "only {covered} of {total_ms} ms kept");
    }
}
