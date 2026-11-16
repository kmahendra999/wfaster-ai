//! One-time download of the AI models, started only when the user clicks "Download models" (a fresh install from
//! GitHub has the engines but no models). Files come from Hugging Face, are written as `<name>.part`, resume if
//! interrupted, and are only renamed into place when their size matches exactly. After that, wfaster is offline.
use crate::paths;
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub struct KnownModel {
    pub file: &'static str,
    pub url: &'static str,
    /// Exact size in bytes (checked after download).
    pub size: u64,
}

/// The models wfaster knows how to fetch (same files and URLs as `scripts/setup-offline.mjs`).
pub const KNOWN_MODELS: &[KnownModel] = &[
    KnownModel {
        file: "ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        size: 190_085_487,
    },
    KnownModel {
        file: "ggml-large-v3-turbo-q5_0.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        size: 574_041_195,
    },
    KnownModel {
        file: "Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/main/Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        size: 2_497_281_120,
    },
    KnownModel {
        file: "Qwen3-1.7B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3-1.7B-GGUF/resolve/main/Qwen3-1.7B-Q4_K_M.gguf",
        size: 1_107_409_472,
    },
];

pub fn known(file: &str) -> Option<&'static KnownModel> {
    KNOWN_MODELS.iter().find(|m| m.file == file)
}

/// Of the models the settings use, those missing on this PC that can be downloaded (no duplicates).
pub fn missing(app: &AppHandle, wanted: &[&str]) -> Vec<&'static KnownModel> {
    let mut out: Vec<&'static KnownModel> = Vec::new();
    for f in wanted {
        if paths::find_model(app, f).is_none() {
            if let Some(m) = known(f) {
                if !out.iter().any(|o| o.file == m.file) {
                    out.push(m);
                }
            }
        }
    }
    out
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Downloads the given models one after another, emitting "models-download" progress events.
pub async fn download(app: &AppHandle, models: Vec<&'static KnownModel>) -> Result<()> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        bail!("The models are already being downloaded.");
    }
    let result = download_all(app, &models).await;
    RUNNING.store(false, Ordering::SeqCst);
    result
}

async fn download_all(app: &AppHandle, models: &[&'static KnownModel]) -> Result<()> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .user_agent("wfaster")
        .build()?;
    let total: u64 = models.iter().map(|m| m.size).sum();
    let mut finished: u64 = 0;
    for (i, m) in models.iter().enumerate() {
        download_one(app, &client, m, i, models.len(), finished, total)
            .await
            .with_context(|| format!("Could not download {}", m.file))?;
        finished += m.size;
    }
    let _ = app.emit("models-download", json!({ "done": total, "total": total, "finished": true }));
    Ok(())
}

async fn download_one(
    app: &AppHandle,
    client: &reqwest::Client,
    m: &KnownModel,
    index: usize,
    count: usize,
    before: u64,
    total: u64,
) -> Result<()> {
    let dir = paths::models_dir(app);
    let dest = dir.join(m.file);
    let part = dir.join(format!("{}.part", m.file));
    let mut have = std::fs::metadata(&part).map(|md| md.len()).unwrap_or(0);
    if have == m.size {
        // Downloaded completely last time, but wfaster closed before the file was renamed.
        std::fs::rename(&part, &dest)?;
        return Ok(());
    }
    if have > m.size {
        let _ = std::fs::remove_file(&part);
        have = 0;
    }
    let mut req = client.get(m.url);
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let mut res = req.send().await?;
    let status = res.status();
    let (mut file, mut done) = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        (std::fs::OpenOptions::new().append(true).open(&part)?, have)
    } else if status.is_success() {
        (std::fs::File::create(&part)?, 0)
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = std::fs::remove_file(&part);
        bail!("the partial download did not match the file on the server; click Download again to start it over");
    } else {
        bail!("the server answered {status}");
    };
    let mut last = Instant::now();
    while let Some(chunk) = res.chunk().await? {
        file.write_all(&chunk)?;
        done += chunk.len() as u64;
        if last.elapsed() >= Duration::from_millis(400) {
            last = Instant::now();
            let _ = app.emit(
                "models-download",
                json!({ "file": m.file, "index": index + 1, "count": count, "done": before + done, "total": total }),
            );
        }
    }
    file.flush()?;
    drop(file);
    if done != m.size {
        bail!("the download stopped early ({done} of {} bytes); click Download again to continue", m.size);
    }
    std::fs::rename(&part, &dest)?;
    Ok(())
}
