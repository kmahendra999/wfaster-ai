# Wispr Flow desktop app — exact feature inventory

Observed on this PC on 2026-11-15 from the installed Windows app (Wispr Flow v1.6.1483, Electron), screen by screen,
by reading its on-screen labels (Windows UI Automation) and window captures. No settings were changed and no personal
content (dictations, meeting text, contacts) is recorded here.

The **Ours** column says how wfaster covers each feature **offline**:
**MVP** = first release · **Later** = planned after MVP · **Skip** = cloud/team/billing feature that doesn't fit an offline, single-PC app.

---

## 1. App shell

| Element | What it does | Ours |
|---|---|---|
| Sidebar | Dictation, Notetaker, Insights, Dictionary, Snippets, Style, Transforms, Scratchpad | MVP: Notetaker, Dictation, Settings. Later: the rest |
| Sidebar footer | Invite your team, Get a free month, Settings, Help | Settings, Help only |
| "Set up Notetaker" checklist | Progress bar + steps: Try Notetaker, Connect calendar, Import your past meetings, Set up MCP (each skippable) | MVP: simple first-run checklist (check models, try a test meeting) |
| Top bar | Toggle sidebar, Account, Theme (light/dark), Notifications bell, window controls | MVP: sidebar toggle, theme. Skip: account |
| Toasts | Bottom-right tips, e.g. "paste your last transcript with Alt+Shift+Z" | MVP: toasts for "meeting detected", "notes ready" |
| Status overlay window | Transparent always-on-top window holding the Flow Bar and cards such as "Connect your calendar — Not now / Connect calendar" | MVP: meeting-detected prompt card |
| Flow Bar | Small pill at the bottom centre of the screen, always visible (setting), expands while dictating; wand menu for Transforms; optional Scratchpad button | Later (with dictation); MVP shows a recording pill during meetings |
| Onboarding tour | "Want to skip ahead? Show me everything / Skip onboarding" | Later |

## 2. Dictation (home)

| Element | What it does | Ours |
|---|---|---|
| Hold-to-talk | Hold a key (here **Caps Lock**) and speak; text is pasted at the cursor in any app | Later (phase after Notetaker) |
| Paste last transcript | **Alt+Shift+Z** pastes the last dictation again | **Done (0.1.3)**, on/off in Settings |
| Banner | "Make Flow sound like you — set up writing styles per app — Start now" | Later |
| History (Today / Yesterday …) | Each item: time, text, **Play audio**, **Copy transcript**, **Send feedback**, **More options**; dismissed items show "This transcription was dismissed — Recover"; **Search past transcripts** | Done: history, copy, delete; **search (0.1.3)**. Later: play audio |
| Stats card | Total words, wpm, day streak | Done: words, **words per minute (0.1.3)**, minutes, count |
| Weekly limit card | "0 words left — weekly dictation limit, resets Sunday — Upgrade to Pro" (limits apply to dictation only, not Notetaker) | **Skip — unlimited** |
| Voice Profile card | "Voice Profile Unlocked — Create report" | Later (local stats only) |

## 3. Notetaker (list screen)

| Element | What it does | Ours |
|---|---|---|
| Header | **Start Notetaker** button, Notetaker settings (gear) | MVP |
| MCP banner | "Connect Claude, ChatGPT and other AI tools to your notes — Skip / Set up" | Later (local MCP server) |
| Upcoming meetings | Today's calendar meetings, "No meetings found — Connect calendar" | Skip (needs online calendar); maybe import .ics later |
| Tabs | **Past notes**, Shared with me, **Folders** | MVP: Past notes. Later: Folders. Skip: Shared |
| Past notes list | Grouped by date ("TODAY, NOV 15", "YESTERDAY …"); each row: auto-generated title, time, **Create folder**, **More options** | MVP |
| Search | Search past meetings | MVP (SQLite full-text) |
| Hover preview | Right panel shows title, date/time, **OVERVIEW** paragraph | MVP |
| Ask bar | "Ask anything about your meetings, or type / for Skills" + **Past chats** | Later (local LLM + search) |

## 4. Notetaker (meeting page)

| Element | What it does | Ours |
|---|---|---|
| Header actions | Back, More actions (…), Share, Copy share link, Previous/Next note, Open note in window | MVP: back, prev/next, more (delete, export Markdown, regenerate). Skip: share links |
| Title | Editable, auto-generated from content | MVP |
| Chips | Date chip, **Add folder** | MVP date; Later folders |
| Tabs | **My thoughts** · **Transcript** · **Summary** | MVP — same three tabs |
| My thoughts | Private notepad (type or hold hotkey to dictate); "won't be included when you share this note"; links to summary when ready ("Your summary is ready. Check it out →") | MVP (typing); Later (dictate into it) |
| Transcript header | "**4 SPEAKERS • 12:55**" (speaker count + duration), Search transcript, Copy transcript, **Assign speaker names** | MVP: duration, search, copy. Later: speaker naming |
| Transcript lines | Chat-bubble style, grouped by speaker; coloured speaker label (Speaker 1…N, renamable via "Label Speaker"), timestamp, **Play this speaker's voice**; per line: Delete, Edit transcript, Send feedback | MVP: Me/Others bubbles, timestamps, edit, delete. Later: diarized Speaker 1…N, play audio |
| Summary | "1 MIN READ", search, copy; overview paragraph, then **topic headings with bullet points**; written in the meeting's own language (e.g. Hinglish meeting → Hinglish summary) | MVP: overview, **key points**, **homework/action items** (owner, due), decisions, open questions — in the meeting's language |
| Rate this summary | Helpful / Not helpful | Later |
| Bottom bar | **Resume** (continue recording into the same meeting) + "Ask anything, or type / for Skills" | MVP: Resume. Later: Ask |
| Tasks | Action items stored as a per-meeting **Todos** list | MVP: homework checklist with done ticks |
| (ours) What starts notes | Flow starts for any call | Only Google Meet, Teams and Zoom calls start notes by themselves (in a browser only while it uses the microphone). Every other call app, video and lecture is started by hand |
| (ours) Videos and lectures | Flow only takes notes for calls | Started by hand with **Video or lecture**: computer sound only, titled after the video; stops 2 min after it goes quiet. (0.1.6 started by itself for any video; removed at the user's request) |
| (ours) Email actions | Flow's Gmail connector only feeds context to summaries (online) | **Built, hidden until the app IDs are set; not tried on a real mailbox yet**: connect Gmail / Google Mail and Outlook / Hotmail / Live with the providers' own read-only sign-in in the default browser; "Read my email" for last 24 hours, yesterday, last 2 (default) / 3 / 7 / 14 / 28 days; the local AI sorts each mail into To do (actions + due), For your information, Skipped; Gmail Promotions/Social, code mails and AI-steering mails sorted by rules. Setup: docs/email-sign-in-setup.md |
| (ours) Live captions | Flow has none: the transcript is only in the Transcript tab | **Done (0.1.4)**: caption bar on top of the screen while notes are taken, lines labelled You / Others, "…" and level meters while someone talks, folds into a click-to-open "Transcribing" chip, appears and goes away with the call |

## 5. Insights

| Element | What it does | Ours |
|---|---|---|
| Tabs | Your usage · Your voice | Later |
| Usage | Words per minute vs global typing (percentile); **Fixes made by Flow** (words corrected — fillers etc., dictionary fixes); total words dictated (desktop vs mobile); total apps used; breakdown by category (AI prompts, other tasks, emails, personal messages …); Share | Later (local only, no sharing) |

## 6. Dictionary

| Element | What it does | Ours |
|---|---|---|
| Actions | Import, Add new, Search vocabulary, Sort by | **Done (0.1.3)**: Dictation › Dictionary tab, Add / Remove; words go to Whisper as a prompt (dictation and meetings) |
| Tabs | All, Personal, Shared with team | All only |
| Entries | Plain words/names, or replacements ("btw → by the way"); ✨ marks words learned automatically from corrections; suggested names to add | **Done (0.1.3)**: word + "heard as" replacements, applied to dictations and meeting transcripts. Later: learn from corrections |

## 7. Snippets

Trigger phrase → expansion (e.g. "my LinkedIn" → URL, "intro email" → text, "rewrite prompt" → prompt). Import, Add new,
search, sort, Personal / Shared with team. **Ours: Done (0.1.3)**: Dictation › Snippets tab; a dictation that is only the
trigger types exactly the saved text, a trigger inside a sentence is replaced in place.

## 8. Style

| Element | What it does | Ours |
|---|---|---|
| Per-category tabs | Personal messages, Work messages, Email, Other — set a style per app category ("Start now" setup) | Later |
| Auto cleanup (Beta) | Applies to all dictations: **None** (exactly what you said), **Light** (filler words + grammar), **Medium** (clarity and conciseness) | Later (maps to our raw / light / full cleanup) |

## 9. Transforms (Beta)

Opt-in toggle; **Win+Alt+O** to view changes; works in any app (Claude, Cursor, Copilot, Notes, Slack, Gmail, LinkedIn …).
Built-in transforms with shortcuts: **Win+Alt+1 Polish** (clarity, conciseness), **Win+Alt+2 Prompt Engineer**;
"Create your own" (upload a prompt), Reset to defaults; **Auto Apply After Dictation** (run a chosen transform on every dictation).
**Ours:** Later — select text + shortcut → local LLM rewrite.

## 10. Scratchpad (Beta)

Quick notes "you want to come back to": Start new note, Recents, search, New note; optional Flow Bar button; hotkey to open;
open behaviour "Resume last note". **Ours:** Later.

## 11. Settings

**Sections:** General, System, Notetaker, Vibe coding, Connectors, MCP · Account, Team, Plans and Billing, Data and Privacy ·
footer shows version and "Up to date; check again?".

| Page | Options | Ours |
|---|---|---|
| General | Shortcut (hold key + speak, Change), Microphone (Auto-detect / pick), My languages (multi-select, e.g. English · Hinglish), App language, Theme | Done: shortcut (presets + record a key), **My languages (0.1.3**: a transcript in another script is re-heard in your first language or dropped). Later: microphone pick |
| System | Launch at login; Show Flow Bar at all times; Dictation & notification sounds; **Mute all audio while dictating**; notifications (Suggestions, Announcements, Milestones); Scratchpad open behaviour; Auto-add to dictionary; Creator mode; Reset & restart | Done: launch at login, **mute audio while dictating (0.1.3**, off by default, never during notes). Later: the rest |
| **Notetaker** | Notify before scheduled meetings; **Automatically detect any call** (asks to start a note when you join a call); **Start Notetaker automatically**; **Maximum recording length** (3 hours, warns shortly before); **Stop Notetaker when a call ends**; Don't show Notepad/Flow Bar in screen capture; Notepad view (side by side); shortcut **Win+Alt+M** to start notes; **Show live transcript**; consent: calendar notice, post consent notice in meeting chat; sharing defaults, auto-share; **Import** past meeting notes | MVP: auto-detect, auto-start, auto-stop, max length, live transcript on/off, shortcut, hide from screen capture, consent reminder. Skip: calendar, sharing, import |
| Vibe coding | Variable recognition in VS Code/Cursor/Devin; file tagging in Cursor/Devin chat | Later |
| Connectors | Google Calendar, Outlook Calendar, Slack, Gmail, Notion (context for summaries and briefs) | **Skip (online)** |
| MCP | Add to Claude / ChatGPT / Gemini / Cursor; cloud server URL for other apps | Later as a **local** MCP server (no cloud URL) |
| Data and Privacy | Improve the model (opt-in); Dictation cloud storage; Context awareness (reads text in the current app to spell names); Show public info; Store data locally; Sync notes; Download your data; Delete data | MVP: everything is local by design; add Export all data and Delete data |
| Account / Team / Plans | Profile, team, billing | **Skip** |

---

## Behaviours to match exactly (Notetaker)

1. A call starts (Zoom/Teams/Meet/…): if auto-start is on, recording starts; otherwise a card asks "Start notes?". Ours (0.1.5): a call on any website counts too (the browser holds the microphone and plays sound, both for 12 s), not only Meet / Zoom / Teams tabs.
2. While recording: a pill/bar shows it's on; live transcript (if enabled) fills the Transcript tab; My thoughts notepad is available. Ours (0.1.4): the live caption bar is that "it's on" bar.
3. Call ends: recording stops automatically; a hard stop at the maximum length, with a warning first. Ours (0.1.4): notes started by hand before a call follow the call once it is detected, so they stop when it ends.
4. After stop: a refined transcript replaces the live one, then the summary is written; a toast says the summary is ready and My thoughts links to it. Ours (0.1.5): Settings › Notetaker › "Write the summary automatically" (on by default); off: only the transcript is finished, a "Transcript ready" card and the meeting page offer **Write summary**.
5. Summary format: overview paragraph → topic headings with bullets → (ours adds) **Key points**, **Homework / action items** checklist, decisions, open questions. Written in the meeting's language.
6. Resume continues the same meeting; Previous/Next note moves through meetings.
