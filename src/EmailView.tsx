import { useCallback, useEffect, useMemo, useState } from "react";
import {
  api,
  dayLabel,
  MAIL_PERIODS,
  on,
  timeLabel,
  type MailAccount,
  type MailItem,
  type MailProgress,
  type MailProvider,
} from "./api";

interface Props {
  onToast: (msg: string) => void;
}

const PROVIDERS: { id: MailProvider; button: string; covers: string }[] = [
  { id: "google", button: "Connect Gmail", covers: "Gmail and Google Mail, also Google Workspace" },
  { id: "microsoft", button: "Connect Outlook", covers: "Outlook, Hotmail, Live and MSN, also work Microsoft 365" },
];

const providerName = (p: MailProvider) => (p === "google" ? "Gmail" : "Outlook");
const sender = (m: MailItem) => m.fromName || m.fromEmail || "Unknown sender";
const when = (ts: number) => `${dayLabel(ts)}, ${timeLabel(ts)}`;

/**
 * Email actions: reads the inbox of the connected Gmail and Outlook accounts for a period and lists what to do.
 * Sign-in is Google's and Microsoft's own (in the default browser), read-only; the local AI sorts the mail.
 */
export default function EmailView({ onToast }: Props) {
  const [accounts, setAccounts] = useState<MailAccount[]>([]);
  const [setup, setSetup] = useState<Record<MailProvider, boolean> | null>(null);
  const [period, setPeriod] = useState<string | null>(null);
  const [items, setItems] = useState<MailItem[]>([]);
  const [progress, setProgress] = useState<MailProgress | null>(null);
  const [signingIn, setSigningIn] = useState<MailProvider | null>(null);
  const [showSkipped, setShowSkipped] = useState(false);

  const loadAccounts = useCallback(() => {
    api.mailAccounts().then(setAccounts).catch(() => {});
  }, []);

  useEffect(() => {
    loadAccounts();
    api.mailSetup().then(setSetup).catch(() => {});
    api.mailProgress().then(setProgress).catch(() => {});
    api.settings().then((s) => setPeriod(MAIL_PERIODS.some(([p]) => p === s.mailPeriod) ? s.mailPeriod : "2d")).catch(() => setPeriod("2d"));
    const offs = [on<MailProgress>("mail-progress", setProgress), on("mail-accounts", loadAccounts)];
    return () => offs.forEach((o) => o());
  }, [loadAccounts]);

  useEffect(() => {
    if (!period) return;
    const load = () => api.mailItems(period).then(setItems).catch(() => {});
    load();
    return on("mail-items", load);
  }, [period]);

  const running = !!progress?.running;

  const connect = async (provider: MailProvider) => {
    setSigningIn(provider);
    try {
      const a = await api.mailConnect(provider);
      onToast(`Connected ${a.email}.`);
      loadAccounts();
    } catch (e) {
      if (!String(e).includes("cancelled")) onToast(String(e));
    } finally {
      setSigningIn(null);
    }
  };

  const disconnect = async (a: MailAccount) => {
    if (!confirm(`Disconnect ${a.email}? wfaster forgets its sign-in and the sorted mail on this PC. Your mailbox is not changed.`)) return;
    try {
      await api.mailDisconnect(a.id);
      loadAccounts();
    } catch (e) {
      onToast(String(e));
    }
  };

  const read = async () => {
    if (!period) return;
    try {
      await api.mailRead(period);
    } catch (e) {
      onToast(String(e));
    }
  };

  const toggle = async (m: MailItem, index: number, done: boolean) => {
    setItems((list) =>
      list.map((x) =>
        x === m ? { ...x, analysis: { ...x.analysis, actions: x.analysis.actions.map((a, i) => (i === index ? { ...a, done } : a)) } } : x,
      ),
    );
    try {
      await api.mailActionDone(m.accountId, m.msgId, index, done);
    } catch (e) {
      onToast(String(e));
    }
  };

  const open = (m: MailItem) => api.mailOpen(m.link).catch((e) => onToast(String(e)));

  const { todo, info, skipped, openCount } = useMemo(() => {
    const todo = items.filter((m) => m.analysis?.kind === "action");
    return {
      todo,
      info: items.filter((m) => m.analysis?.kind === "info"),
      skipped: items.filter((m) => m.analysis?.kind === "skip"),
      openCount: todo.reduce((n, m) => n + m.analysis.actions.filter((a) => !a.done).length, 0),
    };
  }, [items]);

  const copy = () => {
    const lines: string[] = [`Email actions — ${MAIL_PERIODS.find(([p]) => p === period)?.[1] ?? ""}`, "", `To do (${openCount})`];
    for (const m of todo) {
      for (const a of m.analysis.actions) {
        lines.push(`- [${a.done ? "x" : " "}] ${a.task}${a.due ? ` (${a.due})` : ""} — ${sender(m)}: ${m.subject}`);
      }
    }
    lines.push("", `For your information (${info.length})`);
    for (const m of info) lines.push(`- ${m.analysis.summary}`);
    navigator.clipboard.writeText(lines.join("\n")).then(() => onToast("Copied the list."), () => onToast("Could not copy."));
  };

  const noSetup = setup && !setup.google && !setup.microsoft;
  const stageText =
    progress?.stage === "fetch"
      ? `Reading the inbox${progress.account ? ` of ${progress.account}` : ""}…`
      : progress?.stage === "sort"
        ? `The local AI is sorting mail ${Math.min(progress.done + 1, progress.total)} of ${progress.total}…`
        : "";

  return (
    <div className="email scroll">
      <h1>Email actions</h1>
      <p className="muted">
        wfaster reads your inbox and lists what you need to do, what is just for your information, and what you can skip. Sign-in
        is Google's or Microsoft's own, with read-only access: nothing in your mailbox changes. The sorting is done by the AI on this
        PC.
      </p>

      {noSetup && (
        <div className="callout">
          Email sign-in is not set up in this copy of wfaster yet. It needs wfaster's Google and Microsoft app IDs, which come with an
          update.
        </div>
      )}

      <section className="card mail-accounts">
        <h2>Mailboxes</h2>
        {accounts.length === 0 && <p className="muted small">No mailbox connected yet.</p>}
        {accounts.map((a) => (
          <div className="mail-account" key={a.id}>
            <span className={`mail-badge mail-${a.provider}`}>{providerName(a.provider)}</span>
            <span className="mail-address">{a.email}</span>
            {a.needsSignIn && <span className="chip chip-due">Sign in again</span>}
            <span className="spacer" />
            {a.needsSignIn && (
              <button onClick={() => connect(a.provider)} disabled={!!signingIn || running}>Connect again</button>
            )}
            <button className="ghost danger-text" onClick={() => disconnect(a)} disabled={running}>Disconnect</button>
          </div>
        ))}
        {signingIn ? (
          <div className="callout subtle">
            Finish signing in to {providerName(signingIn)} in your browser, then come back here.
            <button className="link" onClick={() => api.mailCancelSignIn()}>Cancel</button>
          </div>
        ) : (
          <div className="mail-connect">
            {PROVIDERS.map((p) => (
              <button key={p.id} onClick={() => connect(p.id)} disabled={setup ? !setup[p.id] : true} title={p.covers}>
                {p.button}
              </button>
            ))}
            <span className="muted small">Gmail also covers Google Mail and Google Workspace; Outlook covers Hotmail, Live and MSN.</span>
          </div>
        )}
      </section>

      <div className="mail-toolbar">
        <select value={period ?? "2d"} onChange={(e) => setPeriod(e.target.value)} disabled={running} aria-label="Which mail to read">
          {MAIL_PERIODS.map(([v, label]) => (
            <option key={v} value={v}>{label}</option>
          ))}
        </select>
        {running ? (
          <button onClick={() => api.mailStop()}>Stop</button>
        ) : (
          <button className="primary" onClick={read} disabled={accounts.length === 0}>Read my email</button>
        )}
        {items.length > 0 && !running && <button className="ghost" onClick={copy}>Copy list</button>}
      </div>

      {running && (
        <div className="mail-progress" role="status">
          <span>{stageText}</span>
          {progress?.stage === "sort" && progress.total > 0 && (
            <span className="bar"><i style={{ width: `${(100 * progress.done) / progress.total}%` }} /></span>
          )}
        </div>
      )}
      {!running && progress?.error && <div className="callout error">{progress.error}</div>}
      {progress?.problems.map((p) => (
        <div className="callout" key={p}>Could not read {p}</div>
      ))}
      {progress?.capped && <p className="muted small">Only the newest 300 mails of each mailbox were read for this period.</p>}

      {items.length === 0 && !running && accounts.length > 0 && (
        <p className="muted">Nothing sorted for this period yet. Click Read my email.</p>
      )}

      {todo.length > 0 && (
        <section className="mail-section">
          <h2>To do <span className="count">{openCount} open</span></h2>
          <ul className="homework">
            {todo.flatMap((m) =>
              m.analysis.actions.map((a, i) => (
                <li key={`${m.accountId}-${m.msgId}-${i}`} className={a.done ? "done" : ""}>
                  <label>
                    <input type="checkbox" checked={!!a.done} onChange={() => toggle(m, i, !a.done)} />
                    <span className="mail-task">
                      <span className="task">{a.task}</span>
                      <span className="mail-meta">{sender(m)} · {m.subject || "(no subject)"} · {when(m.receivedAt)}</span>
                    </span>
                  </label>
                  <span className="hw-meta">
                    {a.due && <span className="chip chip-due">{a.due}</span>}
                    {m.link && <button className="ghost mail-open" onClick={() => open(m)}>Open</button>}
                  </span>
                </li>
              )),
            )}
          </ul>
        </section>
      )}

      {info.length > 0 && (
        <section className="mail-section">
          <h2>For your information <span className="count">{info.length}</span></h2>
          <ul className="mail-list">
            {info.map((m) => (
              <li key={`${m.accountId}-${m.msgId}`}>
                <span className="mail-task">
                  <span>{m.analysis.summary}</span>
                  <span className="mail-meta">{sender(m)} · {m.subject || "(no subject)"} · {when(m.receivedAt)}</span>
                </span>
                {m.link && <button className="ghost mail-open" onClick={() => open(m)}>Open</button>}
              </li>
            ))}
          </ul>
        </section>
      )}

      {skipped.length > 0 && (
        <section className="mail-section">
          <button className="link" onClick={() => setShowSkipped((s) => !s)}>
            {showSkipped ? "Hide" : "Show"} {skipped.length} skipped (promotions, newsletters and notifications)
          </button>
          {showSkipped && (
            <ul className="mail-list mail-skipped">
              {skipped.map((m) => (
                <li key={`${m.accountId}-${m.msgId}`}>
                  <span className="mail-task">
                    <span>{m.subject || "(no subject)"}</span>
                    <span className="mail-meta">{sender(m)} · {when(m.receivedAt)}</span>
                  </span>
                  {m.link && <button className="ghost mail-open" onClick={() => open(m)}>Open</button>}
                </li>
              ))}
            </ul>
          )}
        </section>
      )}
    </div>
  );
}
