import { invoke as rawInvoke, type InvokeArgs } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/**
 * Tauri creates the windows before the backend's setup has finished, so the very first calls can fail with
 * "state not managed". Retry those for a few seconds instead of showing an empty app.
 */
async function invoke<T>(cmd: string, args?: InvokeArgs): Promise<T> {
  for (let attempt = 0; ; attempt++) {
    try {
      return await rawInvoke<T>(cmd, args);
    } catch (e) {
      if (attempt < 40 && String(e).includes("not managed")) {
        await new Promise((r) => setTimeout(r, 150));
        continue;
      }
      throw e;
    }
  }
}

export type MeetingStatus = "recording" | "transcribing" | "summarizing" | "refining" | "done" | "stopped" | "error";

export interface Homework {
  task: string;
  owner: string;
  due: string;
  done?: boolean;
}

export interface Notes {
  title: string;
  summary: string;
  keyPoints: string[];
  decisions: string[];
  homework: Homework[];
  questions: string[];
  transcriptPass?: string;
  generatedAt?: number;
}

export interface Meeting {
  id: number;
  title: string;
  app: string | null;
  startedAt: number;
  endedAt: number | null;
  status: MeetingStatus;
  notes: Notes | null;
  error: string | null;
  hasRefined: boolean;
  /** "My thoughts": private notepad for this meeting. */
  userNotes: string;
}

export interface Segment {
  id: number;
  meetingId: number;
  speaker: "me" | "others";
  pass: "live" | "refined";
  startMs: number;
  endMs: number;
  text: string;
}

export interface MeetingDetail {
  meeting: Meeting;
  segments: Segment[];
  hasAudio: boolean;
}

export interface MicApp {
  id: string;
  name: string;
  meeting: boolean;
}

export interface Status {
  /** `mic`: your microphone is recorded too (not for notes on a video). */
  recording: { meetingId: number; startedAt: number; app: string | null; mic?: boolean } | null;
  micApps: MicApp[];
  backlog: number;
  warnings: string[];
  hotkeyWarning: string | null;
  version: string;
}

export interface Settings {
  autoDetect: boolean;
  autoStart: boolean;
  autoStop: boolean;
  /** Write the summary by itself when a meeting ends (off: only when the user clicks Write summary). */
  autoSummary: boolean;
  captureSystemAudio: boolean;
  liveModel: string;
  refineModel: string;
  autoRefine: boolean;
  llmModel: string;
  language: string;
  notesLanguage: string;
  keepAudio: boolean;
  autoCheckUpdates: boolean;
  launchAtLogin: boolean;
  dictationEnabled: boolean;
  dictationHotkey: string;
  /** Display name of the dictation key, e.g. "Caps Lock" (filled in by the backend). */
  dictationHotkeyLabel: string;
  dictationCleanup: boolean;
  dictationModel: string;
  maxRecordingMinutes: number;
  showLiveTranscript: boolean;
  /** A caption bar on top of the screen shows what is said while notes are taken. */
  liveCaptions: boolean;
  hideFromCapture: boolean;
  notesHotkey: string;
  /** Languages the user speaks (Whisper codes); other scripts are treated as a misdetection or noise. */
  myLanguages: string[];
  dictionary: DictWord[];
  snippets: Snippet[];
  /** Alt + Shift + Z types the last dictation again. */
  pasteLastShortcut: boolean;
  muteWhileDictating: boolean;
  /** Email actions: the period read ("24h", "yesterday", "2d", "3d", "7d", "14d", "28d"). */
  mailPeriod: string;
}

// ---------------------------------------------------------------- email actions

export type MailProvider = "google" | "microsoft";

export interface MailAccount {
  id: number;
  provider: MailProvider;
  email: string;
  name: string;
  addedAt: number;
  /** Google or Microsoft ended wfaster's access: connect again. */
  needsSignIn: boolean;
}

export interface MailAction {
  task: string;
  due: string;
  done?: boolean;
}

export interface MailItem {
  accountId: number;
  msgId: string;
  receivedAt: number;
  fromName: string;
  fromEmail: string;
  subject: string;
  link: string;
  unread: boolean;
  analysis: { kind: "action" | "info" | "skip"; summary: string; actions: MailAction[]; by?: "ai" | "rule" };
}

export interface MailProgress {
  running: boolean;
  stage: "" | "fetch" | "sort" | "done";
  account: string;
  done: number;
  total: number;
  period: string;
  problems: string[];
  capped: boolean;
  error: string | null;
  finishedAt: number | null;
}

export const MAIL_PERIODS: [string, string][] = [
  ["24h", "Last 24 hours"],
  ["yesterday", "Yesterday"],
  ["2d", "Last 2 days"],
  ["3d", "Last 3 days"],
  ["7d", "Last 7 days"],
  ["14d", "Last 14 days"],
  ["28d", "Last 28 days"],
];

/** A name or word spelled the user's way; `heard` = what speech-to-text writes instead (comma-separated). */
export interface DictWord {
  word: string;
  heard: string;
}

/** Saying `trigger` types `text`. */
export interface Snippet {
  trigger: string;
  text: string;
}

/** Languages for "My languages" (Whisper codes). */
export const LANGUAGES: [string, string][] = [
  ["en", "English"],
  ["hi", "Hindi"],
  ["mr", "Marathi"],
  ["bn", "Bengali"],
  ["gu", "Gujarati"],
  ["pa", "Punjabi"],
  ["ta", "Tamil"],
  ["te", "Telugu"],
  ["kn", "Kannada"],
  ["ml", "Malayalam"],
  ["ur", "Urdu"],
  ["es", "Spanish"],
  ["fr", "French"],
  ["de", "German"],
  ["ar", "Arabic"],
  ["zh", "Chinese"],
  ["ja", "Japanese"],
];

export const NOTES_HOTKEYS: [string, string][] = [
  ["win+alt+m", "Win + Alt + M"],
  ["ctrl+alt+m", "Ctrl + Alt + M"],
  ["ctrl+shift+m", "Ctrl + Shift + M"],
  ["off", "Off"],
];

export const MAX_LENGTHS: [number, string][] = [
  [60, "1 hour"],
  [120, "2 hours"],
  [180, "3 hours"],
  [240, "4 hours"],
  [0, "No limit"],
];

export interface Dictation {
  id: number;
  createdAt: number;
  raw: string;
  text: string;
  audioMs: number;
  tookMs: number;
}

/** Dictation key presets. Any other key can be recorded in Settings ("keys:<virtual-key codes>"). */
export const HOTKEYS: [string, string][] = [
  ["caps-lock", "Caps Lock"],
  ["ctrl+win", "Ctrl + Win"],
  ["left-ctrl", "Left Ctrl"],
  ["right-ctrl", "Right Ctrl"],
  ["right-alt", "Right Alt"],
  ["f9", "F9"],
];

const NAMED_KEYS: Record<string, number> = {
  CapsLock: 0x14, ControlLeft: 0xa2, ControlRight: 0xa3, AltLeft: 0xa4, AltRight: 0xa5, ShiftLeft: 0xa0,
  ShiftRight: 0xa1, MetaLeft: 0x5b, MetaRight: 0x5c, OSLeft: 0x5b, OSRight: 0x5c, ContextMenu: 0x5d,
  Space: 0x20, Enter: 0x0d, Tab: 0x09, Backspace: 0x08, Escape: 0x1b, Insert: 0x2d, Delete: 0x2e, Home: 0x24,
  End: 0x23, PageUp: 0x21, PageDown: 0x22, ArrowLeft: 0x25, ArrowUp: 0x26, ArrowRight: 0x27, ArrowDown: 0x28,
  ScrollLock: 0x91, Pause: 0x13, NumLock: 0x90, PrintScreen: 0x2c, AudioVolumeMute: 0xad, AudioVolumeDown: 0xae,
  AudioVolumeUp: 0xaf, MediaTrackNext: 0xb0, MediaTrackPrevious: 0xb1, MediaStop: 0xb2, MediaPlayPause: 0xb3,
  Backquote: 0xc0, Minus: 0xbd, Equal: 0xbb, BracketLeft: 0xdb, BracketRight: 0xdd, Backslash: 0xdc,
  Semicolon: 0xba, Quote: 0xde, Comma: 0xbc, Period: 0xbe, Slash: 0xbf, IntlBackslash: 0xe2,
};

/** Browser KeyboardEvent.code -> Windows virtual-key code (what the keyboard hook matches on). */
export function codeToVk(code: string): number | null {
  if (code in NAMED_KEYS) return NAMED_KEYS[code];
  let m = /^F(\d{1,2})$/.exec(code);
  if (m && +m[1] >= 1 && +m[1] <= 24) return 0x6f + +m[1];
  if ((m = /^Key([A-Z])$/.exec(code))) return m[1].charCodeAt(0);
  if ((m = /^Digit(\d)$/.exec(code))) return 0x30 + +m[1];
  if ((m = /^Numpad(\d)$/.exec(code))) return 0x60 + +m[1];
  return null;
}

export const hotkeyLabel = (s: Pick<Settings, "dictationHotkey" | "dictationHotkeyLabel">) =>
  s.dictationHotkeyLabel || HOTKEYS.find(([v]) => v === s.dictationHotkey)?.[1] || s.dictationHotkey;

/** Live activity of one side of the call (sent ~5 times a second while notes are taken). */
export interface TrackActivity {
  /** Loudness 0..1. */
  level: number;
  /** Someone is talking on this side right now. */
  speaking: boolean;
  /** Words heard on this side are still being transcribed. */
  pending: boolean;
}

export interface Activity {
  meetingId: number;
  me: TrackActivity;
  others: TrackActivity;
}

/** "Others are speaking…", "Transcribing…", or null when all is quiet. */
export function activityText(a: Activity | null): string | null {
  if (!a) return null;
  const talking = [a.me.speaking && "You", a.others.speaking && "Others"].filter(Boolean) as string[];
  if (talking.length === 2) return "You and Others are speaking…";
  if (talking.length === 1) return talking[0] === "You" ? "You are speaking…" : "Others are speaking…";
  if (a.me.pending || a.others.pending) return "Transcribing…";
  return null;
}

export interface ModelsInfo {
  folder: string;
  files: { name: string; size: number }[];
  required: { name: string; purpose: string; present: boolean }[];
  /** Missing models that "Download models" can fetch, and their total size. */
  downloadable: string[];
  downloadBytes: number;
}

export type PromptPayload =
  | { kind: "detected"; app: string }
  | { kind: "started"; app: string; meetingId: number }
  | { kind: "ready"; meetingId: number; title: string }
  | { kind: "transcript"; meetingId: number; title: string }
  | { kind: "warning"; meetingId: number; message: string }
  | { kind: "error"; message: string };

export const api = {
  status: () => invoke<Status>("get_status"),
  start: (appName?: string) => invoke<number>("start_notes", { appName: appName ?? null }),
  /** Notes for a video or lecture: computer sound only, titled after the video that is playing. */
  startVideo: () => invoke<number>("start_video"),
  stop: () => invoke<void>("stop_notes"),
  meetings: () => invoke<Meeting[]>("list_meetings"),
  meeting: (id: number, pass?: "live" | "refined") => invoke<MeetingDetail>("get_meeting", { id, pass: pass ?? null }),
  deleteMeeting: (id: number) => invoke<void>("delete_meeting", { id }),
  rename: (id: number, title: string) => invoke<void>("rename_meeting", { id, title }),
  regenerateNotes: (id: number) => invoke<void>("regenerate_notes", { id }),
  improveTranscript: (id: number) => invoke<void>("improve_transcript", { id }),
  setHomeworkDone: (id: number, index: number, done: boolean) => invoke<void>("set_homework_done", { id, index, done }),
  exportMarkdown: (id: number, transcript = true) => invoke<string>("export_markdown", { id, transcript }),
  resume: (id: number) => invoke<number>("resume_notes", { id }),
  setUserNotes: (id: number, text: string) => invoke<void>("set_user_notes", { id, text }),
  search: (query: string) => invoke<number[]>("search_meetings", { query }),
  editSegment: (id: number, text: string) => invoke<void>("edit_segment", { id, text }),
  /** Checks keys recorded in Settings (Windows virtual-key codes) and returns the dictation key setting. */
  dictationKeyFromKeys: (keys: number[]) => invoke<{ value: string; label: string }>("dictation_key_from_keys", { keys }),
  deleteSegment: (id: number) => invoke<void>("delete_segment", { id }),
  settings: () => invoke<Settings>("get_settings"),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  models: () => invoke<ModelsInfo>("models_info"),
  openModelsFolder: () => invoke<void>("open_models_folder"),
  /** Downloads the missing models (resolves when done); progress arrives as "models-download" events. */
  downloadModels: () => invoke<void>("download_models"),
  prompt: () => invoke<PromptPayload | null>("get_prompt"),
  hidePrompt: () => invoke<void>("hide_prompt"),
  openMeeting: (id: number) => invoke<void>("open_meeting", { id }),
  dictations: () => invoke<Dictation[]>("list_dictations"),
  captions: () => invoke<{ collapsed: boolean; shown: boolean }>("get_captions"),
  setCaptionsCollapsed: (collapsed: boolean) => invoke<void>("set_captions_collapsed", { collapsed }),
  deleteDictation: (id: number) => invoke<void>("delete_dictation", { id }),
  /** Which providers this copy of wfaster can sign in to. */
  mailSetup: () => invoke<Record<MailProvider, boolean>>("mail_setup"),
  mailAccounts: () => invoke<MailAccount[]>("mail_accounts"),
  /** Opens Google's or Microsoft's sign-in in the default browser; resolves when access was allowed. */
  mailConnect: (provider: MailProvider) => invoke<MailAccount>("mail_connect", { provider }),
  mailCancelSignIn: () => invoke<void>("mail_cancel_sign_in"),
  mailDisconnect: (id: number) => invoke<void>("mail_disconnect", { id }),
  /** Starts reading the inbox; progress arrives as "mail-progress" events. */
  mailRead: (period: string) => invoke<void>("mail_read", { period }),
  mailStop: () => invoke<void>("mail_stop"),
  mailProgress: () => invoke<MailProgress>("mail_progress"),
  mailItems: (period: string) => invoke<MailItem[]>("mail_items", { period }),
  mailActionDone: (accountId: number, msgId: string, index: number, done: boolean) =>
    invoke<void>("mail_action_done", { accountId, msgId, index, done }),
  mailOpen: (link: string) => invoke<void>("mail_open", { link }),
};

export function on<T>(event: string, cb: (payload: T) => void): () => void {
  let unlisten: UnlistenFn | undefined;
  let cancelled = false;
  listen<T>(event, (e) => cb(e.payload)).then((u) => {
    if (cancelled) u();
    else unlisten = u;
  });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}

export function fmtClock(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(sec).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

export function fmtDuration(ms: number): string {
  const min = Math.round(ms / 60000);
  if (min < 1) return "< 1 min";
  if (min < 60) return `${min} min`;
  return `${Math.floor(min / 60)} h ${min % 60} min`;
}

export function dayLabel(ts: number): string {
  const d = new Date(ts);
  const today = new Date();
  const y = new Date();
  y.setDate(today.getDate() - 1);
  if (d.toDateString() === today.toDateString()) return "Today";
  if (d.toDateString() === y.toDateString()) return "Yesterday";
  return d.toLocaleDateString(undefined, {
    weekday: "short",
    day: "numeric",
    month: "short",
    year: d.getFullYear() === today.getFullYear() ? undefined : "numeric",
  });
}

export function timeLabel(ts: number): string {
  return new Date(ts).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
}

export const STATUS_TEXT: Record<MeetingStatus, string> = {
  recording: "Recording",
  transcribing: "Finishing transcript",
  summarizing: "Writing notes",
  refining: "Improving transcript",
  done: "Notes ready",
  stopped: "Stopped",
  error: "Error",
};
