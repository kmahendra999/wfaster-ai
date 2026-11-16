//! wfaster — offline meeting notetaker for Windows.
mod audio;
mod db;
mod detector;
mod dictation;
mod engines;
mod models;
mod paths;
mod recorder;
mod settings;
mod summarize;
mod vocab;

use db::{Db, Meeting, Segment};
use detector::MicApp;
use engines::Engines;
use recorder::{LiveJob, PostJob, Session};
use serde::Serialize;
use serde_json::{json, Value};
use settings::Settings;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, RunEvent, WindowEvent, Wry};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tokio::sync::mpsc::UnboundedSender;

pub struct AppState {
    pub db: Arc<Db>,
    pub engines: Arc<Engines>,
    pub settings: RwLock<Settings>,
    pub session: Mutex<Option<Session>>,
    pub live_tx: UnboundedSender<LiveJob>,
    pub post_tx: UnboundedSender<PostJob>,
    pub backlog: Arc<AtomicUsize>,
    pub mic_apps: Mutex<Vec<MicApp>>,
    prompt: Mutex<Option<Value>>,
    tray_toggle: Mutex<Option<MenuItem<Wry>>>,
    warnings: Mutex<Vec<String>>,
    /// Set when the start/stop-notes shortcut could not be registered.
    hotkey_warning: Mutex<Option<String>>,
}

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ---------------------------------------------------------------- recording control

/// Bumped on every start/resume, so a max-length timer only ever stops the recording it was started for.
static SESSION_GEN: AtomicU64 = AtomicU64::new(0);

pub fn start_recording(app: &AppHandle, source_app: Option<String>) -> anyhow::Result<i64> {
    begin_recording(app, source_app, None)
}

/// "Resume": keep recording into an existing meeting; the new audio and transcript continue its timeline.
pub fn resume_recording(app: &AppHandle, meeting_id: i64) -> anyhow::Result<i64> {
    begin_recording(app, None, Some(meeting_id))
}

fn begin_recording(app: &AppHandle, source_app: Option<String>, resume: Option<i64>) -> anyhow::Result<i64> {
    let state = app.state::<AppState>();
    let mut session = state.session.lock().unwrap();
    if let Some(s) = session.as_ref() {
        if resume.is_some_and(|id| id != s.meeting_id) {
            anyhow::bail!("Another meeting is being recorded. Stop it first, then resume this one.");
        }
        return Ok(s.meeting_id);
    }
    let settings = state.settings.read().unwrap().clone();
    if paths::find_model(app, &settings.live_model).is_none() {
        anyhow::bail!(
            "The speech model \"{}\" is missing. Open Settings > Models to add it.",
            settings.live_model
        );
    }
    let now = chrono::Utc::now().timestamp_millis();
    let (id, source_app, offset_ms) = match resume {
        Some(id) => {
            let m = state.db.get_meeting(id)?.ok_or_else(|| anyhow::anyhow!("Meeting not found"))?;
            if ["transcribing", "summarizing", "refining"].contains(&m.status.as_str()) {
                anyhow::bail!("This meeting's notes are still being written. Resume it once they are ready.");
            }
            let last_segment = state.db.segments(id, Some("live"))?.iter().map(|s| s.end_ms).max().unwrap_or(0);
            let offset = recorder::recorded_ms(app, id)
                .unwrap_or_else(|| m.ended_at.unwrap_or(now) - m.started_at)
                .max(last_segment)
                .max(0);
            state.db.reopen(id)?;
            state.db.promote_refined(id)?;
            (id, m.app.clone(), offset)
        }
        None => {
            let title = match &source_app {
                Some(a) => format!("{a} meeting"),
                None => "Meeting notes".to_string(),
            };
            (state.db.create_meeting(&title, source_app.as_deref(), now)?, source_app, 0)
        }
    };
    // The session clock counts from the start of the meeting timeline, so a resumed meeting continues its timer.
    match Session::start(app, id, now - offset_ms, source_app, settings.capture_system_audio, settings.keep_audio, offset_ms) {
        Ok((s, warnings)) => {
            *session = Some(s);
            *state.warnings.lock().unwrap() = warnings;
        }
        Err(e) => {
            let msg = format!("{e:#}");
            if resume.is_some() {
                let _ = state.db.set_ended(id, now);
                let _ = state.db.set_status(id, "stopped", Some(&msg));
            } else {
                let _ = state.db.set_status(id, "error", Some(&msg));
            }
            return Err(e);
        }
    }
    drop(session);
    let generation = SESSION_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if settings.max_recording_minutes > 0 {
        spawn_length_limit(app.clone(), id, generation, settings.max_recording_minutes);
    }
    // Make sure the speech engine is warm.
    let h = app.clone();
    let model = settings.live_model.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = h.state::<AppState>().engines.ensure_whisper(&model).await {
            let _ = h.emit("engine-error", format!("{e:#}"));
        }
    });
    status_changed(app);
    let _ = app.emit("meeting-updated", json!({ "id": id }));
    Ok(id)
}

/// Meetings whose notes were cut short by a quit, crash or update are finished at the next start. With the
/// recording on disk the transcript is rebuilt from it (the live queue was lost); otherwise the notes are written
/// from the lines already transcribed.
fn finish_interrupted_meetings(app: &AppHandle) {
    let st = app.state::<AppState>();
    let Ok(ids) = st.db.take_interrupted() else { return };
    for id in ids {
        let has_audio = [audio::Track::Me, audio::Track::Others].into_iter().any(|t| recorder::wav_path(app, id, t).is_file());
        let has_lines = st.db.segments(id, None).map(|s| !s.is_empty()).unwrap_or(false);
        let job = if has_audio && st.settings.read().unwrap().keep_audio {
            recorder::PostJob::Refine { meeting_id: id }
        } else if has_lines {
            recorder::PostJob::Notes { meeting_id: id }
        } else {
            continue;
        };
        let _ = st.db.set_status(id, "transcribing", None);
        let _ = st.post_tx.send(job);
    }
}

/// Stops the current recording (if any). Transcription of the tail and the notes continue in the background.
pub fn stop_recording(app: &AppHandle) {
    let state = app.state::<AppState>();
    let Some(session) = state.session.lock().unwrap().take() else { return };
    let id = session.meeting_id;
    // End = start of the meeting + length of its timeline. For a resumed meeting the pause between
    // stop and resume is not part of the meeting (session.started_at already accounts for it).
    let now = chrono::Utc::now().timestamp_millis();
    let ended = state.db.get_meeting(id).ok().flatten().map(|m| m.started_at + (now - session.started_at)).unwrap_or(now);
    let _ = state.db.set_ended(id, ended);
    let _ = state.db.set_status(id, "transcribing", None);
    session.stop();
    state.warnings.lock().unwrap().clear();
    status_changed(app);
    let _ = app.emit("meeting-updated", json!({ "id": id }));
}

fn limit_label(minutes: u32) -> String {
    if minutes % 60 == 0 { format!("{}-hour", minutes / 60) } else { format!("{minutes}-minute") }
}

/// Maximum recording length: warn 5 minutes before, then stop (the notes are written as usual).
fn spawn_length_limit(app: AppHandle, meeting_id: i64, generation: u64, minutes: u32) {
    std::thread::spawn(move || {
        let still_this_one = |app: &AppHandle| {
            SESSION_GEN.load(Ordering::SeqCst) == generation
                && app.state::<AppState>().session.lock().unwrap().as_ref().map(|s| s.meeting_id) == Some(meeting_id)
        };
        let total = Duration::from_secs(minutes as u64 * 60);
        let warn_before = Duration::from_secs(5 * 60);
        let mut waited = Duration::ZERO;
        if total > warn_before * 2 {
            std::thread::sleep(total - warn_before);
            waited = total - warn_before;
            if !still_this_one(&app) {
                return;
            }
            show_prompt(
                &app,
                json!({
                    "kind": "warning",
                    "meetingId": meeting_id,
                    "message": format!("Notes stop in 5 minutes ({} limit). Resume afterwards to keep going.", limit_label(minutes)),
                }),
            );
        }
        std::thread::sleep(total - waited);
        if still_this_one(&app) {
            stop_recording(&app);
        }
    });
}

/// Start notes, or stop them if a meeting is being recorded (tray, shortcut).
pub(crate) fn toggle_recording(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let recording = app.state::<AppState>().session.lock().unwrap().is_some();
        if recording {
            stop_recording(&app);
        } else {
            match start_recording(&app, None) {
                Ok(id) => show_prompt(&app, json!({ "kind": "started", "app": "", "meetingId": id })),
                Err(e) => show_prompt(&app, json!({ "kind": "error", "message": format!("{e:#}") })),
            }
        }
    });
}

/// Keeps wfaster's windows out of screenshots and screen sharing (Windows capture exclusion) when enabled.
fn apply_capture_protection(app: &AppHandle, hide: bool) {
    for label in ["main", "prompt", "pill"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.set_content_protected(hide);
        }
    }
}

/// Sets the start/stop-notes shortcut. It is read by the keyboard hook in `dictation.rs` (RegisterHotKey can't
/// be used: Windows reserves Win + Alt + M for the Xbox Game Bar).
fn apply_notes_hotkey(app: &AppHandle, key: &str) {
    dictation::set_notes_hotkey(key);
    *app.state::<AppState>().hotkey_warning.lock().unwrap() = None;
}

fn status_changed(app: &AppHandle) {
    let state = app.state::<AppState>();
    let recording = state.session.lock().unwrap().is_some();
    if let Some(item) = state.tray_toggle.lock().unwrap().as_ref() {
        let _ = item.set_text(if recording { "Stop notes" } else { "Start notes" });
    }
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(if recording { "wfaster — taking notes" } else { "wfaster" }));
    }
    let _ = app.emit("status-changed", ());
}

// ---------------------------------------------------------------- windows

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Bumped on every show_prompt, so an auto-hide timer only hides the card it was started for.
static PROMPT_GEN: AtomicU64 = AtomicU64::new(0);

/// How long each card stays up if the user does not act on it.
fn prompt_timeout(kind: &str) -> Duration {
    Duration::from_secs(match kind {
        "detected" => 45,
        "started" => 8,
        "warning" => 60,
        _ => 20, // ready, error
    })
}

fn hide_prompt_window(app: &AppHandle) {
    *app.state::<AppState>().prompt.lock().unwrap() = None;
    if let Some(w) = app.get_webview_window("prompt") {
        let _ = w.hide();
    }
}

/// Hides a window that something outside wfaster put on screen. Tauri's own `hide()` does nothing then: it
/// remembers the window as hidden (it never showed it), so it skips the call. Ask Windows directly.
fn force_hide(w: &tauri::WebviewWindow) {
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd.0 as _, windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE);
        }
    }
}

/// Hides the card or the dictation bar if it is on screen without wfaster having shown it. On 2026-11-16 the card
/// window was seen as a blank white box at Windows' default position (74, 74) although wfaster never showed it;
/// the windows are also transparent now, so a stray one is invisible for the second before this hides it.
/// Tested by forcing the hidden card on screen with ShowWindow from another process.
fn spawn_window_watchdog(app: AppHandle) {
    std::thread::Builder::new()
        .name("window-watchdog".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(700));
            let state = app.state::<AppState>();
            if let Some(w) = app.get_webview_window("prompt") {
                if state.prompt.lock().unwrap().is_none() && w.is_visible().unwrap_or(false) {
                    force_hide(&w);
                }
            }
            if let Some(w) = app.get_webview_window("pill") {
                if !dictation::pill_expected() && w.is_visible().unwrap_or(false) {
                    force_hide(&w);
                }
            }
        })
        .expect("watchdog thread");
}

/// Small always-on-top card in the bottom-right corner ("Meeting detected in Zoom — Take notes?").
pub fn show_prompt(app: &AppHandle, payload: Value) {
    let state = app.state::<AppState>();
    *state.prompt.lock().unwrap() = Some(payload.clone());
    let generation = PROMPT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let timeout = prompt_timeout(payload.get("kind").and_then(|k| k.as_str()).unwrap_or(""));
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(timeout);
        if PROMPT_GEN.load(Ordering::SeqCst) == generation {
            hide_prompt_window(&h);
        }
    });
    if let Some(w) = app.get_webview_window("prompt") {
        if let Ok(Some(m)) = w.primary_monitor() {
            let area = m.work_area();
            let size = w.outer_size().unwrap_or(tauri::PhysicalSize::new(400, 150));
            let margin = (16.0 * m.scale_factor()) as i32;
            let x = area.position.x + area.size.width as i32 - size.width as i32 - margin;
            let y = area.position.y + area.size.height as i32 - size.height as i32 - margin;
            let _ = w.set_position(PhysicalPosition::new(x, y));
        }
        let _ = w.show();
    }
    let _ = app.emit_to("prompt", "prompt", payload);
}

pub fn notify_notes_ready(app: &AppHandle, id: i64) {
    let state = app.state::<AppState>();
    let title = state.db.get_meeting(id).ok().flatten().map(|m| m.title).unwrap_or_default();
    show_prompt(app, json!({ "kind": "ready", "meetingId": id, "title": title }));
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open wfaster", true, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "toggle", "Start notes", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &toggle, &quit])?;
    *app.state::<AppState>().tray_toggle.lock().unwrap() = Some(toggle);
    TrayIconBuilder::with_id("main")
        .icon(app.default_window_icon().expect("icon").clone())
        .tooltip("wfaster")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "toggle" => {
                let recording = app.state::<AppState>().session.lock().unwrap().is_some();
                let app = app.clone();
                std::thread::spawn(move || {
                    if recording {
                        stop_recording(&app);
                    } else if let Err(e) = start_recording(&app, None) {
                        show_prompt(&app, json!({ "kind": "error", "message": format!("{e:#}") }));
                    }
                });
            }
            "quit" => {
                stop_recording(app);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

// ---------------------------------------------------------------- commands

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    recording: Option<Value>,
    mic_apps: Vec<MicApp>,
    backlog: usize,
    warnings: Vec<String>,
    hotkey_warning: Option<String>,
    version: String,
}

#[tauri::command]
fn get_status(app: AppHandle, state: tauri::State<AppState>) -> Status {
    let recording = state.session.lock().unwrap().as_ref().map(|s| {
        json!({ "meetingId": s.meeting_id, "startedAt": s.started_at, "app": s.source_app })
    });
    Status {
        recording,
        mic_apps: state.mic_apps.lock().unwrap().clone(),
        backlog: state.backlog.load(Ordering::SeqCst),
        warnings: state.warnings.lock().unwrap().clone(),
        hotkey_warning: state.hotkey_warning.lock().unwrap().clone(),
        version: app.package_info().version.to_string(),
    }
}

#[tauri::command]
async fn resume_notes(app: AppHandle, id: i64) -> CmdResult<i64> {
    let h = app.clone();
    let r = tauri::async_runtime::spawn_blocking(move || resume_recording(&h, id))
        .await
        .map_err(err)?
        .map_err(|e| format!("{e:#}"))?;
    let h = app.clone();
    let model = app.state::<AppState>().settings.read().unwrap().live_model.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = h.state::<AppState>().engines.ensure_whisper(&model).await {
            let _ = h.emit("engine-error", format!("{e:#}"));
        }
    });
    Ok(r)
}

#[tauri::command]
fn set_user_notes(state: tauri::State<AppState>, id: i64, text: String) -> CmdResult<()> {
    state.db.set_user_notes(id, &text).map_err(err)
}

#[tauri::command]
fn search_meetings(state: tauri::State<AppState>, query: String) -> CmdResult<Vec<i64>> {
    state.db.search_meetings(query.trim()).map_err(err)
}

#[tauri::command]
fn edit_segment(state: tauri::State<AppState>, id: i64, text: String) -> CmdResult<()> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err("A transcript line can't be empty. Delete it instead.".into());
    }
    state.db.update_segment_text(id, &text).map_err(err)
}

#[tauri::command]
fn delete_segment(app: AppHandle, state: tauri::State<AppState>, id: i64) -> CmdResult<()> {
    let meeting_id = state.db.segment_meeting(id).map_err(err)?.ok_or("Transcript line not found")?;
    state.db.delete_segment(id).map_err(err)?;
    let _ = app.emit("segment-removed", json!({ "meetingId": meeting_id, "id": id }));
    Ok(())
}

#[tauri::command]
async fn start_notes(app: AppHandle, app_name: Option<String>) -> CmdResult<i64> {
    tauri::async_runtime::spawn_blocking(move || start_recording(&app, app_name))
        .await
        .map_err(err)?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn stop_notes(app: AppHandle) -> CmdResult<()> {
    tauri::async_runtime::spawn_blocking(move || stop_recording(&app)).await.map_err(err)
}

#[tauri::command]
fn list_meetings(state: tauri::State<AppState>) -> CmdResult<Vec<Meeting>> {
    state.db.list_meetings().map_err(err)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MeetingDetail {
    meeting: Meeting,
    segments: Vec<Segment>,
    has_audio: bool,
}

#[tauri::command]
fn get_meeting(app: AppHandle, state: tauri::State<AppState>, id: i64, pass: Option<String>) -> CmdResult<MeetingDetail> {
    let meeting = state.db.get_meeting(id).map_err(err)?.ok_or("Meeting not found")?;
    let segments = state.db.segments(id, pass.as_deref()).map_err(err)?;
    let has_audio = [audio::Track::Me, audio::Track::Others].iter().any(|t| recorder::wav_path(&app, id, *t).is_file());
    Ok(MeetingDetail { meeting, segments, has_audio })
}

#[tauri::command]
fn delete_meeting(app: AppHandle, state: tauri::State<AppState>, id: i64) -> CmdResult<()> {
    if state.session.lock().unwrap().as_ref().map(|s| s.meeting_id) == Some(id) {
        return Err("Stop the recording before deleting it.".into());
    }
    state.db.delete_meeting(id).map_err(err)?;
    for t in [audio::Track::Me, audio::Track::Others] {
        let _ = std::fs::remove_file(recorder::wav_path(&app, id, t));
    }
    Ok(())
}

#[tauri::command]
fn rename_meeting(state: tauri::State<AppState>, id: i64, title: String) -> CmdResult<()> {
    state.db.rename_by_user(id, title.trim()).map_err(err)
}

#[tauri::command]
fn regenerate_notes(state: tauri::State<AppState>, id: i64) -> CmdResult<()> {
    state.post_tx.send(PostJob::Notes { meeting_id: id }).map_err(err)
}

#[tauri::command]
fn improve_transcript(state: tauri::State<AppState>, id: i64) -> CmdResult<()> {
    state.post_tx.send(PostJob::Refine { meeting_id: id }).map_err(err)
}

#[tauri::command]
fn set_homework_done(state: tauri::State<AppState>, id: i64, index: usize, done: bool) -> CmdResult<()> {
    let m = state.db.get_meeting(id).map_err(err)?.ok_or("Meeting not found")?;
    let mut notes = m.notes.ok_or("No notes yet")?;
    let item = notes.get_mut("homework").and_then(|h| h.get_mut(index)).ok_or("No such item")?;
    item["done"] = json!(done);
    state.db.set_notes(id, &notes).map_err(err)
}

#[tauri::command]
fn export_markdown(state: tauri::State<AppState>, id: i64, transcript: Option<bool>) -> CmdResult<String> {
    let m = state.db.get_meeting(id).map_err(err)?.ok_or("Meeting not found")?;
    let notes = m.notes.clone().unwrap_or(json!({}));
    let mut md = summarize::to_markdown(&m.title, &notes);
    let segs = if transcript.unwrap_or(true) { state.db.segments(id, None).map_err(err)? } else { Vec::new() };
    if !segs.is_empty() {
        md.push_str("## Transcript\n\n");
        md.push_str(&summarize::format_transcript(&segs));
        md.push('\n');
    }
    Ok(md)
}

#[tauri::command]
fn get_settings(state: tauri::State<AppState>) -> Settings {
    let mut s = state.settings.read().unwrap().clone();
    s.dictation_hotkey_label = dictation::hotkey_label(&s.dictation_hotkey);
    s
}

/// Settings > "Record a key": the page reads the keys the user held (as Windows virtual-key codes); this checks
/// they can be a dictation key and returns the setting value and its name.
#[tauri::command]
fn dictation_key_from_keys(keys: Vec<u8>) -> CmdResult<Value> {
    let value = dictation::hotkey_from_keys(&keys)?;
    if keys.contains(&0x14) {
        // Recording Caps Lock toggled it once; from now on wfaster holds it back, so put it back off.
        dictation::turn_caps_lock_off();
    }
    Ok(json!({ "value": value, "label": dictation::hotkey_label(&value) }))
}

#[tauri::command]
fn save_settings(app: AppHandle, state: tauri::State<AppState>, settings: Settings) -> CmdResult<()> {
    state.db.set_kv("settings", &serde_json::to_string(&settings).map_err(err)?).map_err(err)?;
    let autolaunch = app.autolaunch();
    let enabled = autolaunch.is_enabled().unwrap_or(false);
    if settings.launch_at_login != enabled {
        let r = if settings.launch_at_login { autolaunch.enable() } else { autolaunch.disable() };
        r.map_err(err)?;
    }
    dictation::set_hotkey(&settings.dictation_hotkey, settings.dictation_enabled);
    dictation::set_paste_last(settings.paste_last_shortcut);
    apply_capture_protection(&app, settings.hide_from_capture);
    apply_notes_hotkey(&app, &settings.notes_hotkey);
    *state.settings.write().unwrap() = settings;
    let _ = app.emit("status-changed", ());
    dictation::warm_up(&app);
    Ok(())
}

#[tauri::command]
fn list_dictations(state: tauri::State<AppState>) -> CmdResult<Vec<db::Dictation>> {
    state.db.list_dictations(200).map_err(err)
}

#[tauri::command]
fn delete_dictation(state: tauri::State<AppState>, id: i64) -> CmdResult<()> {
    state.db.delete_dictation(id).map_err(err)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelsInfo {
    folder: String,
    files: Vec<Value>,
    required: Vec<Value>,
    /// Missing models that "Download models" can fetch, and their total size in bytes.
    downloadable: Vec<String>,
    download_bytes: u64,
}

fn wanted_models(s: &Settings) -> [String; 4] {
    [s.live_model.clone(), s.refine_model.clone(), s.llm_model.clone(), s.dictation_model.clone()]
}

#[tauri::command]
fn models_info(app: AppHandle, state: tauri::State<AppState>) -> ModelsInfo {
    let s = state.settings.read().unwrap().clone();
    let files = paths::list_models(&app).into_iter().map(|(n, size)| json!({ "name": n, "size": size })).collect();
    let req = |name: &str, purpose: &str| json!({ "name": name, "purpose": purpose, "present": paths::find_model(&app, name).is_some() });
    let wanted = wanted_models(&s);
    let missing = models::missing(&app, &wanted.iter().map(String::as_str).collect::<Vec<_>>());
    ModelsInfo {
        folder: paths::models_dir(&app).to_string_lossy().into(),
        files,
        required: vec![
            req(&s.live_model, "Live transcript and dictation"),
            req(&s.refine_model, "Improve transcript"),
            req(&s.llm_model, "Summary, key points & homework"),
            req(&s.dictation_model, "Dictation grammar fixes"),
        ],
        downloadable: missing.iter().map(|m| m.file.to_string()).collect(),
        download_bytes: missing.iter().map(|m| m.size).sum(),
    }
}

/// "Download models": fetches the missing models (the only network use besides "Check for updates"), then warms
/// up the engines so wfaster is ready.
#[tauri::command]
async fn download_models(app: AppHandle) -> CmdResult<()> {
    let s = app.state::<AppState>().settings.read().unwrap().clone();
    let wanted = wanted_models(&s);
    let refs: Vec<&str> = wanted.iter().map(String::as_str).collect();
    let missing = models::missing(&app, &refs);
    if missing.is_empty() {
        return Ok(());
    }
    models::download(&app, missing).await.map_err(|e| format!("{e:#}"))?;
    dictation::warm_up(&app);
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = h.state::<AppState>().engines.ensure_whisper(&s.live_model).await;
    });
    let _ = app.emit("status-changed", ());
    Ok(())
}

#[tauri::command]
fn open_models_folder(app: AppHandle) -> CmdResult<()> {
    tauri_plugin_opener::open_path(paths::models_dir(&app), None::<&str>).map_err(err)
}

#[tauri::command]
fn get_prompt(state: tauri::State<AppState>) -> Option<Value> {
    state.prompt.lock().unwrap().clone()
}

#[tauri::command]
fn hide_prompt(app: AppHandle) {
    hide_prompt_window(&app);
}

#[tauri::command]
fn open_meeting(app: AppHandle, id: i64) {
    show_main(&app);
    let _ = app.emit_to("main", "open-meeting", id);
}

// ---------------------------------------------------------------- app

/// Command-line control, e.g. from a keyboard shortcut or script:
/// `wfaster-ai.exe --start-notes` / `--stop-notes`. Returns true if a switch was handled.
fn handle_cli(app: &AppHandle, args: &[String]) -> bool {
    if args.iter().any(|a| a == "--start-notes") {
        let app = app.clone();
        std::thread::spawn(move || {
            if let Err(e) = start_recording(&app, None) {
                show_prompt(&app, json!({ "kind": "error", "message": format!("{e:#}") }));
            }
        });
        return true;
    }
    if args.iter().any(|a| a == "--stop-notes") {
        let app = app.clone();
        std::thread::spawn(move || stop_recording(&app));
        return true;
    }
    false
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !handle_cli(app, &args) {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec!["--minimized"])))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            let handle = app.handle().clone();
            let db = Arc::new(Db::open(&paths::data_dir(&handle).join("wfaster.db"))?);
            let stored: Option<Value> = db.get_kv("settings")?.and_then(|s| serde_json::from_str(&s).ok());
            let mut settings: Settings = stored.clone().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
            if let Some(v) = &stored {
                let version = v.get("settingsVersion").and_then(|n| n.as_u64()).unwrap_or(1) as u32;
                if settings::migrate(&mut settings, version) {
                    db.set_kv("settings", &serde_json::to_string(&settings)?)?;
                }
            }
            let (live_tx, live_rx) = tokio::sync::mpsc::unbounded_channel();
            let (post_tx, post_rx) = tokio::sync::mpsc::unbounded_channel();
            app.manage(AppState {
                db,
                engines: Arc::new(Engines::new(handle.clone())),
                settings: RwLock::new(settings.clone()),
                session: Mutex::new(None),
                live_tx,
                post_tx: post_tx.clone(),
                backlog: recorder::backlog_counter(),
                mic_apps: Mutex::new(Vec::new()),
                prompt: Mutex::new(None),
                tray_toggle: Mutex::new(None),
                warnings: Mutex::new(Vec::new()),
                hotkey_warning: Mutex::new(None),
            });
            apply_capture_protection(&handle, settings.hide_from_capture);
            // "Start wfaster when Windows starts": (re)write the per-user startup entry so it points at this copy
            // (it starts with --minimized, straight to the tray). No admin rights involved.
            {
                let autolaunch = handle.autolaunch();
                let _ = if settings.launch_at_login {
                    autolaunch.enable()
                } else if autolaunch.is_enabled().unwrap_or(false) {
                    autolaunch.disable()
                } else {
                    Ok(())
                };
            }
            apply_notes_hotkey(&handle, &settings.notes_hotkey);
            recorder::spawn_live_worker(handle.clone(), live_rx, post_tx);
            recorder::spawn_post_worker(handle.clone(), post_rx);
            finish_interrupted_meetings(&handle);
            build_tray(app)?;
            spawn_window_watchdog(handle.clone());
            detector::spawn(handle.clone());
            dictation::spawn(handle.clone());
            dictation::warm_up(&handle);

            // Warm up the speech engine so the first meeting starts instantly.
            let h = handle.clone();
            tauri::async_runtime::spawn(async move {
                let st = h.state::<AppState>();
                let model = st.settings.read().unwrap().live_model.clone();
                let _ = st.engines.ensure_whisper(&model).await;
            });

            let args: Vec<String> = std::env::args().collect();
            let quiet = args.iter().any(|a| a == "--minimized");
            if !handle_cli(&handle, &args) && !quiet {
                show_main(&handle);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing a window keeps the app in the tray so meetings are still detected.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            start_notes,
            stop_notes,
            list_meetings,
            get_meeting,
            delete_meeting,
            rename_meeting,
            regenerate_notes,
            improve_transcript,
            set_homework_done,
            export_markdown,
            get_settings,
            save_settings,
            models_info,
            open_models_folder,
            get_prompt,
            hide_prompt,
            open_meeting,
            list_dictations,
            delete_dictation,
            resume_notes,
            set_user_notes,
            search_meetings,
            edit_segment,
            delete_segment,
            download_models,
            dictation_key_from_keys
        ])
        .build(tauri::generate_context!())
        .expect("error while building wfaster");

    app.run(|app, event| {
        if let RunEvent::Exit = event {
            stop_recording(app);
        }
    });
}
