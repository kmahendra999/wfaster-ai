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
"#;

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
const MIGRATIONS: &[(&str, &str)] = &[("user_notes", "ALTER TABLE meetings ADD COLUMN user_notes TEXT NOT NULL DEFAULT ''")];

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
        // Anything still "in progress" was interrupted by an app exit or crash.
        conn.execute(
            "UPDATE meetings SET status = 'stopped', ended_at = COALESCE(ended_at, \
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
            "SELECT id FROM meetings m WHERE m.title LIKE ?1 ESCAPE '\\' OR m.notes_json LIKE ?1 ESCAPE '\\' \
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
}
