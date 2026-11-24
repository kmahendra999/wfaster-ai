//! Gmail / Google Mail through the Gmail API with read-only access (gmail.readonly): list the inbox for a period,
//! then read each mail. Nothing in the mailbox changes (reading through the API does not mark mail as read).
use super::text::{b64_decode, clean_body, decode_entities, html_to_text};
use super::{api_get, Mail, BODY_CHARS};
use anyhow::Result;
use serde_json::Value;

const API: &str = "https://gmail.googleapis.com/gmail/v1/users/me";

/// The account's address.
pub async fn profile(http: &reqwest::Client, token: &str) -> Result<(String, String)> {
    let v = api_get(http, &format!("{API}/profile"), token, None).await?;
    Ok((v["emailAddress"].as_str().unwrap_or_default().to_string(), String::new()))
}

/// Ids of the inbox mails received in [since, until), newest first, at most `cap`.
pub async fn list(http: &reqwest::Client, token: &str, since_ms: i64, until_ms: i64, cap: usize) -> Result<Vec<String>> {
    // Gmail's search takes Unix seconds; `before` is exclusive, so round up.
    let q = format!("in:inbox after:{} before:{}", since_ms / 1000, (until_ms + 999) / 1000);
    let mut ids = Vec::new();
    let mut page: Option<String> = None;
    loop {
        let mut url = url::Url::parse(&format!("{API}/messages")).expect("valid URL");
        url.query_pairs_mut().append_pair("q", &q).append_pair("maxResults", &(cap - ids.len()).min(100).to_string());
        if let Some(p) = &page {
            url.query_pairs_mut().append_pair("pageToken", p);
        }
        let v = api_get(http, url.as_str(), token, None).await?;
        for m in v["messages"].as_array().into_iter().flatten() {
            if let Some(id) = m["id"].as_str() {
                ids.push(id.to_string());
            }
        }
        page = v["nextPageToken"].as_str().map(str::to_string);
        if page.is_none() || ids.len() >= cap {
            break;
        }
    }
    Ok(ids)
}

pub async fn get(http: &reqwest::Client, token: &str, id: &str, account_email: &str) -> Result<Mail> {
    let v = api_get(http, &format!("{API}/messages/{id}?format=full"), token, None).await?;
    Ok(parse_message(&v, account_email))
}

/// "Priya Sharma <priya@example.com>" -> ("Priya Sharma", "priya@example.com").
pub fn split_address(s: &str) -> (String, String) {
    let s = s.trim();
    match (s.rfind('<'), s.rfind('>')) {
        (Some(a), Some(b)) if b > a => {
            let name = s[..a].trim().trim_matches('"').trim().to_string();
            (name, s[a + 1..b].trim().to_string())
        }
        _ => (String::new(), s.trim_matches(|c| c == '<' || c == '>').to_string()),
    }
}

/// The first part of this MIME type that is not an attachment.
fn find_part<'a>(part: &'a Value, mime: &str) -> Option<&'a Value> {
    let is_attachment = part["filename"].as_str().is_some_and(|f| !f.is_empty());
    if !is_attachment && part["mimeType"].as_str() == Some(mime) && part["body"]["data"].is_string() {
        return Some(part);
    }
    part["parts"].as_array()?.iter().find_map(|p| find_part(p, mime))
}

fn part_text(part: &Value) -> String {
    String::from_utf8_lossy(&b64_decode(part["body"]["data"].as_str().unwrap_or_default())).into_owned()
}

pub fn parse_message(v: &Value, account_email: &str) -> Mail {
    let header = |name: &str| {
        v["payload"]["headers"]
            .as_array()
            .and_then(|hs| hs.iter().find(|h| h["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name))))
            .and_then(|h| h["value"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let labels: Vec<&str> = v["labelIds"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).collect();
    let (from_name, from_email) = split_address(&header("From"));
    let payload = &v["payload"];
    let body = if let Some(p) = find_part(payload, "text/plain") {
        part_text(p)
    } else if let Some(p) = find_part(payload, "text/html") {
        html_to_text(&part_text(p))
    } else {
        decode_entities(v["snippet"].as_str().unwrap_or_default())
    };
    let folder = [
        ("CATEGORY_PROMOTIONS", "Promotions"),
        ("CATEGORY_SOCIAL", "Social"),
        ("CATEGORY_UPDATES", "Updates"),
        ("CATEGORY_FORUMS", "Forums"),
    ]
    .iter()
    .find(|(l, _)| labels.contains(l))
    .map(|(_, f)| f.to_string())
    .unwrap_or_else(|| "Primary".into());
    let thread = v["threadId"].as_str().unwrap_or_default();
    Mail {
        id: v["id"].as_str().unwrap_or_default().to_string(),
        received_at: v["internalDate"].as_str().and_then(|d| d.parse().ok()).unwrap_or(0),
        from_name,
        from_email,
        to: header("To"),
        subject: header("Subject"),
        body: clean_body(&body, BODY_CHARS),
        link: format!("https://mail.google.com/mail/?authuser={}#all/{thread}", url::form_urlencoded::byte_serialize(account_email.as_bytes()).collect::<String>()),
        unread: labels.contains(&"UNREAD"),
        folder,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64(s: &str) -> String {
        super::super::oauth::b64url(s.as_bytes())
    }

    #[test]
    fn reads_a_multipart_gmail_message() {
        let v = json!({
            "id": "18c1", "threadId": "18c0", "internalDate": "1794900000000",
            "labelIds": ["INBOX", "UNREAD", "CATEGORY_UPDATES"],
            "snippet": "Please pay &amp; confirm",
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [
                    { "name": "From", "value": "\"Sharma, Priya\" <priya@example.com>" },
                    { "name": "To", "value": "me@gmail.com" },
                    { "name": "Subject", "value": "Invoice due Friday" }
                ],
                "parts": [
                    { "mimeType": "multipart/alternative", "filename": "", "parts": [
                        { "mimeType": "text/plain", "filename": "", "body": { "data": b64("Please pay the invoice by Friday.\r\n\r\nOn Mon, Rahul wrote:\r\n> old") } },
                        { "mimeType": "text/html", "filename": "", "body": { "data": b64("<p>Please pay</p>") } }
                    ]},
                    { "mimeType": "text/plain", "filename": "invoice.txt", "body": { "attachmentId": "a1" } }
                ]
            }
        });
        let m = parse_message(&v, "me@gmail.com");
        assert_eq!((m.from_name.as_str(), m.from_email.as_str()), ("Sharma, Priya", "priya@example.com"));
        assert_eq!(m.subject, "Invoice due Friday");
        assert_eq!(m.body, "Please pay the invoice by Friday.");
        assert_eq!(m.received_at, 1_794_900_000_000);
        assert!(m.unread);
        assert_eq!(m.folder, "Updates");
        assert_eq!(m.link, "https://mail.google.com/mail/?authuser=me%40gmail.com#all/18c0");
    }

    #[test]
    fn html_only_and_empty_messages() {
        let html = json!({ "id": "1", "threadId": "1", "labelIds": ["CATEGORY_PROMOTIONS"], "payload": {
            "mimeType": "text/html", "headers": [{ "name": "from", "value": "deals@shop.example" }],
            "body": { "data": b64("<style>x</style><div>50% off</div><div>today</div>") } } });
        let m = parse_message(&html, "me@gmail.com");
        assert_eq!((m.body.as_str(), m.from_email.as_str(), m.folder.as_str()), ("50% off\ntoday", "deals@shop.example", "Promotions"));
        let bare = json!({ "id": "2", "snippet": "Hi &amp; bye", "payload": { "mimeType": "multipart/mixed", "parts": [] } });
        let m = parse_message(&bare, "me@gmail.com");
        assert_eq!((m.body.as_str(), m.folder.as_str()), ("Hi & bye", "Primary"));
    }
}
