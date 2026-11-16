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
Words like \"I\", \"me\" or \"my\" refer to whoever is speaking on that line: \"I will ...\" on an \"Others\" line is \
a task for that other participant (their name if it was said, otherwise \"Unassigned\"), never for \"You\". Only \
\"Me\" lines are \"You\". \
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
    // One speaker talking for an hour (a webinar where you stay silent) is a single line: cut it at spaces.
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let mut rest = line;
        while rest.len() > PART_CHARS {
            let mut cut = PART_CHARS;
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            let cut = rest[..cut].rfind(' ').filter(|&i| i > PART_CHARS / 2).unwrap_or(cut);
            lines.push(rest[..cut].to_string());
            rest = rest[cut..].trim_start();
        }
        lines.push(rest.to_string());
    }
    let mut parts = vec![String::new()];
    for line in &lines {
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

/// Consecutive partial notes grouped so that each group's JSON stays under `PART_CHARS`.
fn merge_groups(partials: &[Value]) -> Vec<Vec<Value>> {
    let mut groups: Vec<Vec<Value>> = vec![Vec::new()];
    let mut size = 0;
    for p in partials {
        let len = serde_json::to_string_pretty(p).map(|s| s.len()).unwrap_or(0);
        if !groups.last().unwrap().is_empty() && size + len > PART_CHARS {
            groups.push(Vec::new());
            size = 0;
        }
        groups.last_mut().unwrap().push(p.clone());
        size += len;
    }
    groups
}

pub async fn write_notes(db: &Arc<Db>, engines: &Arc<Engines>, meeting_id: i64, model: &str, language: &str) -> Result<()> {
    let segs = db.segments(meeting_id, None)?;
    let pass = segs.first().map(|s| s.pass.clone()).unwrap_or_else(|| "live".into());
    let transcript = format_transcript(&segs);
    let system = format!("{SYSTEM}\nWrite all notes in {language}.");
    // "My thoughts": what the user typed during the meeting. Short, but it says what mattered to them.
    let user_notes = db.get_meeting(meeting_id)?.map(|m| m.user_notes).unwrap_or_default();
    let hints = if user_notes.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\nThe person who recorded the meeting typed these notes during it. Treat them as hints about what \
             mattered (they may be terse); still only report what the transcript supports:\n{}",
            user_notes.trim()
        )
    };

    let mut notes = if transcript.trim().len() < 40 {
        json!({
            "title": "",
            "summary": "No speech was captured in this recording.",
            "keyPoints": [], "decisions": [], "homework": [], "questions": []
        })
    } else {
        let parts = split_parts(&transcript);
        if parts.len() == 1 {
            engines.chat_json(model, &system, &format!("Transcript:\n{transcript}{hints}"), &schema(), 3_000).await?
        } else {
            let mut partials = Vec::new();
            for (i, p) in parts.iter().enumerate() {
                let user = format!("This is part {} of {} of a long meeting.\nTranscript:\n{p}", i + 1, parts.len());
                partials.push(engines.chat_json(model, &system, &user, &schema(), 2_500).await?);
            }
            // Very long meetings: merge the partial notes in groups first, so the final merge fits the model.
            while partials.len() > 2 && serde_json::to_string_pretty(&partials)?.len() > PART_CHARS {
                let mut merged = Vec::new();
                for group in merge_groups(&partials) {
                    if group.len() == 1 {
                        merged.push(group[0].clone());
                        continue;
                    }
                    let user = format!(
                        "These are notes for consecutive parts of ONE meeting. Merge them into a single set of notes: \
                         combine the summaries, keep every distinct key point, decision, homework item and open \
                         question, and remove duplicates.\n{}",
                        serde_json::to_string_pretty(&group)?
                    );
                    merged.push(engines.chat_json(model, &system, &user, &schema(), 3_000).await?);
                }
                if merged.len() == partials.len() {
                    break;
                }
                partials = merged;
            }
            let user = format!(
                "These are notes for consecutive parts of ONE meeting. Merge them into a single set of notes: \
                 combine the summaries, keep every distinct key point, decision, homework item and open question, \
                 and remove duplicates.\n{}{hints}",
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
    drop_decisions_that_are_tasks(&mut notes);
    fix_task_owners(&mut notes, &segs);
    notes["transcriptPass"] = json!(pass);
    notes["model"] = json!(model);
    notes["generatedAt"] = json!(chrono::Utc::now().timestamp_millis());

    if let Some(title) = notes.get("title").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()) {
        if !db.title_by_user(meeting_id)? {
            db.rename(meeting_id, title)?;
        }
    }
    db.set_notes(meeting_id, &notes)?;
    Ok(())
}

fn content_words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2)
        .map(str::to_string)
        .collect()
}

/// Small models often repeat homework as decisions ("Rahul will fix the crash"). A decision whose words are
/// mostly those of a homework task is that task, so it is dropped from the decisions.
pub(crate) fn drop_decisions_that_are_tasks(notes: &mut Value) {
    let tasks: Vec<Vec<String>> = notes["homework"]
        .as_array()
        .map(|a| a.iter().map(|h| content_words(h["task"].as_str().unwrap_or_default())).collect())
        .unwrap_or_default();
    if let Some(decisions) = notes.get_mut("decisions").and_then(|d| d.as_array_mut()) {
        decisions.retain(|d| {
            let words = content_words(d.as_str().unwrap_or_default());
            !tasks.iter().any(|t| {
                !t.is_empty() && t.iter().filter(|w| words.contains(w)).count() * 10 >= t.len() * 7
            })
        });
    }
}

/// "I will prepare the release notes" said by another participant is their task, but small models still give it
/// to "You" (the recorder). A "You" task whose source line is an "Others" line in the first person, not
/// addressed to "you", is reassigned to "Unassigned" (we can't tell which of the others said it).
pub(crate) fn fix_task_owners(notes: &mut Value, segs: &[Segment]) {
    let lines: Vec<(&str, String, Vec<String>)> =
        segs.iter().map(|s| (s.speaker.as_str(), s.text.to_lowercase(), content_words(&s.text))).collect();
    let mut reassigned: Vec<Vec<String>> = Vec::new();
    let Some(items) = notes.get_mut("homework").and_then(|h| h.as_array_mut()) else { return };
    for item in items.iter_mut() {
        let owner = item["owner"].as_str().unwrap_or_default();
        if owner != "You" && owner != "Me" {
            continue;
        }
        let task = content_words(item["task"].as_str().unwrap_or_default());
        if task.is_empty() {
            continue;
        }
        let best = lines
            .iter()
            .map(|l| (task.iter().filter(|w| l.2.contains(w)).count(), l))
            .max_by_key(|(n, _)| *n);
        let Some((hits, (speaker, text, _))) = best else { continue };
        if hits * 2 < task.len() || *speaker != "others" {
            continue;
        }
        let padded = format!(" {} ", text.replace(|c: char| !c.is_alphanumeric() && c != '\'', " "));
        let first_person = [" i will ", " i'll ", " i am going to ", " i'm going to ", " i can ", " let me ", " मैं "]
            .iter()
            .any(|p| padded.contains(p));
        let to_you = padded.contains(" you ") || padded.contains(" your ");
        if first_person && !to_you {
            item["owner"] = json!("Unassigned");
            reassigned.push(task);
        }
    }
    // The same mistake shows up in key points and decisions as "You will ..." sentences about that task.
    for key in ["keyPoints", "decisions"] {
        if let Some(list) = notes.get_mut(key).and_then(|l| l.as_array_mut()) {
            for entry in list.iter_mut() {
                let Some(text) = entry.as_str() else { continue };
                let words = content_words(text);
                let about_task = reassigned.iter().any(|t| t.iter().filter(|w| words.contains(w)).count() * 10 >= t.len() * 7);
                if about_task {
                    for prefix in ["You will ", "You'll ", "You are going to "] {
                        if let Some(rest) = text.strip_prefix(prefix) {
                            *entry = json!(format!("Another participant will {rest}"));
                            break;
                        }
                    }
                }
            }
        }
    }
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

    /// Found in review: an hour of one speaker is one line, and a part could be any size.
    #[test]
    fn one_very_long_line_is_cut_at_spaces() {
        let line = format!("[00:00] Others: {}", "नमस्ते दुनिया hello ".repeat(5_000));
        let parts = split_parts(&line);
        assert!(parts.len() >= 4, "{}", parts.len());
        assert!(parts.iter().all(|p| p.len() <= PART_CHARS + 1), "{:?}", parts.iter().map(|p| p.len()).collect::<Vec<_>>());
        let words = |s: &str| s.split_whitespace().count();
        assert_eq!(parts.iter().map(|p| words(p)).sum::<usize>(), words(&line));
    }

    #[test]
    fn partial_notes_are_merged_in_groups_that_fit() {
        let big = json!({ "summary": "s".repeat(12_000) });
        let groups = merge_groups(&[big.clone(), big.clone(), big.clone(), big.clone(), big]);
        assert_eq!(groups.iter().map(|g| g.len()).collect::<Vec<_>>(), vec![2, 2, 1]);
    }

    /// From a real test run: the model listed every task again under decisions.
    #[test]
    fn decisions_that_repeat_homework_are_dropped() {
        let mut notes = json!({
            "decisions": [
                "The mobile app launch date is moved from Friday to next Monday due to incomplete testing.",
                "Rahul will fix the login crash on Android before Wednesday.",
                "Priya will send the updated test report to the whole team by Thursday.",
                "You will prepare the release notes by Saturday."
            ],
            "homework": [
                { "task": "Send the updated test report to the whole team", "owner": "Priya", "due": "by Thursday" },
                { "task": "Fix the login crash on Android", "owner": "Rahul", "due": "before Wednesday" },
                { "task": "Prepare the release notes", "owner": "Unassigned", "due": "by Saturday" }
            ]
        });
        drop_decisions_that_are_tasks(&mut notes);
        assert_eq!(
            notes["decisions"],
            json!(["The mobile app launch date is moved from Friday to next Monday due to incomplete testing."])
        );
    }

    /// From a real test run: "I will prepare the release notes" came from the computer audio, yet was given to You.
    #[test]
    fn first_person_tasks_from_others_are_not_given_to_you() {
        let segs = vec![
            seg("others", 16_000, 20_000, "Priya, please send the updated test report to the whole team by Thursday."),
            seg("others", 35_490, 38_000, "Also, I will prepare the release notes by Saturday."),
            seg("others", 40_000, 44_000, "Can you update the pricing page before the launch?"),
            seg("me", 50_000, 52_000, "I will share the slides tonight."),
        ];
        let mut notes = json!({
            "keyPoints": ["You will prepare the release notes by Saturday.", "You will share the slides tonight."],
            "decisions": [],
            "homework": [
                { "task": "Prepare the release notes", "owner": "You", "due": "by Saturday" },
                { "task": "Update the pricing page", "owner": "You", "due": "before the launch" },
                { "task": "Share the slides", "owner": "You", "due": "tonight" },
                { "task": "Send the updated test report to the whole team", "owner": "Priya", "due": "by Thursday" }
            ]
        });
        fix_task_owners(&mut notes, &segs);
        let owners: Vec<&str> = notes["homework"].as_array().unwrap().iter().map(|h| h["owner"].as_str().unwrap()).collect();
        assert_eq!(owners, vec!["Unassigned", "You", "You", "Priya"]);
        assert_eq!(
            notes["keyPoints"],
            json!(["Another participant will prepare the release notes by Saturday.", "You will share the slides tonight."])
        );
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
