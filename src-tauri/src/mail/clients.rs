//! wfaster's app IDs for the official Google and Microsoft sign-in. The publisher creates them once (free) in
//! Google Cloud and Microsoft Entra: see docs/email-sign-in-setup.md. They identify the app on the sign-in page;
//! they are not passwords. (Google's desktop "client secret" is public by design: it ships in every copy.)
//! A build can also set them with the WFASTER_GOOGLE_CLIENT_ID, WFASTER_GOOGLE_CLIENT_SECRET and
//! WFASTER_MICROSOFT_CLIENT_ID environment variables. Empty: that provider is not set up in this build.
use super::oauth::Client;
use super::Provider;

const GOOGLE_CLIENT_ID: &str = "";
const GOOGLE_CLIENT_SECRET: &str = "";
const MICROSOFT_CLIENT_ID: &str = "";

fn pick(build_env: Option<&'static str>, constant: &'static str) -> &'static str {
    build_env.filter(|v| !v.trim().is_empty()).unwrap_or(constant).trim()
}

pub fn client(provider: Provider) -> Option<Client> {
    match provider {
        Provider::Google => {
            let id = pick(option_env!("WFASTER_GOOGLE_CLIENT_ID"), GOOGLE_CLIENT_ID);
            let secret = pick(option_env!("WFASTER_GOOGLE_CLIENT_SECRET"), GOOGLE_CLIENT_SECRET);
            (!id.is_empty()).then(|| Client {
                client_id: id.to_string(),
                client_secret: (!secret.is_empty()).then(|| secret.to_string()),
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth",
                token_url: "https://oauth2.googleapis.com/token",
                // Read-only: wfaster can't send, delete, label or mark mail as read.
                scope: "https://www.googleapis.com/auth/gmail.readonly",
                redirect_host: "127.0.0.1",
                // A refresh token (lasting access) and the account chooser, for people with several Google accounts.
                extra: &[("access_type", "offline"), ("prompt", "select_account consent")],
                scope_on_token: false,
            })
        }
        Provider::Microsoft => {
            let id = pick(option_env!("WFASTER_MICROSOFT_CLIENT_ID"), MICROSOFT_CLIENT_ID);
            (!id.is_empty()).then(|| Client {
                client_id: id.to_string(),
                client_secret: None,
                // "common": personal accounts (Outlook.com, Hotmail, Live, MSN) and work or school accounts.
                auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
                scope: "offline_access https://graph.microsoft.com/User.Read https://graph.microsoft.com/Mail.Read",
                redirect_host: "localhost",
                extra: &[("prompt", "select_account")],
                scope_on_token: true,
            })
        }
    }
}
