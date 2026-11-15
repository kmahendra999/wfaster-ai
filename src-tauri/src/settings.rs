//! User settings, stored as one JSON value in the local database.
use serde::{Deserialize, Serialize};

pub const WHISPER_FAST: &str = "ggml-small-q5_1.bin";
pub const WHISPER_ACCURATE: &str = "ggml-large-v3-turbo-q5_0.bin";
pub const LLM_DEFAULT: &str = "Qwen3-4B-Instruct-2507-Q4_K_M.gguf";
/// Fast model for dictation cleanup: ~0.4-2 s per sentence on a 16-core CPU, handles self-corrections and Hinglish.
pub const DICTATION_LLM_DEFAULT: &str = "Qwen3-1.7B-Q4_K_M.gguf";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Watch for apps that start using the microphone (Zoom, Teams, Meet in a browser, ...).
    pub auto_detect: bool,
    /// Start taking notes without asking when a meeting is detected.
    pub auto_start: bool,
    /// Stop and write notes when the meeting app releases the microphone.
    pub auto_stop: bool,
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
    /// Keep wfaster's windows out of screenshots and screen sharing.
    pub hide_from_capture: bool,
    /// Global shortcut that starts/stops notes: "win+alt+m" | "ctrl+alt+m" | "ctrl+shift+m" | "off".
    pub notes_hotkey: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_detect: true,
            auto_start: false,
            auto_stop: true,
            capture_system_audio: true,
            live_model: WHISPER_FAST.into(),
            refine_model: WHISPER_ACCURATE.into(),
            auto_refine: false,
            llm_model: LLM_DEFAULT.into(),
            language: "auto".into(),
            notes_language: "English".into(),
            keep_audio: true,
            auto_check_updates: false,
            launch_at_login: false,
            dictation_enabled: true,
            dictation_hotkey: "ctrl+win".into(),
            dictation_hotkey_label: String::new(),
            dictation_cleanup: true,
            dictation_model: DICTATION_LLM_DEFAULT.into(),
            max_recording_minutes: 180,
            show_live_transcript: true,
            hide_from_capture: false,
            notes_hotkey: "win+alt+m".into(),
        }
    }
}
