//! Local SQLite store for meetings, transcript segments and settings.
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

pub struct Db(Mutex<Connection>);

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Meeting {
    pub id: i64,
    pub title: String,
    pub app: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    /// recording | transcribing | summarizing | refining | done | stopped | error
    pub status: String,
    pub notes: Option<serde_json::Value>,
    pub error: Option<String>,
    pub has_refined: bool,
    /// "My thoughts": the user's private notepad for this meeting.
    pub user_notes: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub id: i64,
    pub meeting_id: i64,
    /// "me" (microphone) or "others" (computer audio)
    pub speaker: String,
    /// "live" or "refined"
    pub pass: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meetings (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  app TEXT,
  started_at INTEGER NOT NULL,
  ended_at INTEGER,
  status TEXT NOT NULL,
  notes_json TEXT,
  error TEXT
);
CREATE TABLE IF NOT EXISTS segments (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
  speaker TEXT NOT NULL,
  pass TEXT NOT NULL DEFAULT 'live',
  start_ms INTEGER NOT NULL,
  end_ms INTEGER NOT NULL,
  text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_segments_meeting ON segments(meeting_id, pass, start_ms);
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS dictations (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  created_at INTEGER NOT NULL,
  raw TEXT NOT NULL,
  text TEXT NOT NULL,
  audio_ms INTEGER NOT NULL,
  took_ms INTEGER NOT NULL
);
-- Email actions: connected mailboxes. `secret` is the lasting sign-in, encrypted with Windows DPAPI.
CREATE TABLE IF NOT EXISTS mail_accounts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider TEXT NOT NULL,
  email TEXT NOT NULL,
  name TEXT NOT NULL DEFAULT '',
  secret BLOB NOT NULL,
  added_at INTEGER NOT NULL,
  needs_sign_in INTEGER NOT NULL DEFAULT 0,
  UNIQUE (provider, email)
);
-- Mail the AI has sorted: who, subject, link and the AI's summary and actions (never the mail text).
CREATE TABLE IF NOT EXISTS mail_items (
  account_id INTEGER NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
  msg_id TEXT NOT NULL,
  received_at INTEGER NOT NULL,
  from_name TEXT NOT NULL,
  from_email TEXT NOT NULL,
  subject TEXT NOT NULL,
  link TEXT NOT NULL,
  unread INTEGER NOT NULL,
  analysis_json TEXT NOT NULL,
  PRIMARY KEY (account_id, msg_id)
);
CREATE INDEX IF NOT EXISTS idx_mail_items_time ON mail_items(received_at);
"#;

/// A connected mailbox (without its saved sign-in).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MailAccount {
    pub id: i64,
    /// "google" | "microsoft"
    pub provider: String,
    pub email: String,
    pub name: String,
    pub added_at: i64,
    /// The provider ended wfaster's access: the user has to connect again.
    pub needs_sign_in: bool,
}

/// One sorted mail. `analysis`: { kind, summary, actions: [{ task, due, done }], by }.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MailItem {
    pub account_id: i64,
    pub msg_id: String,
    pub received_at: i64,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub link: String,
    pub unread: bool,
    pub analysis: serde_json::Value,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Dictation {
    pub id: i64,
    pub created_at: i64,
    pub raw: String,
    pub text: String,
    pub audio_ms: i64,
    pub took_ms: i64,
}

fn row_to_meeting(r: &rusqlite::Row) -> rusqlite::Result<Meeting> {
    let notes: Option<String> = r.get(6)?;
    Ok(Meeting {
        id: r.get(0)?,
        title: r.get(1)?,
        app: r.get(2)?,
        started_at: r.get(3)?,
        ended_at: r.get(4)?,
        status: r.get(5)?,
        notes: notes.and_then(|s| serde_json::from_str(&s).ok()),
        error: r.get(7)?,
        has_refined: r.get::<_, i64>(8)? > 0,
        user_notes: r.get(9)?,
    })
}

const MEETING_COLS: &str = "id, title, app, started_at, ended_at, status, notes_json, error, \
    (SELECT COUNT(*) FROM segments s WHERE s.meeting_id = meetings.id AND s.pass = 'refined'), user_notes";

/// Columns added after the first release; existing databases get them on open.
const MIGRATIONS: &[(&str, &str)] = &[
    ("user_notes", "ALTER TABLE meetings ADD COLUMN user_notes TEXT NOT NULL DEFAULT ''"),
    // 1 once the user renamed the meeting: rewriting the notes then keeps their title.
    ("title_by_user", "ALTER TABLE meetings ADD COLUMN title_by_user INTEGER NOT NULL DEFAULT 0"),
];

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        let cols: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('meetings')")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for (col, sql) in MIGRATIONS {
            if !cols.iter().any(|c| c == col) {
                conn.execute(sql, [])?;
            }
        }
        // Anything still "in progress" was interrupted by an app exit or crash; `take_interrupted` finishes them.
        conn.execute(
            "UPDATE meetings SET status = 'stopped', error = 'interrupted', ended_at = COALESCE(ended_at, \
             started_at + COALESCE((SELECT MAX(end_ms) FROM segments s WHERE s.meeting_id = meetings.id), 0)) \
             WHERE status IN ('recording', 'transcribing', 'summarizing', 'refining')",
            [],
        )?;
        Ok(Db(Mutex::new(conn)))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn create_meeting(&self, title: &str, app: Option<&str>, started_at: i64) -> Result<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO meetings (title, app, started_at, status) VALUES (?1, ?2, ?3, 'recording')",
            params![title, app, started_at],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn set_status(&self, id: i64, status: &str, error: Option<&str>) -> Result<()> {
        self.conn().execute("UPDATE meetings SET status = ?2, error = ?3 WHERE id = ?1", params![id, status, error])?;
        Ok(())
    }

    pub fn set_ended(&self, id: i64, ended_at: i64) -> Result<()> {
        self.conn().execute("UPDATE meetings SET ended_at = ?2 WHERE id = ?1", params![id, ended_at])?;
        Ok(())
    }

    pub fn set_notes(&self, id: i64, notes: &serde_json::Value) -> Result<()> {
        self.conn().execute(
            "UPDATE meetings SET notes_json = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(notes)?],
        )?;
        Ok(())
    }

    pub fn set_user_notes(&self, id: i64, text: &str) -> Result<()> {
        self.conn().execute("UPDATE meetings SET user_notes = ?2 WHERE id = ?1", params![id, text])?;
        Ok(())
    }

    /// Resume: the meeting is recording again until the next stop.
    /// Meetings whose notes were never written because wfaster quit or crashed during or right after them.
    pub fn take_interrupted(&self) -> Result<Vec<i64>> {
        let c = self.conn();
        let ids = c
            .prepare("SELECT id FROM meetings WHERE status = 'stopped' AND error = 'interrupted' ORDER BY id")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        c.execute("UPDATE meetings SET error = NULL WHERE status = 'stopped' AND error = 'interrupted'", [])?;
        Ok(ids)
    }

    /// Resume after "Improve transcript": the improved transcript becomes the one new speech is added to (new
    /// lines are live lines, and a meeting with improved lines would otherwise only ever show those).
    pub fn promote_refined(&self, id: i64) -> Result<()> {
        let c = self.conn();
        let refined: i64 =
            c.query_row("SELECT COUNT(*) FROM segments WHERE meeting_id = ?1 AND pass = 'refined'", params![id], |r| r.get(0))?;
        if refined > 0 {
            c.execute("DELETE FROM segments WHERE meeting_id = ?1 AND pass = 'live'", params![id])?;
            c.execute("UPDATE segments SET pass = 'live' WHERE meeting_id = ?1 AND pass = 'refined'", params![id])?;
        }
        Ok(())
    }

    /// The user's own title (from the meeting page): kept when the notes are written again.
    pub fn rename_by_user(&self, id: i64, title: &str) -> Result<()> {
        self.conn().execute("UPDATE meetings SET title = ?2, title_by_user = 1 WHERE id = ?1", params![id, title])?;
        Ok(())
    }

    /// Notes started by hand turned out to be for a call in `app`: remember the app, and name the meeting after it
    /// unless it already has a real name.
    pub fn adopt_app(&self, id: i64, app: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE meetings SET app = ?2, title = CASE WHEN title_by_user = 0 AND title = 'Meeting notes' THEN ?3 ELSE title END WHERE id = ?1",
            params![id, app, format!("{app} meeting")],
        )?;
        Ok(())
    }

    pub fn title_by_user(&self, id: i64) -> Result<bool> {
        let v: i64 = self.conn().query_row("SELECT title_by_user FROM meetings WHERE id = ?1", params![id], |r| r.get(0))?;
        Ok(v != 0)
    }

    pub fn reopen(&self, id: i64) -> Result<()> {
        self.conn().execute("UPDATE meetings SET status = 'recording', ended_at = NULL, error = NULL WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Meeting ids whose title, notes, "My thoughts" or transcript contain `query` (case-insensitive).
    pub fn search_meetings(&self, query: &str) -> Result<Vec<i64>> {
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let like = format!("%{escaped}%");
        let c = self.conn();
        let mut st = c.prepare(
            "SELECT id FROM meetings m WHERE m.title LIKE ?1 ESCAPE '\\' \
             OR EXISTS (SELECT 1 FROM json_tree(m.notes_json) j WHERE j.type = 'text' \
                        AND j.key NOT IN ('transcriptPass', 'model') AND j.value LIKE ?1 ESCAPE '\\') \
             OR m.user_notes LIKE ?1 ESCAPE '\\' \
             OR EXISTS (SELECT 1 FROM segments s WHERE s.meeting_id = m.id AND s.text LIKE ?1 ESCAPE '\\') \
             ORDER BY m.started_at DESC",
        )?;
        let ids = st.query_map(params![like], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(ids)
    }

    pub fn rename(&self, id: i64, title: &str) -> Result<()> {
        self.conn().execute("UPDATE meetings SET title = ?2 WHERE id = ?1", params![id, title])?;
        Ok(())
    }

    pub fn delete_meeting(&self, id: i64) -> Result<()> {
        let c = self.conn();
        c.execute("DELETE FROM segments WHERE meeting_id = ?1", params![id])?;
        c.execute("DELETE FROM meetings WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn add_segment(&self, meeting_id: i64, speaker: &str, pass: &str, start_ms: i64, end_ms: i64, text: &str) -> Result<Segment> {
        let c = self.conn();
        c.execute(
            "INSERT INTO segments (meeting_id, speaker, pass, start_ms, end_ms, text) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![meeting_id, speaker, pass, start_ms, end_ms, text],
        )?;
        Ok(Segment {
            id: c.last_insert_rowid(),
            meeting_id,
            speaker: speaker.into(),
            pass: pass.into(),
            start_ms,
            end_ms,
            text: text.into(),
        })
    }

    pub fn delete_segment(&self, id: i64) -> Result<()> {
        self.conn().execute("DELETE FROM segments WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn update_segment_text(&self, id: i64, text: &str) -> Result<()> {
        self.conn().execute("UPDATE segments SET text = ?2 WHERE id = ?1", params![id, text])?;
        Ok(())
    }

    pub fn segment_meeting(&self, id: i64) -> Result<Option<i64>> {
        Ok(self.conn().query_row("SELECT meeting_id FROM segments WHERE id = ?1", params![id], |r| r.get(0)).optional()?)
    }

    pub fn clear_segments(&self, meeting_id: i64, pass: &str) -> Result<()> {
        self.conn().execute("DELETE FROM segments WHERE meeting_id = ?1 AND pass = ?2", params![meeting_id, pass])?;
        Ok(())
    }

    pub fn list_meetings(&self) -> Result<Vec<Meeting>> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {MEETING_COLS} FROM meetings ORDER BY started_at DESC"))?;
        let rows = st.query_map([], row_to_meeting)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_meeting(&self, id: i64) -> Result<Option<Meeting>> {
        let c = self.conn();
        let m = c
            .query_row(&format!("SELECT {MEETING_COLS} FROM meetings WHERE id = ?1"), params![id], row_to_meeting)
            .optional()?;
        Ok(m)
    }

    /// The best transcript available: refined if it exists, otherwise live.
    pub fn segments(&self, meeting_id: i64, pass: Option<&str>) -> Result<Vec<Segment>> {
        let c = self.conn();
        let pass = match pass {
            Some(p) => p.to_string(),
            None => {
                let refined: i64 = c.query_row(
                    "SELECT COUNT(*) FROM segments WHERE meeting_id = ?1 AND pass = 'refined'",
                    params![meeting_id],
                    |r| r.get(0),
                )?;
                if refined > 0 { "refined".into() } else { "live".into() }
            }
        };
        let mut st = c.prepare(
            "SELECT id, meeting_id, speaker, pass, start_ms, end_ms, text FROM segments \
             WHERE meeting_id = ?1 AND pass = ?2 ORDER BY start_ms, id",
        )?;
        let rows = st
            .query_map(params![meeting_id, pass], |r| {
                Ok(Segment {
                    id: r.get(0)?,
                    meeting_id: r.get(1)?,
                    speaker: r.get(2)?,
                    pass: r.get(3)?,
                    start_ms: r.get(4)?,
                    end_ms: r.get(5)?,
                    text: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn add_dictation(&self, raw: &str, text: &str, audio_ms: i64, took_ms: i64) -> Result<()> {
        self.conn().execute(
            "INSERT INTO dictations (created_at, raw, text, audio_ms, took_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![chrono::Utc::now().timestamp_millis(), raw, text, audio_ms, took_ms],
        )?;
        Ok(())
    }

    pub fn list_dictations(&self, limit: i64) -> Result<Vec<Dictation>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT id, created_at, raw, text, audio_ms, took_ms FROM dictations ORDER BY id DESC LIMIT ?1")?;
        let rows = st
            .query_map(params![limit], |r| {
                Ok(Dictation { id: r.get(0)?, created_at: r.get(1)?, raw: r.get(2)?, text: r.get(3)?, audio_ms: r.get(4)?, took_ms: r.get(5)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn delete_dictation(&self, id: i64) -> Result<()> {
        self.conn().execute("DELETE FROM dictations WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn get_kv(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn().query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_kv(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ email actions

    /// Adds the mailbox, or saves the new sign-in of one connected before. Returns its id.
    pub fn upsert_mail_account(&self, provider: &str, email: &str, name: &str, secret: &[u8]) -> Result<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO mail_accounts (provider, email, name, secret, added_at) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(provider, email) DO UPDATE SET name = excluded.name, secret = excluded.secret, needs_sign_in = 0",
            params![provider, email, name, secret, chrono::Utc::now().timestamp_millis()],
        )?;
        Ok(c.query_row("SELECT id FROM mail_accounts WHERE provider = ?1 AND email = ?2", params![provider, email], |r| r.get(0))?)
    }

    pub fn mail_accounts(&self) -> Result<Vec<MailAccount>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT id, provider, email, name, added_at, needs_sign_in FROM mail_accounts ORDER BY added_at")?;
        let rows = st.query_map([], |r| {
            Ok(MailAccount {
                id: r.get(0)?,
                provider: r.get(1)?,
                email: r.get(2)?,
                name: r.get(3)?,
                added_at: r.get(4)?,
                needs_sign_in: r.get::<_, i64>(5)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mail_account_secret(&self, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self.conn().query_row("SELECT secret FROM mail_accounts WHERE id = ?1", params![id], |r| r.get(0)).optional()?)
    }

    pub fn set_mail_account_secret(&self, id: i64, secret: &[u8]) -> Result<()> {
        self.conn().execute("UPDATE mail_accounts SET secret = ?2 WHERE id = ?1", params![id, secret])?;
        Ok(())
    }

    pub fn set_mail_needs_sign_in(&self, id: i64, value: bool) -> Result<()> {
        self.conn().execute("UPDATE mail_accounts SET needs_sign_in = ?2 WHERE id = ?1", params![id, value as i64])?;
        Ok(())
    }

    /// Forgets the mailbox and everything sorted from it.
    pub fn delete_mail_account(&self, id: i64) -> Result<()> {
        let c = self.conn();
        c.execute("DELETE FROM mail_items WHERE account_id = ?1", params![id])?;
        c.execute("DELETE FROM mail_accounts WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Ids of the mails of this account that are already sorted.
    pub fn mail_item_ids(&self, account_id: i64) -> Result<std::collections::HashSet<String>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT msg_id FROM mail_items WHERE account_id = ?1")?;
        let ids = st.query_map(params![account_id], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_mail_item(&self, item: &MailItem) -> Result<()> {
        self.conn().execute(
            "INSERT INTO mail_items (account_id, msg_id, received_at, from_name, from_email, subject, link, unread, analysis_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT(account_id, msg_id) DO UPDATE SET \
             received_at = excluded.received_at, from_name = excluded.from_name, from_email = excluded.from_email, \
             subject = excluded.subject, link = excluded.link, unread = excluded.unread, analysis_json = excluded.analysis_json",
            params![
                item.account_id,
                item.msg_id,
                item.received_at,
                item.from_name,
                item.from_email,
                item.subject,
                item.link,
                item.unread as i64,
                item.analysis.to_string()
            ],
        )?;
        Ok(())
    }

    /// Sorted mails received in [since, until), newest first.
    pub fn mail_items(&self, since: i64, until: i64) -> Result<Vec<MailItem>> {
        let c = self.conn();
        let mut st = c.prepare(
            "SELECT account_id, msg_id, received_at, from_name, from_email, subject, link, unread, analysis_json \
             FROM mail_items WHERE received_at >= ?1 AND received_at < ?2 ORDER BY received_at DESC",
        )?;
        let rows = st.query_map(params![since, until], |r| {
            let analysis: String = r.get(8)?;
            Ok(MailItem {
                account_id: r.get(0)?,
                msg_id: r.get(1)?,
                received_at: r.get(2)?,
                from_name: r.get(3)?,
                from_email: r.get(4)?,
                subject: r.get(5)?,
                link: r.get(6)?,
                unread: r.get::<_, i64>(7)? != 0,
                analysis: serde_json::from_str(&analysis).unwrap_or(serde_json::Value::Null),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Drops sorted mails of the period that are no longer in the inbox (archived or deleted since).
    pub fn remove_mail_items_not_in(&self, account_id: i64, since: i64, until: i64, keep: &std::collections::HashSet<String>) -> Result<usize> {
        let c = self.conn();
        let mut st = c.prepare("SELECT msg_id FROM mail_items WHERE account_id = ?1 AND received_at >= ?2 AND received_at < ?3")?;
        let gone: Vec<String> = st
            .query_map(params![account_id, since, until], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|id| !keep.contains(id))
            .collect();
        for id in &gone {
            c.execute("DELETE FROM mail_items WHERE account_id = ?1 AND msg_id = ?2", params![account_id, id])?;
        }
        Ok(gone.len())
    }

    pub fn prune_mail_items(&self, before: i64) -> Result<()> {
        self.conn().execute("DELETE FROM mail_items WHERE received_at < ?1", params![before])?;
        Ok(())
    }

    /// Ticks an action of a sorted mail done (or not).
    pub fn set_mail_action_done(&self, account_id: i64, msg_id: &str, index: usize, done: bool) -> Result<()> {
        let c = self.conn();
        let json: Option<String> = c
            .query_row("SELECT analysis_json FROM mail_items WHERE account_id = ?1 AND msg_id = ?2", params![account_id, msg_id], |r| r.get(0))
            .optional()?;
        let Some(json) = json else { anyhow::bail!("That mail is no longer in the list.") };
        let mut v: serde_json::Value = serde_json::from_str(&json)?;
        let Some(action) = v["actions"].get_mut(index) else { anyhow::bail!("That action is no longer in the list.") };
        action["done"] = serde_json::Value::Bool(done);
        c.execute(
            "UPDATE mail_items SET analysis_json = ?3 WHERE account_id = ?1 AND msg_id = ?2",
            params![account_id, msg_id, v.to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> (std::path::PathBuf, Db) {
        let path = std::env::temp_dir().join(format!("wfaster-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        (path, db)
    }

    #[test]
    fn upgrades_a_database_from_before_my_thoughts() {
        let path = std::env::temp_dir().join(format!("wfaster-old-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE meetings (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, app TEXT, \
                 started_at INTEGER NOT NULL, ended_at INTEGER, status TEXT NOT NULL, notes_json TEXT, error TEXT); \
                 INSERT INTO meetings (title, started_at, status) VALUES ('Old meeting', 1, 'done');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let m = db.get_meeting(1).unwrap().unwrap();
        assert_eq!(m.title, "Old meeting");
        assert_eq!(m.user_notes, "");
        db.set_user_notes(1, "ask about budget").unwrap();
        assert_eq!(db.get_meeting(1).unwrap().unwrap().user_notes, "ask about budget");
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn search_matches_title_thoughts_and_transcript_literally() {
        let (path, db) = temp_db("search");
        let a = db.create_meeting("Weekly sync", None, 1).unwrap();
        let b = db.create_meeting("Budget review", None, 2).unwrap();
        db.add_segment(a, "others", "live", 0, 1000, "Priya will send the 50% discount offer").unwrap();
        db.set_user_notes(b, "follow up with legal").unwrap();
        assert_eq!(db.search_meetings("priya").unwrap(), vec![a]);
        assert_eq!(db.search_meetings("LEGAL").unwrap(), vec![b]);
        assert_eq!(db.search_meetings("budget").unwrap(), vec![b]);
        assert_eq!(db.search_meetings("50%").unwrap(), vec![a]);
        assert!(db.search_meetings("%").unwrap() == vec![a], "% is matched literally, not as a wildcard");
        assert!(db.search_meetings("nothing like this").unwrap().is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reopen_marks_a_meeting_as_recording_again() {
        let (path, db) = temp_db("reopen");
        let id = db.create_meeting("Standup", None, 1).unwrap();
        db.set_ended(id, 5_000).unwrap();
        db.set_status(id, "done", Some("old error")).unwrap();
        db.reopen(id).unwrap();
        let m = db.get_meeting(id).unwrap().unwrap();
        assert_eq!(m.status, "recording");
        assert_eq!(m.ended_at, None);
        assert_eq!(m.error, None);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn edits_a_transcript_line() {
        let (path, db) = temp_db("edit");
        let id = db.create_meeting("Call", None, 1).unwrap();
        let seg = db.add_segment(id, "me", "live", 0, 900, "helo world").unwrap();
        db.update_segment_text(seg.id, "hello world").unwrap();
        assert_eq!(db.segments(id, None).unwrap()[0].text, "hello world");
        assert_eq!(db.segment_meeting(seg.id).unwrap(), Some(id));
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Found in review: after "Improve transcript", Resume added live lines that were never shown or summarised.
    #[test]
    fn resume_continues_from_the_improved_transcript() {
        let (path, db) = temp_db("promote");
        let id = db.create_meeting("Standup", None, 1).unwrap();
        db.add_segment(id, "me", "live", 0, 1_000, "helo").unwrap();
        db.add_segment(id, "me", "refined", 0, 1_000, "hello").unwrap();
        db.promote_refined(id).unwrap();
        db.add_segment(id, "me", "live", 2_000, 3_000, "new words").unwrap();
        let texts: Vec<String> = db.segments(id, None).unwrap().into_iter().map(|s| s.text).collect();
        assert_eq!(texts, vec!["hello", "new words"]);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn meetings_cut_short_by_a_quit_are_found_once_at_the_next_start() {
        let (path, db) = temp_db("interrupted");
        let id = db.create_meeting("Standup", None, 1).unwrap();
        db.set_status(id, "transcribing", None).unwrap();
        let done = db.create_meeting("Done", None, 1).unwrap();
        db.set_status(done, "done", None).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.take_interrupted().unwrap(), vec![id]);
        assert!(db.take_interrupted().unwrap().is_empty());
        assert_eq!(db.get_meeting(id).unwrap().unwrap().error, None);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_title_the_user_typed_is_remembered() {
        let (path, db) = temp_db("title");
        let id = db.create_meeting("Zoom meeting", Some("Zoom"), 1).unwrap();
        db.rename(id, "Weekly sync").unwrap();
        assert!(!db.title_by_user(id).unwrap());
        db.rename_by_user(id, "Budget review").unwrap();
        assert!(db.title_by_user(id).unwrap());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn notes_started_by_hand_take_the_name_of_the_call_they_turn_out_to_be() {
        let (path, db) = temp_db("adopt");
        let id = db.create_meeting("Meeting notes", None, 1).unwrap();
        db.adopt_app(id, "Zoom").unwrap();
        let m = db.get_meeting(id).unwrap().unwrap();
        assert_eq!((m.title.as_str(), m.app.as_deref()), ("Zoom meeting", Some("Zoom")));
        let named = db.create_meeting("Meeting notes", None, 1).unwrap();
        db.rename_by_user(named, "Budget review").unwrap();
        db.adopt_app(named, "Google Meet").unwrap();
        let m = db.get_meeting(named).unwrap().unwrap();
        assert_eq!((m.title.as_str(), m.app.as_deref()), ("Budget review", Some("Google Meet")));
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Found in review: searching "homework" or "summary" matched every meeting through the JSON keys.
    #[test]
    fn search_looks_at_note_text_not_json_keys() {
        let (path, db) = temp_db("search-json");
        let id = db.create_meeting("Standup", None, 1).unwrap();
        db.set_notes(id, &serde_json::json!({ "summary": "Budget approved", "homework": [{ "task": "Send the deck", "owner": "Priya" }], "model": "qwen" })).unwrap();
        assert_eq!(db.search_meetings("budget").unwrap(), vec![id]);
        assert_eq!(db.search_meetings("priya").unwrap(), vec![id]);
        assert!(db.search_meetings("homework").unwrap().is_empty());
        assert!(db.search_meetings("qwen").unwrap().is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mail_accounts_and_sorted_mail() {
        let (path, db) = temp_db("mail");
        let id = db.upsert_mail_account("google", "me@gmail.com", "", b"sealed-1").unwrap();
        db.set_mail_needs_sign_in(id, true).unwrap();
        // Connecting again keeps the id, saves the new sign-in and clears "sign in again".
        assert_eq!(db.upsert_mail_account("google", "me@gmail.com", "Me", b"sealed-2").unwrap(), id);
        let accounts = db.mail_accounts().unwrap();
        assert_eq!((accounts.len(), accounts[0].name.as_str(), accounts[0].needs_sign_in), (1, "Me", false));
        assert_eq!(db.mail_account_secret(id).unwrap().unwrap(), b"sealed-2");
        let item = |msg: &str, at: i64| MailItem {
            account_id: id,
            msg_id: msg.into(),
            received_at: at,
            from_name: "Priya".into(),
            from_email: "p@example.com".into(),
            subject: "Form".into(),
            link: "https://mail.google.com/mail/#all/1".into(),
            unread: true,
            analysis: serde_json::json!({ "kind": "action", "summary": "s", "actions": [{ "task": "Send form", "due": "", "done": false }] }),
        };
        for (m, at) in [("a", 100), ("b", 200), ("c", 300)] {
            db.put_mail_item(&item(m, at)).unwrap();
        }
        db.set_mail_action_done(id, "b", 0, true).unwrap();
        assert!(db.set_mail_action_done(id, "b", 5, true).is_err());
        let shown = db.mail_items(150, 400).unwrap();
        assert_eq!(shown.iter().map(|i| i.msg_id.as_str()).collect::<Vec<_>>(), vec!["c", "b"]);
        assert_eq!(shown[1].analysis["actions"][0]["done"], true);
        // "c" was archived: dropped from the period; "a" is outside it and stays.
        let keep: std::collections::HashSet<String> = ["b".to_string()].into();
        assert_eq!(db.remove_mail_items_not_in(id, 150, 400, &keep).unwrap(), 1);
        assert_eq!(db.mail_item_ids(id).unwrap(), ["a".to_string(), "b".to_string()].into());
        db.delete_mail_account(id).unwrap();
        assert!(db.mail_accounts().unwrap().is_empty() && db.mail_item_ids(id).unwrap().is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
