# wfaster-ai — Product analysis & build plan

Reference product analysed: wisprflow.ai (Dictation + Notetaker), November 2026.
Our goal: the same two capabilities as a **Windows desktop app that runs 100% offline with unlimited use**.
We build our own name, branding and UI — we match the *capabilities*, not their look or copy.

---

## 1. What the reference product does

### 1.1 Dictation ("Don't type, just speak")
| Feature | What it does | Notes for us |
|---|---|---|
| Works in every app | Hold a hotkey, speak, release → polished text appears at the cursor in any app (email, Slack, IDE, ChatGPT…). No plugins. | Global hotkey + paste into the focused window. |
| Speak naturally / auto-edit | Removes fillers ("um", "uh"), repeated words ("the the"), applies self-corrections ("Friday… actually Monday", "end of week sorry end of day Thursday"), adds punctuation, splits into paragraphs, formats as email when appropriate. | Speech-to-text **plus** an LLM cleanup pass. This is the core "magic". |
| 4x faster than typing | Marketing: 220 wpm speaking vs 45 wpm typing. | We show a local stats page (words, wpm, time saved). |
| 100+ languages, auto-detect, mid-sentence switching | e.g. Hindi + English + German in one dictation. | Whisper multilingual models cover ~99 languages with auto language ID. |
| Learns your vocabulary | Dictionary of names/jargon, added manually or learned from your corrections. | Feed dictionary into STT prompt + LLM correction. Auto-learning = later phase. |
| Snippets | Speak a shortcut ("my LinkedIn") → expands to saved text (URL, address, bio). | Trigger phrase → replacement, matched after transcription. |
| Styles per app | Formal / Casual / Very casual, chosen per app category (messages, work chat, email, other). | Detect the foreground app, pick a style, pass it to the cleanup prompt. |
| Floating recording pill | Small overlay with a waveform while you speak. | Always-on-top, click-through overlay window. |
| Cross-device sync, privacy certifications | Mac/Win/iOS/Android, SOC 2, HIPAA. | **Not applicable** — offline, single PC, data never leaves the machine. |

### 1.2 Notetaker ("Meeting notes that get the details right")
| Feature | What it does | Notes for us |
|---|---|---|
| No bot | Records audio locally from the computer (your mic + whatever the computer plays), so it works with Zoom, Meet, Teams, Slack huddles, Discord, WhatsApp, browser calls, and in-person meetings. | Windows WASAPI: microphone + **loopback** capture of system audio. |
| Starts automatically | One button to record; detects you're in a call that's not on the calendar and asks to start notes. | Detect apps currently using the microphone + known meeting app windows → toast "Take notes?" |
| Live transcript | Separates "you" from other speakers during the meeting. | Mic channel = Me, loopback channel = Others → free 2-way split. |
| Speaker names | After the meeting, labels full names using calendar attendees, dictionary and context ("thanks, Priya"); rename a speaker once → applies everywhere. | Offline speaker diarization + manual rename. Calendar is online-only → optional/import .ics. |
| Second pass | After the meeting a bigger model re-transcribes to fix mistakes before writing the summary. | Re-run full recording with the larger Whisper model + dictionary. |
| Summary / The details / Ask anything / What did I miss? | Structured summary, action items, Q&A over one or all meetings, recap of the last few minutes mid-call. | Local LLM summary + local search (full-text + embeddings). |
| MCP | Exposes meeting history to Claude/ChatGPT/Gemini via MCP. | A local stdio MCP server reading our SQLite DB. Optional. |
| Voice memos, import from Granola/Otter | — | Voice memos = cheap to add. Import = skip. |
| Consent | Reminds the user to tell participants they're being recorded. | Show a consent reminder when recording starts. |

### 1.3 Plans (what we drop)
Free tier limits words per week and Notetaker meetings; Pro/Growth/Enterprise add unlimited use, team workspaces, SSO, SCIM, billing, admin controls.
**For us:** no accounts, no quotas, no billing, no team/admin features. "Unlimited" is natural because everything runs locally; the only limit is disk space (add a retention setting).

### 1.4 How the installed Wispr Flow app works (observed on this PC, v1.6.1483, Electron)
Learned from its local settings names, database table layout and meeting folder layout (no user content read):
- **Sidebar:** Dictation, Notetaker, Insights, Dictionary, Snippets, Style, Transforms, Scratchpad.
- **Per-meeting folder:** `mic.pcm` (raw mic), `upload.ogg` (encoded audio sent to their cloud), `live.ndjson` (live transcript), `refined.ndjson` (second-pass transcript), `speakers.observations.ndjson`, `audio-devices.json` (output device + detected meeting platform).
- **Live transcript lines:** `{segment, text, speaker{id, source: mic|system, name}, startRecordingMs, endRecordingMs}`. The live provider is a cloud streaming STT (Soniox); a refined pass replaces it after the meeting.
- **Speaker names without a bot:** while recording it reads the meeting app's own window (e.g. Zoom participant list, who is speaking/muted) and logs timed observations, then matches them to the transcript. We can do the same offline with Windows UI Automation (later phase).
- **Meeting record:** user's own typed notes (notepad during the meeting), summary, speaker map, transcript/summary-ready flags, versions created by "Transforms" (re-run notes with a different prompt).
- **Tasks:** a `Todos` table linked to each meeting, so action items become a checklist.
- **Notetaker settings:** auto-detect meetings, auto-start, auto-end, long-meeting check-in, max recording length, live transcript on/off, auto-open summary, open window on record, hide recorder during screen-share, consent chat message.
- **Free plan friction on this PC:** "weekly words limit reached" was shown 7 times, so unlimited use matters.

---

## 2. Offline architecture

```
┌──────────────────────── Desktop app (Tauri 2: Rust core + React UI) ────────────────────────┐
│                                                                                            │
│  Hotkey hook ─► Mic capture (WASAPI 16 kHz mono) ─► VAD ─► STT (whisper.cpp) ─┐             │
│                                                                             ▼             │
│  Foreground-app detector ─► style ──► Cleanup (local LLM via llama.cpp) ◄── dictionary     │
│                                          │                                 + snippets     │
│                                          ▼                                                │
│                         Text inserter (clipboard + Ctrl+V, restore clipboard)              │
│                                                                                            │
│  Meeting detector ─► Mic + loopback capture ─► live STT ─► transcript                      │
│                                 │                                                          │
│                                 └─► audio file ─► 2nd-pass STT ─► diarization ─► LLM notes │
│                                                                                            │
│  SQLite (history, meetings, dictionary, snippets, FTS5 + vector index)                     │
│  Local MCP server (optional) ─────────────────────────────► Claude / ChatGPT desktop        │
└────────────────────────────────────────────────────────────────────────────────────────────┘
          Models stored in %LOCALAPPDATA%\wfaster-ai\models (downloaded once or bundled)
```

### 2.1 Recommended stack
| Concern | Choice | Why |
|---|---|---|
| App shell | **Tauri 2** (Rust) + React/TypeScript | Small installer, low RAM, native Windows APIs from Rust, system tray, overlay windows. |
| Speech-to-text | **whisper.cpp** (via `whisper-rs`) | Fully offline, 99 languages, quantized models, CPU-optimized (AVX2), OpenVINO/Vulkan acceleration possible on Intel. |
| Voice activity detection | Silero VAD (ONNX) | Trims silence, splits audio at pauses for incremental transcription. |
| Text cleanup & meeting notes | **llama.cpp** (`llama-server` sidecar) + small instruct model | Offline LLM; swap models without code changes. |
| Speaker diarization | **sherpa-onnx** speaker diarization (segmentation + speaker embedding models) | Offline, ONNX, no Python needed. |
| Audio | `cpal` (mic), `wasapi` crate (system-audio loopback) | Native Windows capture. |
| Hotkeys & typing | `windows` crate: low-level keyboard hook, `SendInput`, clipboard APIs | Push-to-talk needs key-down/key-up, not just a shortcut. |
| Storage & search | SQLite (`rusqlite`) + FTS5 + `sqlite-vec`; embeddings from a small local model | "Ask anything" across meetings offline. |

Alternative stack: Python + `faster-whisper` + PySide6. Quicker to prototype, and CTranslate2 int8 is fast on CPU, but the installer is much heavier, startup is slower, and global hooks/overlays are clumsier. Recommended only if the team is Python-first.

### 2.2 Models for this PC (i9-12900K, 16 cores, 160 GB RAM, Intel UHD 770, no NVIDIA GPU)
| Task | Default model | Size | Expectation on this CPU |
|---|---|---|---|
| Dictation STT (fast) | Whisper `large-v3-turbo` q5 (or `small` q5 for lowest latency) | ~550 MB (~190 MB) | ~1–3 s for a 10 s utterance; less with incremental transcription. |
| Meeting 2nd pass | Whisper `large-v3` q5 | ~1.1 GB | Slower than real time is fine — runs in the background after the meeting. |
| Dictation cleanup | ~3–4B instruct model, Q4 (e.g. Qwen2.5-3B-Instruct) | ~2 GB | ~1–3 s per dictation. Can be turned off (rule-based cleanup only). |
| Meeting summary / Q&A | ~7–8B instruct model, Q4, 32k context | ~5 GB | Fine in the background; RAM is not a constraint here. |
| Embeddings | small embedding model (e.g. bge-small / nomic-embed) | ~100–300 MB | Fast. |
| Diarization | sherpa-onnx segmentation + speaker-embedding models | ~50 MB | Fast. |

**Honest gap vs. the cloud product:** the reference app returns polished text in about a second using large cloud models. Fully local on a CPU-only machine we should target **≤ 2–3 s** from key release to text for a typical sentence, and cleanup quality from a 3B model will be good but less "smart" on messy self-corrections. Mitigations: transcribe chunks while the user is still speaking (VAD pauses), keep the LLM loaded in memory, use a tight few-shot cleanup prompt, and offer "raw / light / full cleanup" modes. A discrete NVIDIA GPU later would bring latency close to the cloud product.

---

## 3. Key implementation details

**Dictation flow**
1. Low-level keyboard hook: hold-to-talk (default `Ctrl+Win`) and double-tap for hands-free toggle; `Esc` cancels.
2. Start mic capture immediately (keep the device warm to avoid clipping the first word); show the overlay pill with live waveform.
3. VAD splits on pauses → each chunk transcribed in the background while speaking.
4. On release: transcribe the last chunk, join, apply snippets, then LLM cleanup with: style for the current app, dictionary terms, detected language (output in the same language — never translate).
5. Insert: save clipboard → put text → `SendInput` Ctrl+V → restore clipboard after ~150 ms. Fallback: type via `SendInput` Unicode for apps that block paste.
6. Save to history (raw + cleaned, app, duration, word count) for stats and "re-paste last".

**Cleanup prompt rules** (from the site's own examples): remove fillers; drop stutters/repeats; when the speaker corrects themselves ("actually", "sorry", "I mean", "no wait"), keep only the final intent; add punctuation and paragraphs; format greetings/sign-offs as email in email apps; apply the per-app style (formal / casual / very casual = lowercase, light punctuation); spell dictionary terms exactly; never add content or answer questions in the text.

**Notetaker flow**
1. Meeting detection: poll which apps currently hold the microphone (Windows capability-access registry `…\CapabilityAccessManager\ConsentStore\microphone`) + window titles of Zoom/Teams/Meet/Slack/Discord/WhatsApp → toast "Take notes?".
2. Record mic and loopback as two tracks (Opus/FLAC on disk); consent reminder banner.
3. Live: transcribe each track every few seconds with the fast model → "Me" / "Others" live transcript; "What did I miss?" summarises the last N minutes.
4. After stop: 2nd-pass transcription with the large model + dictionary prompt → diarize the "Others" track → guess names from in-transcript mentions; user renames once, applied everywhere.
5. LLM (map-reduce for long meetings): summary, key decisions, action items with owners, follow-up email draft.
6. Index transcript chunks in FTS5 + vectors → "Ask anything" across all meetings with links back to the timestamp.

---

## 4. Build phases

| Phase | Scope | Done when |
|---|---|---|
| **0. Skeleton** | Tauri app, tray icon, settings window, model downloader/manager, SQLite schema. | App installs, downloads a model, runs offline afterwards. |
| **1. Dictation MVP** | Hotkey push-to-talk, mic capture, overlay pill, whisper.cpp, paste into any app, language auto-detect. | Hold key in Notepad/Chrome/Slack → accurate raw text appears. |
| **2. Smart dictation** | LLM cleanup, per-app styles, dictionary, snippets, history, stats, hands-free mode. | The site's "launch is slipping" example comes out clean. |
| **3. Notetaker MVP** | Mic + loopback recording, live Me/Others transcript, meeting list, LLM summary + action items, voice memos. | A Zoom/Teams call produces a transcript + summary with no internet. |
| **4. Notetaker+** | 2nd-pass transcription, speaker diarization + rename, meeting auto-detection, "Ask anything", "What did I miss?". | Questions across past meetings return cited answers. |
| **5. Extras & polish** | Local MCP server, auto-learn dictionary from edits, export (Markdown/DOCX), retention settings, installer with bundled models option, onboarding. | Ready to hand to other users. |

**Out of scope (cloud/team features):** accounts, sync, mobile apps, billing, SSO/SCIM, admin dashboards, Granola/Otter import, calendar sync (could be added later as optional online integration).
