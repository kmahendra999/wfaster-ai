import { useCallback, useEffect, useMemo, useState } from "react";
import { api, dayLabel, fmtClock, fmtDuration, hotkeyLabel, on, STATUS_TEXT, timeLabel, type Meeting, type ModelsInfo, type Settings, type Status } from "./api";
import MeetingView from "./MeetingView";
import SettingsView from "./SettingsView";
import DictationView from "./DictationView";
import EmailView from "./EmailView";
import ModelDownload from "./ModelDownload";
import { checkForUpdates } from "./updates";

type View = { kind: "meeting"; id: number } | { kind: "settings" } | { kind: "dictation" } | { kind: "email" } | { kind: "home" };

export default function App() {
  const [status, setStatus] = useState<Status | null>(null);
  const [meetings, setMeetings] = useState<Meeting[]>([]);
  const [view, setView] = useState<View>({ kind: "home" });
  const [now, setNow] = useState(Date.now());
  const [toast, setToast] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [models, setModels] = useState<ModelsInfo | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<number[] | null>(null);
  /** Email actions is shown only when this build can sign in to a mail provider (src-tauri/src/mail/clients.rs). */
  const [mailReady, setMailReady] = useState(false);

  // Search titles, notes, "My thoughts" and transcripts (local SQLite).
  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setHits(null);
      return;
    }
    const t = setTimeout(() => api.search(q).then(setHits).catch(() => setHits([])), 250);
    return () => clearTimeout(t);
  }, [query, meetings]);

  const refresh = useCallback(async () => {
    api.settings().then(setSettings).catch(() => {});
    const [s, m] = await Promise.all([api.status(), api.meetings()]);
    setStatus((prev) => {
      // Notes started from the tray, a prompt or a shortcut: jump to the live meeting.
      if (s.recording && prev?.recording?.meetingId !== s.recording.meetingId) {
        const id = s.recording.meetingId;
        setView((v) => (v.kind === "settings" ? v : { kind: "meeting", id }));
      }
      return s;
    });
    setMeetings(m);
  }, []);

  useEffect(() => {
    refresh();
    api.models().then(setModels);
    api.mailSetup().then((m) => setMailReady(m.google || m.microsoft)).catch(() => {});
    api.settings().then((s) => {
      if (s.autoCheckUpdates) checkForUpdates(true).then((msg) => msg && setToast(msg));
    });
    const offs = [
      on("status-changed", refresh),
      on("meeting-updated", refresh),
      on<Status["micApps"]>("mic-apps", (micApps) => setStatus((s) => (s ? { ...s, micApps } : s))),
      on<number>("backlog", (backlog) => setStatus((s) => (s ? { ...s, backlog } : s))),
      on<string>("engine-error", (msg) => setToast(msg)),
      on<number>("open-meeting", (id) => setView({ kind: "meeting", id })),
    ];
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      offs.forEach((off) => off());
      clearInterval(t);
    };
  }, [refresh]);

  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 9000);
    return () => clearTimeout(t);
  }, [toast]);

  const recording = status?.recording ?? null;

  const toggle = async () => {
    setBusy(true);
    try {
      if (recording) {
        const id = recording.meetingId;
        await api.stop();
        setView({ kind: "meeting", id });
      } else {
        const id = await api.start();
        setView({ kind: "meeting", id });
      }
      await refresh();
    } catch (e) {
      setToast(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** Videos never start notes by themselves; this is the way to take notes for one. */
  const startVideo = async () => {
    setBusy(true);
    try {
      const id = await api.startVideo();
      setView({ kind: "meeting", id });
      await refresh();
    } catch (e) {
      setToast(String(e));
    } finally {
      setBusy(false);
    }
  };

  const groups = useMemo(() => {
    const out: { label: string; items: Meeting[] }[] = [];
    for (const m of hits ? meetings.filter((x) => hits.includes(x.id)) : meetings) {
      const label = dayLabel(m.startedAt);
      const g = out.find((x) => x.label === label);
      if (g) g.items.push(m);
      else out.push({ label, items: [m] });
    }
    return out;
  }, [meetings, hits]);

  const meetingApps = status?.micApps.filter((a) => a.meeting) ?? [];
  const missingModels = models?.required.filter((r) => !r.present) ?? [];

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <span className="logo" aria-hidden>
            <svg viewBox="0 0 24 24" width="18" height="18"><path d="M4 14v-4M8 17V7M12 20V4M16 17V7M20 14v-4" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" fill="none" /></svg>
          </span>
          <span className="brand-name">wfaster</span>
          {/* What wfaster is doing now. (It used to say "Offline", which read as "not working".) */}
          <span
            className={`mode-chip ${recording ? "rec" : settings?.autoDetect === false ? "off" : ""}`}
            title={
              (recording
                ? "Taking notes now."
                : settings?.autoDetect === false
                  ? "Automatic notes are off (Settings › Notetaker). Click Start notes to take notes."
                  : "Google Meet, Teams and Zoom calls are detected. Everything else is started by hand.") +
              " Everything runs on this PC; nothing is sent to the internet."
            }
          >
            {recording ? "Taking notes" : settings?.autoDetect === false ? "Auto-detect off" : "Auto-detect on"}
          </span>
        </div>

        <button className={`record-btn ${recording ? "is-recording" : ""}`} onClick={toggle} disabled={busy}>
          {recording ? (
            <>
              <span className="rec-dot" />
              <span>Stop notes</span>
              <span className="rec-time">{fmtClock(now - recording.startedAt)}</span>
            </>
          ) : (
            <>
              <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden><rect x="9" y="3" width="6" height="12" rx="3" fill="currentColor" /><path d="M5 11a7 7 0 0 0 14 0M12 18v3" stroke="currentColor" strokeWidth="2" fill="none" strokeLinecap="round" /></svg>
              <span>Start notes</span>
            </>
          )}
        </button>
        {!recording && (
          <button
            className="video-btn"
            onClick={startVideo}
            disabled={busy}
            title="Takes notes for a YouTube or offline video that you play. Records the computer's sound only, not your microphone."
          >
            <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden><rect x="3" y="5" width="18" height="14" rx="3" stroke="currentColor" strokeWidth="2" fill="none" /><path d="M10 9.2v5.6l4.8-2.8z" fill="currentColor" /></svg>
            Video or lecture
          </button>
        )}

        <div className="detect-line">
          {recording ? (
            <span>
              Listening{recording.app ? ` to ${recording.app}` : ""}
              {status && status.backlog > 2 ? ` · transcribing ${status.backlog} behind` : ""}
            </span>
          ) : meetingApps.length > 0 ? (
            <span>
              <span className="pulse" /> {meetingApps.map((a) => a.name).join(", ")} {meetingApps.length > 1 ? "are" : "is"} using the mic
            </span>
          ) : settings?.autoDetect === false ? (
            <span className="muted">Automatic notes are off</span>
          ) : (
            <span className="muted">Watching for Google Meet, Teams and Zoom calls</span>
          )}
        </div>
        {status?.warnings.map((w) => (
          <div className="warn" key={w}>{w}</div>
        ))}

        {meetings.length > 0 && (
          <div className="side-search">
            <input
              type="search"
              placeholder="Search meetings"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Escape" && setQuery("")}
              aria-label="Search meetings, notes and transcripts"
            />
          </div>
        )}

        <nav className="meeting-list">
          {groups.length === 0 && <p className="muted small pad">{hits ? `Nothing matches “${query.trim()}”.` : "No meetings yet."}</p>}
          {groups.map((g) => (
            <div key={g.label}>
              <div className="group-label">{g.label}</div>
              {g.items.map((m) => {
                const active = view.kind === "meeting" && view.id === m.id;
                const dur = (m.endedAt ?? (m.status === "recording" ? now : m.startedAt)) - m.startedAt;
                return (
                  <button key={m.id} className={`meeting-item ${active ? "active" : ""}`} onClick={() => setView({ kind: "meeting", id: m.id })}>
                    <span className="mi-title">{m.title}</span>
                    <span className="mi-meta">
                      {timeLabel(m.startedAt)} · {fmtDuration(dur)}
                      {m.status !== "done" && <span className={`badge badge-${m.status}`}>{STATUS_TEXT[m.status]}</span>}
                    </span>
                  </button>
                );
              })}
            </div>
          ))}
        </nav>

        {mailReady && (
          <button className={`nav-btn ${view.kind === "email" ? "active" : ""}`} onClick={() => setView({ kind: "email" })}>
            <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden><rect x="3" y="5" width="18" height="14" rx="2" stroke="currentColor" strokeWidth="2" fill="none" /><path d="M4 7l8 6 8-6" stroke="currentColor" strokeWidth="2" fill="none" strokeLinejoin="round" /></svg>
            Email actions
          </button>
        )}
        <button className={`nav-btn ${view.kind === "dictation" ? "active" : ""}`} onClick={() => setView({ kind: "dictation" })}>
          <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden><rect x="3" y="6" width="18" height="12" rx="2" stroke="currentColor" strokeWidth="2" fill="none" /><path d="M7 10h1M11 10h1M15 10h2M7 14h10" stroke="currentColor" strokeWidth="2" strokeLinecap="round" /></svg>
          Dictation
        </button>
        <button className={`nav-btn ${view.kind === "settings" ? "active" : ""}`} onClick={() => setView({ kind: "settings" })}>
          <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden><circle cx="12" cy="12" r="3" stroke="currentColor" strokeWidth="2" fill="none" /><path d="M12 2v3M12 19v3M4.2 4.2l2.1 2.1M17.7 17.7l2.1 2.1M2 12h3M19 12h3M4.2 19.8l2.1-2.1M17.7 6.3l2.1-2.1" stroke="currentColor" strokeWidth="2" strokeLinecap="round" /></svg>
          Settings
          {missingModels.length > 0 && <span className="dot-alert" title="Models missing" />}
        </button>
      </aside>

      <main className="content">
        {view.kind === "meeting" && (
          <MeetingView
            key={view.id}
            id={view.id}
            recording={recording?.meetingId === view.id}
            otherRecording={!!recording && recording.meetingId !== view.id}
            showLive={settings?.showLiveTranscript ?? true}
            autoSummary={settings?.autoSummary ?? true}
            onDeleted={() => { setView({ kind: "home" }); refresh(); }}
            onToast={setToast}
          />
        )}
        {view.kind === "settings" && <SettingsView status={status} onToast={setToast} onModels={setModels} />}
        {view.kind === "dictation" && <DictationView onToast={setToast} onSettings={() => setView({ kind: "settings" })} />}
        {view.kind === "email" && <EmailView onToast={setToast} />}
        {view.kind === "home" && (
          <div className="empty">
            <h1>Meeting notes that stay on your PC</h1>
            <p>
              Join a call in Google Meet, Teams or Zoom and wfaster {settings?.autoStart === false ? "offers to take notes" : "takes notes automatically"}.
              You get a live transcript, then a summary, the key points and the homework everyone was given.
            </p>
            {missingModels.length > 0 ? (
              <div className="callout">
                <strong>Models needed.</strong> {missingModels.map((m) => m.name).join(", ")} {missingModels.length > 1 ? "are" : "is"} missing.{" "}
                <button className="link" onClick={() => setView({ kind: "settings" })}>Open Settings</button>
                <ModelDownload models={models} onDone={setModels} onToast={setToast} />
              </div>
            ) : (
              <button className="primary" onClick={toggle} disabled={busy || !!recording}>Start notes now</button>
            )}
            <ul className="how">
              <li><b>Detects meetings</b> in Google Meet, Teams and Zoom. Notes start and stop with the call; nothing else starts them.</li>
              <li><b>Videos and lectures when you ask</b>: play a YouTube or offline video and click <b>Video or lecture</b>. For any other call, click <b>Start notes</b>.</li>
              <li><b>Records both sides</b>: your mic as “You”, the computer audio as “Others”. No bot joins the call.</li>
              <li><b>Live captions</b>: while notes are taken, a caption bar on top of your screen shows what is said, line by line, and stops when the call ends.</li>
              <li><b>Writes notes</b> with a local AI model when the call ends (or when you ask, if you turn that off): summary, key points, decisions, homework and open questions.</li>
              <li><b>Dictation everywhere.</b> Hold <kbd>{settings ? hotkeyLabel(settings) : "your dictation key"}</kbd>, speak, let go: clean, grammar-fixed text is typed into any app.</li>
              {mailReady && (
                <li><b>Email actions.</b> Connect Gmail or Outlook/Hotmail (read-only) and wfaster lists what you need to do from the last day, week or month of mail.</li>
              )}
              <li><b>Unlimited and offline.</b> {mailReady ? "No word limits; the AI runs on this computer." : "No account, no word limits, nothing leaves this computer."}</li>
            </ul>
          </div>
        )}
      </main>

      {toast && (
        <div className="toast" role="status" onClick={() => setToast(null)}>
          {toast}
        </div>
      )}
    </div>
  );
}
