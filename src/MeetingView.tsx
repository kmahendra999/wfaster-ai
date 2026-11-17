import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { activityText, api, fmtClock, fmtDuration, on, STATUS_TEXT, timeLabel, type Activity, type MeetingDetail, type Segment } from "./api";

interface Props {
  id: number;
  /** This meeting is being recorded right now. */
  recording: boolean;
  /** Some other meeting is being recorded (Resume is not possible). */
  otherRecording: boolean;
  /** Settings > Show live transcript. */
  showLive: boolean;
  /** Settings > Write the summary automatically. */
  autoSummary: boolean;
  onDeleted: () => void;
  onToast: (msg: string) => void;
}

type Tab = "thoughts" | "transcript" | "summary";

const BUSY = ["transcribing", "summarizing", "refining"];
const who = (s: Segment) => (s.speaker === "me" ? "You" : "Others");

/** Consecutive lines from the same speaker, shown as one block like a chat. */
function groupSegments(segs: Segment[]) {
  const groups: { speaker: Segment["speaker"]; startMs: number; items: Segment[] }[] = [];
  for (const s of segs) {
    const last = groups[groups.length - 1];
    const prev = last?.items[last.items.length - 1];
    if (last && last.speaker === s.speaker && prev && s.startMs - prev.endMs < 30_000) last.items.push(s);
    else groups.push({ speaker: s.speaker, startMs: s.startMs, items: [s] });
  }
  return groups;
}

function highlight(text: string, q: string): ReactNode {
  if (!q) return text;
  const parts = text.split(new RegExp(`(${q.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})`, "gi"));
  return parts.map((p, i) => (p.toLowerCase() === q.toLowerCase() ? <mark key={i}>{p}</mark> : p));
}

export default function MeetingView({ id, recording, otherRecording, showLive, autoSummary, onDeleted, onToast }: Props) {
  const [detail, setDetail] = useState<MeetingDetail | null>(null);
  const [tab, setTab] = useState<Tab>(recording ? (showLive ? "transcript" : "thoughts") : "summary");
  const [pass, setPass] = useState<"live" | "refined" | undefined>(undefined);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  const [editingTitle, setEditingTitle] = useState(false);
  const [title, setTitle] = useState("");
  const [thoughts, setThoughts] = useState("");
  const [thoughtsState, setThoughtsState] = useState<"saved" | "saving" | "idle">("idle");
  const [query, setQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [editSeg, setEditSeg] = useState<{ id: number; text: string } | null>(null);
  const [now, setNow] = useState(Date.now());
  const [activity, setActivity] = useState<{ text: string | null; at: number } | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const thoughtsLoaded = useRef(false);
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const load = useCallback(async () => {
    try {
      const d = await api.meeting(id, pass);
      setDetail(d);
      setTitle(d.meeting.title);
      if (!thoughtsLoaded.current) {
        thoughtsLoaded.current = true;
        setThoughts(d.meeting.userNotes ?? "");
      }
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
      // ~5 events a second: re-render (the whole transcript) only when the text changes, or once a second to stay fresh.
      on<Activity>("meeting-activity", (a) => {
        if (a.meetingId !== id) return;
        const text = activityText(a);
        setActivity((prev) => (prev && prev.text === text && Date.now() - prev.at < 1000 ? prev : { text, at: Date.now() }));
      }),
    ];
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      offs.forEach((o) => o());
      clearInterval(t);
    };
  }, [id, pass, load]);

  // Save "My thoughts" shortly after typing stops, and on leaving the meeting.
  const flushThoughts = useCallback(
    async (text: string) => {
      if (saveTimer.current) clearTimeout(saveTimer.current);
      saveTimer.current = null;
      setThoughtsState("saving");
      try {
        await api.setUserNotes(id, text);
        setThoughtsState("saved");
      } catch (e) {
        onToast(String(e));
        setThoughtsState("idle");
      }
    },
    [id, onToast],
  );
  const latestThoughts = useRef(thoughts);
  latestThoughts.current = thoughts;
  useEffect(
    () => () => {
      if (saveTimer.current) {
        clearTimeout(saveTimer.current);
        api.setUserNotes(id, latestThoughts.current).catch(() => {});
      }
    },
    [id],
  );
  const onThoughts = (text: string) => {
    setThoughts(text);
    setThoughtsState("idle");
    if (saveTimer.current) clearTimeout(saveTimer.current);
    saveTimer.current = setTimeout(() => flushThoughts(text), 700);
  };

  // Show the summary once it is ready (unless the user is reading the transcript or typing thoughts).
  const status = detail?.meeting.status;
  useEffect(() => {
    if (status === "done" && !recording) setTab((t) => (t === "transcript" || t === "thoughts" ? t : "summary"));
    if (status !== "refining") setProgress(null);
    if (recording) setTab((t) => (t === "summary" ? (showLive ? "transcript" : "thoughts") : t));
  }, [status, recording]); // eslint-disable-line react-hooks/exhaustive-deps

  // Keep the live transcript scrolled to the bottom unless the user scrolled up.
  useEffect(() => {
    const el = listRef.current;
    if (el && stick.current && !query) el.scrollTop = el.scrollHeight;
  }, [detail?.segments.length, tab, query]);

  const segments = detail?.segments ?? [];
  const visible = useMemo(() => {
    const q = query.trim().toLowerCase();
    return q ? segments.filter((s) => s.text.toLowerCase().includes(q)) : segments;
  }, [segments, query]);
  const groups = useMemo(() => groupSegments(visible), [visible]);

  if (!detail) return <div className="loading">Loading…</div>;
  const m = detail.meeting;
  const notes = m.notes;
  const end = m.endedAt ?? (m.status === "recording" ? now : m.startedAt);
  const busy = BUSY.includes(m.status);
  const speakers = new Set(segments.map(who));
  const lengthMs = Math.max(end - m.startedAt, segments.reduce((mx, s) => Math.max(mx, s.endMs), 0));

  const act = async (fn: () => Promise<unknown>, ok?: string) => {
    try {
      await fn();
      if (ok) onToast(ok);
      load();
    } catch (e) {
      onToast(String(e));
    }
  };

  const copyText = async (text: string, ok: string) => {
    await navigator.clipboard.writeText(text);
    onToast(ok);
  };
  const transcriptText = () => segments.map((s) => `[${fmtClock(s.startMs)}] ${who(s)}: ${s.text}`).join("\n");

  const saveTitle = async () => {
    setEditingTitle(false);
    if (title.trim() && title.trim() !== m.title) await act(() => api.rename(id, title.trim()));
  };

  const saveSegment = async () => {
    if (!editSeg) return;
    const { id: segId, text } = editSeg;
    setEditSeg(null);
    try {
      await api.editSegment(segId, text);
      setDetail((d) => (d ? { ...d, segments: d.segments.map((s) => (s.id === segId ? { ...s, text: text.trim() } : s)) } : d));
    } catch (e) {
      onToast(String(e));
    }
  };

  const summaryWords = notes
    ? [notes.summary, ...notes.keyPoints, ...notes.decisions, ...notes.questions, ...notes.homework.map((h) => h.task)].join(" ").split(/\s+/).length
    : 0;
  const readMin = Math.max(1, Math.round(summaryWords / 200));

  return (
    <div className="meeting">
      <header className="m-head">
        <div className="m-title-row">
          {editingTitle ? (
            <input className="title-input" value={title} autoFocus onChange={(e) => setTitle(e.target.value)} onBlur={saveTitle} onKeyDown={(e) => e.key === "Enter" && saveTitle()} />
          ) : (
            <h1 onDoubleClick={() => setEditingTitle(true)} title="Double-click to rename">{m.title}</h1>
          )}
          <span className={`status status-${m.status}`}>
            {m.status === "recording" && <span className="rec-dot small" />}
            {busy && <span className="spinner" />}
            {m.status === "done" && !notes ? "Transcript ready" : STATUS_TEXT[m.status]}
            {progress && ` ${progress.done}/${progress.total}`}
          </span>
        </div>
        <div className="m-meta">
          {new Date(m.startedAt).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" })} · {timeLabel(m.startedAt)} ·{" "}
          {m.status === "recording" ? fmtClock(end - m.startedAt) : fmtDuration(lengthMs)}
          {m.app && ` · ${m.app}`}
        </div>
        <div className="m-actions">
          {recording ? (
            <button className="danger" onClick={() => act(() => api.stop())}>Stop notes</button>
          ) : (
            <>
              <button
                className="resume"
                onClick={() => act(() => api.resume(id), "Recording resumed. New speech is added to this meeting.")}
                disabled={busy || otherRecording}
                title={otherRecording ? "Stop the meeting that is being recorded first" : "Keep recording into this meeting"}
              >
                <span className="rec-dot small" /> Resume
              </button>
              {notes ? (
                <button onClick={() => act(() => api.regenerateNotes(id), "Writing new notes…")} disabled={busy || segments.length === 0}>Rewrite notes</button>
              ) : (
                <button className="primary" onClick={() => act(() => api.regenerateNotes(id), "Writing the summary…")} disabled={busy || segments.length === 0}>Write summary</button>
              )}
              {detail.hasAudio && (
                <button onClick={() => act(() => api.improveTranscript(id), "Improving the transcript with the accurate model. This can take a while.")} disabled={busy} title="Re-transcribe the recording with the more accurate model, then rewrite the notes">
                  Improve transcript
                </button>
              )}
              <button onClick={async () => copyText(await api.exportMarkdown(id), "Notes and transcript copied as Markdown.")} disabled={!notes && segments.length === 0}>Copy all</button>
              <button
                className="ghost danger-text"
                onClick={() => {
                  if (confirm("Delete this meeting, its transcript and recording? This cannot be undone.")) api.deleteMeeting(id).then(onDeleted, (e) => onToast(String(e)));
                }}
              >
                Delete
              </button>
            </>
          )}
        </div>
        {m.status === "error" && m.error && <div className="callout error">{m.error}</div>}
        {m.status === "stopped" && m.error && <div className="callout">{m.error}</div>}
      </header>

      <div className="tabs" role="tablist">
        <button role="tab" aria-selected={tab === "thoughts"} className={tab === "thoughts" ? "active" : ""} onClick={() => setTab("thoughts")}>My thoughts</button>
        <button role="tab" aria-selected={tab === "transcript"} className={tab === "transcript" ? "active" : ""} onClick={() => setTab("transcript")}>
          Transcript <span className="count">{segments.length}</span>
        </button>
        <button role="tab" aria-selected={tab === "summary"} className={tab === "summary" ? "active" : ""} onClick={() => setTab("summary")}>
          <span className="sparkle" aria-hidden>✦</span> Summary
        </button>
        {tab === "transcript" && m.hasRefined && (
          <div className="pass-toggle">
            <button className={(pass ?? "refined") === "refined" ? "active" : ""} onClick={() => setPass("refined")}>Improved</button>
            <button className={pass === "live" ? "active" : ""} onClick={() => setPass("live")}>Live</button>
          </div>
        )}
      </div>

      {tab === "thoughts" && (
        <div className="thoughts">
          {notes && !recording && (
            <p className="thoughts-ready">
              Your summary is ready. <button className="link" onClick={() => setTab("summary")}>Check it out →</button>
            </p>
          )}
          <textarea
            className="thoughts-input"
            value={thoughts}
            placeholder={recording ? "Type your own notes while the meeting runs…" : "Your own notes about this meeting…"}
            onChange={(e) => onThoughts(e.target.value)}
            onBlur={() => saveTimer.current && flushThoughts(thoughts)}
          />
          <p className="fineprint">
            Private to you and not included when you copy the summary. The local AI uses them as hints when it writes the notes.
            {thoughtsState === "saving" && " Saving…"}
            {thoughtsState === "saved" && " Saved."}
          </p>
        </div>
      )}

      {tab === "transcript" && (
        <div className="transcript-pane">
          <div className="pane-bar">
            <span className="pane-label">
              {speakers.size === 0 ? "No speakers yet" : [...speakers].join(" + ")} · {fmtClock(lengthMs)}
            </span>
            {searching ? (
              <input className="pane-search" autoFocus placeholder="Search transcript" value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={(e) => e.key === "Escape" && (setQuery(""), setSearching(false))} />
            ) : null}
            <button className="icon-btn" title="Search transcript" aria-pressed={searching} onClick={() => { setSearching((s) => !s); setQuery(""); }}>⌕</button>
            <button className="icon-btn" title="Copy transcript" disabled={segments.length === 0} onClick={() => copyText(transcriptText(), "Transcript copied.")}>⧉</button>
          </div>
          <div
            className="transcript scroll"
            ref={listRef}
            onScroll={(e) => {
              const el = e.currentTarget;
              stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
            }}
          >
            {recording && !showLive ? (
              <div className="placeholder"><p>The live transcript is hidden (Settings › Notetaker). It is still being written and will be here after the meeting.</p></div>
            ) : segments.length === 0 ? (
              <div className="placeholder"><p>{m.status === "recording" ? "Listening… the transcript appears a few seconds after someone speaks." : "No speech was captured."}</p></div>
            ) : visible.length === 0 ? (
              <div className="placeholder"><p>No lines match “{query}”.</p></div>
            ) : (
              groups.map((g) => (
                <div key={g.items[0].id} className={`turn turn-${g.speaker}`}>
                  <div className="turn-head">
                    <span className="turn-who">{g.speaker === "me" ? "You" : "Others"}</span>
                    <span className="turn-time">{fmtClock(g.startMs)}</span>
                  </div>
                  {g.items.map((s) =>
                    editSeg?.id === s.id ? (
                      <div key={s.id} className="bubble editing">
                        <textarea
                          autoFocus
                          value={editSeg.text}
                          onChange={(e) => setEditSeg({ id: s.id, text: e.target.value })}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); saveSegment(); }
                            if (e.key === "Escape") setEditSeg(null);
                          }}
                        />
                        <div className="bubble-edit-actions">
                          <button className="primary" onClick={saveSegment}>Save</button>
                          <button onClick={() => setEditSeg(null)}>Cancel</button>
                        </div>
                      </div>
                    ) : (
                      <div key={s.id} className="bubble">
                        <p>{highlight(s.text, query.trim())}</p>
                        {!recording && (
                          <span className="bubble-actions">
                            <button title="Edit this line" onClick={() => setEditSeg({ id: s.id, text: s.text })}>Edit</button>
                            <button title="Delete this line" onClick={() => act(() => api.deleteSegment(s.id))}>Delete</button>
                          </span>
                        )}
                      </div>
                    ),
                  )}
                </div>
              ))
            )}
            {m.status === "recording" && showLive && (
              <div className="listening" aria-live="polite">
                <span className="pulse" />{" "}
                {activity?.text && now - activity.at < 2500 ? <span className="speaking-now">{activity.text}</span> : "Listening"}
              </div>
            )}
          </div>
        </div>
      )}

      {tab === "summary" && (
        <div className="notes scroll">
          {!notes ? (
            <div className="placeholder">
              {m.status === "recording" ? (
                autoSummary ? (
                  <p>The summary is written when the meeting ends. Use <b>My thoughts</b> to jot down what matters to you.</p>
                ) : (
                  <p>Automatic summaries are off (Settings › Notetaker). After the meeting, click <b>Write summary</b> to get one.</p>
                )
              ) : busy ? (
                <p><span className="spinner" /> {m.status === "summarizing" ? "The local AI is reading the transcript and writing your notes…" : `${STATUS_TEXT[m.status]}…`}</p>
              ) : segments.length > 0 ? (
                <>
                  <p>No summary yet. The local AI can write the summary, key points, decisions and homework from the transcript.</p>
                  <p><button className="primary" onClick={() => act(() => api.regenerateNotes(id), "Writing the summary…")}>Write summary</button></p>
                </>
              ) : (
                <p>No summary: no speech was captured.</p>
              )}
            </div>
          ) : (
            <>
              <div className="pane-bar">
                <span className="pane-label">{readMin} min read</span>
                <button className="icon-btn" title="Copy summary" onClick={async () => copyText(await api.exportMarkdown(id, false), "Summary copied as Markdown.")}>⧉</button>
              </div>
              {busy && <div className="callout subtle"><span className="spinner" /> Updating notes…</div>}
              <section>
                <h2>Overview</h2>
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
      )}
    </div>
  );
}
