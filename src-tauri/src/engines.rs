//! Runs the bundled offline engines as child processes bound to 127.0.0.1:
//!  - whisper-server (speech to text)
//!  - llama-server (summaries, key points, homework)
//! The processes are placed in a Windows job object, so they die with the app even after a crash.
use crate::paths;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Cursor;
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tokio::sync::Mutex;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The engines use every core while they load and work. Below normal priority they only take what is spare:
/// the call app, the user's typing and wfaster's keyboard hook never wait for them (a starved hook made
/// Windows skip it for ~30 s after start-up, so the dictation key did nothing and Caps Lock toggled).
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// Which LLM server: meeting notes (bigger model, long context) or dictation (small, fast model).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum LlmRole {
    Notes,
    Dictation,
}

/// Parallel slots of the dictation server: long dictations are cleaned in ~40-word chunks at the same time.
/// Measured on an i9-12900K with the 4B model: a 200-word dictation took 17 s in one request (and was
/// paraphrased), 7.5 s as 6 chunks over 4 slots.
pub const DICTATION_SLOTS: u32 = 4;

impl LlmRole {
    /// Total context; each parallel slot gets an equal share (dictation: 2,048 tokens per slot).
    fn ctx(self) -> u32 {
        match self {
            LlmRole::Notes => 24_576,
            LlmRole::Dictation => 2_048 * DICTATION_SLOTS,
        }
    }
    fn parallel(self) -> u32 {
        match self {
            LlmRole::Notes => 1,
            LlmRole::Dictation => DICTATION_SLOTS,
        }
    }
    fn log_name(self) -> &'static str {
        match self {
            LlmRole::Notes => "llama-notes",
            LlmRole::Dictation => "llama-dictation",
        }
    }
}

pub struct Engines {
    app: AppHandle,
    http: reqwest::Client,
    whisper: Mutex<HashMap<String, Server>>,
    llama: Mutex<HashMap<LlmRole, (String, Server)>>,
    /// Jobs using the notes model now (meeting notes, email sorting): `stop_llama` waits for all of them.
    notes_holds: Arc<AtomicUsize>,
}

/// While alive, the notes model is not stopped (see `Engines::hold_notes`).
pub struct NotesHold(Arc<AtomicUsize>);

impl Drop for NotesHold {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// About two thirds of the logical cores: on an i9-12900K (24 threads) that is 16, which measured
/// ~1.5x faster than 8 for Whisper while leaving room for the rest of the system.
fn threads() -> usize {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);
    (n * 2 / 3).clamp(2, 16)
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// One job object for the whole app; KILL_ON_JOB_CLOSE ends children when our process ends.
fn assign_to_job(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        h as usize
    });
    unsafe {
        AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
    }
}

fn log_tail(path: &PathBuf) -> String {
    let s = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

pub fn wav_bytes(samples: &[f32]) -> Result<Vec<u8>> {
    let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut cur = Cursor::new(Vec::with_capacity(samples.len() * 2 + 64));
    {
        let mut w = hound::WavWriter::new(&mut cur, spec)?;
        for &s in samples {
            w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
        }
        w.finalize()?;
    }
    Ok(cur.into_inner())
}

impl Engines {
    pub fn new(app: AppHandle) -> Self {
        // reqwest is shared with the updater plugin, which turns on rustls without a crypto provider.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30 * 60))
            .build()
            .expect("http client");
        Self {
            app,
            http,
            whisper: Mutex::new(HashMap::new()),
            llama: Mutex::new(HashMap::new()),
            notes_holds: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Keeps the notes model running until the returned hold is dropped, so another job finishing meanwhile
    /// does not stop it in the middle of this one.
    pub fn hold_notes(&self) -> NotesHold {
        self.notes_holds.fetch_add(1, Ordering::SeqCst);
        NotesHold(self.notes_holds.clone())
    }

    fn spawn(&self, engine: &str, args: &[String], log_name: &str) -> Result<(Child, PathBuf)> {
        let dir = paths::engine_dir(&self.app, engine);
        let exe = dir.join(format!("{engine}-server.exe"));
        if !exe.is_file() {
            bail!("Engine not found: {}", exe.display());
        }
        let log_path = paths::logs_dir(&self.app).join(format!("{log_name}.log"));
        let log = std::fs::File::create(&log_path)?;
        let child = Command::new(&exe)
            .args(args)
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;
        assign_to_job(&child);
        Ok((child, log_path))
    }

    /// Start (or reuse) a whisper-server for this model; returns its port.
    pub async fn ensure_whisper(&self, model_file: &str) -> Result<u16> {
        let mut map = self.whisper.lock().await;
        if let Some(s) = map.get_mut(model_file) {
            if s.child.try_wait()?.is_none() {
                return Ok(s.port);
            }
            map.remove(model_file);
        }
        let model = paths::find_model(&self.app, model_file)
            .ok_or_else(|| anyhow!("Speech model \"{model_file}\" not found. Put it in the models folder (Settings > Models)."))?;
        let port = free_port()?;
        let args: Vec<String> = vec![
            "-m".into(), model.to_string_lossy().into(),
            "--host".into(), "127.0.0.1".into(),
            "--port".into(), port.to_string(),
            "-t".into(), threads().to_string(),
            "-l".into(), "auto".into(),
            "-sns".into(),
        ];
        let stem = model_file.trim_end_matches(".bin");
        let (mut child, log_path) = self.spawn("whisper", &args, &format!("whisper-{stem}"))?;
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("Speech engine stopped ({status}).\n{}", log_tail(&log_path));
            }
            if TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300)).is_ok() {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                bail!("Speech engine did not start in time.\n{}", log_tail(&log_path));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        map.insert(model_file.to_string(), Server { child, port });
        Ok(port)
    }

    /// Transcribe 16 kHz mono audio. `language` is "auto" or a code like "en"/"hi".
    pub async fn transcribe(&self, model_file: &str, samples: &[f32], language: &str, prompt: &str) -> Result<String> {
        let port = self.ensure_whisper(model_file).await?;
        let wav = wav_bytes(samples)?;
        let mut form = reqwest::multipart::Form::new()
            .part("file", reqwest::multipart::Part::bytes(wav).file_name("audio.wav").mime_str("audio/wav")?)
            .text("response_format", "json")
            .text("temperature", "0.0")
            .text("temperature_inc", "0.2")
            .text("language", language.to_string());
        if !prompt.trim().is_empty() {
            form = form.text("prompt", prompt.to_string());
        }
        let res = self
            .http
            .post(format!("http://127.0.0.1:{port}/inference"))
            .multipart(form)
            .send()
            .await?;
        let status = res.status();
        let body: Value = res.json().await.context("speech engine returned invalid JSON")?;
        if !status.is_success() {
            bail!("speech engine error {status}: {body}");
        }
        Ok(body.get("text").and_then(|t| t.as_str()).unwrap_or("").trim().to_string())
    }

    /// `transcribe`, guarded: a transcript in a script none of the user's languages uses (Whisper guessed the
    /// language wrong, or turned noise into broken characters) is transcribed again in the user's first language
    /// when the language was detected automatically. `None` if it is still not in the user's languages.
    pub async fn transcribe_checked(
        &self,
        model_file: &str,
        samples: &[f32],
        language: &str,
        prompt: &str,
        my_languages: &[String],
    ) -> Result<Option<String>> {
        let allowed = crate::vocab::allowed_languages(my_languages, language);
        let text = self.transcribe(model_file, samples, language, prompt).await?;
        if !crate::vocab::foreign_script(&text, &allowed) {
            return Ok(Some(text));
        }
        if language == "auto" {
            let again = self.transcribe(model_file, samples, &allowed[0], prompt).await?;
            if !crate::vocab::foreign_script(&again, &allowed) {
                return Ok(Some(again));
            }
        }
        Ok(None)
    }

    /// Start (or reuse) a llama-server for this role and model; returns its port.
    pub async fn ensure_llama(&self, role: LlmRole, model_file: &str) -> Result<u16> {
        let mut map = self.llama.lock().await;
        if let Some((name, s)) = map.get_mut(&role) {
            if name == model_file && s.child.try_wait()?.is_none() {
                return Ok(s.port);
            }
        }
        map.remove(&role); // drops (kills) a server running a different model
        let model = paths::find_model(&self.app, model_file)
            .ok_or_else(|| anyhow!("AI model \"{model_file}\" not found. Put it in the models folder (Settings > Models)."))?;
        let port = free_port()?;
        let args: Vec<String> = vec![
            "-m".into(), model.to_string_lossy().into(),
            "--host".into(), "127.0.0.1".into(),
            "--port".into(), port.to_string(),
            // Notes: 24k context with an 8-bit KV cache (~6 GB RAM instead of ~9 GB at 32k/f16).
            "-c".into(), role.ctx().to_string(),
            "-ctk".into(), "q8_0".into(),
            "-ctv".into(), "q8_0".into(),
            "-np".into(), role.parallel().to_string(),
            "-t".into(), threads().to_string(),
            "-tb".into(), threads().to_string(),
            "--no-webui".into(),
        ];
        let (mut child, log_path) = self.spawn("llama", &args, role.log_name())?;
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("AI engine stopped ({status}).\n{}", log_tail(&log_path));
            }
            if let Ok(r) = self.http.get(format!("http://127.0.0.1:{port}/health")).timeout(Duration::from_secs(2)).send().await {
                if r.status().is_success() {
                    break;
                }
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                bail!("AI engine did not start in time.\n{}", log_tail(&log_path));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        map.insert(role, (model_file.to_string(), Server { child, port }));
        Ok(port)
    }

    /// Plain-text chat completion (dictation cleanup). `messages` may include few-shot example turns.
    pub async fn chat_text(&self, role: LlmRole, model_file: &str, messages: Vec<Value>, max_tokens: u32) -> Result<String> {
        let port = self.ensure_llama(role, model_file).await?;
        let body = json!({
            "messages": messages,
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "cache_prompt": true,
            // Qwen3 models: answer directly, no hidden "thinking" (ignored by other templates).
            "chat_template_kwargs": { "enable_thinking": false }
        });
        let res = self
            .http
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .timeout(Duration::from_secs(60))
            .json(&body)
            .send()
            .await?;
        let status = res.status();
        let v: Value = res.json().await.context("AI engine returned invalid JSON")?;
        if !status.is_success() {
            bail!("AI engine error {status}: {v}");
        }
        Ok(v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string())
    }

    /// Chat completion constrained to a JSON schema; returns the parsed JSON object.
    pub async fn chat_json(&self, model_file: &str, system: &str, user: &str, schema: &Value, max_tokens: u32) -> Result<Value> {
        let port = self.ensure_llama(LlmRole::Notes, model_file).await?;
        let body = json!({
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ],
            "temperature": 0.2,
            "max_tokens": max_tokens,
            "response_format": { "type": "json_schema", "json_schema": { "name": "notes", "strict": true, "schema": schema } }
        });
        let res = self.http.post(format!("http://127.0.0.1:{port}/v1/chat/completions")).json(&body).send().await?;
        let status = res.status();
        let v: Value = res.json().await.context("AI engine returned invalid JSON")?;
        if !status.is_success() {
            bail!("AI engine error {status}: {v}");
        }
        let content = v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string();
        serde_json::from_str(&content).or_else(|_| {
            // Fall back to the outermost {...} if the model wrapped the JSON in text.
            let (a, b) = (content.find('{'), content.rfind('}'));
            match (a, b) {
                (Some(a), Some(b)) if b > a => serde_json::from_str(&content[a..=b]).context("could not parse notes JSON"),
                _ => Err(anyhow!("AI engine returned no JSON")),
            }
        })
    }

    /// Free the notes model's memory once the notes are written (the dictation model stays warm). Does nothing
    /// while another job holds the model (`hold_notes`); the last one to finish stops it.
    pub async fn stop_llama(&self) {
        let mut map = self.llama.lock().await;
        if self.notes_holds.load(Ordering::SeqCst) == 0 {
            map.remove(&LlmRole::Notes);
        }
    }
}
