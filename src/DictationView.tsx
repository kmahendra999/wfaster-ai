import { useCallback, useEffect, useState } from "react";
import { api, dayLabel, hotkeyLabel, on, timeLabel, type Dictation, type Settings } from "./api";

interface Props {
  onToast: (msg: string) => void;
  onSettings: () => void;
}

export default function DictationView({ onToast, onSettings }: Props) {
  const [items, setItems] = useState<Dictation[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);

  const load = useCallback(() => {
    api.dictations().then(setItems);
  }, []);

  useEffect(() => {
    load();
    api.settings().then(setSettings);
    return on("dictation-added", load);
  }, [load]);

  const words = items.reduce((n, d) => n + d.text.split(/\s+/).filter(Boolean).length, 0);
  const minutes = items.reduce((n, d) => n + d.audioMs, 0) / 60000;
  const key = settings ? hotkeyLabel(settings.dictationHotkey) : "Ctrl + Win";

  return (
    <div className="dictation scroll">
      <h1>Dictation</h1>
      {settings && !settings.dictationEnabled ? (
        <div className="callout">
          Dictation is turned off. <button className="link" onClick={onSettings}>Turn it on in Settings</button>
        </div>
      ) : (
        <div className="hero-key">
          <div>
            Hold <kbd>{key}</kbd> and speak in any app. Let go and the text is typed where your cursor is, with grammar and
            punctuation fixed.
          </div>
          <div className="muted small">
            While holding, press <kbd>Space</kbd> for hands-free; press <kbd>{key}</kbd> again to finish. <kbd>Esc</kbd> cancels.
          </div>
        </div>
      )}

      {items.length > 0 && (
        <div className="stats">
          <div><b>{words.toLocaleString()}</b><span>words dictated</span></div>
          <div><b>{minutes < 1 ? "<1" : Math.round(minutes)}</b><span>minutes spoken</span></div>
          <div><b>{items.length}</b><span>dictations</span></div>
        </div>
      )}

      <h2 className="section-title">History</h2>
      {items.length === 0 ? (
        <p className="muted">Nothing yet. Try it now: click into any text box, hold {key} and say a sentence.</p>
      ) : (
        <ul className="dict-list">
          {items.map((d, i) => {
            const newDay = i === 0 || dayLabel(d.createdAt) !== dayLabel(items[i - 1].createdAt);
            return (
              <li key={d.id}>
                {newDay && <div className="group-label">{dayLabel(d.createdAt)}</div>}
                <div className="dict-item">
                  <span className="dict-time">{timeLabel(d.createdAt)}</span>
                  <p className="dict-text" title={d.raw !== d.text ? `Heard: ${d.raw}` : undefined}>{d.text}</p>
                  <span className="dict-actions">
                    <button
                      className="ghost"
                      onClick={async () => {
                        await navigator.clipboard.writeText(d.text);
                        onToast("Copied.");
                      }}
                    >
                      Copy
                    </button>
                    <button className="ghost danger-text" onClick={() => api.deleteDictation(d.id).then(load)}>Delete</button>
                  </span>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
