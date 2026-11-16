import { useCallback, useEffect, useMemo, useState } from "react";
import { api, dayLabel, hotkeyLabel, on, timeLabel, type Dictation, type DictWord, type Settings, type Snippet } from "./api";

interface Props {
  onToast: (msg: string) => void;
  onSettings: () => void;
}

type Tab = "history" | "dictionary" | "snippets";

export default function DictationView({ onToast, onSettings }: Props) {
  const [items, setItems] = useState<Dictation[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [tab, setTab] = useState<Tab>("history");
  const [query, setQuery] = useState("");

  const load = useCallback(() => {
    api.dictations().then(setItems);
  }, []);

  useEffect(() => {
    load();
    api.settings().then(setSettings);
    return on("dictation-added", load);
  }, [load]);

  /** Saves the dictionary or snippets (the rest of the settings are re-read first, so nothing else is undone). */
  const saveLists = async (patch: Pick<Partial<Settings>, "dictionary" | "snippets">) => {
    try {
      const next = { ...(await api.settings()), ...patch };
      await api.saveSettings(next);
      setSettings(next);
    } catch (e) {
      onToast(String(e));
    }
  };

  const words = items.reduce((n, d) => n + d.text.split(/\s+/).filter(Boolean).length, 0);
  const minutes = items.reduce((n, d) => n + d.audioMs, 0) / 60000;
  const wpm = minutes > 0.2 ? Math.round(words / minutes) : null;
  const key = settings ? hotkeyLabel(settings) : "Ctrl + Win";
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    return q ? items.filter((d) => d.text.toLowerCase().includes(q) || d.raw.toLowerCase().includes(q)) : items;
  }, [items, query]);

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
            {settings?.pasteLastShortcut && (
              <> <kbd>Alt + Shift + Z</kbd> types your last dictation again.</>
            )}
          </div>
        </div>
      )}

      {items.length > 0 && (
        <div className="stats stats-4">
          <div><b>{words.toLocaleString()}</b><span>words dictated</span></div>
          <div><b>{wpm ?? "–"}</b><span>words per minute</span></div>
          <div><b>{minutes < 1 ? "<1" : Math.round(minutes)}</b><span>minutes spoken</span></div>
          <div><b>{items.length}</b><span>dictations</span></div>
        </div>
      )}

      <div className="tabs tabs-flush" role="tablist">
        <button role="tab" aria-selected={tab === "history"} className={tab === "history" ? "active" : ""} onClick={() => setTab("history")}>History</button>
        <button role="tab" aria-selected={tab === "dictionary"} className={tab === "dictionary" ? "active" : ""} onClick={() => setTab("dictionary")}>
          Dictionary{settings?.dictionary.length ? ` · ${settings.dictionary.length}` : ""}
        </button>
        <button role="tab" aria-selected={tab === "snippets"} className={tab === "snippets" ? "active" : ""} onClick={() => setTab("snippets")}>
          Snippets{settings?.snippets.length ? ` · ${settings.snippets.length}` : ""}
        </button>
      </div>

      {tab === "history" && (
        <>
          {items.length > 0 && (
            <input
              type="search"
              className="list-search"
              placeholder="Search past dictations"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Escape" && setQuery("")}
              aria-label="Search past dictations"
            />
          )}
          {items.length === 0 ? (
            <p className="muted">Nothing yet. Try it now: click into any text box, hold {key} and say a sentence.</p>
          ) : shown.length === 0 ? (
            <p className="muted">No dictation contains “{query.trim()}”.</p>
          ) : (
            <ul className="dict-list">
              {shown.map((d, i) => {
                const newDay = i === 0 || dayLabel(d.createdAt) !== dayLabel(shown[i - 1].createdAt);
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
        </>
      )}

      {tab === "dictionary" && settings && (
        <DictionaryTab words={settings.dictionary} onSave={(dictionary) => saveLists({ dictionary })} onToast={onToast} />
      )}
      {tab === "snippets" && settings && (
        <SnippetsTab snippets={settings.snippets} onSave={(snippets) => saveLists({ snippets })} onToast={onToast} />
      )}
    </div>
  );
}

function DictionaryTab({ words, onSave, onToast }: { words: DictWord[]; onSave: (w: DictWord[]) => void; onToast: (m: string) => void }) {
  const [word, setWord] = useState("");
  const [heard, setHeard] = useState("");

  const add = () => {
    const w = word.trim().replace(/\s+/g, " ");
    if (!w) return;
    const h = heard.split(",").map((x) => x.trim()).filter(Boolean).join(", ");
    const rest = words.filter((x) => x.word.toLowerCase() !== w.toLowerCase());
    onSave([{ word: w, heard: h }, ...rest]);
    onToast(`“${w}” added. Dictations and meeting transcripts will spell it this way.`);
    setWord("");
    setHeard("");
  };

  return (
    <div className="vocab">
      <p className="muted small">
        Names, places and words wfaster should spell your way, in dictation and meeting transcripts. If speech-to-text keeps
        writing something else (Mira for Meera, whisper flow for Wispr Flow), put that in “Heard as”.
      </p>
      <form
        className="vocab-add"
        onSubmit={(e) => {
          e.preventDefault();
          add();
        }}
      >
        <input placeholder="Word or name, e.g. Meera" value={word} onChange={(e) => setWord(e.target.value)} aria-label="Word or name" />
        <input placeholder="Heard as (optional), e.g. Mira, Mera" value={heard} onChange={(e) => setHeard(e.target.value)} aria-label="Heard as" />
        <button className="primary" type="submit" disabled={!word.trim()}>Add</button>
      </form>
      {words.length === 0 ? (
        <p className="muted">No words yet.</p>
      ) : (
        <ul className="vocab-list">
          {words.map((w) => (
            <li key={w.word}>
              <span className="vocab-word">{w.word}</span>
              <span className="muted small">{w.heard ? `heard as ${w.heard}` : ""}</span>
              <button className="ghost danger-text" onClick={() => onSave(words.filter((x) => x !== w))} aria-label={`Remove ${w.word}`}>
                Remove
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function SnippetsTab({ snippets, onSave, onToast }: { snippets: Snippet[]; onSave: (s: Snippet[]) => void; onToast: (m: string) => void }) {
  const [trigger, setTrigger] = useState("");
  const [text, setText] = useState("");

  const add = () => {
    const t = trigger.trim().replace(/\s+/g, " ");
    if (!t || !text.trim()) return;
    const rest = snippets.filter((x) => x.trigger.toLowerCase() !== t.toLowerCase());
    onSave([{ trigger: t, text }, ...rest]);
    onToast(`Say “${t}” while dictating and wfaster types the saved text.`);
    setTrigger("");
    setText("");
  };

  return (
    <div className="vocab">
      <p className="muted small">
        Say a short phrase while dictating and wfaster types the saved text instead: a link, your address, an email
        signature, a prompt you use often.
      </p>
      <form
        className="vocab-add snippet-add"
        onSubmit={(e) => {
          e.preventDefault();
          add();
        }}
      >
        <input placeholder="When I say, e.g. my LinkedIn" value={trigger} onChange={(e) => setTrigger(e.target.value)} aria-label="Phrase to say" />
        <textarea placeholder="Type this, e.g. https://linkedin.com/in/your-name" value={text} onChange={(e) => setText(e.target.value)} rows={3} aria-label="Text to type" />
        <button className="primary" type="submit" disabled={!trigger.trim() || !text.trim()}>Add</button>
      </form>
      {snippets.length === 0 ? (
        <p className="muted">No snippets yet.</p>
      ) : (
        <ul className="vocab-list">
          {snippets.map((s) => (
            <li key={s.trigger}>
              <span className="vocab-word">“{s.trigger}”</span>
              <span className="snippet-text">{s.text}</span>
              <button className="ghost danger-text" onClick={() => onSave(snippets.filter((x) => x !== s))} aria-label={`Remove ${s.trigger}`}>
                Remove
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
