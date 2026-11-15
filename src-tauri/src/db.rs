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
    })
}

const MEETING_COLS: &str = "id, title, app, started_at, ended_at, status, notes_json, error, \
    (SELECT COUNT(*) FROM segments s WHERE s.meeting_id = meetings.id AND s.pass = 'refined')";

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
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
