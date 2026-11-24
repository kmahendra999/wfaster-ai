//! Outlook, Hotmail, Live and MSN (and work Microsoft 365 mail) through Microsoft Graph with read-only access
//! (Mail.Read): the inbox for a period, with only the new text of each mail (`uniqueBody`). Nothing changes in
//! the mailbox (reading through Graph does not mark mail as read).
use super::text::clean_body;
use super::{api_get, Mail, BODY_CHARS};
use anyhow::Result;
use serde_json::Value;

const API: &str = "https://graph.microsoft.com/v1.0/me";
const FIELDS: &str = "id,subject,from,toRecipients,receivedDateTime,isRead,uniqueBody,bodyPreview,webLink,inferenceClassification";

/// Percent-encoding for query values (spaces as %20, which OData expects).
fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn iso(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The account's address and name.
pub async fn profile(http: &reqwest::Client, token: &str) -> Result<(String, String)> {
    let v = api_get(http, &format!("{API}?$select=displayName,mail,userPrincipalName"), token, None).await?;
    let email = v["mail"].as_str().filter(|m| !m.is_empty()).or(v["userPrincipalName"].as_str()).unwrap_or_default();
    Ok((email.to_string(), v["displayName"].as_str().unwrap_or_default().to_string()))
}

pub fn first_page_url(since_ms: i64, until_ms: i64) -> String {
    let filter = format!("receivedDateTime ge {} and receivedDateTime lt {}", iso(since_ms), iso(until_ms + 1000));
    format!(
        "{API}/mailFolders/inbox/messages?$filter={}&$orderby={}&$top=50&$select={FIELDS}",
        pct(&filter),
        pct("receivedDateTime desc")
    )
}

/// Inbox mails received in [since, until), newest first, at most `cap`.
pub async fn list(http: &reqwest::Client, token: &str, since_ms: i64, until_ms: i64, cap: usize) -> Result<Vec<Mail>> {
    let mut url = Some(first_page_url(since_ms, until_ms));
    let mut out = Vec::new();
    while let Some(u) = url.take() {
        // Plain-text bodies, so no HTML has to be taken apart.
        let v = api_get(http, &u, token, Some(("Prefer", "outlook.body-content-type=\"text\""))).await?;
        for m in v["value"].as_array().into_iter().flatten() {
            out.push(parse_message(m));
        }
        if out.len() < cap {
            url = v["@odata.nextLink"].as_str().map(str::to_string);
        }
    }
    out.truncate(cap);
    Ok(out)
}

pub fn parse_message(v: &Value) -> Mail {
    let from = &v["from"]["emailAddress"];
    let body = v["uniqueBody"]["content"].as_str().filter(|b| !b.trim().is_empty()).or(v["bodyPreview"].as_str()).unwrap_or_default();
    let to: Vec<String> = v["toRecipients"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let a = &r["emailAddress"];
            a["name"].as_str().filter(|n| !n.is_empty()).or(a["address"].as_str()).map(str::to_string)
        })
        .collect();
    Mail {
        id: v["id"].as_str().unwrap_or_default().to_string(),
        received_at: v["receivedDateTime"]
            .as_str()
            .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
            .map(|d| d.timestamp_millis())
            .unwrap_or(0),
        from_name: from["name"].as_str().unwrap_or_default().to_string(),
        from_email: from["address"].as_str().unwrap_or_default().to_string(),
        to: to.join(", "),
        subject: v["subject"].as_str().unwrap_or_default().to_string(),
        body: clean_body(body, BODY_CHARS),
        link: v["webLink"].as_str().unwrap_or_default().to_string(),
        unread: v["isRead"].as_bool() == Some(false),
        // Outlook's Focused / Other split: "Other" is mostly newsletters and notifications.
        folder: if v["inferenceClassification"].as_str() == Some("other") { "Other".into() } else { "Focused".into() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_the_inbox_query() {
        let u = first_page_url(1_794_787_200_000, 1_794_873_600_000);
        assert!(u.starts_with("https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages?$filter=receivedDateTime%20ge%20"), "{u}");
        assert!(u.contains("ge%202026-11-16T00%3A00%3A00Z%20and%20receivedDateTime%20lt%202026-11-17T00%3A00%3A01Z"), "{u}");
        assert!(u.contains("$orderby=receivedDateTime%20desc&$top=50&$select=id,subject"), "{u}");
        assert!(!u.contains(' '));
    }

    #[test]
    fn reads_a_graph_message() {
        let v = json!({
            "id": "AAMk1", "subject": "Leave approval", "isRead": false, "inferenceClassification": "focused",
            "receivedDateTime": "2026-11-16T05:02:03Z",
            "from": { "emailAddress": { "name": "Rahul Verma", "address": "rahul@contoso.com" } },
            "toRecipients": [{ "emailAddress": { "name": "", "address": "me@hotmail.com" } }],
            "uniqueBody": { "contentType": "text", "content": "Please approve my leave for 20 Nov.\r\n\r\nThanks\r\nRahul" },
            "bodyPreview": "Please approve", "webLink": "https://outlook.live.com/owa/?ItemID=AAMk1"
        });
        let m = parse_message(&v);
        assert_eq!((m.from_name.as_str(), m.from_email.as_str(), m.to.as_str()), ("Rahul Verma", "rahul@contoso.com", "me@hotmail.com"));
        assert_eq!(m.body, "Please approve my leave for 20 Nov.\nThanks\nRahul");
        assert_eq!(m.received_at, 1_794_805_323_000);
        assert!(m.unread);
        assert_eq!((m.folder.as_str(), m.link.as_str()), ("Focused", "https://outlook.live.com/owa/?ItemID=AAMk1"));
        let other = json!({ "id": "2", "inferenceClassification": "other", "isRead": true, "bodyPreview": "Weekly digest" });
        let m = parse_message(&other);
        assert_eq!((m.folder.as_str(), m.body.as_str(), m.unread), ("Other", "Weekly digest", false));
    }
}
