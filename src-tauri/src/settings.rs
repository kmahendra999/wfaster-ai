//! User settings, stored as one JSON value in the local database.
use serde::{Deserialize, Serialize};

pub const WHISPER_FAST: &str = "ggml-small-q5_1.bin";
pub const WHISPER_ACCURATE: &str = "ggml-large-v3-turbo-q5_0.bin";
pub const LLM_DEFAULT: &str = "Qwen3-4B-Instruct-2507-Q4_K_M.gguf";
/// Dictation cleanup uses the same 4B model as the notes: measured on real dictations it fixed grammar without
/// answering, translating or inventing text (~1 s per sentence on a 16-core CPU). The 1.7B model it replaced
/// wrote a poem when asked to, translated "translate this" and copied example sentences into dictations.
pub const DICTATION_LLM_DEFAULT: &str = LLM_DEFAULT;
const OLD_DICTATION_LLM_DEFAULT: &str = "Qwen3-1.7B-Q4_K_M.gguf";

/// Version of the stored settings; `migrate` brings older ones up to date.
pub const SETTINGS_VERSION: u32 = 3;

/// Upgrades settings saved by an older version (`stored` is the version they were saved with: 1 when the field
/// is missing). Returns true if anything changed and the settings should be saved again.
pub fn migrate(s: &mut Settings, stored: u32) -> bool {
    if stored >= SETTINGS_VERSION {
        return false;
    }
    if stored < 2 && s.dictation_model == OLD_DICTATION_LLM_DEFAULT {
        s.dictation_model = DICTATION_LLM_DEFAULT.into();
    }
    if stored < 3 {
        // 0.1.2: wfaster runs in the background from sign-in and takes notes for every call without asking
        // (the card says it is recording, with a Stop button). Older installs never chose otherwise.
        s.auto_start = true;
        s.launch_at_login = true;
    }
    s.settings_version = SETTINGS_VERSION;
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Watch for Google Meet, Microsoft Teams and Zoom calls. Everything else (other call apps, videos, lectures) is
    /// started by hand.
    pub auto_detect: bool,
    /// Start taking notes without asking when a meeting is detected.
    pub auto_start: bool,
    /// Stop and write notes when the meeting app releases the microphone.
    pub auto_stop: bool,
    /// When a meeting ends, the local AI writes the summary, key points and homework by itself. Off: only the
    /// transcript is finished, and the summary is written when the user asks for it (Write summary).
    pub auto_summary: bool,
    /// Also record what the computer plays (the other participants).
    pub capture_system_audio: bool,
    /// Whisper model for the live transcript.
    pub live_model: String,
    /// Whisper model for "Improve transcript" after the meeting.
    pub refine_model: String,
    /// Run "Improve transcript" automatically after every meeting.
    pub auto_refine: bool,
    /// Local LLM used for summary, key points and homework.
    pub llm_model: String,
    /// "auto" or a Whisper language code such as "en" or "hi".
    pub language: String,
    /// Language the notes are written in (meetings may mix Hindi and English).
    pub notes_language: String,
    /// Keep the WAV recordings (needed for "Improve transcript").
    pub keep_audio: bool,
    /// Check for app updates on startup. Off by default: the app stays offline unless the user asks.
    pub auto_check_updates: bool,
    /// Launch at Windows sign-in so meetings are detected all day.
    pub launch_at_login: bool,
    /// Hold-to-talk dictation into any app.
    pub dictation_enabled: bool,
    /// Preset ("caps-lock" | "ctrl+win" | "left-ctrl" | "right-ctrl" | "right-alt" | "f9") or keys recorded in
    /// Settings as virtual-key codes, e.g. "keys:20" (Caps Lock) or "keys:162,32" (Left Ctrl + Space).
    pub dictation_hotkey: String,
    /// Display name of the dictation key, filled in when settings are read (not stored).
    #[serde(skip_deserializing)]
    pub dictation_hotkey_label: String,
    /// Fix grammar, punctuation and filler words with the small local model before typing.
    pub dictation_cleanup: bool,
    /// Small LLM used for dictation cleanup.
    pub dictation_model: String,
    /// Notes stop automatically at this length (with a warning 5 minutes before). 0 = no limit.
    pub max_recording_minutes: u32,
    /// Show the transcript while the meeting is being recorded.
    pub show_live_transcript: bool,
    /// While notes are taken, a caption bar on top of the screen shows what is said, line by line.
    pub live_captions: bool,
    /// Keep wfaster's windows out of screenshots and screen sharing.
    pub hide_from_capture: bool,
    /// Global shortcut that starts/stops notes: "win+alt+m" | "ctrl+alt+m" | "ctrl+shift+m" | "off".
    pub notes_hotkey: String,
    /// Languages the user speaks (Whisper codes). With "Detect automatically", a transcript in any other script
    /// is a misdetection or noise: it is transcribed again in the first of these, or dropped.
    pub my_languages: Vec<String>,
    /// Names and words spelled the user's way (dictation and meeting transcripts).
    pub dictionary: Vec<crate::vocab::Word>,
    /// Spoken phrases that type a saved text.
    pub snippets: Vec<crate::vocab::Snippet>,
    /// Alt + Shift + Z types the last dictation again.
    pub paste_last_shortcut: bool,
    /// Mute the computer's sound while dictating (not while notes are being taken).
    pub mute_while_dictating: bool,
    /// Email actions: the period read ("24h", "yesterday", "2d", "3d", "7d", "14d", "28d").
    pub mail_period: String,
    /// See `migrate`.
    pub settings_version: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_detect: true,
            auto_start: true,
            auto_stop: true,
            auto_summary: true,
            capture_system_audio: true,
            live_model: WHISPER_FAST.into(),
            refine_model: WHISPER_ACCURATE.into(),
            auto_refine: false,
            llm_model: LLM_DEFAULT.into(),
            language: "auto".into(),
            notes_language: "English".into(),
            keep_audio: true,
            auto_check_updates: false,
            launch_at_login: true,
            dictation_enabled: true,
            dictation_hotkey: "ctrl+win".into(),
            dictation_hotkey_label: String::new(),
            dictation_cleanup: true,
            dictation_model: DICTATION_LLM_DEFAULT.into(),
            max_recording_minutes: 180,
            show_live_transcript: true,
            live_captions: true,
            hide_from_capture: false,
            notes_hotkey: "win+alt+m".into(),
            my_languages: vec!["en".into(), "hi".into()],
            dictionary: Vec::new(),
            snippets: Vec::new(),
            paste_last_shortcut: true,
            mute_while_dictating: false,
            mail_period: crate::mail::period::DEFAULT.into(),
            settings_version: SETTINGS_VERSION,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.1.6 stored "autoVideos" (notes for any video); it is gone, and settings that still have it must load.
    #[test]
    fn settings_saved_with_automatic_video_notes_still_load() {
        let s: Settings = serde_json::from_str(r#"{"autoVideos":true,"autoStop":false,"settingsVersion":3}"#).unwrap();
        assert!(s.auto_detect && !s.auto_stop);
        assert!(!serde_json::to_string(&s).unwrap().contains("autoVideos"));
    }

    #[test]
    fn old_settings_move_dictation_to_the_4b_model_once() {
        // Saved by 0.1.0: no settingsVersion, dictation on the 1.7B model.
        let mut s: Settings = serde_json::from_str(r#"{"dictationModel":"Qwen3-1.7B-Q4_K_M.gguf"}"#).unwrap();
        assert!(migrate(&mut s, 1));
        assert_eq!(s.dictation_model, LLM_DEFAULT);
        assert!(s.auto_start && s.launch_at_login, "background note-taking turned on by the 0.1.2 upgrade");
        assert_eq!(s.settings_version, SETTINGS_VERSION);
        // Chosen again after the upgrade: left alone.
        s.dictation_model = OLD_DICTATION_LLM_DEFAULT.into();
        s.auto_start = false;
        let current = s.settings_version;
        assert!(!migrate(&mut s, current));
        assert_eq!(s.dictation_model, OLD_DICTATION_LLM_DEFAULT);
        assert!(!s.auto_start, "a choice made after the upgrade is kept");
    }
}
