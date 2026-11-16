//! The personal dictionary (names and words spelled the user's way), snippets (a spoken phrase that types a saved
//! text) and the language check that keeps speech-to-text garbage out of dictations and transcripts.
use serde::{Deserialize, Serialize};

/// A dictionary entry: `word` is how it should be written ("Wispr Flow", "Meera", "Pune"); `heard` lists what
/// speech-to-text writes instead, comma-separated ("whisper flow, wisper flow"). An entry without `heard` still
/// fixes the capitalisation ("wispr flow" -> "Wispr Flow") and helps the speech model spell it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Word {
    pub word: String,
    pub heard: String,
}

/// Saying `trigger` ("my linkedin") types `text` instead.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Snippet {
    pub trigger: String,
    pub text: String,
}

/// The dictionary words as a prompt for Whisper, which then tends to spell them this way.
/// Kept short: Whisper only reads about 220 tokens of prompt.
pub fn whisper_prompt(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words.iter().map(|w| w.word.trim()).filter(|w| !w.is_empty()) {
        if out.len() + w.len() > 300 {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(w);
    }
    if !out.is_empty() {
        out.push('.');
    }
    out
}

/// Whisper sometimes "hears" its own prompt on near-silent audio: the whole transcript is just the word list.
pub fn echoes_prompt(text: &str, prompt: &str) -> bool {
    let norm = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let (t, p) = (norm(text), norm(prompt));
    !p.is_empty() && p.split(' ').count() >= 2 && (t == p || (t.split(' ').count() >= 3 && p.contains(&t)))
}

fn lower_chars(s: &str) -> Vec<char> {
    // One char per char so positions line up with the original text.
    s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

/// Replaces every whole-word, any-case occurrence of `from` with `to`.
fn replace_phrase(text: &str, from: &str, to: &str) -> String {
    let from: Vec<char> = lower_chars(&from.split_whitespace().collect::<Vec<_>>().join(" "));
    if from.is_empty() {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let lower = lower_chars(text);
    let word_char = |c: char| c.is_alphanumeric() || c == '\'';
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let fits = i + from.len() <= chars.len()
            && lower[i..i + from.len()] == from[..]
            && (i == 0 || !word_char(chars[i - 1]))
            && (i + from.len() == chars.len() || !word_char(chars[i + from.len()]));
        if fits {
            out.push_str(to);
            i += from.len();
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Spells dictionary words the user's way: what was heard instead, and the word itself in another case.
pub fn apply_words(text: &str, words: &[Word]) -> String {
    let mut out = text.to_string();
    for w in words {
        let word = w.word.trim();
        if word.is_empty() {
            continue;
        }
        for heard in w.heard.split(',').map(str::trim).filter(|h| !h.is_empty()) {
            out = replace_phrase(&out, heard, word);
        }
        out = replace_phrase(&out, word, word);
    }
    out
}

/// Types each snippet's text where its trigger phrase was said. A dictation that is only the trigger
/// ("My LinkedIn.") becomes exactly the snippet text, without the full stop the cleanup added.
pub fn apply_snippets(text: &str, snippets: &[Snippet]) -> String {
    let bare = |s: &str| lower_chars(s).into_iter().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    let whole = bare(text);
    for s in snippets {
        if !s.trigger.trim().is_empty() && whole == bare(&s.trigger) {
            return s.text.clone();
        }
    }
    let mut out = text.to_string();
    for s in snippets.iter().filter(|s| !s.trigger.trim().is_empty()) {
        out = replace_phrase(&out, s.trigger.trim(), &s.text);
    }
    out
}

/// Unicode blocks of the scripts each language is written in (Latin is always allowed: English words and Hindi
/// written in English letters turn up in every Indian meeting).
fn script_blocks(lang: &str) -> &'static [(u32, u32)] {
    match lang {
        "hi" | "mr" | "ne" | "sa" => &[(0x0900, 0x097F), (0xA8E0, 0xA8FF)],
        "bn" | "as" => &[(0x0980, 0x09FF)],
        "pa" => &[(0x0A00, 0x0A7F)],
        "gu" => &[(0x0A80, 0x0AFF)],
        "or" => &[(0x0B00, 0x0B7F)],
        "ta" => &[(0x0B80, 0x0BFF)],
        "te" => &[(0x0C00, 0x0C7F)],
        "kn" => &[(0x0C80, 0x0CFF)],
        "ml" => &[(0x0D00, 0x0D7F)],
        "ur" | "ar" | "fa" => &[(0x0600, 0x06FF), (0x0750, 0x077F), (0xFB50, 0xFDFF), (0xFE70, 0xFEFF)],
        "ru" | "uk" | "bg" | "sr" => &[(0x0400, 0x04FF)],
        "el" => &[(0x0370, 0x03FF)],
        "he" => &[(0x0590, 0x05FF)],
        "th" => &[(0x0E00, 0x0E7F)],
        "zh" => &[(0x3400, 0x4DBF), (0x4E00, 0x9FFF), (0x3000, 0x303F)],
        "ja" => &[(0x3040, 0x30FF), (0x4E00, 0x9FFF), (0x3000, 0x303F)],
        "ko" => &[(0xAC00, 0xD7AF), (0x1100, 0x11FF), (0x3130, 0x318F)],
        _ => &[],
    }
}

fn is_latin(c: char) -> bool {
    matches!(c as u32, 0x0000..=0x024F | 0x1E00..=0x1EFF)
}

/// Speech-to-text output that is not in the user's languages: Whisper's language detection guessed wrong (an
/// English sentence written as Korean) or it produced noise (broken characters in several scripts).
pub fn foreign_script(text: &str, languages: &[String]) -> bool {
    if text.contains('\u{FFFD}') {
        return true;
    }
    let blocks: Vec<(u32, u32)> = languages.iter().flat_map(|l| script_blocks(l).iter().copied()).collect();
    let (mut letters, mut foreign) = (0usize, 0usize);
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        let cp = c as u32;
        if !is_latin(c) && !blocks.iter().any(|&(a, b)| (a..=b).contains(&cp)) {
            foreign += 1;
        }
    }
    letters > 0 && foreign * 10 > letters * 3
}

/// The languages a transcript may be in: the user's languages plus the one chosen as "Spoken language".
pub fn allowed_languages(my_languages: &[String], spoken: &str) -> Vec<String> {
    let mut out: Vec<String> = my_languages.to_vec();
    if spoken != "auto" && !out.iter().any(|l| l == spoken) {
        out.push(spoken.to_string());
    }
    if out.is_empty() {
        out.push("en".into());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(word: &str, heard: &str) -> Word {
        Word { word: word.into(), heard: heard.into() }
    }

    #[test]
    fn dictionary_spells_names_the_users_way() {
        let words = [w("Wispr Flow", "whisper flow, wisper flow"), w("Meera", "Mira"), w("Pune", "")];
        assert_eq!(
            apply_words("Like the Whisper Flow app. Mira lives in pune, not in Mirage.", &words),
            "Like the Wispr Flow app. Meera lives in Pune, not in Mirage."
        );
        // Whole words only: "Pune" inside another word is left alone.
        assert_eq!(apply_words("punes and impune", &words), "punes and impune");
        assert_eq!(apply_words("Hindi मीरा text", &words), "Hindi मीरा text");
    }

    #[test]
    fn snippets_type_the_saved_text() {
        let snips = [Snippet { trigger: "my linkedin".into(), text: "https://linkedin.com/in/example".into() }];
        assert_eq!(apply_snippets("My LinkedIn.", &snips), "https://linkedin.com/in/example");
        assert_eq!(
            apply_snippets("Here is my LinkedIn, have a look.", &snips),
            "Here is https://linkedin.com/in/example, have a look."
        );
        assert_eq!(apply_snippets("Nothing to expand.", &snips), "Nothing to expand.");
    }

    #[test]
    fn whisper_prompt_lists_the_words_and_its_echo_is_dropped() {
        let words = [w("Wispr Flow", ""), w("Meera", ""), w("  ", "")];
        let p = whisper_prompt(&words);
        assert_eq!(p, "Wispr Flow, Meera.");
        assert!(echoes_prompt("Wispr Flow, Meera.", &p));
        assert!(!echoes_prompt("Meera", &p), "a dictation of one dictionary word is real");
        assert!(!echoes_prompt("Send it to Meera.", &p));
        assert_eq!(whisper_prompt(&[]), "");
    }

    #[test]
    fn transcripts_in_other_scripts_are_caught() {
        let mine = vec!["en".to_string(), "hi".to_string()];
        // Real dictations: an English sentence heard as Korean, and noise in several scripts.
        assert!(foreign_script("안나오버래 한 번 더!", &mine));
        assert!(foreign_script("ᧀ្ៀ។ �ר' � artery �それで ក �י ្ᶤែ ᴛ embroider ក", &mine));
        assert!(!foreign_script("Please add Marathi language as well.", &mine));
        assert!(!foreign_script("Yaar, aaj office nahi aa paunga.", &mine));
        assert!(!foreign_script("मैं कल आऊंगा, okay?", &mine));
        assert!(!foreign_script("Café résumé naïve.", &mine));
        assert!(foreign_script("நான் நாளை வருவேன்", &mine));
        assert!(!foreign_script("நான் நாளை வருவேன்", &allowed_languages(&mine, "ta")));
        assert!(!foreign_script("123 ... !!", &mine));
    }
}
