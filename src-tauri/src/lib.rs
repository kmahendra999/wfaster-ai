//! wfaster — offline meeting notetaker for Windows.
mod audio;
mod db;
mod detector;
mod dictation;
mod engines;
mod mail;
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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, RunEvent, WindowEvent, Wry};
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
    /// Where the caption bar sits and whether it is folded into the small chip (saved between meetings).
    captions: Mutex<CaptionsPlace>,
}

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ---------------------------------------------------------------- recording control

/// Bumped on every start/resume, so a max-length timer only ever stops the recording it was started for.
static SESSION_GEN: AtomicU64 = AtomicU64::new(0);

pub fn start_recording(app: &AppHandle, source_app: Option<String>) -> anyhow::Result<i64> {
    begin_recording(app, source_app, None, None, false)
}

/// Notes the user starts for a video or lecture: computer sound only, titled after the video that is playing (if one
/// is). Videos never start notes by themselves.
fn start_video_notes(app: &AppHandle) -> anyhow::Result<i64> {
    let (source, title) = match detector::current_video() {
        Some((source, title)) => (Some(source), title),
        None => (None, None),
    };
    let default_title = source.as_ref().map(|s| format!("{s} video")).unwrap_or_else(|| "Video notes".into());
    let id = begin_recording(app, source, None, Some(title.clone().unwrap_or(default_title)), true)?;
    // The video's own title is kept (the summary would otherwise rename the notes). Not if notes were already
    // being taken: begin_recording then returns that meeting.
    if let Some(t) = title {
        let db = &app.state::<AppState>().db;
        if db.get_meeting(id).ok().flatten().is_some_and(|m| m.title == t) {
            let _ = db.rename_by_user(id, &t);
        }
    }
    Ok(id)
}

/// "Resume": keep recording into an existing meeting; the new audio and transcript continue its timeline.
pub fn resume_recording(app: &AppHandle, meeting_id: i64) -> anyhow::Result<i64> {
    begin_recording(app, None, Some(meeting_id), None, false)
}

/// `video`: notes for a video or lecture record only the computer's sound (not the microphone).
fn begin_recording(app: &AppHandle, source_app: Option<String>, resume: Option<i64>, title: Option<String>, video: bool) -> anyhow::Result<i64> {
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
            let title = match (title, &source_app) {
                (Some(t), _) => t,
                (None, Some(a)) => format!("{a} meeting"),
                (None, None) => "Meeting notes".to_string(),
            };
            (state.db.create_meeting(&title, source_app.as_deref(), now)?, source_app, 0)
        }
    };
    // The session clock counts from the start of the meeting timeline, so a resumed meeting continues its timer.
    let (mic, system_audio) = if video { (false, true) } else { (true, settings.capture_system_audio) };
    match Session::start(app, id, now - offset_ms, source_app, mic, system_audio, settings.keep_audio, offset_ms) {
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
    show_captions(app);
    let _ = app.emit("meeting-updated", json!({ "id": id }));
    Ok(id)
}

/// Notes started by hand (or resumed) before or during a call: once the call is detected, the notes follow it, so
/// they stop when it ends and are named after it. Returns false if there is nothing to adopt.
pub(crate) fn adopt_call(app: &AppHandle, name: &str) -> bool {
    let state = app.state::<AppState>();
    let id = {
        let mut session = state.session.lock().unwrap();
        let Some(s) = session.as_mut().filter(|s| s.source_app.is_none()) else { return false };
        s.source_app = Some(name.to_string());
        s.meeting_id
    };
    let _ = state.db.adopt_app(id, name);
    status_changed(app);
    let _ = app.emit("meeting-updated", json!({ "id": id }));
    true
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
            recorder::PostJob::Recover { meeting_id: id, refine: true }
        } else if has_lines {
            recorder::PostJob::Recover { meeting_id: id, refine: false }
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
    end_captions(app);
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
                // With live captions on, the caption bar says notes are being taken (with Stop); no card needed.
                Ok(id) if !captions_on(&app) => show_prompt(&app, json!({ "kind": "started", "app": "", "meetingId": id })),
                Ok(_) => {}
                Err(e) => show_prompt(&app, json!({ "kind": "error", "message": format!("{e:#}") })),
            }
        }
    });
}

/// Keeps wfaster's windows out of screenshots and screen sharing (Windows capture exclusion) when enabled.
fn apply_capture_protection(app: &AppHandle, hide: bool) {
    for label in ["main", "prompt", "pill", "captions"] {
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

pub(crate) fn show_main(app: &AppHandle) {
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
            if let Some(w) = app.get_webview_window("captions") {
                if !CAPTIONS_SHOWN.load(Ordering::SeqCst) && w.is_visible().unwrap_or(false) {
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

/// Automatic summaries are off: the meeting's transcript is ready, and the card offers to write the summary.
pub fn notify_transcript_ready(app: &AppHandle, id: i64) {
    let state = app.state::<AppState>();
    let title = state.db.get_meeting(id).ok().flatten().map(|m| m.title).unwrap_or_default();
    show_prompt(app, json!({ "kind": "transcript", "meetingId": id, "title": title }));
}

// ---------------------------------------------------------------- live captions
//
// While notes are taken, a caption bar floats above the other windows (bottom centre by default, draggable) and
// shows what is said, line by line, with who said it. It can be folded into a small "Transcribing" chip; a click
// on the chip opens it again. It appears when notes start (also when a call is detected and notes start on their
// own) and goes away a few seconds after they stop.

/// The caption bar should be on screen (the window watchdog hides it otherwise).
static CAPTIONS_SHOWN: AtomicBool = AtomicBool::new(false);
/// Bumped whenever the caption bar is shown or hidden, so a delayed hide only hides the bar it was meant for.
static CAPTIONS_GEN: AtomicU64 = AtomicU64::new(0);

/// Logical sizes of the caption bar and of the folded chip.
const CAPTIONS_SIZE: (f64, f64) = (680.0, 156.0);
const CHIP_SIZE: (f64, f64) = (250.0, 52.0);
/// Distance of the bar from the bottom of the screen (above the taskbar), logical px.
const CAPTIONS_MARGIN: f64 = 72.0;
/// How long "Meeting ended" stays up after notes stop.
const CAPTIONS_LINGER: Duration = Duration::from_secs(6);

#[derive(Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CaptionsPlace {
    /// Centre x and bottom y of the bar or chip, in physical screen pixels, once it has been on screen.
    anchor: Option<(i32, i32)>,
    collapsed: bool,
}

/// A screen's work area (without the taskbar) in physical pixels, and its scale factor.
#[derive(Clone, Copy, Debug)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f64,
}

impl Area {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y > self.y && y <= self.y + self.h
    }
}

/// Position and size (physical px) of the caption bar or chip: where the user left it if that point is still on a
/// screen, else bottom centre of the main screen. Always kept fully on that screen.
fn captions_rect(place: &CaptionsPlace, areas: &[Area], primary: usize) -> (i32, i32, i32, i32) {
    let found = place.anchor.and_then(|(x, y)| areas.iter().find(|a| a.contains(x, y)).map(|a| (*a, x, y)));
    let (area, cx, bottom) = match found {
        Some(f) => f,
        None => {
            let a = areas.get(primary).or(areas.first()).copied().unwrap_or(Area { x: 0, y: 0, w: 1920, h: 1040, scale: 1.0 });
            (a, a.x + a.w / 2, a.y + a.h - (CAPTIONS_MARGIN * a.scale).round() as i32)
        }
    };
    let (lw, lh) = if place.collapsed { CHIP_SIZE } else { CAPTIONS_SIZE };
    let (w, h) = (((lw * area.scale).round() as i32).min(area.w), ((lh * area.scale).round() as i32).min(area.h));
    let x = (cx - w / 2).clamp(area.x, area.x + area.w - w);
    let y = (bottom - h).clamp(area.y, area.y + area.h - h);
    (x, y, w, h)
}

fn captions_on(app: &AppHandle) -> bool {
    app.state::<AppState>().settings.read().unwrap().live_captions
}

fn place_captions(app: &AppHandle) {
    let Some(w) = app.get_webview_window("captions") else { return };
    let monitors = w.available_monitors().unwrap_or_default();
    let primary_pos = w.primary_monitor().ok().flatten().map(|m| *m.position());
    let areas: Vec<Area> = monitors
        .iter()
        .map(|m| {
            let a = m.work_area();
            Area { x: a.position.x, y: a.position.y, w: a.size.width as i32, h: a.size.height as i32, scale: m.scale_factor() }
        })
        .collect();
    let primary = monitors.iter().position(|m| Some(*m.position()) == primary_pos).unwrap_or(0);
    let place = *app.state::<AppState>().captions.lock().unwrap();
    let (x, y, width, height) = captions_rect(&place, &areas, primary);
    let _ = w.set_size(PhysicalSize::new(width as u32, height as u32));
    let _ = w.set_position(PhysicalPosition::new(x, y));
}

/// The caption bar moved (dragged by the user, or placed by wfaster): remember where (centre x, bottom y), so it
/// keeps that place when it is folded or opened and at the next meeting.
fn captions_moved(app: &AppHandle, w: &tauri::Window, pos: PhysicalPosition<i32>) {
    if !CAPTIONS_SHOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(size) = w.outer_size() {
        app.state::<AppState>().captions.lock().unwrap().anchor = Some((pos.x + size.width as i32 / 2, pos.y + size.height as i32));
    }
}

fn save_captions_place(app: &AppHandle) {
    let state = app.state::<AppState>();
    let place = *state.captions.lock().unwrap();
    if let Ok(v) = serde_json::to_string(&place) {
        let _ = state.db.set_kv("captions", &v);
    }
}

/// Shows the caption bar for the meeting being recorded (if live captions are on).
fn show_captions(app: &AppHandle) {
    if !captions_on(app) {
        return;
    }
    CAPTIONS_GEN.fetch_add(1, Ordering::SeqCst);
    let was_shown = CAPTIONS_SHOWN.swap(true, Ordering::SeqCst);
    if let Some(w) = app.get_webview_window("captions") {
        if !was_shown {
            place_captions(app);
        }
        let _ = w.show();
    }
    let _ = app.emit_to("captions", "captions", json!({ "state": "live" }));
}

fn hide_captions(app: &AppHandle) {
    CAPTIONS_GEN.fetch_add(1, Ordering::SeqCst);
    if !CAPTIONS_SHOWN.swap(false, Ordering::SeqCst) {
        return;
    }
    save_captions_place(app);
    if let Some(w) = app.get_webview_window("captions") {
        let _ = w.hide();
    }
}

/// Notes stopped: the bar says "Meeting ended · writing your notes" for a few seconds, then goes away.
fn end_captions(app: &AppHandle) {
    if !CAPTIONS_SHOWN.load(Ordering::SeqCst) {
        return;
    }
    let generation = CAPTIONS_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let summary = app.state::<AppState>().settings.read().unwrap().auto_summary;
    let _ = app.emit_to("captions", "captions", json!({ "state": "ended", "summary": summary }));
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(CAPTIONS_LINGER);
        if CAPTIONS_GEN.load(Ordering::SeqCst) == generation && h.state::<AppState>().session.lock().unwrap().is_none() {
            hide_captions(&h);
        }
    });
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
        json!({ "meetingId": s.meeting_id, "startedAt": s.started_at, "app": s.source_app, "mic": s.mic })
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
async fn start_video(app: AppHandle) -> CmdResult<i64> {
    tauri::async_runtime::spawn_blocking(move || start_video_notes(&app))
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
    let captions = settings.live_captions;
    *state.settings.write().unwrap() = settings;
    // Live captions switched on or off during a meeting.
    if state.session.lock().unwrap().is_some() {
        if captions {
            show_captions(&app);
        } else {
            hide_captions(&app);
        }
    }
    let _ = app.emit("status-changed", ());
    dictation::warm_up(&app);
    Ok(())
}

// ---------------------------------------------------------------- email actions

/// Which providers this build can sign in to.
#[tauri::command]
fn mail_setup() -> Value {
    mail::setup()
}

#[tauri::command]
fn mail_accounts(state: tauri::State<AppState>) -> CmdResult<Vec<db::MailAccount>> {
    state.db.mail_accounts().map_err(err)
}

/// Opens Google's or Microsoft's sign-in in the default browser; resolves once the user allowed access.
#[tauri::command]
async fn mail_connect(app: AppHandle, provider: String) -> CmdResult<db::MailAccount> {
    let provider = mail::Provider::parse(&provider).ok_or("Unknown mail provider")?;
    mail::connect(&app, provider).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn mail_cancel_sign_in() {
    mail::cancel_sign_in();
}

#[tauri::command]
fn mail_disconnect(app: AppHandle, id: i64) -> CmdResult<()> {
    mail::disconnect(&app, id).map_err(|e| format!("{e:#}"))
}

/// Starts reading the inbox for the period ("mail-progress" events); the period is remembered.
#[tauri::command]
fn mail_read(app: AppHandle, state: tauri::State<AppState>, period: String) -> CmdResult<()> {
    mail::start_reading(app.clone(), period.clone()).map_err(|e| format!("{e:#}"))?;
    let mut s = state.settings.write().unwrap();
    if s.mail_period != period {
        s.mail_period = period;
        let _ = state.db.set_kv("settings", &serde_json::to_string(&*s).map_err(err)?);
    }
    Ok(())
}

#[tauri::command]
fn mail_stop() {
    mail::stop_reading();
}

#[tauri::command]
fn mail_progress() -> mail::Progress {
    mail::progress()
}

/// The sorted mail of the period, newest first.
#[tauri::command]
fn mail_items(state: tauri::State<AppState>, period: String) -> CmdResult<Vec<db::MailItem>> {
    let (since, until) = mail::period::range(&period, chrono::Local::now()).ok_or("Unknown period")?;
    state.db.mail_items(since, until).map_err(err)
}

#[tauri::command]
fn mail_action_done(state: tauri::State<AppState>, account_id: i64, msg_id: String, index: usize, done: bool) -> CmdResult<()> {
    state.db.set_mail_action_done(account_id, &msg_id, index, done).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn mail_open(link: String) -> CmdResult<()> {
    mail::open_link(&link).map_err(|e| format!("{e:#}"))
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
fn get_captions(state: tauri::State<AppState>) -> Value {
    json!({ "collapsed": state.captions.lock().unwrap().collapsed, "shown": CAPTIONS_SHOWN.load(Ordering::SeqCst) })
}

/// Folds the caption bar into the small chip, or opens it again; it keeps its place on the screen.
#[tauri::command]
fn set_captions_collapsed(app: AppHandle, collapsed: bool) {
    app.state::<AppState>().captions.lock().unwrap().collapsed = collapsed;
    if CAPTIONS_SHOWN.load(Ordering::SeqCst) {
        place_captions(&app);
    }
    save_captions_place(&app);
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

#[cfg(test)]
mod tests {
    use super::{captions_rect, Area, CaptionsPlace};

    const MAIN: Area = Area { x: 0, y: 0, w: 3840, h: 2088, scale: 2.0 };
    const LEFT: Area = Area { x: -1920, y: 0, w: 1920, h: 1040, scale: 1.0 };

    #[test]
    fn the_caption_bar_starts_bottom_centre_above_the_taskbar() {
        let (x, y, w, h) = captions_rect(&CaptionsPlace::default(), &[LEFT, MAIN], 1);
        assert_eq!((w, h), (1360, 312));
        assert_eq!(x, (3840 - 1360) / 2);
        assert_eq!(y + h, 2088 - 144);
    }

    #[test]
    fn the_caption_bar_keeps_its_place_when_folded_and_stays_on_screen() {
        // Dragged to the left screen: folding keeps the centre and the bottom edge.
        let place = CaptionsPlace { anchor: Some((-960, 900)), collapsed: true };
        let (x, y, w, h) = captions_rect(&place, &[LEFT, MAIN], 1);
        assert_eq!((x + w / 2, y + h, w, h), (-960, 900, 250, 52));
        // Dragged against the right edge: opening it again keeps it fully on the screen.
        let place = CaptionsPlace { anchor: Some((3800, 2000)), collapsed: false };
        let (x, _, w, _) = captions_rect(&place, &[LEFT, MAIN], 1);
        assert_eq!(x + w, 3840);
        // That screen is gone (laptop undocked): back to the default place on the main screen.
        let place = CaptionsPlace { anchor: Some((-960, 900)), collapsed: false };
        assert_eq!(captions_rect(&place, &[MAIN], 0), captions_rect(&CaptionsPlace::default(), &[MAIN], 0));
    }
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
            let captions_place: CaptionsPlace =
                db.get_kv("captions")?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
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
                captions: Mutex::new(captions_place),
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
        .on_window_event(|window, event| match event {
            // Closing a window keeps the app in the tray so meetings are still detected.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            WindowEvent::Moved(pos) if window.label() == "captions" => captions_moved(window.app_handle(), window, *pos),
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            start_notes,
            start_video,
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
            dictation_key_from_keys,
            get_captions,
            set_captions_collapsed,
            mail_setup,
            mail_accounts,
            mail_connect,
            mail_cancel_sign_in,
            mail_disconnect,
            mail_read,
            mail_stop,
            mail_progress,
            mail_items,
            mail_action_done,
            mail_open
        ])
        .build(tauri::generate_context!())
        .expect("error while building wfaster");

    app.run(|app, event| {
        if let RunEvent::Exit = event {
            stop_recording(app);
        }
    });
}
