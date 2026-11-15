import { useEffect, useState } from "react";
import { api, on, type PromptPayload } from "./api";

const AUTO_HIDE: Record<PromptPayload["kind"], number> = { detected: 45_000, started: 8_000, ready: 20_000, warning: 60_000, error: 20_000 };

/** The small always-on-top card in the corner of the screen. */
export default function Prompt() {
  const [p, setP] = useState<PromptPayload | null>(null);

  useEffect(() => {
    api.prompt().then(setP);
    return on<PromptPayload>("prompt", setP);
  }, []);

  useEffect(() => {
    if (!p) return;
    const t = setTimeout(() => api.hidePrompt(), AUTO_HIDE[p.kind]);
    return () => clearTimeout(t);
  }, [p]);

  if (!p) return null;
  const close = () => api.hidePrompt();

  let title = "";
  let body = "";
  let actions: [string, () => void, boolean][] = [];
  switch (p.kind) {
    case "detected":
      title = "Meeting detected";
      body = `${p.app} is using your microphone. Take notes for this meeting?`;
      actions = [
        ["Take notes", async () => { close(); try { const id = await api.start(p.app); api.openMeeting(id); } catch (e) { setP({ kind: "error", message: String(e) }); } }, true],
        ["Not now", close, false],
      ];
      break;
    case "started":
      title = "Taking notes";
      body = `Recording your ${p.app ? `${p.app} ` : ""}meeting. Notes will be ready when it ends.`;
      actions = [
        ["Open", () => { close(); api.openMeeting(p.meetingId); }, true],
        ["Stop", () => { close(); api.stop(); }, false],
      ];
      break;
    case "ready":
      title = "Notes ready";
      body = p.title || "Your meeting notes are ready.";
      actions = [
        ["View notes", () => { close(); api.openMeeting(p.meetingId); }, true],
        ["Dismiss", close, false],
      ];
      break;
    case "warning":
      title = "Recording ends soon";
      body = p.message;
      actions = [
        ["Stop now", () => { close(); api.stop(); }, false],
        ["Keep going", close, true],
      ];
      break;
    case "error":
      title = "Couldn't start notes";
      body = p.message;
      actions = [["Dismiss", close, true]];
      break;
  }

  return (
    <div className="prompt">
      <div className="prompt-head">
        <span className={`prompt-icon prompt-${p.kind}`} aria-hidden />
        <strong>{title}</strong>
        <button className="x" onClick={close} aria-label="Close">×</button>
      </div>
      <p className="prompt-body">{body}</p>
      <div className="prompt-actions">
        {actions.map(([label, fn, primary]) => (
          <button key={label} className={primary ? "primary" : ""} onClick={fn}>{label}</button>
        ))}
      </div>
    </div>
  );
}
