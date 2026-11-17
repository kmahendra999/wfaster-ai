import { useCallback, useEffect, useRef, useState, type MouseEvent } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, fmtClock, on, type Activity, type Segment, type Status, type TrackActivity } from "./api";

/** Lines kept for the rolling captions; the oldest scroll out of view at the top. */
const KEEP = 8;
/** Activity older than this is stale (the recording ended or the app is busy). */
const ACTIVITY_MS = 1500;

type Speaker = Segment["speaker"];
const WHO: Record<Speaker, string> = { me: "You", others: "Others" };

/**
 * Live captions: a bar on top of the other windows while notes are taken. It shows what is said, line by line,
 * with who said it, and "…" while words are on the way. It folds into a small "Transcribing" chip; a click on the
 * chip opens it again. Drag it anywhere. The backend shows it when notes start and hides it after they stop.
 */
export default function Captions() {
  const [status, setStatus] = useState<Status | null>(null);
  const [lines, setLines] = useState<Segment[]>([]);
  const [activity, setActivity] = useState<(Activity & { at: number }) | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const [ended, setEnded] = useState<number | null>(null);
  /** The summary is written by itself when the meeting ends (Settings > Notetaker). */
  const [summary, setSummary] = useState(true);
  const [now, setNow] = useState(Date.now());
  const meetingRef = useRef<number | null>(null);
  const recordingRef = useRef<Status["recording"]>(null);

  const sync = useCallback(async () => {
    try {
      const [s, c] = await Promise.all([api.status(), api.captions()]);
      setStatus(s);
      setCollapsed(c.collapsed);
      const rec = s.recording;
      if (!rec) return; // ended: keep showing the last lines until the bar goes away
      recordingRef.current = rec;
      setEnded(null);
      if (rec.meetingId !== meetingRef.current) {
        meetingRef.current = rec.meetingId;
        setActivity(null);
        setLines([]);
        const d = await api.meeting(rec.meetingId);
        if (meetingRef.current === rec.meetingId) setLines(d.segments.slice(-KEEP));
      }
    } catch {
      /* the backend is starting; the next event syncs again */
    }
  }, []);

  useEffect(() => {
    sync();
    const offs = [
      on<{ state: "live" | "ended"; summary?: boolean }>("captions", (p) => {
        if (p.state === "ended") {
          setEnded(Date.now());
          setSummary(p.summary ?? true);
          setActivity(null);
        } else sync();
      }),
      on("status-changed", sync),
      on<Segment>("segment", (seg) => {
        if (seg.meetingId !== meetingRef.current) return;
        setLines((l) => (l.some((x) => x.id === seg.id) ? l : [...l, seg].slice(-KEEP)));
      }),
      on<{ meetingId: number; id: number }>("segment-removed", (p) => {
        if (p.meetingId === meetingRef.current) setLines((l) => l.filter((x) => x.id !== p.id));
      }),
      on<Activity>("meeting-activity", (a) => {
        if (a.meetingId === meetingRef.current) setActivity({ ...a, at: Date.now() });
      }),
      on<number>("backlog", (backlog) => setStatus((s) => (s ? { ...s, backlog } : s))),
    ];
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      offs.forEach((o) => o());
      clearInterval(t);
    };
  }, [sync]);

  const fold = (value: boolean) => {
    setCollapsed(value);
    api.setCaptionsCollapsed(value).catch(() => {});
  };

  /** Drag the bar by any part that is not a button; a click without moving runs `onClick`. */
  const dragOrClick = (onClick?: () => void) => (e: MouseEvent) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("button")) return;
    const x0 = e.screenX;
    const y0 = e.screenY;
    const move = (m: globalThis.MouseEvent) => {
      if (Math.abs(m.screenX - x0) + Math.abs(m.screenY - y0) > 4) {
        done();
        getCurrentWindow().startDragging().catch(() => {});
      }
    };
    const up = () => {
      done();
      onClick?.();
    };
    const done = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  const rec = status?.recording ?? recordingRef.current;
  if (!rec) return null;
  const elapsed = (ended ?? now) - rec.startedAt;
  const live = activity && now - activity.at < ACTIVITY_MS ? activity : null;
  const openNotes = () => api.openMeeting(rec.meetingId);

  if (collapsed) {
    return (
      <div className="cc-chip" role="status" title="Show live captions (drag to move)" onMouseDown={dragOrClick(() => fold(false))}>
        <span className={`cc-dot ${ended ? "ended" : ""}`} />
        <span className="cc-chip-text">{ended ? (summary ? "Writing notes…" : "Finishing…") : "Transcribing"}</span>
        {!ended && <Bars a={live && (live.others.level > live.me.level ? live.others : live.me)} />}
        <span className="cc-time">{fmtClock(elapsed)}</span>
        <span className="cc-chip-cc" aria-hidden>CC</span>
      </div>
    );
  }

  // Consecutive lines from the same side read as one caption block.
  const blocks: { speaker: Speaker; text: string; key: number }[] = [];
  for (const s of lines) {
    const last = blocks[blocks.length - 1];
    if (last && last.speaker === s.speaker) last.text += ` ${s.text}`;
    else blocks.push({ speaker: s.speaker, text: s.text, key: s.id });
  }
  // Sides whose words are on the way: "…" after their last line, or a new line for them. On laptop speakers the
  // microphone also hears the others; that echo is dropped from the transcript, so no "You …" while they talk.
  const coming = live && !ended
    ? (["me", "others"] as const).filter((k) => (live[k].speaking || live[k].pending) && !(k === "me" && live.others.speaking))
    : [];
  const lastSpeaker = blocks[blocks.length - 1]?.speaker;
  const extra = coming.filter((k) => k !== lastSpeaker);
  const behind = (status?.backlog ?? 0) > 2;
  const warning = status?.warnings[0];

  return (
    <div className="cc" role="region" aria-label="Live captions">
      <div className="cc-head" onMouseDown={dragOrClick()} title="Drag to move">
        <span className={`cc-dot ${ended ? "ended" : ""}`} />
        <span className="cc-title">
          {ended ? `Meeting ended · ${summary ? "writing your notes" : "finishing the transcript"}` : `Transcribing${rec.app ? ` · ${rec.app}` : ""}`}
        </span>
        <span className="cc-time">{fmtClock(elapsed)}</span>
        {behind && !ended && <span className="cc-behind" title="The transcript is a little behind and will catch up">catching up</span>}
        {!ended && (
          <span className="cc-meters">
            {rec.mic !== false && <Meter side="me" a={live?.me} />}
            <Meter side="others" a={live?.others} />
          </span>
        )}
        <span className="cc-actions">
          <button onClick={openNotes} title="Open this meeting in wfaster">Open</button>
          {!ended && <button className="cc-stop" onClick={() => api.stop()} title="Stop taking notes">Stop</button>}
          <button className="cc-icon" onClick={() => fold(true)} title="Make small" aria-label="Make the captions small">–</button>
        </span>
      </div>
      <div className="cc-lines" aria-live="polite" onMouseDown={dragOrClick()}>
        {blocks.length === 0 && coming.length === 0 ? (
          <p className={`cc-hint ${warning ? "cc-warn" : ""}`}>
            {warning ?? (ended ? "No speech was captured." : "Listening… captions appear a few seconds after someone speaks.")}
          </p>
        ) : (
          <>
            {blocks.map((b, i) => (
              <p key={b.key} className={`cc-line cc-${b.speaker}`}>
                <span className="cc-who">{WHO[b.speaker]}</span>
                {b.text}
                {i === blocks.length - 1 && coming.includes(b.speaker) && <Dots />}
              </p>
            ))}
            {extra.map((k) => (
              <p key={k} className={`cc-line cc-${k}`}>
                <span className="cc-who">{WHO[k]}</span>
                <Dots />
              </p>
            ))}
          </>
        )}
      </div>
    </div>
  );
}

function Dots() {
  return (
    <span className="cc-typing" aria-label="words on the way">
      <i />
      <i />
      <i />
    </span>
  );
}

const STEPS = [0.08, 0.2, 0.38, 0.6];

function Bars({ a }: { a: TrackActivity | null | undefined }) {
  const level = a?.level ?? 0;
  return (
    <span className="cc-bars" aria-hidden>
      {STEPS.map((t) => (
        <i key={t} className={level > t ? "on" : ""} />
      ))}
    </span>
  );
}

function Meter({ side, a }: { side: Speaker; a: TrackActivity | undefined }) {
  return (
    <span className={`cc-meter cc-${side} ${a?.speaking ? "talking" : ""}`} title={`${WHO[side]}: ${side === "me" ? "your microphone" : "the computer's sound"}`}>
      {WHO[side]}
      <Bars a={a} />
    </span>
  );
}
