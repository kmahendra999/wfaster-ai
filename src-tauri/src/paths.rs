//! Where things live on disk. Everything is local to this PC.
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

/// %LOCALAPPDATA%\com.wfaster.app
pub fn data_dir(app: &AppHandle) -> PathBuf {
    let dir = app.path().app_local_data_dir().expect("no local data dir");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Primary models folder (%LOCALAPPDATA%\com.wfaster.app\models).
pub fn models_dir(app: &AppHandle) -> PathBuf {
    let dir = data_dir(app).join("models");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Model folders searched in order: the app's models folder, then a "models" folder next to the exe
/// (handy for a portable, fully offline copy on a USB stick).
pub fn model_search_dirs(app: &AppHandle) -> Vec<PathBuf> {
    let mut dirs = vec![models_dir(app)];
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())) {
        dirs.push(exe_dir.join("models"));
    }
    dirs
}

pub fn find_model(app: &AppHandle, file: &str) -> Option<PathBuf> {
    model_search_dirs(app).into_iter().map(|d| d.join(file)).find(|p| p.is_file())
}

pub fn list_models(app: &AppHandle) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    for dir in model_search_dirs(app) {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let lower = name.to_lowercase();
                if (lower.ends_with(".bin") || lower.ends_with(".gguf")) && !out.iter().any(|(n, _)| n == &name) {
                    out.push((name, e.metadata().map(|m| m.len()).unwrap_or(0)));
                }
            }
        }
    }
    out.sort();
    out
}

/// Bundled engine executables (whisper-server, llama-server).
pub fn engine_dir(app: &AppHandle, name: &str) -> PathBuf {
    let bundled = app.path().resource_dir().map(|d| d.join("engines").join(name)).ok();
    if let Some(p) = bundled.filter(|p| p.join(format!("{name}-server.exe")).is_file()) {
        return p;
    }
    // Dev fallback: run straight from the source tree.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources").join("engines").join(name)
}

pub fn recordings_dir(app: &AppHandle) -> PathBuf {
    let dir = data_dir(app).join("recordings");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn logs_dir(app: &AppHandle) -> PathBuf {
    let dir = data_dir(app).join("logs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}
