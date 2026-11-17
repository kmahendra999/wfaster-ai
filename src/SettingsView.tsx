import { useEffect, useRef, useState } from "react";
import { api, codeToVk, HOTKEYS, hotkeyLabel, LANGUAGES, MAX_LENGTHS, NOTES_HOTKEYS, type ModelsInfo, type Settings, type Status } from "./api";
import { checkForUpdates } from "./updates";
import ModelDownload from "./ModelDownload";

interface Props {
  status: Status | null;
  onToast: (msg: string) => void;
  onModels: (m: ModelsInfo) => void;
}

const LANGS: [string, string][] = [
  ["auto", "Detect automatically"],
  ["en", "English"],
  ["hi", "Hindi"],
  ["mr", "Marathi"],
  ["ta", "Tamil"],
  ["te", "Telugu"],
  ["bn", "Bengali"],
  ["gu", "Gujarati"],
  ["es", "Spanish"],
  ["fr", "French"],
  ["de", "German"],
];

const NOTE_LANGS = ["English", "Hindi", "the same language as the meeting"];

function size(bytes: number) {
  return bytes > 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`;
}

export default function SettingsView({ status, onToast, onModels }: Props) {
  const [s, setS] = useState<Settings | null>(null);
  const [models, setModels] = useState<ModelsInfo | null>(null);
  const [updating, setUpdating] = useState<string | null>(null);
  const [capturing, setCapturing] = useState(false);
  // Leaving Settings while "Record a key" waits must not keep swallowing keys.
  const stopCapture = useRef<(() => void) | null>(null);
  useEffect(() => () => stopCapture.current?.(), []);

  useEffect(() => {
    api.settings().then(setS);
    api.models().then((m) => {
      setModels(m);
      onModels(m);
    });
  }, [onModels]);

  if (!s) return <div className="loading">Loading…</div>;

  const update = async (patch: Partial<Settings>) => {
    const next = { ...s, ...patch };
    setS(next);
    try {
      await api.saveSettings(next);
      const m = await api.models();
      setModels(m);
      onModels(m);
    } catch (e) {
      onToast(String(e));
    }
  };

  /** "Record a key": the keys held together (up to 3) become the dictation key when the first is released. */
  const recordKey = () => {
    setCapturing(true);
    const order: number[] = [];
    let finished = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const detach = () => {
      finished = true;
      clearTimeout(timer);
      window.removeEventListener("keydown", down, true);
      window.removeEventListener("keyup", up, true);
      stopCapture.current = null;
    };
    const finish = async (keys: number[] | null) => {
      if (finished) return;
      detach();
      setCapturing(false);
      if (!keys?.length) {
        onToast("No key recorded. Click “Record a key…” and hold the key you want.");
        return;
      }
      try {
        const k = await api.dictationKeyFromKeys(keys);
        await update({ dictationHotkey: k.value, dictationHotkeyLabel: k.label });
        onToast(`Dictation key set to ${k.label}. Hold it in any app and speak.`);
      } catch (e) {
        onToast(String(e));
      }
    };
    const down = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.repeat) return;
      if (e.code === "Escape" && order.length === 0) {
        finish(null);
        return;
      }
      const vk = codeToVk(e.code);
      if (vk != null && !order.includes(vk) && order.length < 3) order.push(vk);
    };
    const up = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const vk = codeToVk(e.code);
      if (vk != null && order.includes(vk)) finish([...order]);
    };
    window.addEventListener("keydown", down, true);
    window.addEventListener("keyup", up, true);
    timer = setTimeout(() => finish(null), 15_000);
    stopCapture.current = detach;
  };

  const whisperFiles = models?.files.filter((f) => f.name.toLowerCase().endsWith(".bin")) ?? [];
  const llmFiles = models?.files.filter((f) => f.name.toLowerCase().endsWith(".gguf")) ?? [];

  const Toggle = ({ k, label, hint }: { k: keyof Settings; label: string; hint?: string }) => (
    <label className="row toggle-row">
      <span>
        <span className="row-label">{label}</span>
        {hint && <span className="row-hint">{hint}</span>}
      </span>
      <input type="checkbox" className="switch" checked={s[k] as boolean} onChange={(e) => update({ [k]: e.target.checked } as Partial<Settings>)} />
    </label>
  );

  const Select = ({ k, label, options, hint }: { k: keyof Settings; label: string; options: [string, string][]; hint?: string }) => (
    <label className="row">
      <span>
        <span className="row-label">{label}</span>
        {hint && <span className="row-hint">{hint}</span>}
      </span>
      <select value={s[k] as string} onChange={(e) => update({ [k]: e.target.value } as Partial<Settings>)}>
        {!options.some(([v]) => v === s[k]) && <option value={s[k] as string}>{s[k] as string} (missing)</option>}
        {options.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
      </select>
    </label>
  );

  return (
    <div className="settings scroll">
      <h1>Settings</h1>

      <section className="card">
        <h2>Dictation</h2>
        <Toggle k="dictationEnabled" label="Hold a key to dictate in any app" hint="Speak while holding the key; the text is typed where your cursor is when you let go." />
        <div className="row">
          <span>
            <span className="row-label">Dictation key</span>
            <span className="row-hint">
              {capturing
                ? "Press and hold the key you want now (or two keys together), then let go. Esc cancels."
                : "Hold to talk, let go to type. While holding, Space switches to hands-free; Esc cancels. Pressing another key with it (like Ctrl + C) works as normal."}
            </span>
          </span>
          <span className="row-controls">
            <select value={s.dictationHotkey} disabled={capturing} onChange={(e) => update({ dictationHotkey: e.target.value })}>
              {!HOTKEYS.some(([v]) => v === s.dictationHotkey) && <option value={s.dictationHotkey}>{hotkeyLabel(s)}</option>}
              {HOTKEYS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
            </select>
            <button className={capturing ? "primary" : ""} disabled={capturing} onClick={recordKey}>
              {capturing ? "Press a key…" : "Record a key…"}
            </button>
          </span>
        </div>
        <Toggle k="dictationCleanup" label="Fix grammar and remove filler words" hint="Uses a small local AI model. Turn off for the raw transcript (slightly faster)." />
        <Select k="dictationModel" label="Grammar model" options={llmFiles.map((f) => [f.name, `${f.name} (${size(f.size)})`])} />
        <Toggle k="pasteLastShortcut" label="Alt + Shift + Z types the last dictation again" hint="Handy when the text went into the wrong window." />
        <Toggle k="muteWhileDictating" label="Mute audio while dictating" hint="Silences music and videos while you hold the key, then turns the sound back on. Not while notes are being taken." />
        <div className="row">
          <span>
            <span className="row-label">Dictionary and snippets</span>
            <span className="row-hint">Names spelled your way, and phrases that type saved text. On the Dictation page.</span>
          </span>
        </div>
      </section>

      <section className="card">
        <h2>Notetaker</h2>
        <Toggle k="autoDetect" label="Detect meetings automatically" hint="When a call app (Zoom, Teams, Slack, WhatsApp, ...) uses the microphone or plays call sound, or a call runs in your browser (Google Meet, Teams, Zoom or any other site that uses the microphone and plays sound)." />
        <Toggle k="autoVideos" label="Take notes for videos and lectures" hint="When a video plays with sound for 30 seconds (YouTube, Coursera, ... in your browser, or VLC and other video players), notes and live captions start by themselves. They stop 2 minutes after it stops playing, so short pauses keep the same notes. Music sites are skipped." />
        <Toggle k="autoStart" label="Start notes without asking" hint="On: notes and live captions start as soon as a call is detected. Off: a small card asks first. Tell people before you record them." />
        <Toggle k="autoStop" label="Stop when the call ends" hint="Stops 15 seconds after the call ends (the app releases the microphone and stops playing call sound), then finishes the transcript." />
        <Toggle k="autoSummary" label="Write the summary automatically" hint="On: when a meeting ends, the local AI writes the summary, key points, decisions and homework by itself. Off: only the transcript is kept; open the meeting and click Write summary when you want one." />
        <label className="row">
          <span>
            <span className="row-label">Maximum recording length</span>
            <span className="row-hint">Notes stop automatically at this length, with a warning 5 minutes before. Resume to keep going.</span>
          </span>
          <select value={s.maxRecordingMinutes} onChange={(e) => update({ maxRecordingMinutes: Number(e.target.value) })}>
            {!MAX_LENGTHS.some(([v]) => v === s.maxRecordingMinutes) && <option value={s.maxRecordingMinutes}>{s.maxRecordingMinutes} min</option>}
            {MAX_LENGTHS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
          </select>
        </label>
        <Select k="notesHotkey" label="Start / stop notes shortcut" options={NOTES_HOTKEYS} hint="Works from any app, even when wfaster is in the tray." />
        {status?.hotkeyWarning && <div className="warn">{status.hotkeyWarning}</div>}
        <Toggle k="showLiveTranscript" label="Show live transcript" hint="See the words appear while the meeting is recorded. Off: the transcript is still written, just not shown until the end." />
        <Toggle k="liveCaptions" label="Live captions" hint="While notes are taken, a caption bar on top of your screen shows what is said, line by line. Drag it anywhere; – makes it a small Transcribing chip, click the chip to open it again." />
        <Toggle k="hideFromCapture" label="Hide wfaster from screen sharing" hint="wfaster's windows won't appear in screenshots, recordings or when you share your screen. Always tell people before you record them." />
        <Toggle k="launchAtLogin" label="Start wfaster when Windows starts" hint="Runs quietly in the tray so no meeting is missed." />
        <div className="row">
          <span className="row-label">Using the microphone now</span>
          <span className="muted">{status?.micApps.length ? status.micApps.map((a) => a.name).join(", ") : "No apps"}</span>
        </div>
      </section>

      <section className="card">
        <h2>Recording</h2>
        <Toggle k="captureSystemAudio" label="Record the other participants" hint="Captures what your computer plays (the call audio) as “Others”. Use headphones for the cleanest result." />
        <Toggle k="keepAudio" label="Keep audio recordings" hint="Saved on this PC. Needed for “Improve transcript”." />
      </section>

      <section className="card">
        <h2>Transcription</h2>
        <Select k="language" label="Spoken language" options={LANGS} hint="Detect automatically handles meetings that mix Hindi and English. Picking one language makes live transcription about 2× faster." />
        <div className="row lang-row">
          <span>
            <span className="row-label">My languages</span>
            <span className="row-hint">
              The languages you speak. When speech-to-text writes something in another script (a wrong guess, or noise), wfaster
              listens again in {LANGUAGES.find(([c]) => c === s.myLanguages[0])?.[1] ?? "English"} instead of typing it.
            </span>
          </span>
          <span className="lang-chips">
            {LANGUAGES.map(([code, name]) => {
              const on = s.myLanguages.includes(code);
              return (
                <button
                  key={code}
                  aria-pressed={on}
                  onClick={() => {
                    const next = on ? s.myLanguages.filter((c) => c !== code) : [...s.myLanguages, code];
                    if (next.length === 0) return onToast("Keep at least one language.");
                    update({ myLanguages: next });
                  }}
                >
                  {name}
                </button>
              );
            })}
          </span>
        </div>
        <Select k="liveModel" label="Live transcript model" options={whisperFiles.map((f) => [f.name, `${f.name} (${size(f.size)})`])} hint="Smaller is faster. small-q5_1 keeps up in real time on most PCs." />
        <Select k="refineModel" label="“Improve transcript” model" options={whisperFiles.map((f) => [f.name, `${f.name} (${size(f.size)})`])} hint="Used after the meeting for a more accurate transcript." />
        <Toggle k="autoRefine" label="Improve every transcript automatically" hint="Slower: runs the accurate model after each meeting before writing notes." />
      </section>

      <section className="card">
        <h2>Notes</h2>
        <Select k="notesLanguage" label="Write notes in" options={NOTE_LANGS.map((l) => [l, l[0].toUpperCase() + l.slice(1)])} />
        <Select k="llmModel" label="AI model for notes" options={llmFiles.map((f) => [f.name, `${f.name} (${size(f.size)})`])} hint="Writes the summary, key points, decisions and homework." />
      </section>

      <section className="card">
        <h2>Models</h2>
        <p className="row-hint">Models are files on this PC. To set up another computer without internet, copy this folder to it.</p>
        <ModelDownload models={models} onDone={(m) => { setModels(m); onModels(m); }} onToast={onToast} />
        <div className="row">
          <code className="path">{models?.folder}</code>
          <button onClick={() => api.openModelsFolder()}>Open folder</button>
        </div>
        <ul className="model-list">
          {models?.required.map((r) => (
            <li key={r.name + r.purpose} className={r.present ? "ok" : "missing"}>
              <span className="mark">{r.present ? "✓" : "!"}</span>
              <span className="model-name">{r.name}</span>
              <span className="muted">{r.purpose}</span>
            </li>
          ))}
        </ul>
      </section>

      <section className="card">
        <h2>Privacy & updates</h2>
        <p className="row-hint">
          wfaster works completely offline. Audio, transcripts, dictations and notes never leave this computer. It only connects to the
          internet when you click Download models (once, after installing) or Check for updates.
        </p>
        <Toggle k="autoCheckUpdates" label="Check for updates when wfaster starts" hint="Off by default." />
        <div className="row">
          <span>
            <span className="row-label">Version {status?.version}</span>
            {updating && <span className="row-hint">{updating}</span>}
          </span>
          <button
            disabled={!!updating}
            onClick={async () => {
              setUpdating("Checking…");
              const msg = await checkForUpdates(false, (p) => setUpdating(`Downloading update… ${p}%`));
              setUpdating(null);
              if (msg) onToast(msg);
            }}
          >
            Check for updates
          </button>
        </div>
      </section>
    </div>
  );
}
