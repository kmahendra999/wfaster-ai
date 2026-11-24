//! Automatic meeting detection, fully local: which apps use the microphone (Windows records it under
//! Settings > Privacy > Microphone; an app whose LastUsedTimeStop is 0 holds the mic), which apps play sound
//! (Windows audio sessions) and which browser windows show a meeting site. When a call starts we prompt or start
//! notes; when it ends we stop and finish the transcript (see "meeting signals" below).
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
/// A call that was offered, recorded or stopped is not offered or started again until it has been gone this long
/// (switching tabs, muting, or the call moving from the microphone signal to the sound signal is not a new call).
const SUPPRESS_FOR: Duration = Duration::from_secs(60);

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
    ("viber.exe", "Viber", true),
    ("line.exe", "LINE", true),
    ("messenger.exe", "Messenger", true),
    ("chime.exe", "Amazon Chime", true),
    ("bluejeans.exe", "BlueJeans", true),
    ("element.exe", "Element", true),
    ("jitsi meet.exe", "Jitsi Meet", true),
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

// ---------------------------------------------------------------- meeting signals
//
// A call is detected from local signals, read every 2 seconds:
//  1. a meeting app holds the microphone (above);
//  2. a meeting app keeps playing sound (Windows audio sessions), e.g. a Zoom or Teams call while you are muted;
//     an app must play for OUTPUT_FOR first, so notification sounds don't count;
//  3. for browsers: a window whose title is a meeting site (Google Meet, Zoom, Teams, ...) while the browser holds
//     the microphone or keeps playing sound;
//  4. a call on any other website (or with another tab in front): the browser holds the microphone and plays sound
//     at the same time, both for BROWSER_CALL_FOR. Sound or mic alone in a browser is a video, voice search or
//     voice typing, not a call.
// Notes START by themselves only for Google Meet, Microsoft Teams and Zoom (`auto_calls`), and in a browser only
// while it uses the microphone: YouTube or an offline video never starts them. Every other call, video or lecture is
// started by hand. The looser signals above only decide whether a call that is already being recorded goes on.
// Videos (`videos`) are looked at only for notes the user started for a video: to name them and to stop them.

/// The only calls notes start for by themselves.
const AUTO_CALLS: &[&str] = &["Google Meet", "Microsoft Teams", "Zoom"];

/// Desktop meeting apps whose sound output alone means a call is on.
const OUTPUT_MEETING_APPS: &[(&str, &str)] = &[
    ("zoom.exe", "Zoom"),
    ("ms-teams.exe", "Microsoft Teams"),
    ("teams.exe", "Microsoft Teams"),
    ("ciscocollabhost.exe", "Webex"),
    ("webexmta.exe", "Webex"),
    ("webex.exe", "Webex"),
    ("atmgr.exe", "Webex"),
    ("g2mcomm.exe", "GoTo Meeting"),
    ("goto.exe", "GoTo Meeting"),
    ("ringcentral.exe", "RingCentral"),
];

const BROWSERS: &[&str] = &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "arc.exe"];

/// How long an app must keep playing sound before it counts as a call.
const OUTPUT_FOR: Duration = Duration::from_secs(6);
/// How long a browser must hold the microphone (while also playing sound) before it counts as a call on a site we
/// don't recognise. Voice search holds it for a few seconds.
const BROWSER_CALL_FOR: Duration = Duration::from_secs(12);

/// Desktop video players whose sound counts as a video or lecture.
const MEDIA_PLAYERS: &[(&str, &str)] = &[
    ("vlc.exe", "VLC"),
    ("video.ui.exe", "Movies & TV"),
    ("microsoft.media.player.exe", "Media Player"),
    ("wmplayer.exe", "Windows Media Player"),
    ("mpc-hc64.exe", "MPC-HC"),
    ("mpc-hc.exe", "MPC-HC"),
    ("potplayermini64.exe", "PotPlayer"),
    ("potplayermini.exe", "PotPlayer"),
];
/// How long a video must keep playing before notes started for a video follow it (a notification doesn't count).
const MEDIA_FOR: Duration = Duration::from_secs(30);
/// Notes for a video stop this long after its sound stops: pausing a lecture for a minute keeps the same notes.
const MEDIA_STOP_AFTER: Duration = Duration::from_secs(120);

fn is_browser(exe: &str) -> bool {
    BROWSERS.contains(&exe)
}

fn player_name(exe: &str) -> Option<&'static str> {
    MEDIA_PLAYERS.iter().find(|(e, _)| *e == exe).map(|(_, n)| *n)
}

/// The video or course site in a browser window title ("Lecture 1 - YouTube - Google Chrome" -> YouTube).
pub(crate) fn video_site(title: &str) -> Option<&'static str> {
    let t = title.to_lowercase();
    const SITES: &[(&str, &str)] = &[
        (" - youtube", "YouTube"),
        ("vimeo", "Vimeo"),
        ("coursera", "Coursera"),
        ("udemy", "Udemy"),
        ("edx", "edX"),
        ("khan academy", "Khan Academy"),
        ("linkedin learning", "LinkedIn Learning"),
        ("nptel", "NPTEL"),
        ("swayam", "SWAYAM"),
        ("unacademy", "Unacademy"),
        ("physics wallah", "Physics Wallah"),
        ("skillshare", "Skillshare"),
        ("dailymotion", "Dailymotion"),
        ("twitch", "Twitch"),
    ];
    if music_site(title) {
        return None;
    }
    SITES.iter().find(|(k, _)| t.contains(k)).map(|(_, n)| *n)
}

/// Music sites: their sound is not a lecture.
pub(crate) fn music_site(title: &str) -> bool {
    let t = title.to_lowercase();
    ["youtube music", "spotify", "jiosaavn", "gaana", "soundcloud", "wynk", "apple music", "amazon music", "deezer", "tidal", "pandora"]
        .iter()
        .any(|m| t.contains(m))
}

/// A window title without the browser, profile, site and tab-count parts: "(3) Lecture 1 - YouTube - Google Chrome"
/// -> "Lecture 1".
pub(crate) fn clean_title(title: &str) -> String {
    let mut s = title.replace('\u{200b}', "");
    for cut in [
        " - YouTube", " | Coursera", " | Udemy", " - Google Chrome", " - Microsoft Edge", " — Mozilla Firefox",
        " - Mozilla Firefox", " - Brave", " - Opera", " - Vivaldi", " - VLC media player", " - Media Player",
    ] {
        if let Some(i) = s.find(cut) {
            s.truncate(i);
        }
    }
    // Edge: "Title and 2 more pages - Profile 1".
    if let Some((head, last)) = s.rsplit_once(" - ") {
        if last.starts_with("Profile") || last == "Personal" || last == "Work" {
            s = head.to_string();
        }
    }
    if let Some(i) = s.find(" and ").filter(|&i| s[i..].contains(" more page")) {
        s.truncate(i);
    }
    let s = s.trim();
    // YouTube's unread-notification count: "(3) Title".
    let s = match s.strip_prefix('(').and_then(|r| r.split_once(") ")) {
        Some((n, rest)) if n.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => s,
    };
    s.chars().take(90).collect::<String>().trim().to_string()
}

/// Lowercase exe file name of a microphone-registry key (packaged apps keep their package name).
fn exe_of(mic_key: &str) -> String {
    mic_key.rsplit('#').next().unwrap_or(mic_key).to_lowercase()
}

/// The meeting site shown in a browser window title ("Meet – abc-defg-hij - Google Chrome" -> Google Meet).
pub(crate) fn meeting_site(title: &str) -> Option<&'static str> {
    let t = title.to_lowercase();
    // A page *about* a meeting app is not a meeting: "How to use Google Meet - YouTube", "zoom meeting - Google Search".
    if [" - youtube", " - google search", " - search -"].iter().any(|p| t.contains(p)) || music_site(title) {
        return None;
    }
    if t.starts_with("meet - ") || t.starts_with("meet – ") || t.contains("google meet") {
        Some("Google Meet")
    } else if t.contains("zoom meeting") || t.contains("zoom workplace") || t.contains("zoom webinar") {
        Some("Zoom")
    } else if t.contains("microsoft teams") || t.contains("| teams") {
        Some("Microsoft Teams")
    } else if t.contains("webex") {
        Some("Webex")
    } else if t.contains("jitsi meet") {
        Some("Jitsi Meet")
    } else if t.contains("whereby") {
        Some("Whereby")
    } else if t.contains("zoho meeting") {
        Some("Zoho Meeting")
    } else if t.contains("goto meeting") || t.contains("gotomeeting") {
        Some("GoTo Meeting")
    } else if t.contains("bluejeans") {
        Some("BlueJeans")
    } else if t.contains("amazon chime") {
        Some("Amazon Chime")
    } else {
        None
    }
}

/// What the PC is doing right now, as far as meetings are concerned.
#[derive(Default)]
pub(crate) struct Snapshot {
    pub mic: Vec<MicApp>,
    /// Exe names (lowercase) holding the microphone.
    pub mic_exes: HashSet<String>,
    /// Exe names that have been playing sound for at least OUTPUT_FOR.
    pub playing: HashSet<String>,
    /// Exe names that have held the microphone for at least BROWSER_CALL_FOR.
    pub long_mic: HashSet<String>,
    /// (browser exe, meeting site) for each browser window showing a meeting site.
    pub tabs: Vec<(String, &'static str)>,
    /// Exe names playing sound right now (however briefly).
    pub sounding: HashSet<String>,
    /// Exe names that have been playing sound for at least MEDIA_FOR.
    pub long_playing: HashSet<String>,
    /// (exe, window title) of each visible browser and video-player window.
    pub titles: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Candidate {
    /// Stable per source, so one call is only prompted / started once.
    pub key: String,
    pub name: String,
    /// The browser running the call, for calls in a browser tab (for videos: the browser or player playing it).
    pub browser: Option<String>,
    /// For videos: the video's title, used as the title of the notes.
    pub title: Option<String>,
}

/// The calls going on right now.
pub(crate) fn meetings(s: &Snapshot) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut add = |c: Candidate| {
        if !out.iter().any(|o| o.name == c.name) {
            out.push(c);
        }
    };
    for a in s.mic.iter().filter(|a| a.meeting && !is_browser(&exe_of(&a.id))) {
        add(Candidate { key: a.id.clone(), name: a.name.clone(), ..Default::default() });
    }
    for (exe, name) in OUTPUT_MEETING_APPS {
        if s.playing.contains(*exe) {
            add(Candidate { key: format!("sound:{exe}"), name: name.to_string(), ..Default::default() });
        }
    }
    for (exe, site) in &s.tabs {
        if s.mic_exes.contains(exe) || s.playing.contains(exe) {
            add(Candidate { key: format!("tab:{exe}:{site}"), name: site.to_string(), browser: Some(exe.clone()), ..Default::default() });
        }
    }
    // A call on any other website: the browser talks and listens at once, for a while.
    let mut browsers: Vec<&String> = s.long_mic.iter().filter(|e| is_browser(e) && s.playing.contains(*e)).collect();
    browsers.sort();
    for exe in browsers {
        // With a meeting tab, the call was added above under the site's name.
        if !s.tabs.iter().any(|(e, _)| e == exe) {
            add(Candidate { key: format!("browser:{exe}"), name: classify(exe).0, browser: Some(exe.clone()), ..Default::default() });
        }
    }
    out
}

/// Calls that are certainly going on: a browser call counts only while the browser uses the microphone. (A meeting
/// tab plus sound can be a Teams chat in one window and YouTube in another.)
pub(crate) fn certain_calls(s: &Snapshot) -> Vec<Candidate> {
    meetings(s).into_iter().filter(|c| c.browser.as_ref().is_none_or(|b| s.mic_exes.contains(b))).collect()
}

/// The calls notes start for by themselves: Google Meet, Microsoft Teams and Zoom, nothing else.
pub(crate) fn auto_calls(s: &Snapshot) -> Vec<Candidate> {
    certain_calls(s).into_iter().filter(|c| AUTO_CALLS.contains(&c.name.as_str())).collect()
}

/// Videos and lectures playing right now: a browser or video player that has kept playing sound for MEDIA_FOR,
/// named after the site ("YouTube") or player and titled after the video. Music sites are skipped.
pub(crate) fn videos(s: &Snapshot) -> Vec<Candidate> {
    let mut exes: Vec<&String> = s.long_playing.iter().collect();
    exes.sort();
    let mut out = Vec::new();
    for exe in exes {
        let titles: Vec<&str> = s.titles.iter().filter(|(e, _)| e == exe).map(|(_, t)| t.as_str()).collect();
        let first = || titles.first().map(|t| clean_title(t)).unwrap_or_default();
        let (name, title) = if is_browser(exe) {
            if titles.iter().any(|t| music_site(t)) {
                continue;
            }
            match titles.iter().find_map(|t| video_site(t).map(|site| (site, *t))) {
                Some((site, t)) => (site.to_string(), clean_title(t)),
                None => (classify(exe).0, first()),
            }
        } else if let Some(player) = player_name(exe) {
            (player.to_string(), first())
        } else {
            continue;
        };
        out.push(Candidate {
            key: format!("video:{exe}"),
            name,
            browser: Some(exe.clone()),
            title: Some(title).filter(|t| !t.is_empty()),
        });
    }
    out
}

/// The video playing right now (name of the site or player, and the video's title if its window shows one), for
/// notes the user starts for a video.
pub(crate) fn current_video() -> Option<(String, Option<String>)> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let procs = processes();
    let snap = Snapshot {
        long_playing: playing_pids().into_iter().filter_map(|pid| app_exe(pid, &procs)).collect(),
        titles: window_titles(&procs),
        ..Default::default()
    };
    videos(&snap).into_iter().next().map(|v| (v.name, v.title))
}

/// Is the video being recorded still playing? Its notes stop MEDIA_STOP_AFTER after it goes quiet.
pub(crate) fn still_playing(exe: Option<&str>, s: &Snapshot) -> bool {
    exe.is_some_and(|e| s.sounding.contains(e))
}

/// Calls that must not be offered or started again, with when each was last seen missing. A call is known by its
/// name ("Zoom", "Google Meet") and, in a browser, by the browser too: one browser call shows up as "Google Meet"
/// while its tab is in front and as "Google Chrome" when another tab is.
#[derive(Default)]
pub(crate) struct Suppressed(std::collections::HashMap<String, Option<Instant>>);

fn call_keys(name: &str, browser: Option<&str>) -> Vec<String> {
    let mut keys = vec![name.to_string()];
    if let Some(b) = browser {
        keys.push(format!("browser:{b}"));
    }
    keys
}

impl Suppressed {
    pub fn insert(&mut self, name: &str, browser: Option<&str>) {
        for k in call_keys(name, browser) {
            self.0.insert(k, None);
        }
    }
    pub fn contains(&self, c: &Candidate) -> bool {
        call_keys(&c.name, c.browser.as_deref()).iter().any(|k| self.0.contains_key(k))
    }
    /// Forget calls that have been gone for `SUPPRESS_FOR`.
    pub fn update(&mut self, calls: &[Candidate], now: Instant) {
        let seen: HashSet<String> = calls.iter().flat_map(|c| call_keys(&c.name, c.browser.as_deref())).collect();
        self.0.retain(|key, gone| {
            if seen.contains(key) {
                *gone = None;
                true
            } else {
                now.duration_since(*gone.get_or_insert(now)) < SUPPRESS_FOR
            }
        });
    }
}

/// Is the call that is being recorded still going on? A browser call continues while the browser holds the
/// microphone even if another tab is in front (the title then no longer shows the meeting).
pub(crate) fn still_in_call(source: &str, browser: Option<&str>, s: &Snapshot) -> bool {
    meetings(s).iter().any(|c| c.name == source) || browser.is_some_and(|b| s.mic_exes.contains(b))
}

/// Process id -> (lowercase exe name, parent process id).
fn processes() -> std::collections::HashMap<u32, (String, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let mut map = std::collections::HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return map;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            map.insert(e.th32ProcessID, (String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase(), e.th32ParentProcessID));
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    map
}

/// The app a process belongs to: WebView2 helpers (new Teams plays its audio from one) count as their host app.
fn app_exe(pid: u32, procs: &std::collections::HashMap<u32, (String, u32)>) -> Option<String> {
    let mut cur = pid;
    for _ in 0..5 {
        let (exe, parent) = procs.get(&cur)?;
        if exe != "msedgewebview2.exe" {
            return Some(exe.clone());
        }
        cur = *parent;
    }
    None
}

/// Process ids with an active sound-output session on any playback device.
fn playing_pids() -> HashSet<u32> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    let mut out = HashSet::new();
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(devices) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
        for i in 0..devices.GetCount().unwrap_or(0) {
            let Ok(device) = devices.Item(i) else { continue };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(j) else { continue };
                if session.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                if let Ok(pid) = session.cast::<IAudioSessionControl2>().and_then(|s| s.GetProcessId()) {
                    if pid != 0 {
                        out.insert(pid);
                    }
                }
            }
        }
    }
    out
}

/// (exe, title) of each visible browser and video-player window.
fn window_titles(procs: &std::collections::HashMap<u32, (String, u32)>) -> Vec<(String, String)> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
        let list = unsafe { &mut *(lparam as *mut Vec<(u32, String)>) };
        if unsafe { IsWindowVisible(hwnd) } != 0 {
            let mut buf = [0u16; 256];
            let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if n > 0 {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
                list.push((pid, String::from_utf16_lossy(&buf[..n as usize])));
            }
        }
        1
    }
    let mut windows: Vec<(u32, String)> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut windows as *mut _ as LPARAM) };
    windows
        .into_iter()
        .filter_map(|(pid, title)| {
            let (exe, _) = procs.get(&pid)?;
            (is_browser(exe) || player_name(exe).is_some()).then(|| (exe.clone(), title))
        })
        .collect()
}

/// (browser exe, meeting site) for each browser window showing a meeting site.
fn meeting_tabs(titles: &[(String, String)]) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for (exe, title) in titles {
        if !is_browser(exe) {
            continue;
        }
        if let Some(site) = meeting_site(title) {
            if !out.iter().any(|(e, s)| e == exe && *s == site) {
                out.push((exe.clone(), site));
            }
        }
    }
    out
}

pub fn spawn(app: AppHandle) {
    std::thread::Builder::new()
        .name("meeting-detector".into())
        .spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let me = std::process::id();
            let mut suppressed = Suppressed::default();
            let mut last: Vec<MicApp> = Vec::new();
            let mut gone_since: Option<Instant> = None;
            // Auto-stop only after the recorded call has been seen during this recording: a Resume after the call
            // ended, or notes started by hand, must not stop on their own 15 s later.
            let mut seen_in_call = false;
            // When each app started playing sound / using the microphone (cleared when it stops).
            let mut playing_since: std::collections::HashMap<String, Instant> = Default::default();
            let mut mic_since: std::collections::HashMap<String, Instant> = Default::default();
            // The browser running the call being recorded, if it is a browser call (or the browser / player playing
            // the video, for notes started for a video).
            let mut recording_browser: Option<String> = None;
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
                let procs = processes();
                let now_playing: HashSet<String> = playing_pids()
                    .into_iter()
                    .filter(|pid| *pid != me && procs.get(pid).map(|p| p.1) != Some(me))
                    .filter_map(|pid| app_exe(pid, &procs))
                    .collect();
                playing_since.retain(|exe, _| now_playing.contains(exe));
                for exe in &now_playing {
                    playing_since.entry(exe.clone()).or_insert_with(Instant::now);
                }
                let mic_exes: HashSet<String> = apps.iter().map(|a| exe_of(&a.id)).collect();
                mic_since.retain(|exe, _| mic_exes.contains(exe));
                for exe in &mic_exes {
                    mic_since.entry(exe.clone()).or_insert_with(Instant::now);
                }
                let longer = |since: &std::collections::HashMap<String, Instant>, d: Duration| -> HashSet<String> {
                    since.iter().filter(|(_, t)| t.elapsed() >= d).map(|(e, _)| e.clone()).collect()
                };
                let titles = window_titles(&procs);
                let snap = Snapshot {
                    mic_exes,
                    mic: apps,
                    playing: longer(&playing_since, OUTPUT_FOR),
                    long_mic: longer(&mic_since, BROWSER_CALL_FOR),
                    tabs: meeting_tabs(&titles),
                    long_playing: longer(&playing_since, MEDIA_FOR),
                    sounding: now_playing,
                    titles,
                };
                let calls = meetings(&snap);
                suppressed.update(&calls, Instant::now());

                let recording = state.session.lock().unwrap().as_ref().map(|s| (s.source_app.clone(), s.mic));
                match recording {
                    None => {
                        gone_since = None;
                        recording_browser = None;
                        seen_in_call = false;
                        if !settings.auto_detect {
                            continue;
                        }
                        let Some(c) = auto_calls(&snap).into_iter().find(|c| !suppressed.contains(c)) else { continue };
                        suppressed.insert(&c.name, c.browser.as_deref());
                        if settings.auto_start {
                            match crate::start_recording(&app, Some(c.name.clone())) {
                                Ok(id) => {
                                    recording_browser = c.browser.clone();
                                    // The caption bar (if on) already says notes are being taken, with a Stop button.
                                    if !settings.live_captions {
                                        crate::show_prompt(&app, json!({ "kind": "started", "app": c.name, "meetingId": id }))
                                    }
                                }
                                Err(e) => crate::show_prompt(&app, json!({ "kind": "error", "message": format!("{e:#}") })),
                            }
                        } else {
                            crate::show_prompt(&app, json!({ "kind": "detected", "app": c.name }));
                        }
                    }
                    // Notes the user started for a video (computer sound only): they stop some time after it goes quiet.
                    Some((source, false)) => {
                        if recording_browser.is_none() {
                            let playing = videos(&snap);
                            recording_browser = playing
                                .iter()
                                .find(|v| Some(&v.name) == source.as_ref())
                                .or(playing.first().filter(|_| source.is_none()))
                                .and_then(|v| v.browser.clone());
                        }
                        if still_playing(recording_browser.as_deref(), &snap) {
                            seen_in_call = true;
                            gone_since = None;
                        } else if settings.auto_stop
                            && seen_in_call
                            && gone_since.get_or_insert_with(Instant::now).elapsed() >= MEDIA_STOP_AFTER
                        {
                            gone_since = None;
                            crate::stop_recording(&app);
                        }
                    }
                    Some((Some(source), true)) => {
                        if recording_browser.is_none() {
                            // Notes started from the card or by Resume: learn which browser runs the call.
                            if let Some(c) = calls.iter().find(|c| c.name == source) {
                                recording_browser = c.browser.clone();
                            }
                        }
                        // Stopping by hand during the call must not restart it.
                        suppressed.insert(&source, recording_browser.as_deref());
                        if still_in_call(&source, recording_browser.as_deref(), &snap) {
                            seen_in_call = true;
                            gone_since = None;
                        } else if settings.auto_stop
                            && seen_in_call
                            && gone_since.get_or_insert_with(Instant::now).elapsed() >= AUTO_STOP_AFTER
                        {
                            gone_since = None;
                            crate::stop_recording(&app);
                        }
                    }
                    Some((None, true)) => {
                        // Notes started by hand before or during a call: follow the call once it is seen, so the
                        // notes also stop by themselves when it ends. (A video playing meanwhile, even next to an
                        // open meeting tab, is not a call: those notes stay until stopped by hand.)
                        if settings.auto_detect {
                            if let Some(c) = certain_calls(&snap).first() {
                                if crate::adopt_call(&app, &c.name) {
                                    suppressed.insert(&c.name, c.browser.as_deref());
                                    recording_browser = c.browser.clone();
                                    seen_in_call = true;
                                    gone_since = None;
                                }
                            }
                        }
                    }
                }
            }
        })
        .expect("detector thread");
}

#[cfg(test)]
mod tests {
    use super::{
        auto_calls, certain_calls, classify, clean_title, meeting_site, meetings, still_in_call, still_playing, videos, MicApp,
        Snapshot, Suppressed, MEDIA_STOP_AFTER, SUPPRESS_FOR,
    };
    use std::time::{Duration, Instant};

    /// Found in review: stopping notes and switching tabs (or Meet moving from the mic signal to the sound signal)
    /// started the same call again within 2 s.
    #[test]
    fn a_stopped_call_is_not_started_again_until_it_has_been_gone_a_while() {
        let meet = meetings(&snap(&[], &["chrome.exe"], &[("chrome.exe", "Google Meet")]));
        let none = meetings(&snap(&[], &[], &[]));
        let t0 = Instant::now();
        let mut s = Suppressed::default();
        s.insert("Google Meet", Some("chrome.exe"));
        s.update(&none, t0); // another tab in front
        s.update(&none, t0 + Duration::from_secs(20));
        assert!(s.contains(&meet[0]));
        s.update(&meet, t0 + Duration::from_secs(30)); // back to the Meet tab: still the same call
        assert!(s.contains(&meet[0]));
        s.update(&none, t0 + Duration::from_secs(40));
        s.update(&none, t0 + Duration::from_secs(40) + SUPPRESS_FOR);
        assert!(!s.contains(&meet[0]), "a new call later is offered again");
    }

    /// A Meet call stopped by hand, then another tab brought to the front: the same call now shows up as a call in
    /// Chrome. It must not start again under that name.
    #[test]
    fn a_browser_call_stopped_by_hand_does_not_start_again_from_another_tab() {
        let chrome = r"C:#Program Files#Google#Chrome#Application#chrome.exe";
        let meet = meetings(&snap(&[chrome], &["chrome.exe"], &[("chrome.exe", "Google Meet")]));
        let other_tab = meetings(&snap_long(&[chrome], &["chrome.exe"], &[]));
        assert_eq!(other_tab[0].name, "Google Chrome");
        let t0 = Instant::now();
        let mut s = Suppressed::default();
        s.insert(&meet[0].name, meet[0].browser.as_deref());
        s.update(&other_tab, t0);
        assert!(s.contains(&other_tab[0]));
        // A Zoom call is a different call.
        let zoom = meetings(&snap(&[], &["zoom.exe"], &[]));
        assert!(!s.contains(&zoom[0]));
    }

    #[test]
    fn a_call_on_any_website_is_detected_when_the_browser_talks_and_listens() {
        let edge = r"C:#Program Files (x86)#Microsoft#Edge#Application#msedge.exe";
        // A call on a site wfaster doesn't know (or with another tab in front): mic and sound for a while.
        let calls = meetings(&snap_long(&[edge], &["msedge.exe"], &[]));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "Microsoft Edge");
        assert_eq!(calls[0].browser.as_deref(), Some("msedge.exe"));
        // Voice search for a moment while a video plays: not long enough.
        assert!(meetings(&snap(&[edge], &["msedge.exe"], &[])).is_empty());
        // Voice typing without sound, or a video without the mic: not a call.
        assert!(meetings(&snap_long(&[edge], &[], &[])).is_empty());
        assert!(meetings(&snap_long(&[], &["msedge.exe"], &[])).is_empty());
        // A known meeting tab names the call; the same browser is not counted twice.
        let calls = meetings(&snap_long(&[edge], &["msedge.exe"], &[("msedge.exe", "Microsoft Teams")]));
        assert_eq!(calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Microsoft Teams"]);
        // Desktop apps that are not browsers (a game, a recorder) are not calls by this rule.
        assert!(meetings(&snap_long(&[r"C:#Games#game.exe"], &["game.exe"], &[])).is_empty());
        // The call goes on while the browser holds the mic, and ends when it lets go.
        assert!(still_in_call("Microsoft Edge", Some("msedge.exe"), &snap(&[edge], &[], &[])));
        assert!(!still_in_call("Microsoft Edge", Some("msedge.exe"), &snap(&[], &["msedge.exe"], &[])));
    }

    /// Like `snap`, with every app holding the mic for longer than BROWSER_CALL_FOR.
    fn snap_long(mic_keys: &[&str], playing: &[&str], tabs: &[(&str, &'static str)]) -> Snapshot {
        let mut s = snap(mic_keys, playing, tabs);
        s.long_mic = s.mic_exes.clone();
        s
    }

    fn mic(id: &str) -> MicApp {
        let (name, meeting) = classify(id);
        MicApp { id: id.into(), name, meeting }
    }

    fn snap(mic_keys: &[&str], playing: &[&str], tabs: &[(&str, &'static str)]) -> Snapshot {
        let mic: Vec<MicApp> = mic_keys.iter().map(|k| mic(k)).collect();
        Snapshot {
            mic_exes: mic_keys.iter().map(|k| super::exe_of(k)).collect(),
            mic,
            playing: playing.iter().map(|s| s.to_string()).collect(),
            long_mic: Default::default(),
            tabs: tabs.iter().map(|(e, s)| (e.to_string(), *s)).collect(),
            ..Default::default()
        }
    }

    /// Something playing sound for longer than MEDIA_FOR, with these window titles.
    fn playing_video(exe: &str, titles: &[&str]) -> Snapshot {
        Snapshot {
            sounding: [exe.to_string()].into(),
            playing: [exe.to_string()].into(),
            long_playing: [exe.to_string()].into(),
            titles: titles.iter().map(|t| (exe.to_string(), t.to_string())).collect(),
            ..Default::default()
        }
    }

    fn names(c: &[super::Candidate]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }

    const CHROME: &str = r"C:#Program Files#Google#Chrome#Application#chrome.exe";

    /// The user's rule: notes start by themselves only for Google Meet, Teams and Zoom.
    #[test]
    fn only_meet_teams_and_zoom_start_notes() {
        // Zoom and Teams apps: microphone, or (muted) the call's sound.
        assert_eq!(names(&auto_calls(&snap(&[r"C:#Zoom#bin#Zoom.exe"], &[], &[]))), vec!["Zoom"]);
        assert_eq!(names(&auto_calls(&snap(&[], &["zoom.exe"], &[]))), vec!["Zoom"]);
        assert_eq!(names(&auto_calls(&snap(&["MSTeams_8wekyb3d8bbwe"], &[], &[]))), vec!["Microsoft Teams"]);
        assert_eq!(names(&auto_calls(&snap(&[], &["ms-teams.exe"], &[]))), vec!["Microsoft Teams"]);
        // In a browser: the meeting tab and the microphone.
        for site in ["Google Meet", "Microsoft Teams", "Zoom"] {
            assert_eq!(names(&auto_calls(&snap(&[CHROME], &["chrome.exe"], &[("chrome.exe", site)]))), vec![site]);
        }
        // Other call apps and sites are started by hand.
        for app in [r"C:#Slack#slack.exe", r"C:#Discord#Discord.exe", "5319275A.WhatsAppDesktop_cv1g1gvanyjgm", r"C:#Webex#webex.exe"] {
            assert!(auto_calls(&snap(&[app], &[], &[])).is_empty(), "{app}");
        }
        assert!(auto_calls(&snap(&[], &["webex.exe"], &[])).is_empty());
        assert!(auto_calls(&snap(&[CHROME], &["chrome.exe"], &[("chrome.exe", "Webex")])).is_empty());
        assert!(auto_calls(&snap_long(&[CHROME], &["chrome.exe"], &[])).is_empty(), "a call on any other website");
    }

    #[test]
    fn videos_never_start_notes() {
        for (exe, title) in [
            ("chrome.exe", "Lecture 4: Neural Networks - YouTube - Google Chrome"),
            ("msedge.exe", "Intro to Rust - Profile 1 - Microsoft\u{200b} Edge"),
            ("vlc.exe", "week3-lecture.mp4 - VLC media player"),
            ("video.ui.exe", "Movies & TV"),
        ] {
            let s = playing_video(exe, &[title]);
            assert!(auto_calls(&s).is_empty() && certain_calls(&s).is_empty(), "{title}");
        }
        // YouTube playing while a Teams chat or a Meet page is open in another window: no microphone, not a call,
        // and notes started by hand for the video do not turn into "Microsoft Teams" notes.
        for site in ["Google Meet", "Microsoft Teams", "Zoom"] {
            let s = snap(&[], &["chrome.exe"], &[("chrome.exe", site)]);
            assert!(auto_calls(&s).is_empty() && certain_calls(&s).is_empty(), "{site}");
        }
        // Videos and searches about the meeting apps.
        for title in [
            "How to use Google Meet - YouTube - Google Chrome",
            "Meet - the team - YouTube - Google Chrome",
            "Microsoft Teams tutorial - YouTube and 2 more pages - Personal - Microsoft Edge",
            "zoom meeting - Google Search - Google Chrome",
            "google meet - Search - Microsoft Edge",
        ] {
            assert_eq!(meeting_site(title), None, "{title}");
        }
    }

    #[test]
    fn a_call_already_being_recorded_goes_on_while_muted() {
        // Muted and Chrome let go of the microphone: not enough to start notes, but the recording is not cut off.
        let s = snap(&[], &["chrome.exe"], &[("chrome.exe", "Google Meet")]);
        assert!(auto_calls(&s).is_empty());
        assert!(still_in_call("Google Meet", Some("chrome.exe"), &s));
    }

    #[test]
    fn notes_started_for_a_video_are_named_after_it() {
        let name = |exe: &str, title: &str| videos(&playing_video(exe, &[title])).first().map(|v| (v.name.clone(), v.title.clone().unwrap_or_default()));
        let is = |n: &str, t: &str| Some((n.to_string(), t.to_string()));
        assert_eq!(name("chrome.exe", "(2) Lecture 4: Neural Networks - YouTube - Google Chrome"), is("YouTube", "Lecture 4: Neural Networks"));
        assert_eq!(name("msedge.exe", "Intro to Rust - Profile 1 - Microsoft\u{200b} Edge"), is("Microsoft Edge", "Intro to Rust"));
        assert_eq!(name("vlc.exe", "week3-lecture.mp4 - VLC media player"), is("VLC", "week3-lecture.mp4"));
        assert_eq!(name("chrome.exe", "Kesariya - YouTube Music - Google Chrome"), None, "music");
        assert_eq!(name("game.exe", "Some game"), None);
    }

    /// Prints what the detector sees on this PC right now (read-only): cargo test live_snapshot -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_snapshot() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let procs = super::processes();
        let mic = super::active_mic_apps();
        let sounding: std::collections::HashSet<String> =
            super::playing_pids().into_iter().filter_map(|p| super::app_exe(p, &procs)).collect();
        let titles = super::window_titles(&procs);
        let s = Snapshot {
            mic_exes: mic.iter().map(|a| super::exe_of(&a.id)).collect(),
            mic,
            playing: sounding.clone(),
            long_playing: sounding.clone(),
            tabs: super::meeting_tabs(&titles),
            sounding,
            titles,
            ..Default::default()
        };
        println!("mic: {:?}", s.mic_exes);
        println!("sound: {:?}", s.sounding);
        println!("meeting tabs: {:?}", s.tabs);
        println!("videos playing: {}", videos(&s).len());
        println!("would start notes for: {:?}", names(&auto_calls(&s)));
    }

    #[test]
    fn video_notes_go_on_while_it_plays_and_through_short_pauses() {
        let s = playing_video("chrome.exe", &["Lecture - YouTube - Google Chrome"]);
        assert!(still_playing(Some("chrome.exe"), &s));
        assert!(!still_playing(Some("chrome.exe"), &Snapshot::default()), "paused or closed");
        assert!(MEDIA_STOP_AFTER >= Duration::from_secs(60), "a short pause keeps the same notes");
    }

    #[test]
    fn cleans_window_titles() {
        assert_eq!(clean_title("(12) How CPUs work - YouTube - Google Chrome"), "How CPUs work");
        assert_eq!(clean_title("Lecture 2 - YouTube and 3 more pages - Personal - Microsoft\u{200b} Edge"), "Lecture 2");
        assert_eq!(clean_title("Notes and 2 more pages - Work - Microsoft Edge"), "Notes");
        assert_eq!(clean_title("Week 1 | Coursera — Mozilla Firefox"), "Week 1");
    }

    #[test]
    fn recognises_meeting_sites_in_browser_titles() {
        assert_eq!(meeting_site("Meet – abc-defg-hij - Google Chrome"), Some("Google Meet"));
        assert_eq!(meeting_site("Meet - abc-defg-hij and 2 more pages - Personal - Microsoft Edge"), Some("Google Meet"));
        assert_eq!(meeting_site("Zoom Meeting - Google Chrome"), Some("Zoom"));
        assert_eq!(meeting_site("Meeting with Priya | Microsoft Teams - Microsoft Edge"), Some("Microsoft Teams"));
        assert_eq!(meeting_site("KISI AUR KAY SATH | NEW SONG - YouTube - Google Chrome"), None);
        assert_eq!(meeting_site("How to meet deadlines - Google Search"), None);
        assert_eq!(meeting_site("Zoho Meeting - Weekly sync - Google Chrome"), Some("Zoho Meeting"));
    }

    #[test]
    fn detects_calls_by_microphone_sound_or_meeting_tab() {
        // Zoom holds the mic.
        let s = snap(&[r"C:#Users#me#AppData#Roaming#Zoom#bin#Zoom.exe"], &[], &[]);
        assert_eq!(meetings(&s).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Zoom"]);
        // Muted in Zoom: no mic, but Zoom keeps playing the call's sound.
        let s = snap(&[], &["zoom.exe"], &[]);
        assert_eq!(meetings(&s)[0].name, "Zoom");
        // Google Meet in Chrome: meeting tab + Chrome holds the mic (or plays sound).
        let s = snap(&[r"C:#Program Files#Google#Chrome#Application#chrome.exe"], &[], &[("chrome.exe", "Google Meet")]);
        assert_eq!(meetings(&s)[0].name, "Google Meet");
        assert_eq!(meetings(&s)[0].browser.as_deref(), Some("chrome.exe"));
        let s = snap(&[], &["msedge.exe"], &[("msedge.exe", "Microsoft Teams")]);
        assert_eq!(meetings(&s)[0].name, "Microsoft Teams");
    }

    #[test]
    fn music_videos_and_voice_search_are_not_calls() {
        // YouTube playing in Chrome, no meeting tab.
        assert!(meetings(&snap(&[], &["chrome.exe"], &[])).is_empty());
        // Chrome using the mic for voice search, no meeting tab.
        assert!(meetings(&snap(&[r"C:#Program Files#Google#Chrome#Application#chrome.exe"], &[], &[])).is_empty());
        // A Meet tab left open but silent and without the mic.
        assert!(meetings(&snap(&[], &[], &[("chrome.exe", "Google Meet")])).is_empty());
        // Spotify playing music.
        assert!(meetings(&snap(&[], &["spotify.exe"], &[])).is_empty());
    }

    #[test]
    fn a_browser_call_continues_when_another_tab_is_in_front() {
        let chrome = r"C:#Program Files#Google#Chrome#Application#chrome.exe";
        // Meet tab no longer in the title, but Chrome still holds the mic: the call goes on.
        assert!(still_in_call("Google Meet", Some("chrome.exe"), &snap(&[chrome], &["chrome.exe"], &[])));
        // Mic released and the tab is gone: the call is over (YouTube still playing doesn't keep it alive).
        assert!(!still_in_call("Google Meet", Some("chrome.exe"), &snap(&[], &["chrome.exe"], &[])));
    }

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
