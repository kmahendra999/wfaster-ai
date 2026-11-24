//! Mail bodies to short plain text for the local AI: HTML to text, quoted replies and signatures cut, links and
//! invisible padding removed, and the length capped (the AI only needs the new part of the mail).

/// Decodes base64 / base64url (Gmail's message parts), ignoring padding and line breaks.
pub fn b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

fn decode_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" | "ensp" | "emsp" | "thinsp" => ' ',
        "zwnj" | "zwj" => '\u{200c}',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "rsquo" | "lsquo" => '\'',
        "rdquo" | "ldquo" => '"',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "rupee" | "inr" => '₹',
        "euro" => '€',
        "pound" => '£',
        "middot" | "bull" => '·',
        _ => {
            let n = name.strip_prefix('#')?;
            let code = match n.strip_prefix('x').or_else(|| n.strip_prefix('X')) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(code)?
        }
    })
}

pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        match end.filter(|&e| e <= 10 && rest.as_bytes().get(e) == Some(&b';')).and_then(|e| decode_entity(&rest[1..e]).map(|c| (e, c))) {
            Some((e, c)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Plain text from an HTML mail: no styles, scripts or hidden preheaders; block elements become line breaks.
pub fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() / 3);
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map(|n| i + n).unwrap_or(html.len());
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }
        let end = html[i..].find('>').map(|n| i + n + 1).unwrap_or(html.len());
        let tag = &lower[i + 1..end.saturating_sub(1).max(i + 1)];
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        // Skip the content of these elements entirely.
        if !tag.starts_with('/') && matches!(name.as_str(), "style" | "script" | "head" | "title") {
            let close = format!("</{name}");
            i = lower[end..].find(&close).map(|n| end + n).unwrap_or(html.len());
            i = html[i..].find('>').map(|n| i + n + 1).unwrap_or(html.len());
            continue;
        }
        if tag.starts_with("!--") {
            i = lower[i..].find("-->").map(|n| i + n + 3).unwrap_or(html.len());
            continue;
        }
        match name.as_str() {
            "br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" | "blockquote" | "hr" => {
                out.push('\n')
            }
            "td" | "th" => out.push(' '),
            _ => {}
        }
        i = end;
    }
    decode_entities(&out)
}

fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}' | '\u{00ad}' | '\u{034f}' | '\u{180e}')
}

/// Where the quoted earlier mail starts in a reply ("On Mon, ... wrote:", Outlook's "From: ... Sent:" block).
fn quote_start(line: &str, next: Option<&str>) -> bool {
    let l = line.trim();
    (l.starts_with("On ") && l.ends_with("wrote:"))
        || l.ends_with("लिखा:")
        || l.starts_with("-----Original Message-----")
        || l.starts_with("________________________________")
        || (l.starts_with("From:") && next.is_some_and(|n| n.trim_start().starts_with("Sent:") || n.trim_start().starts_with("Date:")))
}

/// The new text of a mail, shortened for the AI: quoted replies cut, links replaced by "[link]", invisible
/// padding and blank lines removed, at most `max_chars` characters.
pub fn clean_body(text: &str, max_chars: usize) -> String {
    let text: String = text.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|c| !is_invisible(*c)).collect();
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if quote_start(line, lines.get(i + 1).copied()) {
            break;
        }
        if line.trim_start().starts_with('>') {
            continue;
        }
        let words: Vec<String> = line
            .split_whitespace()
            .map(|w| if w.starts_with("http://") || w.starts_with("https://") || w.starts_with("<http") { "[link]".to_string() } else { w.to_string() })
            .collect();
        let mut joined = words.join(" ");
        while joined.contains("[link] [link]") {
            joined = joined.replace("[link] [link]", "[link]");
        }
        // Blank lines carry nothing for the AI (HTML mails have dozens).
        if !joined.is_empty() {
            kept.push(joined);
        }
    }
    let mut out = kept.join("\n").trim().to_string();
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars).collect::<String>();
        if let Some(cut) = out.rfind(char::is_whitespace).filter(|&c| c > max_chars / 2) {
            out.truncate(cut);
        }
        out.push_str(" …");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64url_with_and_without_padding() {
        assert_eq!(b64_decode("SGVsbG8gd29ybGQ"), b"Hello world");
        assert_eq!(b64_decode("SGVsbG8gd29ybGQ="), b"Hello world");
        assert_eq!(String::from_utf8(b64_decode("4KSo4KSu4KS44KWN4KSk4KWH")).unwrap(), "नमस्ते");
        assert_eq!(b64_decode("-_8"), [0xfb, 0xff]);
    }

    #[test]
    fn html_mail_becomes_plain_text() {
        let html = "<html><head><style>p{color:red}</style><title>x</title></head><body><!-- hidden -->\
                    <div>Hi Mahi,</div><p>Please send the <b>signed</b> form by&nbsp;Friday &amp; call me.</p>\
                    <table><tr><td>Total</td><td>&#8377;1,200</td></tr></table><script>alert(1)</script></body></html>";
        let t = clean_body(&html_to_text(html), 500);
        assert_eq!(t, "Hi Mahi,\nPlease send the signed form by Friday & call me.\nTotal ₹1,200");
    }

    #[test]
    fn replies_lose_the_quoted_mail_and_links() {
        let body = "Sounds good, I'll join at 5.\r\nDetails: https://meet.example.com/abc https://x.y\r\n\r\n\r\n\
                    Thanks\r\nOn Mon, 16 Nov 2026 at 10:00, Priya <p@example.com> wrote:\r\n> Can you join at 5?\r\n";
        assert_eq!(clean_body(body, 500), "Sounds good, I'll join at 5.\nDetails: [link]\nThanks");
        let outlook = "Approved.\n\nFrom: Rahul Verma\nSent: Monday, 16 November 2026 09:12\nTo: You\nSubject: Leave";
        assert_eq!(clean_body(outlook, 500), "Approved.");
    }

    #[test]
    fn padding_is_removed_and_long_bodies_are_capped() {
        let promo = "Big sale \u{200c} \u{200c} \u{200c}\u{feff} today only";
        assert_eq!(clean_body(promo, 500), "Big sale today only");
        let long = "word ".repeat(1000);
        let t = clean_body(&long, 100);
        assert!(t.chars().count() <= 102 && t.ends_with(" …"), "{t}");
    }

    #[test]
    fn unknown_or_broken_entities_stay_as_written() {
        assert_eq!(decode_entities("R&D &unknown; &#x41; &lt;b&gt; a & b"), "R&D &unknown; A <b> a & b");
    }
}
