//! Meeting notes with the local LLM: title, summary, key points, decisions, homework (action items)
//! and open questions. Long meetings are summarised in parts, then merged.
use crate::db::{Db, Segment};
use crate::engines::Engines;
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;

// ~8-12k tokens (Devanagari needs more tokens per character), leaving room in the 24k context for the answer.
const PART_CHARS: usize = 30_000;

fn schema() -> Value {
    let list = json!({ "type": "array", "items": { "type": "string" } });
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "title": { "type": "string" },
            "summary": { "type": "string" },
            "keyPoints": list,
            "decisions": list,
            "homework": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "task": { "type": "string" },
                        "owner": { "type": "string" },
                        "due": { "type": "string" }
                    },
                    "required": ["task", "owner", "due"]
                }
            },
            "questions": list
        },
        "required": ["title", "summary", "keyPoints", "decisions", "homework", "questions"]
    })
}

const SYSTEM: &str = "You are a precise meeting notetaker. You receive a meeting transcript produced by speech \
recognition, so expect small recognition errors and mixed languages (for example Hindi and English). Lines \
labelled \"Me\" are the person who recorded the meeting: in every field call this person \"You\" (never \"Me\" \
or \"the recorder\"). \
Lines labelled \"Others\" are the other participants (possibly several people) heard through the computer. \
Only use what is in the transcript: never invent names, numbers, dates or tasks.\n\
Return JSON with:\n\
- title: a short, specific meeting title (max 8 words)\n\
- summary: 2-4 sentences on what the meeting was about and its outcome\n\
- keyPoints: the most important points discussed, one sentence each, in order (3-12 items; fewer for short meetings)\n\
- decisions: every decision that was made or agreed, including anything said as \"we decided\", \"agreed\", \
\"let's go with\" or \"we will\". A task given to one person is homework, not a decision (empty if nothing was decided)\n\
- homework: every task, action item or homework that someone was asked to do or agreed to do. task starts with \
a capitalised verb; owner is the person's name if said, \"You\" if it is the recorder, otherwise \"Unassigned\"; \
due is the deadline exactly as said (e.g. \"by Friday\"), or \"\" if none\n\
- questions: questions raised that were not answered (empty if none)";

pub fn format_transcript(segs: &[Segment]) -> String {
    let mut out = String::new();
    let mut last_speaker = "";
    let mut last_end = -10_000i64;
    for s in segs {
        let who = if s.speaker == "me" { "Me" } else { "Others" };
        if who == last_speaker && s.start_ms - last_end < 4_000 {
            out.push(' ');
            out.push_str(&s.text);
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            let t = s.start_ms / 1000;
            out.push_str(&format!("[{:02}:{:02}] {who}: {}", t / 60, t % 60, s.text));
        }
        last_speaker = who;
        last_end = s.end_ms;
    }
    out
}

fn split_parts(text: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    for line in text.lines() {
        let cur = parts.last_mut().unwrap();
        if !cur.is_empty() && cur.len() + line.len() > PART_CHARS {
            parts.push(String::new());
        }
        let cur = parts.last_mut().unwrap();
        cur.push_str(line);
        cur.push('\n');
    }
    parts
}

pub async fn write_notes(db: &Arc<Db>, engines: &Arc<Engines>, meeting_id: i64, model: &str, language: &str) -> Result<()> {
    let segs = db.segments(meeting_id, None)?;
    let pass = segs.first().map(|s| s.pass.clone()).unwrap_or_else(|| "live".into());
    let transcript = format_transcript(&segs);
    let system = format!("{SYSTEM}\nWrite all notes in {language}.");

    let mut notes = if transcript.trim().len() < 40 {
        json!({
            "title": "",
            "summary": "No speech was captured in this recording.",
            "keyPoints": [], "decisions": [], "homework": [], "questions": []
        })
    } else {
        let parts = split_parts(&transcript);
        if parts.len() == 1 {
            engines.chat_json(model, &system, &format!("Transcript:\n{transcript}"), &schema(), 3_000).await?
        } else {
            let mut partials = Vec::new();
            for (i, p) in parts.iter().enumerate() {
                let user = format!("This is part {} of {} of a long meeting.\nTranscript:\n{p}", i + 1, parts.len());
                partials.push(engines.chat_json(model, &system, &user, &schema(), 2_500).await?);
            }
            let user = format!(
                "These are notes for consecutive parts of ONE meeting. Merge them into a single set of notes: \
                 combine the summaries, keep every distinct key point, decision, homework item and open question, \
                 and remove duplicates.\n{}",
                serde_json::to_string_pretty(&partials)?
            );
            engines.chat_json(model, &system, &user, &schema(), 3_000).await?
        }
    };

    // Keep ticked-off homework when notes are regenerated.
    let previous_done: Vec<String> = db
        .get_meeting(meeting_id)?
        .and_then(|m| m.notes)
        .and_then(|n| n.get("homework").cloned())
        .and_then(|h| h.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|h| h.get("done").and_then(|d| d.as_bool()).unwrap_or(false))
        .filter_map(|h| h.get("task").and_then(|t| t.as_str()).map(|t| t.to_lowercase()))
        .collect();
    if let Some(items) = notes.get_mut("homework").and_then(|h| h.as_array_mut()) {
        for item in items.iter_mut() {
            let task = item.get("task").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
            item["done"] = json!(previous_done.contains(&task.to_lowercase()));
            item["task"] = json!(capitalize(&task));
        }
    }
    notes["transcriptPass"] = json!(pass);
    notes["model"] = json!(model);
    notes["generatedAt"] = json!(chrono::Utc::now().timestamp_millis());

    if let Some(title) = notes.get("title").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()) {
        db.rename(meeting_id, title)?;
    }
    db.set_notes(meeting_id, &notes)?;
    Ok(())
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Plain Markdown for copying into email, docs or chat.
pub fn to_markdown(title: &str, notes: &Value) -> String {
    let mut md = format!("# {title}\n\n");
    if let Some(s) = notes["summary"].as_str() {
        md.push_str(&format!("{s}\n\n"));
    }
    let section = |md: &mut String, name: &str, key: &str| {
        if let Some(items) = notes[key].as_array().filter(|a| !a.is_empty()) {
            md.push_str(&format!("## {name}\n"));
            for i in items {
                md.push_str(&format!("- {}\n", i.as_str().unwrap_or_default()));
            }
            md.push('\n');
        }
    };
    section(&mut md, "Key points", "keyPoints");
    section(&mut md, "Decisions", "decisions");
    if let Some(items) = notes["homework"].as_array().filter(|a| !a.is_empty()) {
        md.push_str("## Homework / action items\n");
        for h in items {
            let done = if h["done"].as_bool().unwrap_or(false) { "x" } else { " " };
            let mut line = format!("- [{done}] {}", h["task"].as_str().unwrap_or_default());
            let owner = h["owner"].as_str().unwrap_or_default();
            if !owner.is_empty() && owner != "Unassigned" {
                line.push_str(&format!(" — {owner}"));
            }
            let due = h["due"].as_str().unwrap_or_default();
            if !due.is_empty() {
                line.push_str(&format!(" ({due})"));
            }
            md.push_str(&line);
            md.push('\n');
        }
        md.push('\n');
    }
    section(&mut md, "Open questions", "questions");
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(speaker: &str, start: i64, end: i64, text: &str) -> Segment {
        Segment { id: 0, meeting_id: 1, speaker: speaker.into(), pass: "live".into(), start_ms: start, end_ms: end, text: text.into() }
    }

    #[test]
    fn merges_consecutive_lines_from_same_speaker() {
        let t = format_transcript(&[
            seg("me", 0, 3_000, "Hello team."),
            seg("me", 3_500, 6_000, "Quick update."),
            seg("others", 7_000, 9_000, "Sounds good."),
            seg("me", 65_000, 67_000, "Bye."),
        ]);
        assert_eq!(t, "[00:00] Me: Hello team. Quick update.\n[00:07] Others: Sounds good.\n[01:05] Me: Bye.");
    }

    #[test]
    fn splits_long_transcripts_on_line_boundaries() {
        let line = "x".repeat(1_000);
        let text = std::iter::repeat(line.as_str()).take(100).collect::<Vec<_>>().join("\n");
        let parts = split_parts(&text);
        assert_eq!(parts.len(), 4); // 29 lines of 1,001 chars fit in each 30,000-char part
        assert_eq!(parts.concat().lines().count(), 100);
        assert!(parts.iter().all(|p| p.len() <= PART_CHARS + 1_001));
    }

    #[test]
    fn markdown_includes_homework_owner_and_due() {
        let notes = json!({
            "summary": "S", "keyPoints": ["A"], "decisions": [], "questions": [],
            "homework": [{ "task": "Send deck", "owner": "Priya", "due": "by Friday", "done": true }]
        });
        let md = to_markdown("T", &notes);
        assert!(md.contains("- [x] Send deck — Priya (by Friday)"));
        assert!(!md.contains("## Decisions"));
    }
}
