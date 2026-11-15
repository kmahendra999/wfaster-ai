import { useCallback, useEffect, useRef, useState } from "react";
import { api, fmtClock, fmtDuration, on, STATUS_TEXT, timeLabel, type MeetingDetail, type Segment } from "./api";

interface Props {
  id: number;
  recording: boolean;
  onDeleted: () => void;
  onToast: (msg: string) => void;
}

const BUSY = ["transcribing", "summarizing", "refining"];

export default function MeetingView({ id, recording, onDeleted, onToast }: Props) {
  const [detail, setDetail] = useState<MeetingDetail | null>(null);
  const [tab, setTab] = useState<"notes" | "transcript">(recording ? "transcript" : "notes");
  const [pass, setPass] = useState<"live" | "refined" | undefined>(undefined);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState("");
  const [now, setNow] = useState(Date.now());
  const listRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);

  const load = useCallback(async () => {
    try {
      const d = await api.meeting(id, pass);
      setDetail(d);
      setTitle(d.meeting.title);
    } catch (e) {
      onToast(String(e));
    }
  }, [id, pass, onToast]);

  useEffect(() => {
    load();
    const offs = [
      on<Segment>("segment", (seg) => {
        if (seg.meetingId !== id) return;
        setDetail((d) => (d && (pass ?? "live") === "live" && !d.meeting.hasRefined ? { ...d, segments: [...d.segments, seg] } : d));
      }),
      on<{ meetingId: number; id: number }>("segment-removed", (p) => {
        if (p.meetingId !== id) return;
        setDetail((d) => (d ? { ...d, segments: d.segments.filter((s) => s.id !== p.id) } : d));
      }),
      on<{ id: number }>("meeting-updated", (p) => p.id === id && load()),
      on<{ id: number; done: number; total: number }>("refine-progress", (p) => p.id === id && setProgress({ done: p.done, total: p.total })),
    ];
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      offs.forEach((o) => o());
      clearInterval(t);
    };
  }, [id, pass, load]);

  // Switch to the notes once they are ready.
  const status = detail?.meeting.status;
  useEffect(() => {
    if (status === "done" && !recording) setTab((t) => (t === "transcript" && detail?.meeting.notes ? t : "notes"));
    if (status !== "refining") setProgress(null);
  }, [status]); // eslint-disable-line react-hooks/exhaustive-deps

  // Keep the live transcript scrolled to the bottom unless the user scrolled up.
  useEffect(() => {
    const el = listRef.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [detail?.segments.length, tab]);

  if (!detail) return <div className="loading">Loading…</div>;
  const m = detail.meeting;
  const notes = m.notes;
  const end = m.endedAt ?? (m.status === "recording" ? now : m.startedAt);
  const busy = BUSY.includes(m.status);

  const act = async (fn: () => Promise<unknown>, ok?: string) => {
    try {
      await fn();
      if (ok) onToast(ok);
      load();
    } catch (e) {
      onToast(String(e));
    }
  };

  const copy = async () => {
    const md = await api.exportMarkdown(id);
    await navigator.clipboard.writeText(md);
    onToast("Notes and transcript copied as Markdown.");
  };

  const saveTitle = async () => {
    setEditing(false);
    if (title.trim() && title.trim() !== m.title) await act(() => api.rename(id, title.trim()));
  };

  return (
    <div className="meeting">
      <header className="m-head">
        <div className="m-title-row">
          {editing ? (
            <input className="title-input" value={title} autoFocus onChange={(e) => setTitle(e.target.value)} onBlur={saveTitle} onKeyDown={(e) => e.key === "Enter" && saveTitle()} />
          ) : (
            <h1 onDoubleClick={() => setEditing(true)} title="Double-click to rename">{m.title}</h1>
          )}
          <span className={`status status-${m.status}`}>
            {m.status === "recording" && <span className="rec-dot small" />}
            {busy && <span className="spinner" />}
            {STATUS_TEXT[m.status]}
            {progress && ` ${progress.done}/${progress.total}`}
          </span>
        </div>
        <div className="m-meta">
          {new Date(m.startedAt).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" })} · {timeLabel(m.startedAt)} ·{" "}
          {m.status === "recording" ? fmtClock(end - m.startedAt) : fmtDuration(end - m.startedAt)}
          {m.app && ` · ${m.app}`}
        </div>
        <div className="m-actions">
          {recording && (
            <button className="danger" onClick={() => act(() => api.stop())}>Stop notes</button>
          )}
          {!recording && (
            <>
              <button onClick={copy} disabled={!notes && detail.segments.length === 0}>Copy</button>
              <button onClick={() => act(() => api.regenerateNotes(id), "Writing new notes…")} disabled={busy || detail.segments.length === 0}>Rewrite notes</button>
              {detail.hasAudio && (
                <button onClick={() => act(() => api.improveTranscript(id), "Improving the transcript with the accurate model. This can take a while.")} disabled={busy} title="Re-transcribe the recording with the more accurate model, then rewrite the notes">
                  Improve transcript
                </button>
              )}
              <button
                className="ghost danger-text"
                onClick={() => {
                  if (confirm("Delete this meeting, its transcript and recording? This cannot be undone.")) act(() => api.deleteMeeting(id)).then(onDeleted);
                }}
              >
                Delete
              </button>
            </>
          )}
        </div>
        {m.status === "error" && m.error && <div className="callout error">{m.error}</div>}
      </header>

      <div className="tabs" role="tablist">
        <button role="tab" aria-selected={tab === "notes"} className={tab === "notes" ? "active" : ""} onClick={() => setTab("notes")}>Notes</button>
        <button role="tab" aria-selected={tab === "transcript"} className={tab === "transcript" ? "active" : ""} onClick={() => setTab("transcript")}>
          Transcript <span className="count">{detail.segments.length}</span>
        </button>
        {tab === "transcript" && m.hasRefined && (
          <div className="pass-toggle">
            <button className={(pass ?? "refined") === "refined" ? "active" : ""} onClick={() => setPass("refined")}>Improved</button>
            <button className={pass === "live" ? "active" : ""} onClick={() => setPass("live")}>Live</button>
          </div>
        )}
      </div>

      {tab === "notes" ? (
        <div className="notes scroll">
          {!notes ? (
            <div className="placeholder">
              {m.status === "recording" ? (
                <p>Notes are written when the meeting ends. Switch to <b>Transcript</b> to follow along live.</p>
              ) : busy ? (
                <p><span className="spinner" /> {m.status === "summarizing" ? "The local AI is reading the transcript and writing your notes…" : `${STATUS_TEXT[m.status]}…`}</p>
              ) : (
                <p>No notes yet. {detail.segments.length > 0 && <button className="link" onClick={() => act(() => api.regenerateNotes(id))}>Write notes</button>}</p>
              )}
            </div>
          ) : (
            <>
              {busy && <div className="callout subtle"><span className="spinner" /> Updating notes…</div>}
              <section>
                <h2>Summary</h2>
                <p className="summary">{notes.summary}</p>
              </section>
              {notes.keyPoints.length > 0 && (
                <section>
                  <h2>Key points</h2>
                  <ul className="points">{notes.keyPoints.map((p, i) => <li key={i}>{p}</li>)}</ul>
                </section>
              )}
              <section>
                <h2>Homework <span className="count">{notes.homework.filter((h) => !h.done).length} open</span></h2>
                {notes.homework.length === 0 ? (
                  <p className="muted">No tasks were assigned in this meeting.</p>
                ) : (
                  <ul className="homework">
                    {notes.homework.map((h, i) => (
                      <li key={i} className={h.done ? "done" : ""}>
                        <label>
                          <input type="checkbox" checked={!!h.done} onChange={(e) => act(() => api.setHomeworkDone(id, i, e.target.checked))} />
                          <span className="task">{h.task}</span>
                        </label>
                        <span className="hw-meta">
                          {h.owner && h.owner !== "Unassigned" && <span className={`chip ${h.owner === "You" || h.owner === "Me" ? "chip-you" : ""}`}>{h.owner === "Me" ? "You" : h.owner}</span>}
                          {h.due && <span className="chip chip-due">{h.due}</span>}
                        </span>
                      </li>
                    ))}
                  </ul>
                )}
              </section>
              {notes.decisions.length > 0 && (
                <section>
                  <h2>Decisions</h2>
                  <ul className="points">{notes.decisions.map((p, i) => <li key={i}>{p}</li>)}</ul>
                </section>
              )}
              {notes.questions.length > 0 && (
                <section>
                  <h2>Open questions</h2>
                  <ul className="points">{notes.questions.map((p, i) => <li key={i}>{p}</li>)}</ul>
                </section>
              )}
              <p className="fineprint">
                Written on this PC by a local AI model from the {notes.transcriptPass === "refined" ? "improved" : "live"} transcript. Check important details against the transcript.
              </p>
            </>
          )}
        </div>
      ) : (
        <div
          className="transcript scroll"
          ref={listRef}
          onScroll={(e) => {
            const el = e.currentTarget;
            stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
          }}
        >
          {detail.segments.length === 0 ? (
            <div className="placeholder">
              <p>{m.status === "recording" ? "Listening… the transcript appears a few seconds after someone speaks." : "No speech was captured."}</p>
            </div>
          ) : (
            detail.segments.map((s) => (
              <div key={s.id} className={`seg seg-${s.speaker}`}>
                <span className="seg-time">{fmtClock(s.startMs)}</span>
                <span className="seg-who">{s.speaker === "me" ? "You" : "Others"}</span>
                <p className="seg-text">{s.text}</p>
              </div>
            ))
          )}
          {m.status === "recording" && detail.segments.length > 0 && <div className="listening"><span className="pulse" /> Listening</div>}
        </div>
      )}
    </div>
  );
}
