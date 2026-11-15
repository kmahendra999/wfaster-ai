//! Automatic meeting detection, fully local: Windows records which apps are using the microphone
//! right now (Settings > Privacy > Microphone). An app whose LastUsedTimeStop is 0 holds the mic.
//! When a known meeting app (or a browser, for Google Meet / web Zoom / web Teams) grabs the mic,
//! we prompt or start notes; when it lets go, we stop and write the notes.
use crate::AppState;
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

const MIC_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
const AUTO_STOP_AFTER: Duration = Duration::from_secs(15);

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MicApp {
    /// Registry key name (unique per app).
    pub id: String,
    /// Friendly name ("Zoom", "Google Chrome", ...).
    pub name: String,
    pub meeting: bool,
}

/// (lowercase exe or package prefix, display name, is a meeting app)
const KNOWN: &[(&str, &str, bool)] = &[
    ("zoom.exe", "Zoom", true),
    ("ms-teams.exe", "Microsoft Teams", true),
    ("teams.exe", "Microsoft Teams", true),
    ("msteams_", "Microsoft Teams", true),
    ("slack.exe", "Slack", true),
    ("discord.exe", "Discord", true),
    ("ciscocollabhost.exe", "Webex", true),
    ("webexmta.exe", "Webex", true),
    ("webex.exe", "Webex", true),
    ("atmgr.exe", "Webex", true),
    ("skype.exe", "Skype", true),
    ("microsoft.skypeapp", "Skype", true),
    ("5319275a.whatsappdesktop", "WhatsApp", true),
    ("whatsapp.exe", "WhatsApp", true),
    ("whatsapp.root.exe", "WhatsApp", true),
    ("telegram.exe", "Telegram", true),
    ("signal.exe", "Signal", true),
    ("g2mcomm.exe", "GoTo Meeting", true),
    ("goto.exe", "GoTo Meeting", true),
    ("ringcentral.exe", "RingCentral", true),
    ("lark.exe", "Lark", true),
    ("chrome.exe", "Google Chrome", true),
    ("msedge.exe", "Microsoft Edge", true),
    ("firefox.exe", "Firefox", true),
    ("brave.exe", "Brave", true),
    ("opera.exe", "Opera", true),
    ("vivaldi.exe", "Vivaldi", true),
    ("arc.exe", "Arc", true),
];

fn classify(key: &str) -> (String, bool) {
    // Non-packaged apps are stored as full paths with '#' instead of '\'.
    let file = key.rsplit('#').next().unwrap_or(key).to_lowercase();
    for (pat, name, meeting) in KNOWN {
        // ".exe" patterns match the file name exactly; packaged-app patterns match the key prefix.
        if file == *pat || (!pat.ends_with(".exe") && file.starts_with(pat)) {
            return (name.to_string(), *meeting);
        }
    }
    let pretty = key.rsplit('#').next().unwrap_or(key);
    let pretty = pretty.split('_').next().unwrap_or(pretty).trim_end_matches(".exe").trim_end_matches(".EXE");
    (pretty.to_string(), false)
}

fn in_use(key: &RegKey) -> bool {
    let start: u64 = key.get_value("LastUsedTimeStart").unwrap_or(0);
    let stop: u64 = key.get_value("LastUsedTimeStop").unwrap_or(1);
    start > 0 && stop == 0
}

/// Apps currently using the microphone (excluding this app).
pub fn active_mic_apps() -> Vec<MicApp> {
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(root) = hkcu.open_subkey(MIC_KEY) else { return vec![] };
    let mut out: Vec<MicApp> = Vec::new();
    let mut push = |id: String, key: &RegKey| {
        if !in_use(key) {
            return;
        }
        if id.rsplit('#').next().map(|f| f.to_lowercase()) == Some(me.clone()) {
            return;
        }
        let (name, meeting) = classify(&id);
        if !out.iter().any(|a| a.name == name) {
            out.push(MicApp { id, name, meeting });
        }
    };
    for name in root.enum_keys().flatten() {
        if name.eq_ignore_ascii_case("NonPackaged") {
            if let Ok(np) = root.open_subkey(&name) {
                for sub in np.enum_keys().flatten() {
                    if let Ok(k) = np.open_subkey(&sub) {
                        push(sub, &k);
                    }
                }
            }
        } else if let Ok(k) = root.open_subkey(&name) {
            push(name, &k);
        }
    }
    out
}

pub fn spawn(app: AppHandle) {
    std::thread::Builder::new()
        .name("meeting-detector".into())
        .spawn(move || {
            let mut prompted: HashSet<String> = HashSet::new();
            let mut last: Vec<MicApp> = Vec::new();
            let mut gone_since: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let state = app.state::<AppState>();
                let settings = state.settings.read().unwrap().clone();
                let apps = active_mic_apps();
                if apps != last {
                    *state.mic_apps.lock().unwrap() = apps.clone();
                    let _ = app.emit("mic-apps", &apps);
                    last = apps.clone();
                }
                let meeting_apps: Vec<&MicApp> = apps.iter().filter(|a| a.meeting).collect();
                prompted.retain(|id| meeting_apps.iter().any(|a| &a.id == id));

                let recording = state.session.lock().unwrap().as_ref().map(|s| s.source_app.clone());
                match recording {
                    None => {
                        gone_since = None;
                        if !settings.auto_detect {
                            continue;
                        }
                        let Some(a) = meeting_apps.iter().find(|a| !prompted.contains(&a.id)) else { continue };
                        prompted.insert(a.id.clone());
                        if settings.auto_start {
                            match crate::start_recording(&app, Some(a.name.clone())) {
                                Ok(id) => crate::show_prompt(&app, json!({ "kind": "started", "app": a.name, "meetingId": id })),
                                Err(e) => crate::show_prompt(&app, json!({ "kind": "error", "message": format!("{e:#}") })),
                            }
                        } else {
                            crate::show_prompt(&app, json!({ "kind": "detected", "app": a.name }));
                        }
                    }
                    Some(Some(source)) if settings.auto_stop => {
                        if meeting_apps.iter().any(|a| a.name == source) {
                            gone_since = None;
                        } else if gone_since.get_or_insert_with(Instant::now).elapsed() >= AUTO_STOP_AFTER {
                            gone_since = None;
                            crate::stop_recording(&app);
                        }
                    }
                    _ => {}
                }
            }
        })
        .expect("detector thread");
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn classifies_common_apps() {
        assert_eq!(classify(r"C:#Users#me#AppData#Roaming#Zoom#bin#Zoom.exe"), ("Zoom".into(), true));
        assert_eq!(classify("MSTeams_8wekyb3d8bbwe"), ("Microsoft Teams".into(), true));
        assert_eq!(classify(r"C:#Program Files#Google#Chrome#Application#chrome.exe"), ("Google Chrome".into(), true));
        assert_eq!(classify("5319275A.WhatsAppDesktop_cv1g1gvanyjgm"), ("WhatsApp".into(), true));
        assert_eq!(classify("Microsoft.WindowsSoundRecorder_8wekyb3d8bbwe"), ("Microsoft.WindowsSoundRecorder".into(), false));
        assert_eq!(classify(r"C:#Users#me#AppData#Local#WisprFlow#app-1.6#Wispr Flow.exe"), ("Wispr Flow".into(), false));
    }
}
