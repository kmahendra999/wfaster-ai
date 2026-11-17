import { useEffect, useState } from "react";
import { api, on, type PromptPayload } from "./api";

/**
 * The small always-on-top card in the corner of the screen. The backend shows it, hides it after a while
 * (see `prompt_timeout` in lib.rs) and hides it if it is ever on screen without a message.
 */
export default function Prompt() {
  const [p, setP] = useState<PromptPayload | null>(null);

  useEffect(() => {
    api.prompt().then(setP);
    return on<PromptPayload>("prompt", setP);
  }, []);

  if (!p) return null;
  const close = () => api.hidePrompt();

  let title = "";
  let body = "";
  let actions: [string, () => void, boolean][] = [];
  switch (p.kind) {
    case "detected":
      title = p.video ? "Video playing" : "Meeting detected";
      body = p.video ? `A video is playing in ${p.app}. Take notes for it?` : `${p.app} is using your microphone. Take notes for this meeting?`;
      actions = [
        // The card stays up until notes have started, so a failure (missing model, busy microphone) is shown on it.
        ["Take notes", async () => { try { const id = await api.start(p.app); close(); api.openMeeting(id); } catch (e) { setP({ kind: "error", message: String(e) }); } }, true],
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
    case "transcript":
      // Automatic summaries are off (Settings > Notetaker).
      title = "Transcript ready";
      body = p.title || "Your meeting transcript is ready.";
      actions = [
        ["Write summary", () => { close(); api.regenerateNotes(p.meetingId); api.openMeeting(p.meetingId); }, true],
        ["View", () => { close(); api.openMeeting(p.meetingId); }, false],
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
