//! Email actions: reads the inbox of the user's Gmail / Google Mail and Outlook / Hotmail accounts for a period
//! (last 24 hours, yesterday, last 2-28 days) and sorts every mail with the local AI into "to do" (with the
//! actions to take), "for your information" and "skipped".
//!
//! Sign-in is Google's and Microsoft's own, in the default browser, with read-only access: wfaster never sees the
//! password and cannot send, delete or change mail (nothing is marked as read). Mail bodies are only held in
//! memory while the AI reads them; the database keeps the sender, subject, link and the AI's summary and actions.
//! The only internet traffic is to the providers' sign-in and mail servers, when the user connects an account or
//! clicks "Read my email". The AI runs on this PC.
mod clients;
mod digest;
mod gmail;
mod oauth;
mod outlook;
pub mod period;
mod text;
mod vault;

use crate::db::{MailAccount, MailItem};
use crate::AppState;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

/// Characters of each mail the AI reads (the new text of a reply; quoted mail is cut first).
pub(crate) const BODY_CHARS: usize = 1_800;
/// At most this many mails per account and run (newest first); the page says when more were left out.
const CAP_PER_ACCOUNT: usize = 300;
/// Gmail mails fetched at the same time.
const FETCH_PARALLEL: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Google,
    Microsoft,
}

impl Provider {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "google" => Some(Provider::Google),
            "microsoft" => Some(Provider::Microsoft),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Google => "google",
            Provider::Microsoft => "microsoft",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Provider::Google => "Google",
            Provider::Microsoft => "Microsoft",
        }
    }
}

/// One mail as read from the provider.
#[derive(Clone, Debug)]
pub struct Mail {
    pub id: String,
    pub received_at: i64,
    pub from_name: String,
    pub from_email: String,
    pub to: String,
    pub subject: String,
    /// Cleaned new text, at most `BODY_CHARS` (never stored).
    pub body: String,
    /// Opens the mail in Gmail / Outlook on the web.
    pub link: String,
    pub unread: bool,
    /// Where the provider filed it: Gmail "Primary" / "Updates" / "Promotions" / ..., Outlook "Focused" / "Other".
    pub folder: String,
}

/// GET a JSON API with the access token; the provider's own error message on failure.
pub(crate) async fn api_get(http: &reqwest::Client, url: &str, token: &str, header: Option<(&str, &str)>) -> Result<Value> {
    let mut req = http.get(url).bearer_auth(token);
    if let Some((k, v)) = header {
        req = req.header(k, v);
    }
    let res = req.send().await.context("could not reach the mail server (are you online?)")?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().or(v["error"].as_str()).unwrap_or("no details");
        bail!("the mail server said {status}: {msg}");
    }
    Ok(v)
}

fn http() -> reqwest::Client {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .user_agent("wfaster")
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(90))
            .build()
            .expect("http client")
    })
    .clone()
}

/// Access tokens (about an hour each), in memory only.
fn tokens() -> &'static Mutex<HashMap<i64, (String, Instant)>> {
    static T: OnceLock<Mutex<HashMap<i64, (String, Instant)>>> = OnceLock::new();
    T.get_or_init(Default::default)
}

fn remember_token(id: i64, token: &oauth::Tokens) {
    let valid = Duration::from_secs(token.expires_in.saturating_sub(120).max(60));
    tokens().lock().unwrap().insert(id, (token.access_token.clone(), Instant::now() + valid));
}

/// Which providers this build can sign in to (their app IDs are set).
pub fn setup() -> Value {
    json!({
        "google": clients::client(Provider::Google).is_some(),
        "microsoft": clients::client(Provider::Microsoft).is_some(),
    })
}

/// The cancel switch of the sign-in that is waiting in the browser.
fn waiting_sign_in() -> &'static Mutex<Option<Arc<AtomicBool>>> {
    static S: OnceLock<Mutex<Option<Arc<AtomicBool>>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

pub fn cancel_sign_in() {
    if let Some(c) = waiting_sign_in().lock().unwrap().take() {
        c.store(true, Ordering::SeqCst);
    }
}

/// Opens the provider's sign-in in the default browser and saves the account once access is allowed.
pub async fn connect(app: &AppHandle, provider: Provider) -> Result<MailAccount> {
    let client = clients::client(provider)
        .ok_or_else(|| anyhow!("{} sign-in is not set up in this copy of wfaster yet.", provider.label()))?;
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(previous) = waiting_sign_in().lock().unwrap().replace(cancel.clone()) {
        previous.store(true, Ordering::SeqCst); // a new sign-in replaces one still waiting
    }
    let http = http();
    let open = |url: &str| tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| anyhow!("could not open the browser: {e}"));
    let signed_in = oauth::sign_in(&http, &client, open, cancel).await;
    crate::show_main(app);
    let tokens = signed_in?;
    let refresh = tokens
        .refresh_token
        .clone()
        .ok_or_else(|| anyhow!("{} did not give lasting access. Try Connect again.", provider.label()))?;
    let (email, name) = match provider {
        Provider::Google => gmail::profile(&http, &tokens.access_token).await?,
        Provider::Microsoft => outlook::profile(&http, &tokens.access_token).await?,
    };
    if email.is_empty() {
        bail!("{} did not say which mailbox this is.", provider.label());
    }
    let db = app.state::<AppState>().db.clone();
    let id = db.upsert_mail_account(provider.as_str(), &email, &name, &vault::protect(refresh.as_bytes())?)?;
    remember_token(id, &tokens);
    let _ = app.emit("mail-accounts", ());
    db.mail_accounts()?.into_iter().find(|a| a.id == id).ok_or_else(|| anyhow!("account not saved"))
}

/// Forgets the account on this PC: its saved sign-in and its sorted mail.
pub fn disconnect(app: &AppHandle, id: i64) -> Result<()> {
    if RUNNING.load(Ordering::SeqCst) {
        bail!("Wait until wfaster has finished reading your email.");
    }
    tokens().lock().unwrap().remove(&id);
    app.state::<AppState>().db.delete_mail_account(id)?;
    let _ = app.emit("mail-accounts", ());
    let _ = app.emit("mail-items", ());
    Ok(())
}

async fn access_token(app: &AppHandle, http: &reqwest::Client, account: &MailAccount) -> Result<String> {
    if let Some((t, until)) = tokens().lock().unwrap().get(&account.id) {
        if Instant::now() < *until {
            return Ok(t.clone());
        }
    }
    let provider = Provider::parse(&account.provider).ok_or_else(|| anyhow!("unknown mail provider"))?;
    let client = clients::client(provider)
        .ok_or_else(|| anyhow!("{} sign-in is not set up in this copy of wfaster.", provider.label()))?;
    let db = app.state::<AppState>().db.clone();
    let sealed = db.mail_account_secret(account.id)?.ok_or_else(|| anyhow!("no saved sign-in"))?;
    let refresh = String::from_utf8(vault::unprotect(&sealed)?)?;
    let fresh = match oauth::refresh(http, &client, &refresh).await {
        Ok(t) => t,
        Err(e) if e.is::<oauth::SignInAgain>() => {
            db.set_mail_needs_sign_in(account.id, true)?;
            let _ = app.emit("mail-accounts", ());
            bail!("{} ended wfaster's access. Click Connect again to sign in.", provider.label());
        }
        Err(e) => return Err(e),
    };
    if let Some(new) = fresh.refresh_token.as_deref().filter(|n| *n != refresh) {
        db.set_mail_account_secret(account.id, &vault::protect(new.as_bytes())?)?;
    }
    remember_token(account.id, &fresh);
    Ok(fresh.access_token)
}

// ---------------------------------------------------------------- reading

static RUNNING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub running: bool,
    /// "fetch" (reading the inbox), "sort" (the AI is sorting), "done"
    pub stage: String,
    pub account: String,
    pub done: usize,
    pub total: usize,
    pub period: String,
    /// Accounts that could not be read, with the reason.
    pub problems: Vec<String>,
    /// More mails than `CAP_PER_ACCOUNT` in the period: the oldest were left out.
    pub capped: bool,
    pub error: Option<String>,
    pub finished_at: Option<i64>,
}

fn progress_cell() -> &'static Mutex<Progress> {
    static P: OnceLock<Mutex<Progress>> = OnceLock::new();
    P.get_or_init(Default::default)
}

pub fn progress() -> Progress {
    progress_cell().lock().unwrap().clone()
}

fn update(app: &AppHandle, f: impl FnOnce(&mut Progress)) {
    let p = {
        let mut p = progress_cell().lock().unwrap();
        f(&mut p);
        p.clone()
    };
    let _ = app.emit("mail-progress", p);
}

pub fn stop_reading() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Starts reading all connected accounts for the period in the background ("mail-progress" events).
pub fn start_reading(app: AppHandle, period: String) -> Result<()> {
    if !period::PERIODS.contains(&period.as_str()) {
        bail!("Unknown period \"{period}\".");
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        bail!("wfaster is already reading your email.");
    }
    CANCEL.store(false, Ordering::SeqCst);
    update(&app, |p| *p = Progress { running: true, stage: "fetch".into(), period: period.clone(), ..Default::default() });
    tauri::async_runtime::spawn(async move {
        let result = read_all(&app, &period).await;
        RUNNING.store(false, Ordering::SeqCst);
        update(&app, |p| {
            p.running = false;
            p.stage = "done".into();
            p.error = result.err().map(|e| format!("{e:#}"));
            p.finished_at = Some(chrono::Utc::now().timestamp_millis());
        });
        let _ = app.emit("mail-items", ());
    });
    Ok(())
}

/// The inbox mails of one account in the period that the AI has not sorted yet. Sorted mails that are no longer
/// in the inbox (archived or deleted meanwhile) are dropped from the list.
async fn fetch_account(app: &AppHandle, http: &reqwest::Client, account: &MailAccount, since: i64, until: i64) -> Result<(Vec<Mail>, bool)> {
    let token = access_token(app, http, account).await?;
    let db = app.state::<AppState>().db.clone();
    let known = db.mail_item_ids(account.id)?;
    let (ids, mails) = match Provider::parse(&account.provider) {
        Some(Provider::Google) => {
            let ids = gmail::list(http, &token, since, until, CAP_PER_ACCOUNT).await?;
            let sem = Arc::new(tokio::sync::Semaphore::new(FETCH_PARALLEL));
            let mut set = tokio::task::JoinSet::new();
            for id in ids.iter().filter(|id| !known.contains(*id)) {
                // Each task owns its copies (it may outlive this loop).
                let (id, http, token, email, sem) = (id.clone(), http.clone(), token.clone(), account.email.clone(), sem.clone());
                set.spawn(async move {
                    let _permit = sem.acquire_owned().await;
                    gmail::get(&http, &token, &id, &email).await
                });
            }
            let (mut mails, mut failed) = (Vec::new(), None);
            while let Some(r) = set.join_next().await {
                match r {
                    Ok(Ok(m)) => mails.push(m),
                    Ok(Err(e)) => failed = Some(e),
                    Err(_) => {}
                }
                if CANCEL.load(Ordering::SeqCst) {
                    set.abort_all();
                }
            }
            if let (Some(e), true) = (failed, mails.is_empty()) {
                return Err(e);
            }
            (ids, mails)
        }
        Some(Provider::Microsoft) => {
            let all = outlook::list(http, &token, since, until, CAP_PER_ACCOUNT).await?;
            let ids = all.iter().map(|m| m.id.clone()).collect();
            (ids, all.into_iter().filter(|m| !known.contains(&m.id)).collect())
        }
        None => bail!("unknown mail provider"),
    };
    let capped = ids.len() >= CAP_PER_ACCOUNT;
    if !capped && !CANCEL.load(Ordering::SeqCst) {
        db.remove_mail_items_not_in(account.id, since, until, &ids.into_iter().collect::<HashSet<_>>())?;
    }
    Ok((mails, capped))
}

async fn read_all(app: &AppHandle, period_id: &str) -> Result<()> {
    let st = app.state::<AppState>();
    let (db, engines) = (st.db.clone(), st.engines.clone());
    let settings = st.settings.read().unwrap().clone();
    let now = chrono::Local::now();
    let (since, until) = period::range(period_id, now).ok_or_else(|| anyhow!("unknown period"))?;
    let accounts = db.mail_accounts()?;
    if accounts.is_empty() {
        bail!("Connect Gmail or Outlook first.");
    }
    // Sorted mail older than 60 days is not shown any more.
    db.prune_mail_items(now.timestamp_millis() - 60 * 86_400_000)?;
    let http = http();
    let mut todo: Vec<(i64, Mail)> = Vec::new();
    for account in &accounts {
        update(app, |p| p.account = account.email.clone());
        match fetch_account(app, &http, account, since, until).await {
            Ok((mails, capped)) => {
                todo.extend(mails.into_iter().map(|m| (account.id, m)));
                update(app, |p| p.capped |= capped);
            }
            Err(e) => {
                let why = format!("{}: {e:#}", account.email);
                update(app, |p| p.problems.push(why));
            }
        }
        if CANCEL.load(Ordering::SeqCst) {
            return Ok(());
        }
    }
    let _ = app.emit("mail-items", ()); // archived mail may have been dropped
    todo.sort_by_key(|(_, m)| -m.received_at);
    let total = todo.len();
    update(app, |p| {
        p.stage = "sort".into();
        p.total = total;
        p.account.clear();
    });
    if total == 0 {
        return Ok(());
    }
    let hold = engines.hold_notes();
    let today = now.format("%a %d %b %Y").to_string();
    let sorted = async {
        for (i, (account_id, mail)) in todo.iter().enumerate() {
            if CANCEL.load(Ordering::SeqCst) {
                break;
            }
            let analysis = digest::analyze(&engines, &settings.llm_model, &settings.notes_language, mail, &today).await?;
            db.put_mail_item(&MailItem {
                account_id: *account_id,
                msg_id: mail.id.clone(),
                received_at: mail.received_at,
                from_name: mail.from_name.clone(),
                from_email: mail.from_email.clone(),
                subject: mail.subject.clone(),
                link: mail.link.clone(),
                unread: mail.unread,
                analysis: serde_json::to_value(&analysis)?,
            })?;
            update(app, |p| p.done = i + 1);
            let _ = app.emit("mail-items", ());
        }
        anyhow::Ok(())
    }
    .await;
    drop(hold);
    engines.stop_llama().await; // gives the RAM back unless meeting notes are being written
    sorted
}

/// Opens a mail in Gmail / Outlook on the web (only links to those sites).
pub fn open_link(link: &str) -> Result<()> {
    let u = url::Url::parse(link).context("not a link")?;
    let allowed = ["mail.google.com", "outlook.live.com", "outlook.office.com", "outlook.office365.com"];
    if u.scheme() != "https" || !u.host_str().is_some_and(|h| allowed.contains(&h)) {
        bail!("Not a Gmail or Outlook link.");
    }
    tauri_plugin_opener::open_url(link, None::<&str>).map_err(|e| anyhow!("could not open the browser: {e}"))
}
