# Email actions: setting up the Google and Microsoft sign-in

Email actions uses Google's and Microsoft's own sign-in, which opens in the default browser. wfaster asks for
**read-only** access to mail. It never sees the password, and it can't send, delete or change mail.

For the sign-in page to know which app is asking, wfaster needs two free app IDs that the publisher creates once. Users
of wfaster never do this.

## 1. Google (Gmail / Google Mail / Google Workspace)

1. Open <https://console.cloud.google.com/>, signed in with the Google account that publishes wfaster.
2. Create a project named **wfaster**.
3. **APIs & Services → Library**: find **Gmail API** and click **Enable**.
4. **Google Auth Platform → Branding** (formerly "OAuth consent screen"):
   - App name **wfaster**, with your support email.
   - Audience: **External**.
   - Data access: add the scope `https://www.googleapis.com/auth/gmail.readonly`.
5. **Audience → Publish app** (status **In production**).
   - **In testing**, Google ends the sign-in after 7 days.
   - **In production but not verified**, people see "Google hasn't verified this app": they click **Advanced → Go to
     wfaster**. Up to 100 people can sign in this way.
   - To go beyond 100 people and remove the warning, Gmail access needs Google's verification, including a security
     assessment.
6. **Clients → Create client**:
   - Application type: **Desktop app**, name **wfaster**.
   - Copy the **Client ID** and the **Client secret**.
   - Google treats a desktop client's secret as public: it ships inside every copy of the app.

## 2. Microsoft (Outlook / Hotmail / Live / MSN / work Microsoft 365)

1. Open <https://entra.microsoft.com/> (or <https://portal.azure.com/> → **Microsoft Entra ID**), signed in with the
   Microsoft account that publishes wfaster.
   - If it says the account has no directory, create a free Azure account first.
   - Registering an app costs nothing.
2. **App registrations → New registration**:
   - Name: **wfaster**
   - Supported account types: **Accounts in any organizational directory and personal Microsoft accounts**
   - Redirect URI: platform **Public client/native (mobile & desktop)**, value `http://localhost`
3. Click **Register**, then copy the **Application (client) ID**.
4. **API permissions**: check that these Microsoft Graph *delegated* permissions are listed: `User.Read` and
   `Mail.Read` (plus `offline_access`). No admin consent is needed; each person allows them at sign-in.
5. No client secret is needed. wfaster is a public client and uses PKCE.

## 3. Put the IDs into wfaster

Choose one of these:

- Edit `src-tauri/src/mail/clients.rs`: set `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` and `MICROSOFT_CLIENT_ID`.
- Or set the environment variables `WFASTER_GOOGLE_CLIENT_ID`, `WFASTER_GOOGLE_CLIENT_SECRET` and
  `WFASTER_MICROSOFT_CLIENT_ID` when building.

Then build as usual. While no ID is set, the Email actions page is hidden. With only one set, the other provider's
**Connect** button is greyed out.

## What happens at sign-in

1. **Connect Gmail** or **Connect Outlook** opens the provider's page in the default browser. If you're already signed
   in there, you pick the account and click **Allow**.
2. The browser comes back to `http://127.0.0.1:<port>` (Google) or `http://localhost:<port>` (Microsoft), which
   wfaster listens on only during the sign-in. The page says "wfaster is connected".
3. wfaster keeps the lasting sign-in (refresh token) encrypted with Windows DPAPI in its database. Only this Windows
   user can decrypt it. **Disconnect** deletes it.
4. You can also remove wfaster's access from the account:
   - Google: <https://myaccount.google.com/permissions>
   - Microsoft: <https://account.live.com/consent/Manage>
