//! The providers' official sign-in for desktop apps (OAuth 2.0 authorization code with PKCE, RFC 8252): the sign-in
//! page opens in the user's default browser, where they are usually signed in already, so it is one click to allow
//! read-only access. The browser comes back to a one-shot listener on 127.0.0.1; wfaster never sees the password.
use super::vault;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the sign-in page may stay open before wfaster gives up waiting.
const SIGN_IN_WAIT: Duration = Duration::from_secs(5 * 60);

pub struct Client {
    pub client_id: String,
    /// Google's desktop clients have a "secret" that is not confidential (it ships in every copy of the app).
    pub client_secret: Option<String>,
    pub auth_url: &'static str,
    pub token_url: &'static str,
    pub scope: &'static str,
    /// "127.0.0.1" (Google) or "localhost" (Microsoft's registered redirect is http://localhost, any port).
    pub redirect_host: &'static str,
    /// Extra parameters for the sign-in page (e.g. ask Google for lasting access).
    pub extra: &'static [(&'static str, &'static str)],
    /// The token endpoint wants the scope again (Microsoft).
    pub scope_on_token: bool,
}

#[derive(Debug)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: u64,
}

/// The provider ended wfaster's access (password changed, access removed, or unused for months): sign in again.
#[derive(Debug)]
pub struct SignInAgain;

impl std::fmt::Display for SignInAgain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the sign-in has ended")
    }
}
impl std::error::Error for SignInAgain {}

pub fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 3);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// PKCE: the browser carries only the hash of a random secret that stays in wfaster (RFC 7636, S256).
pub fn code_challenge(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

pub fn sign_in_url(client: &Client, redirect: &str, challenge: &str, state: &str) -> String {
    let mut url = url::Url::parse(client.auth_url).expect("valid sign-in URL");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("response_type", "code")
            .append_pair("scope", client.scope)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state);
        for (k, v) in client.extra {
            q.append_pair(k, v);
        }
    }
    url.into()
}

#[derive(Debug, PartialEq)]
pub enum Redirect {
    Code(String),
    /// The user pressed Cancel / Deny, or the provider refused (the text says why).
    Refused(String),
    /// Not our redirect (a favicon request, or a stale tab from an earlier sign-in).
    Other,
}

/// Reads the first line of the browser's request, e.g. "GET /?code=...&state=... HTTP/1.1".
pub fn parse_redirect(request_line: &str, state: &str) -> Redirect {
    let Some(target) = request_line.strip_prefix("GET ").and_then(|r| r.split(' ').next()) else { return Redirect::Other };
    let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{target}")) else { return Redirect::Other };
    let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    if get("state").as_deref() != Some(state) {
        return Redirect::Other;
    }
    if let Some(code) = get("code").filter(|c| !c.is_empty()) {
        return Redirect::Code(code);
    }
    match get("error") {
        Some(e) => Redirect::Refused(get("error_description").unwrap_or(e)),
        None => Redirect::Other,
    }
}

fn page(title: &str, text: &str) -> String {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>wfaster</title><style>body{{font:16px system-ui,sans-serif;\
         display:grid;place-items:center;height:90vh;margin:0;color:#1d2433}}div{{max-width:440px;text-align:center}}\
         h1{{font-size:22px}}p{{color:#5b6475}}</style></head><body><div><h1>{title}</h1><p>{text}</p></div></body></html>"
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn read_request_line(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while buf.len() < 16 * 1024 && !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8_lossy(&buf).lines().next().unwrap_or_default().to_string()
}

/// Waits (blocking) for the browser to come back with the sign-in code.
fn wait_for_code(listener: TcpListener, state: &str, cancel: &AtomicBool) -> Result<String> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + SIGN_IN_WAIT;
    loop {
        if cancel.load(Ordering::SeqCst) {
            bail!("Sign-in cancelled.");
        }
        if Instant::now() > deadline {
            bail!("The sign-in page was not finished within 5 minutes. Try again.");
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let _ = stream.set_nonblocking(false);
        match parse_redirect(&read_request_line(&mut stream), state) {
            Redirect::Code(code) => {
                let _ = stream.write_all(page("wfaster is connected", "You can close this tab and go back to wfaster.").as_bytes());
                return Ok(code);
            }
            Redirect::Refused(why) => {
                let _ = stream.write_all(page("Not connected", "wfaster did not get access. You can close this tab.").as_bytes());
                bail!("Sign-in was not completed ({why}).");
            }
            Redirect::Other => {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        }
    }
}

/// Opens the provider's sign-in page in the default browser and returns the tokens once the user allowed access.
/// `cancel` stops the wait (a newer sign-in, or the user clicked Cancel).
pub async fn sign_in(
    http: &reqwest::Client,
    client: &Client,
    open: impl FnOnce(&str) -> Result<()>,
    cancel: Arc<AtomicBool>,
) -> Result<Tokens> {
    let listener = TcpListener::bind("127.0.0.1:0").context("could not open the sign-in return address")?;
    let redirect = format!("http://{}:{}", client.redirect_host, listener.local_addr()?.port());
    let verifier = b64url(&vault::random(32));
    let state = b64url(&vault::random(16));
    open(&sign_in_url(client, &redirect, &code_challenge(&verifier), &state))?;
    let wait_state = state.clone();
    let code = tokio::task::spawn_blocking(move || wait_for_code(listener, &wait_state, &cancel)).await??;
    let mut params = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("redirect_uri", redirect),
        ("code_verifier", verifier),
    ];
    if client.scope_on_token {
        params.push(("scope", client.scope.to_string()));
    }
    token_request(http, client, params).await
}

/// A fresh access token from the saved refresh token. Microsoft also sends a new refresh token to save.
pub async fn refresh(http: &reqwest::Client, client: &Client, refresh_token: &str) -> Result<Tokens> {
    let mut params = vec![("grant_type", "refresh_token".to_string()), ("refresh_token", refresh_token.to_string())];
    if client.scope_on_token {
        params.push(("scope", client.scope.to_string()));
    }
    token_request(http, client, params).await
}

async fn token_request(http: &reqwest::Client, client: &Client, mut params: Vec<(&str, String)>) -> Result<Tokens> {
    params.push(("client_id", client.client_id.clone()));
    if let Some(secret) = &client.client_secret {
        params.push(("client_secret", secret.clone()));
    }
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params.iter().map(|(k, v)| (*k, v.as_str()))).finish();
    let res = http
        .post(client.token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .context("could not reach the sign-in server (are you online?)")?;
    let status = res.status();
    let v: Value = res.json().await.context("the sign-in server sent an unexpected answer")?;
    if !status.is_success() {
        if v["error"] == "invalid_grant" {
            return Err(SignInAgain.into());
        }
        let why = v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("unknown error");
        return Err(anyhow!("Sign-in failed: {why}"));
    }
    Ok(Tokens {
        access_token: v["access_token"].as_str().ok_or_else(|| anyhow!("the sign-in server sent no access token"))?.to_string(),
        refresh_token: v["refresh_token"].as_str().map(str::to_string),
        expires_in: v["expires_in"].as_u64().unwrap_or(3600),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_7636_example() {
        assert_eq!(code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"fo"), "Zm8");
        assert_eq!(b64url(b"foo"), "Zm9v");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn reads_the_browser_redirect() {
        let s = "abc";
        assert_eq!(parse_redirect("GET /?code=4%2F0Ab&state=abc&scope=x HTTP/1.1", s), Redirect::Code("4/0Ab".into()));
        assert_eq!(parse_redirect("GET /?state=abc&error=access_denied HTTP/1.1", s), Redirect::Refused("access_denied".into()));
        assert_eq!(parse_redirect("GET /?code=zzz&state=other HTTP/1.1", s), Redirect::Other, "another sign-in's tab");
        assert_eq!(parse_redirect("GET /favicon.ico HTTP/1.1", s), Redirect::Other);
        assert_eq!(parse_redirect("POST /?code=a&state=abc HTTP/1.1", s), Redirect::Other);
    }

    #[test]
    fn sign_in_url_has_pkce_and_state() {
        let c = Client {
            client_id: "id-1".into(),
            client_secret: None,
            auth_url: "https://login.example.com/authorize",
            token_url: "https://login.example.com/token",
            scope: "offline_access Mail.Read",
            redirect_host: "localhost",
            extra: &[("prompt", "select_account")],
            scope_on_token: true,
        };
        let u = url::Url::parse(&sign_in_url(&c, "http://localhost:5000", "CH", "ST")).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["redirect_uri"], "http://localhost:5000");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["scope"], "offline_access Mail.Read");
        assert_eq!((q["state"].as_str(), q["prompt"].as_str()), ("ST", "select_account"));
    }

    /// The whole loop on 127.0.0.1: a stray request is ignored, the real redirect returns the code.
    #[test]
    fn listener_returns_the_code_from_the_browser() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let browser = std::thread::spawn(move || {
            for path in ["/favicon.ico", "/?code=good&state=S1"] {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                s.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()).unwrap();
                let mut reply = String::new();
                let _ = s.read_to_string(&mut reply);
                if path.contains("code") {
                    assert!(reply.contains("wfaster is connected"), "{reply}");
                }
            }
        });
        let code = wait_for_code(listener, "S1", &AtomicBool::new(false)).unwrap();
        browser.join().unwrap();
        assert_eq!(code, "good");
        // Cancelled: returns at once.
        let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(wait_for_code(l2, "S1", &AtomicBool::new(true)).is_err());
    }
}
