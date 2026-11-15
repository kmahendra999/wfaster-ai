import { useEffect, useRef, useState } from "react";
import { on } from "./api";

type PillState = "hidden" | "recording" | "handsfree" | "processing" | "error";

const BARS = 14;

/** The floating capsule shown while dictating. It never takes keyboard focus. */
export default function Pill() {
  const [state, setState] = useState<PillState>("hidden");
  const [message, setMessage] = useState<string | null>(null);
  const [levels, setLevels] = useState<number[]>(() => Array(BARS).fill(0));
  const levelRef = useRef(levels);

  useEffect(() => {
    const offs = [
      on<{ state: PillState; message: string | null }>("dictation", (p) => {
        setState(p.state);
        setMessage(p.message);
        if (p.state === "recording") {
          levelRef.current = Array(BARS).fill(0);
          setLevels(levelRef.current);
        }
      }),
      on<number>("dictation-level", (lvl) => {
        levelRef.current = [...levelRef.current.slice(1), lvl];
        setLevels(levelRef.current);
      }),
    ];
    return () => offs.forEach((o) => o());
  }, []);

  if (state === "hidden") return null;

  return (
    <div className={`pill pill-${state}`} role="status">
      {(state === "recording" || state === "handsfree") && (
        <>
          <span className="pill-dot" />
          <span className="pill-bars" aria-hidden>
            {levels.map((l, i) => (
              <span key={i} style={{ height: `${Math.max(3, Math.round(l * 26))}px` }} />
            ))}
          </span>
          <span className="pill-text">{state === "handsfree" ? "Hands-free" : "Listening"}</span>
        </>
      )}
      {state === "processing" && (
        <>
          <span className="spinner" />
          <span className="pill-text">Writing…</span>
        </>
      )}
      {state === "error" && <span className="pill-text pill-error">{message}</span>}
    </div>
  );
}
