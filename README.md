# wfaster

Offline meeting notes and dictation for Windows. Everything runs on the PC: no account, no word limits, and no audio,
transcript or note ever leaves the machine.

- **Meeting notetaker**: starts by itself only for Google Meet, Microsoft Teams and Zoom calls (in a browser only while
  it uses the microphone), records your mic ("You") and the computer audio ("Others") without a bot, shows a live
  transcript, then writes a summary, key points, decisions, homework (action items with owner and due date) and open
  questions. Everything else is started by hand: **Start notes** for any other call, **Video or lecture** for a YouTube
  or offline video (computer sound only; stops 2 minutes after the video goes quiet).
  Each meeting has three tabs like Wispr Flow's: **My thoughts** (a private notepad the AI uses as hints),
  **Transcript** (speaker turns as chat bubbles; search, copy, edit or delete a line) and **Summary** (reading time,
  copy). **Resume** keeps recording into a finished meeting; meetings can be searched by title, notes or transcript.
  Notetaker settings: maximum recording length (3 h, with a 5-minute warning), start/stop shortcut (Win + Alt + M by
  default), live transcript on/off, and hiding wfaster from screen sharing.
- **Dictation**: hold the dictation key, speak, let go; the text is typed into whatever app has the cursor, with
  grammar, punctuation, filler words and self-corrections fixed. Space while holding = hands-free, Esc = cancel.
  The key is chosen in Settings: Caps Lock, Ctrl + Win (default), Left/Right Ctrl, Right Alt, F9, or **Record a key…**
  for any other key or two-key combination. Caps Lock and other non-modifier keys are held back (Caps Lock does not
  toggle); with Ctrl/Alt/Win, pressing another key (e.g. Ctrl + C) works as a normal shortcut and drops the dictation.
  Keys are read with a low-level keyboard hook, which does not receive keys while wfaster's own window has focus, so
  dictate into other apps. `%LOCALAPPDATA%\com.wfaster.app\logs\keyboard.log` records hook start and dictation events
  (never which keys were typed).

Product analysis and roadmap: [docs/analysis-and-plan.md](docs/analysis-and-plan.md),
[docs/wispr-flow-app-features.md](docs/wispr-flow-app-features.md).

## How it works

| Part | What runs | Where |
|---|---|---|
| App | Tauri 2 (Rust) + React | `src-tauri/src`, `src` |
| Speech to text | whisper.cpp `whisper-server` (pinned build) on 127.0.0.1 | `engines.rs` |
| Notes and grammar | llama.cpp `llama-server` (pinned build) on 127.0.0.1 | `engines.rs`, `summarize.rs`, `dictation.rs` |
| Audio | WASAPI mic + loopback via `cpal`, 16 kHz chunks cut at pauses | `audio.rs`, `recorder.rs` |
| Meeting detection | Windows' "apps using the microphone" registry | `detector.rs` |
| Storage | SQLite + WAV files in `%LOCALAPPDATA%\com.wfaster.app` | `db.rs` |

Models (in `%LOCALAPPDATA%\com.wfaster.app\models`, or a `models` folder next to the exe):

| File | Used for |
|---|---|
| `ggml-small-q5_1.bin` (190 MB) | Live transcript and dictation |
| `ggml-large-v3-turbo-q5_0.bin` (574 MB) | "Improve transcript" after a meeting |
| `Qwen3-4B-Instruct-2507-Q4_K_M.gguf` (2.5 GB) | Summary, key points, homework |
| `Qwen3-1.7B-Q4_K_M.gguf` (1.1 GB) | Optional faster dictation cleanup (default is the 4B model since 0.1.1) |

Measured on an i9-12900K without a GPU: live transcription runs ~2.5x faster than real time; dictation cleanup takes
0.4-2 s per sentence; notes for a 1-minute meeting take ~45 s (a 1-hour meeting ~5-8 min, in the background).

The only network access in the app is the updater, and only when the user clicks **Check for updates** (or turns on
the startup check). The engine HTTP calls go to 127.0.0.1.

## Develop

Needs Node 20+, Rust (stable, MSVC) and Visual Studio Build Tools with the C++ workload.

```bash
npm install
npm run setup          # one time, online: engines -> src-tauri/resources/engines, models -> %LOCALAPPDATA%
npm run tauri dev
npm run test:rust      # unit tests (chunker, echo removal, detection, notes formatting, ...)
```

Command-line control for scripts and shortcuts: `wfaster-ai.exe --start-notes` / `--stop-notes`.

## Release (same flow as Kovasis)

Code lives in this private repo. Installers and the update feed go to the public repo
[kmahendra999/wfaster-ai-releases](https://github.com/kmahendra999/wfaster-ai-releases).

```bash
npm run release -- patch "What changed"   # or minor / major / none: bumps, builds, signs, writes release/<ver>/latest.json
npm run release -- publish                # uploads the installer + latest.json to the public repo
```

Builds are signed with the minisign key at `%USERPROFILE%\.tauri\wfaster-ai.key` (never commit it; its public key is in
`src-tauri/tauri.conf.json`). Installed apps only accept updates signed with that key, so keep a backup of it.
