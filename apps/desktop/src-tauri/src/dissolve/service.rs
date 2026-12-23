//! Connecting a dissolve.email account, collecting its inboxes' mail, and making, extending and burning inboxes. Each
//! inbox is a folder of the dissolve.email workspace, named by its address.
//!
//! Collecting follows the plan, as the website does: on Pro and up, the account stream says the moment mail lands and
//! the loop collects at once (with a check every ten minutes as a safety net); otherwise the loop checks every minute.
//! A check reads the changes feed, one call for every inbox; a server without the feed is polled inbox by inbox.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use buun_mail_message::{Contact, Outgoing, build, rfc3339, unix_of};
use buun_mail_store::Placement;
use serde::Serialize;
use tauri::AppHandle;

use super::WORKSPACE;
use super::api::{Api, ApiError, Feed, Me, Meter, Persona, RemoteIdentity, RemoteInbox, RemoteMessage};
use super::identity_events::{IdentityChange, IdentitySink, record_of};
use super::oauth::{self, Metadata, OAuthError, SIGN_IN_WAIT};
use super::settings::{self, Account, DissolveSettings, Extensions, KnownInbox};
use super::stream::{self, Ended, Heartbeat};
use crate::dto::MessageDto;
use crate::error::AppError;
use crate::events;
use crate::mailbox::{Actor, Mailbox, ProvidedWorkspace, unix_now};

/// How often the inboxes are checked without the live stream: dissolve.email's poll interval for the feed.
const INTERVAL: Duration = Duration::from_secs(60);

/// How often they are checked while the live stream is up, as a safety net for an event that was lost.
const SAFETY_EVERY: Duration = Duration::from_mins(10);

/// How long the stream waits before trying again after a plan without it, or a server without it, in seconds.
const STREAM_RETRY_LATER: i64 = 15 * 60;

/// How long a server without the changes feed is polled inbox by inbox before the feed is tried again, in seconds.
const FEED_RETRY_LATER: i64 = 60 * 60;

/// The first and the longest wait before the stream reconnects after a drop.
const STREAM_RETRY_FIRST: Duration = Duration::from_secs(5);
const STREAM_RETRY_MOST: Duration = Duration::from_mins(5);

/// The most pages of the changes feed one check reads, 200 changes each; the rest come on the next.
const FEED_PAGES: usize = 10;

/// How many inboxes' messages one check lists. dissolve.email allows five message polls a minute from one address,
/// so a check takes four and the rest come on the next, in turn, until it offers one call for every inbox.
pub const POLLS_PER_CHECK: usize = 4;

/// Refresh the access token when it has less than this left, in seconds.
const REFRESH_AHEAD: i64 = 120;

/// The message polls a minute dissolve.email allows from one address.
pub const SERVER_POLLS_PER_MINUTE: i64 = 5;

/// How often the plan and its limits are read again, in seconds.
const ME_EVERY: i64 = 300;

/// The window API calls are counted over.
const CALL_WINDOW: Duration = Duration::from_secs(60);

/// The plan's limits and what is used of them, as far as dissolve.email reports or this app has seen.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DissolveLimitsDto {
    /// The plan.
    pub plan: Option<String>,
    /// Live inboxes against the plan's cap.
    pub inboxes: Meter,
    /// How long a new inbox lasts.
    pub inbox_minutes: Option<i64>,
    /// The longest an inbox can live, extensions included.
    pub lifetime_minutes: Option<i64>,
    /// Extensions per inbox; negative for unlimited.
    pub extensions_per_inbox: Option<i64>,
    /// Whether the name before the @ can be chosen.
    pub custom_names: Option<bool>,
    /// New inboxes this hour: the plan's limit, and the count when dissolve.email reported it.
    pub hourly_creations: Meter,
    /// API calls this minute: counted by this app unless dissolve.email reports its own count.
    pub requests: Meter,
    /// Message polls a minute: what this app makes of what dissolve.email allows.
    pub message_checks: Meter,
}

/// One inbox as the app shows it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DissolveInboxDto {
    /// Its id on dissolve.email.
    pub id: String,
    /// Its address, which is also its folder's name.
    pub address: String,
    /// The name the person gave it.
    pub name: Option<String>,
    /// When it ends, RFC 3339.
    pub expires_at: String,
    /// True once it has ended on dissolve.email and its mail was kept here.
    pub ended: bool,
    /// Messages of it stored here.
    pub stored: usize,
    /// Its extensions, as last reported.
    pub extensions: Option<Extensions>,
    /// True when it is known to have an agent identity.
    pub identity: bool,
}

/// An agent identity as the window sees it: never the password, which only [`DissolveService::identity_password`]
/// gives, through the reveal lock.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityDto {
    /// Its id on dissolve.email.
    pub id: String,
    /// The email to sign up with: the inbox's address.
    pub email: String,
    /// Whether dissolve.email holds a password for it that can be read now.
    pub has_password: bool,
    /// The made-up person to fill the form in with.
    pub persona: Option<Persona>,
}

impl From<RemoteIdentity> for IdentityDto {
    fn from(identity: RemoteIdentity) -> Self {
        Self { id: identity.id, email: identity.email, has_password: identity.password.is_some_and(|password| !password.is_empty()), persona: identity.persona }
    }
}

/// A new inbox, with the identity made with it or why there is none.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MadeInboxDto {
    /// The inbox.
    #[serde(flatten)]
    pub inbox: DissolveInboxDto,
    /// Its agent identity, when one was made.
    pub identity_made: Option<IdentityDto>,
    /// Why one asked for was not made, in dissolve.email's words.
    pub identity_skipped: Option<String>,
}

/// Agent identities: whether the plan has them, whether this app may make them, and how many are live.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DissolveIdentitiesDto {
    /// Whether the plan includes them; `None` until dissolve.email has said.
    pub plan: Option<bool>,
    /// True when the person approved them for this app, so it can make and read them.
    pub granted: bool,
    /// Inboxes here with an identity, against the plan's cap.
    pub live: Meter,
    /// Make one with each new address.
    pub with_new: bool,
}

/// The connection as Settings and the workspace header show it. Never a token.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DissolveStatusDto {
    /// True while signed in.
    pub connected: bool,
    /// The server.
    pub server: String,
    /// The account's email.
    pub email: Option<String>,
    /// The account's plan.
    pub plan: Option<String>,
    /// Keep mail after its inbox ends.
    pub keep_after_expiry: bool,
    /// Every inbox, live ones first, newest first.
    pub inboxes: Vec<DissolveInboxDto>,
    /// When it was last checked, RFC 3339.
    pub last_checked: Option<String>,
    /// What went wrong last, if anything.
    pub problem: Option<String>,
    /// The plan's limits and what is used of them.
    pub limits: DissolveLimitsDto,
    /// Agent identities on this plan and sign-in.
    pub identities: DissolveIdentitiesDto,
}

#[derive(Default)]
struct Progress {
    last_checked: Option<String>,
    problem: Option<String>,
    turn: usize,
    /// The account as `/v1/me` last answered, and when.
    me: Option<(Me, i64)>,
    /// New inboxes this hour, as a refusal last reported them.
    hourly: Option<Meter>,
    /// When each API call of the last minute was made.
    calls: VecDeque<Instant>,
    /// Until when (Unix seconds) the changes feed is not tried: the server has none.
    feed_off_until: i64,
    /// Until when (Unix seconds) the stream is not tried: the plan or the server has none.
    stream_off_until: i64,
    /// Inboxes still to poll one by one after the feed starts (or starts again), for mail from before its cursor.
    sweep: Vec<String>,
}

type Opener = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub(super) struct Inner {
    config_folder: PathBuf,
    pub(super) settings: Mutex<DissolveSettings>,
    progress: Mutex<Progress>,
    metadata: Mutex<Option<Metadata>>,
    pub(super) checking: Mutex<()>,
    /// Set by the stream (or Check now) to collect at once; the loop waits on it.
    woken: Mutex<bool>,
    wake: Condvar,
    /// True while the account stream is up, so the loop only checks as a safety net.
    live: AtomicBool,
    pub(super) mailbox: Arc<Mailbox>,
    app: Option<AppHandle>,
    open_browser: Opener,
    /// Hears identity changes (`identity_events`), once `lib.rs` connects one.
    pub(super) identity_sink: Mutex<Option<IdentitySink>>,
}

/// The dissolve.email connection. Cheap to clone, so slow work runs away from the window's thread.
#[derive(Clone)]
pub struct DissolveService(pub(super) Arc<Inner>);

impl DissolveService {
    /// Loads the saved account, shows its workspace, and checks every minute while connected.
    #[must_use]
    pub fn start(config_folder: PathBuf, mailbox: Arc<Mailbox>, app: Option<AppHandle>) -> Self {
        let handle = app.clone();
        let open_browser: Opener = Box::new(move |url: &str| {
            use tauri_plugin_opener::OpenerExt as _;
            handle
                .as_ref()
                .ok_or_else(|| "no window to open the browser from".to_owned())?
                .opener()
                .open_url(url, None::<&str>)
                .map_err(|error| error.to_string())
        });
        let service = Self::new(config_folder, mailbox, app, open_browser);
        let looping = service.clone();
        std::thread::spawn(move || looping.run());
        let streaming = service.clone();
        std::thread::spawn(move || streaming.keep_streaming());
        service.watch_changes();
        service
    }

    /// The service without its loop, opening the browser with `open_browser`.
    pub(super) fn new(config_folder: PathBuf, mailbox: Arc<Mailbox>, app: Option<AppHandle>, open_browser: Opener) -> Self {
        let saved = settings::load(&config_folder);
        let service = Self(Arc::new(Inner {
            config_folder,
            settings: Mutex::new(saved),
            progress: Mutex::default(),
            metadata: Mutex::default(),
            checking: Mutex::new(()),
            woken: Mutex::new(false),
            wake: Condvar::new(),
            live: AtomicBool::new(false),
            mailbox,
            app,
            open_browser,
            identity_sink: Mutex::new(None),
        }));
        let _ = service.show_workspace();
        service
    }

    /// The connection and every inbox.
    ///
    /// # Errors
    ///
    /// [`AppError::Poisoned`] after an earlier failure.
    pub fn status(&self) -> Result<DissolveStatusDto, AppError> {
        let saved = self.0.settings.lock()?.clone();
        let progress = self.0.progress.lock()?;
        let mut inboxes: Vec<DissolveInboxDto> = saved
            .inboxes
            .iter()
            .map(|(id, known)| DissolveInboxDto {
                id: id.clone(),
                address: known.address.clone(),
                name: known.custom_name.clone(),
                expires_at: known.expires_at.clone(),
                ended: known.ended,
                stored: known.messages.len(),
                extensions: known.extensions.clone(),
                identity: known.identity.is_some(),
            })
            .collect();
        inboxes.sort_by(|a, b| a.ended.cmp(&b.ended).then_with(|| b.expires_at.cmp(&a.expires_at)));
        Ok(DissolveStatusDto {
            connected: saved.account.is_some(),
            server: saved.server().to_owned(),
            email: saved.account.as_ref().and_then(|account| account.email.clone()),
            plan: saved.account.as_ref().map(|account| account.plan.clone()),
            keep_after_expiry: saved.keep_after_expiry,
            inboxes,
            last_checked: progress.last_checked.clone(),
            problem: progress.problem.clone(),
            limits: limits_of(&saved, &progress),
            identities: identities_of(&saved, &progress),
        })
    }

    /// Signs in: opens the browser at dissolve.email's approval page, waits up to five minutes for it to come back to
    /// this computer, keeps the tokens, then collects. `server` replaces the saved server when given; `identities`
    /// asks for agent identities too (or stops asking), and otherwise the last choice stands.
    ///
    /// # Errors
    ///
    /// Why it failed, in words for Settings.
    pub fn connect(&self, server: Option<&str>, identities: Option<bool>) -> Result<DissolveStatusDto, String> {
        let mut saved = self.0.settings.lock().map_err(|error| error.to_string())?.clone();
        let before = (saved.client_id.clone(), saved.account.as_ref().map(|account| account.refresh_token.clone()));
        if let Some(identities) = identities {
            saved.identities = identities;
        }
        if let Some(server) = server.map(str::trim).filter(|server| !server.is_empty()) {
            check_server(server)?;
            if server.trim_end_matches('/') != saved.server() {
                saved.client_id.clear();
            }
            server.trim_end_matches('/').clone_into(&mut saved.server);
        }
        let metadata = oauth::discover(saved.server()).map_err(|error| error.to_string())?;
        // A client registered for the other way back (a computer's settings restored on a phone) cannot come back here.
        let registered_for = if saved.client_redirect.is_empty() { oauth::REDIRECT } else { saved.client_redirect.as_str() };
        if let Some(own) = oauth::first_party_client(saved.server()) {
            // dissolve.email knows this app: its own client shows as verified, and needs no registration. Kept in
            // memory only until the sign-in succeeds, so a failed one leaves the old client for refreshing its tokens.
            own.clone_into(&mut saved.client_id);
            oauth::REGISTERED_REDIRECT.clone_into(&mut saved.client_redirect);
        } else if saved.client_id.is_empty() || registered_for != oauth::REGISTERED_REDIRECT {
            saved.client_id = oauth::register(&metadata).map_err(|error| error.to_string())?;
            oauth::REGISTERED_REDIRECT.clone_into(&mut saved.client_redirect);
            self.keep_server(&saved)?;
        }
        let way_back = oauth::Return::open().map_err(|error| error.to_string())?;
        let pair = oauth::pkce().map_err(|error| error.to_string())?;
        let state = oauth::random(24).map_err(|error| error.to_string())?;
        let scopes = oauth::scopes(saved.identities);
        let request = oauth::Request {
            client_id: &saved.client_id,
            redirect: way_back.redirect(),
            state: &state,
            challenge: &pair.challenge,
            scopes: &scopes,
            resource: None,
        };
        (self.0.open_browser)(&oauth::authorize_url(&metadata, &request))?;
        let code = way_back.wait(&state, &metadata.issuer, SIGN_IN_WAIT).map_err(|error| error.to_string())?;
        let tokens = oauth::exchange(&metadata, &request, &code, &pair.verifier, unix_now()).map_err(|error| error.to_string())?;
        let me = Api::new(saved.server(), &tokens.access).me().map_err(|error| error.to_string())?;
        let account = Account {
            email: me.email.clone(),
            plan: me.plan.clone(),
            access_token: tokens.access,
            refresh_token: tokens.refresh,
            expires_at: tokens.expires_at,
        };
        if let Ok(mut progress) = self.0.progress.lock() {
            progress.me = Some((me, unix_now()));
        }
        // The browser was out for minutes: only what signing in decides is written, over the settings as they are now.
        self.keep_server(&saved)?;
        self.change(|now| {
            now.identities = saved.identities;
            // A new sign-in starts the changes feed again: the old cursor may be another account's.
            now.cursor = None;
            now.account = Some(account);
        })
        .map_err(|error| error.to_string())?;
        // Signed in with another client (an unverified registered one, now Buun Mail's own): end the old connection,
        // so dissolve.email's connected apps list Buun Mail once.
        if let (old_client, Some(old_refresh)) = before
            && !old_client.is_empty()
            && old_client != saved.client_id
        {
            oauth::revoke(&metadata, &old_client, &old_refresh);
        }
        *self.0.metadata.lock().map_err(|error| error.to_string())? = Some(metadata);
        let _ = self.check();
        self.status().map_err(|error| error.to_string())
    }

    /// Keeps which server and client the app signs in with, and nothing else of `chosen`.
    fn keep_server(&self, chosen: &DissolveSettings) -> Result<(), String> {
        self.change(|now| {
            now.server.clone_from(&chosen.server);
            now.client_id.clone_from(&chosen.client_id);
            now.client_redirect.clone_from(&chosen.client_redirect);
        })
        .map_err(|error| error.to_string())
    }

    /// Signs out: revokes the tokens and forgets them. With `delete_mail`, every message collected from
    /// dissolve.email is deleted here too and the workspace goes; otherwise it stays, readable, until deleted.
    ///
    /// # Errors
    ///
    /// [`AppError`] when the settings or the store cannot be written.
    pub fn disconnect(&self, delete_mail: bool) -> Result<DissolveStatusDto, AppError> {
        let before = self.change(|saved| {
            let before = saved.clone();
            saved.cursor = None;
            saved.account = None;
            before
        })?;
        if let Some(account) = &before.account
            && let Ok(metadata) = self.metadata(&before)
        {
            oauth::revoke(&metadata, &before.client_id, &account.refresh_token);
        }
        if delete_mail {
            let ids: Vec<String> = before.inboxes.values().flat_map(|known| known.messages.values().cloned()).collect();
            self.0.mailbox.delete_forever(&ids, &Actor::App)?;
            self.change(|saved| saved.inboxes.clear())?;
        }
        self.0.progress.lock()?.problem = None;
        self.show_workspace()?;
        self.announce(&[]);
        self.status()
    }

    /// Keeps, or stops keeping, an inbox's mail after it ends on dissolve.email.
    ///
    /// # Errors
    ///
    /// [`AppError`] when the settings cannot be written.
    pub fn set_keep_after_expiry(&self, keep: bool) -> Result<DissolveStatusDto, AppError> {
        self.change(|saved| saved.keep_after_expiry = keep)?;
        self.status()
    }

    /// Makes an inbox, on `domain` or the account's default, and gives it a folder. With `identity`, and agent
    /// identities approved for this app, dissolve.email makes one for it in the same call; when it cannot (the plan's
    /// cap, say) the inbox is still made and the answer says why.
    ///
    /// # Errors
    ///
    /// Why it failed, such as a plan limit, in dissolve.email's words.
    pub fn create_inbox(&self, domain: Option<&str>, name: Option<&str>, identity: bool) -> Result<MadeInboxDto, String> {
        // Without the scope dissolve.email refuses the whole request, inbox and all, so only ask when it was approved.
        let identity = identity && self.status().is_ok_and(|status| status.identities.granted);
        let made = match self.call(|api| api.create_inbox(domain, name, identity)) {
            Ok(made) => made,
            Err(ApiError::Limited { message, meter }) => {
                if let Ok(mut progress) = self.0.progress.lock() {
                    progress.hourly = Some(meter);
                }
                return Err(message);
            }
            Err(other) => return Err(other.to_string()),
        };
        if let Ok(mut progress) = self.0.progress.lock()
            && let Some(hourly) = progress.hourly.as_mut()
        {
            hourly.used = hourly.used.map(|used| used + 1);
        }
        let extensions = self
            .change(|saved| {
                remember(saved, &made);
                let known = saved.inboxes.get_mut(&made.id)?;
                if let Some(identity) = &made.identity {
                    known.identity = Some(identity.id.clone());
                }
                known.extensions.clone()
            })
            .map_err(|error| error.to_string())?;
        self.show_workspace().map_err(|error| error.to_string())?;
        self.announce(&[]);
        if let Some(identity) = &made.identity {
            self.identity_changed(IdentityChange::Saved(record_of(identity, Some(&made.id), Some(&made.expires_at))));
        }
        let inbox = DissolveInboxDto {
            id: made.id,
            address: made.address,
            name: made.custom_name,
            expires_at: made.expires_at,
            ended: false,
            stored: 0,
            extensions,
            identity: made.identity.is_some(),
        };
        Ok(MadeInboxDto { inbox, identity_made: made.identity.map(IdentityDto::from), identity_skipped: made.identity_skipped.map(|skipped| skipped.message) })
    }

    /// An inbox's agent identity, or `None` when it has none.
    ///
    /// # Errors
    ///
    /// Why it could not be read, in words for the window.
    pub fn identity(&self, inbox: &str) -> Result<Option<IdentityDto>, String> {
        Ok(self.fetch_identity(inbox)?.map(IdentityDto::from))
    }

    /// The password of an inbox's identity, read from dissolve.email each time: it is never kept here. For the reveal
    /// lock, which asks for the reveal code first when one is set.
    ///
    /// # Errors
    ///
    /// Why it could not be read, in words for the window.
    pub fn identity_password(&self, inbox: &str) -> Result<Option<String>, String> {
        Ok(self.fetch_identity(inbox)?.and_then(|identity| identity.password))
    }

    fn fetch_identity(&self, inbox: &str) -> Result<Option<RemoteIdentity>, String> {
        let found = self.call(|api| api.inbox_identity(inbox)).map_err(|error| error.to_string())?;
        self.note_identity(inbox, found.as_ref().map(|identity| identity.id.clone()))?;
        Ok(found)
    }

    /// Gives an inbox an agent identity, with a persona.
    ///
    /// # Errors
    ///
    /// dissolve.email's refusal, such as the plan's cap, in its words.
    pub fn add_identity(&self, inbox: &str) -> Result<IdentityDto, String> {
        let made = self.call(|api| api.add_identity(inbox)).map_err(|error| error.to_string())?;
        self.note_identity(inbox, Some(made.id.clone()))?;
        self.identity_changed(IdentityChange::Saved(record_of(&made, Some(inbox), self.expiry_of(inbox).as_deref())));
        Ok(made.into())
    }

    /// A new persona and password for an inbox's identity, keeping its address. The old password is gone for good.
    ///
    /// # Errors
    ///
    /// Why it failed, such as an inbox that has ended, in words for the window.
    pub fn regenerate_identity(&self, inbox: &str) -> Result<IdentityDto, String> {
        let known = self.0.settings.lock().map_err(|error| error.to_string())?.inboxes.get(inbox).and_then(|known| known.identity.clone());
        let id = match known {
            Some(id) => id,
            None => self.fetch_identity(inbox)?.map(|identity| identity.id).ok_or_else(|| "this address has no agent identity".to_owned())?,
        };
        let replaced = self.call(|api| api.regenerate_identity(&id)).map_err(|error| error.to_string())?;
        // The old password cannot be read again, so the copy elsewhere is replaced at once.
        self.identity_changed(IdentityChange::Saved(record_of(&replaced, Some(inbox), self.expiry_of(inbox).as_deref())));
        Ok(replaced.into())
    }

    /// When an inbox kept here ends, RFC 3339.
    fn expiry_of(&self, inbox: &str) -> Option<String> {
        self.0.settings.lock().ok()?.inboxes.get(inbox).map(|known| known.expires_at.clone())
    }

    /// Makes an agent identity with each new address, or not.
    ///
    /// # Errors
    ///
    /// [`AppError`] when the settings cannot be written.
    pub fn set_identity_with_new(&self, on: bool) -> Result<DissolveStatusDto, AppError> {
        self.change(|saved| saved.identity_with_new = Some(on))?;
        self.status()
    }

    /// Remembers which identity an inbox has, or that it has none.
    pub(super) fn note_identity(&self, inbox: &str, identity: Option<String>) -> Result<(), String> {
        if self.0.settings.lock().map_err(|error| error.to_string())?.inboxes.get(inbox).is_none_or(|known| known.identity == identity) {
            return Ok(());
        }
        self.change(|saved| {
            if let Some(known) = saved.inboxes.get_mut(inbox) {
                known.identity = identity;
            }
        })
        .map_err(|error| error.to_string())
    }

    /// The domains a new inbox can be made on, the default first.
    ///
    /// # Errors
    ///
    /// Why they could not be read, in words for the window.
    pub fn domains(&self) -> Result<Vec<String>, String> {
        self.call(Api::domains).map_err(|error| error.to_string())
    }

    /// Gives an inbox more time.
    ///
    /// # Errors
    ///
    /// dissolve.email's refusal, such as too early or the plan's last extension, in its words.
    pub fn extend_inbox(&self, id: &str) -> Result<DissolveStatusDto, String> {
        let (found, refused) = match self.call(|api| api.extend(id)) {
            Ok(extended) => (Ok(extended), None),
            Err(ApiError::Limited { message, meter }) => (Err(meter), Some(message)),
            Err(other) => return Err(other.to_string()),
        };
        self.change(|saved| {
            let Some(known) = saved.inboxes.get_mut(id) else { return };
            match found {
                Ok(extended) => {
                    known.expires_at.clone_from(&extended.expires_at);
                    if let Some(found) = extensions_of(&extended) {
                        known.extensions = Some(found);
                    }
                }
                Err(meter) => {
                    let mut found = known.extensions.clone().unwrap_or_default();
                    found.used = meter.used.or(found.used);
                    found.limit = meter.limit.or(found.limit);
                    found.available_at = meter.reset_at;
                    found.can_extend = Some(false);
                    known.extensions = Some(found);
                }
            }
        })
        .map_err(|error| error.to_string())?;
        match refused {
            Some(message) => Err(message),
            None => self.status().map_err(|error| error.to_string()),
        }
    }

    /// Burns an inbox: ends it on dissolve.email and deletes its mail here, whatever the keep setting says.
    ///
    /// # Errors
    ///
    /// Why it failed, in words for a toast.
    pub fn burn_inbox(&self, id: &str) -> Result<DissolveStatusDto, String> {
        self.call(|api| api.delete_inbox(id)).map_err(|error| error.to_string())?;
        if let Some(known) = self.change(|saved| saved.inboxes.remove(id)).map_err(|error| error.to_string())? {
            if known.identity.is_some() {
                self.identity_changed(IdentityChange::Ended { identity_id: known.identity.clone(), email: known.address.clone() });
            }
            self.0.mailbox.delete_forever(&known.messages.into_values().collect::<Vec<_>>(), &Actor::You).map_err(|error| error.to_string())?;
        }
        self.show_workspace().map_err(|error| error.to_string())?;
        self.announce(&[]);
        self.status().map_err(|error| error.to_string())
    }

    /// Checks now: the inbox list, ended inboxes, and up to [`POLLS_PER_CHECK`] inboxes' new mail, in turn. Returns
    /// how many messages arrived. Does nothing while not connected.
    ///
    /// # Errors
    ///
    /// Why the check failed, also kept for Settings.
    pub fn check(&self) -> Result<usize, String> {
        let Ok(_one_at_a_time) = self.0.checking.lock() else { return Ok(0) };
        if self.0.settings.lock().map_err(|error| error.to_string())?.account.is_none() {
            return Ok(0);
        }
        let outcome = self.collect();
        if let Ok(mut progress) = self.0.progress.lock() {
            progress.last_checked = Some(rfc3339(unix_now()));
            progress.problem = outcome.as_ref().err().cloned();
        }
        outcome
    }

    fn collect(&self) -> Result<usize, String> {
        self.refresh_me_when_stale()?;
        let remote = self.call(Api::inboxes).map_err(|error| error.to_string())?;
        let mut saved = self.0.settings.lock().map_err(|error| error.to_string())?.clone();
        let before: Vec<String> = saved.inboxes.keys().cloned().collect();
        let mut arrived: Vec<MessageDto> = Vec::new();
        let mut taken = 0;
        let outcome = self.gather(&remote, &mut saved, &mut arrived, &mut taken);
        // Also after a failure: what was taken in is here, and is announced and remembered. Only what a check finds out
        // is written: tokens it refreshed, choices made and inboxes made meanwhile stay as they are.
        self.change(|now| {
            for (id, known) in std::mem::take(&mut now.inboxes) {
                if !before.contains(&id) {
                    saved.inboxes.entry(id).or_insert(known);
                }
            }
            now.inboxes = saved.inboxes;
            if now.account.is_some() {
                now.cursor = saved.cursor;
            }
        })
        .map_err(|error| error.to_string())?;
        self.show_workspace().map_err(|error| error.to_string())?;
        self.announce(&arrived);
        if outcome? && taken == 0 {
            return Err(ApiError::Slow.to_string());
        }
        Ok(taken)
    }

    /// One check's reading: ended inboxes, then new mail from the feed or inbox by inbox. Returns true when
    /// dissolve.email asked it to slow down.
    fn gather(&self, remote: &[RemoteInbox], saved: &mut DissolveSettings, arrived: &mut Vec<MessageDto>, taken: &mut usize) -> Result<bool, String> {
        for inbox in remote {
            remember(saved, inbox);
        }
        // Inboxes no longer listed have ended: their mail goes, unless the person keeps it.
        let ended: Vec<String> =
            saved.inboxes.iter().filter(|(id, known)| !known.ended && !remote.iter().any(|inbox| &inbox.id == *id)).map(|(id, _)| id.clone()).collect();
        for id in ended {
            if let Some(known) = saved.inboxes.get(&id).filter(|known| known.identity.is_some()) {
                self.identity_changed(IdentityChange::Ended { identity_id: known.identity.clone(), email: known.address.clone() });
            }
            if saved.keep_after_expiry {
                if let Some(known) = saved.inboxes.get_mut(&id) {
                    known.ended = true;
                }
            } else if let Some(known) = saved.inboxes.remove(&id) {
                self.0.mailbox.delete_forever(&known.messages.into_values().collect::<Vec<_>>(), &Actor::App).map_err(|error| error.to_string())?;
            }
        }
        let feed_on = self.0.progress.lock().map_or(true, |progress| unix_now() >= progress.feed_off_until);
        let polled: Vec<&RemoteInbox> = if feed_on && self.read_feed(remote, saved, arrived, taken)? {
            // The feed brings every new message; only inboxes still owed their sweep are polled one by one.
            let owed: Vec<String> = self.0.progress.lock().map(|progress| progress.sweep.iter().take(POLLS_PER_CHECK).cloned().collect()).unwrap_or_default();
            remote.iter().filter(|inbox| owed.contains(&inbox.id)).collect()
        } else {
            let turn = self.0.progress.lock().map_or(0, |progress| progress.turn);
            let chosen: Vec<&RemoteInbox> = remote.iter().cycle().skip(turn % remote.len().max(1)).take(remote.len().min(POLLS_PER_CHECK)).collect();
            if let Ok(mut progress) = self.0.progress.lock() {
                progress.turn = turn.wrapping_add(chosen.len());
            }
            chosen
        };
        let mut slowed = false;
        for inbox in polled {
            let messages = match self.call(|api| api.messages(&inbox.id)) {
                Ok(messages) => messages,
                Err(ApiError::Slow) => {
                    slowed = true;
                    break;
                }
                Err(ApiError::Gone) => Vec::new(),
                Err(error) => return Err(error.to_string()),
            };
            for message in &messages {
                *taken += self.take_message(&inbox.id, &inbox.address, message, saved, arrived)?;
            }
            if let Ok(mut progress) = self.0.progress.lock() {
                progress.sweep.retain(|id| id != &inbox.id);
            }
        }
        Ok(slowed)
    }

    /// Reads the changes feed from the saved cursor and takes in what it brings. With no cursor, takes the feed's head
    /// and owes every inbox one poll, for mail from before it. Returns false when the server has no feed, so the caller
    /// polls inbox by inbox instead (and the feed is tried again in an hour).
    fn read_feed(&self, remote: &[RemoteInbox], saved: &mut DissolveSettings, arrived: &mut Vec<MessageDto>, taken: &mut usize) -> Result<bool, String> {
        for _ in 0..FEED_PAGES {
            let cursor = saved.cursor.clone();
            match self.call(|api| api.changes(cursor.as_deref())).map_err(|error| error.to_string())? {
                Feed::Unsupported => {
                    if let Ok(mut progress) = self.0.progress.lock() {
                        progress.feed_off_until = unix_now() + FEED_RETRY_LATER;
                    }
                    return Ok(false);
                }
                Feed::Expired if cursor.is_some() => saved.cursor = None,
                Feed::Expired => return Ok(false),
                Feed::Page(page) if cursor.is_none() => {
                    saved.cursor = Some(page.next_cursor);
                    if let Ok(mut progress) = self.0.progress.lock() {
                        progress.sweep = remote.iter().map(|inbox| inbox.id.clone()).collect();
                    }
                    return Ok(true);
                }
                Feed::Page(page) => {
                    for item in &page.messages {
                        match saved.inboxes.get(&item.inbox_id).map(|known| known.address.clone()) {
                            Some(address) => *taken += self.take_message(&item.inbox_id, &address, &item.message, saved, arrived)?,
                            // An inbox newer than the list read this check: the next check lists it and polls it once.
                            None => {
                                if let Ok(mut progress) = self.0.progress.lock()
                                    && !progress.sweep.contains(&item.inbox_id)
                                {
                                    progress.sweep.push(item.inbox_id.clone());
                                }
                            }
                        }
                    }
                    self.apply_removals(&page.removed, saved).map_err(|error| error.to_string())?;
                    saved.cursor = Some(page.next_cursor);
                    if !page.has_more {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Takes in one message of an inbox unless it is already here: its original when dissolve.email kept it, otherwise
    /// one rebuilt from the API's fields. Returns 1 when it was stored.
    fn take_message(
        &self,
        inbox: &str,
        address: &str,
        message: &RemoteMessage,
        saved: &mut DissolveSettings,
        arrived: &mut Vec<MessageDto>,
    ) -> Result<usize, String> {
        if saved.inboxes.get(inbox).is_some_and(|known| known.messages.contains_key(&message.id)) {
            return Ok(0);
        }
        let raw = match self.call(|api| api.source(inbox, &message.id)).map_err(|error| error.to_string())? {
            Some(raw) => raw,
            None => stand_in(message, address),
        };
        let placement = Placement { workspace: WORKSPACE.to_owned(), folder: Some(address.to_owned()) };
        let received = unix_of(&message.received_at).unwrap_or_else(unix_now);
        match self.0.mailbox.take_in_placed(&raw, address, &placement, received) {
            Ok((stored, announce)) => {
                if let Some(known) = saved.inboxes.get_mut(inbox) {
                    known.messages.insert(message.id.clone(), stored);
                }
                arrived.extend(announce);
                Ok(1)
            }
            // Not stored: the check stops before the feed's place is saved, so the next one brings this message again.
            Err(error) => Err(format!("A message could not be saved here and stays at dissolve.email: {error}")),
        }
    }

    /// The collection loop: a check, then a wait until the stream wakes it or the timer runs out (every minute
    /// without the stream, every ten minutes with it).
    fn run(&self) {
        loop {
            let _ = self.check();
            let wait = if self.0.live.load(Ordering::SeqCst) { SAFETY_EVERY } else { INTERVAL };
            let Ok(woken) = self.0.woken.lock() else { return };
            let Ok((mut woken, _)) = self.0.wake.wait_timeout_while(woken, wait, |woken| !*woken) else { return };
            *woken = false;
        }
    }

    /// Wakes the loop for a check now.
    fn wake_now(&self) {
        if let Ok(mut woken) = self.0.woken.lock() {
            *woken = true;
            self.0.wake.notify_all();
        }
    }

    /// Keeps the account stream open while connected and the plan has it: wakes the loop on connecting and on every
    /// event, refreshes the token when the server ends it, and stands down for a while on a plan or server without it.
    fn keep_streaming(&self) {
        let mut wait = STREAM_RETRY_FIRST;
        loop {
            let off_until = self.0.progress.lock().map_or(0, |progress| progress.stream_off_until);
            let Some((server, token)) = (if unix_now() < off_until { None } else { self.stream_token() }) else {
                std::thread::sleep(STREAM_RETRY_FIRST);
                continue;
            };
            let opened = AtomicBool::new(false);
            let on_open = || {
                opened.store(true, Ordering::SeqCst);
                self.0.live.store(true, Ordering::SeqCst);
                self.wake_now();
            };
            let connected = || self.0.settings.lock().is_ok_and(|saved| saved.account.is_some());
            let ended = stream::hold(&server, &token, Heartbeat::default(), &on_open, &|| self.wake_now(), &connected);
            self.0.live.store(false, Ordering::SeqCst);
            if opened.load(Ordering::SeqCst) {
                wait = STREAM_RETRY_FIRST;
            }
            match ended {
                Ended::TokenRefused if self.refresh().is_ok() => {}
                Ended::NotOnPlan | Ended::Unsupported | Ended::AccountGone => {
                    if let Ok(mut progress) = self.0.progress.lock() {
                        progress.stream_off_until = unix_now() + STREAM_RETRY_LATER;
                    }
                }
                Ended::Stopped => {}
                Ended::TokenRefused | Ended::Dropped => {
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(STREAM_RETRY_MOST);
                }
            }
        }
    }

    /// The server and a fresh access token for the stream, or `None` while not connected or when refreshing fails.
    fn stream_token(&self) -> Option<(String, String)> {
        let saved = self.0.settings.lock().ok()?.clone();
        let account = saved.account.as_ref()?;
        let token = if account.expires_at - unix_now() < REFRESH_AHEAD { self.refresh().ok()? } else { account.access_token.clone() };
        Some((saved.server().to_owned(), token))
    }

    /// How long a new inbox lives on this plan, in minutes, as `/v1/me` last said.
    pub(super) fn plan_inbox_minutes(&self) -> Option<i64> {
        self.0.progress.lock().ok()?.me.as_ref()?.0.limits.inbox_duration_minutes
    }

    /// Runs one API call with a fresh token, refreshing once and trying again when the token was refused.
    pub(super) fn call<T>(&self, run: impl Fn(&Api) -> Result<T, ApiError>) -> Result<T, ApiError> {
        let saved = self.0.settings.lock().map_err(|_| ApiError::NotConnected)?.clone();
        let Some(account) = &saved.account else { return Err(ApiError::NotConnected) };
        let token = if account.expires_at - unix_now() < REFRESH_AHEAD { self.refresh()? } else { account.access_token.clone() };
        self.count_call();
        match run(&Api::new(saved.server(), &token)) {
            Err(ApiError::Unauthorized) => {
                let fresh = self.refresh()?;
                self.count_call();
                run(&Api::new(saved.server(), &fresh))
            }
            other => other,
        }
    }

    /// Notes one API call, for the per-minute count.
    fn count_call(&self) {
        if let Ok(mut progress) = self.0.progress.lock() {
            let now = Instant::now();
            while progress.calls.front().is_some_and(|at| now.duration_since(*at) >= CALL_WINDOW) {
                progress.calls.pop_front();
            }
            progress.calls.push_back(now);
        }
    }

    /// Reads the plan and its limits again when the last read is older than [`ME_EVERY`]. A failed read is left for
    /// the next check.
    fn refresh_me_when_stale(&self) -> Result<(), String> {
        let stale = self.0.progress.lock().map_or(true, |progress| progress.me.as_ref().is_none_or(|(_, at)| unix_now() - at >= ME_EVERY));
        if !stale {
            return Ok(());
        }
        let Ok(me) = self.call(Api::me) else { return Ok(()) };
        self.change(|saved| {
            if let Some(account) = saved.account.as_mut() {
                account.plan.clone_from(&me.plan);
            }
            // Off a plan with identities, stop asking for them: the approval page would refuse the next sign-in.
            if me.limits.agent_identities == Some(false) {
                saved.identities = false;
            }
        })
        .map_err(|error| error.to_string())?;
        if let Ok(mut progress) = self.0.progress.lock() {
            progress.me = Some((me, unix_now()));
        }
        Ok(())
    }

    /// New tokens from the refresh token, saved at once. Returns the new access token.
    fn refresh(&self) -> Result<String, ApiError> {
        let saved = self.0.settings.lock().map_err(|_| ApiError::NotConnected)?.clone();
        let metadata = self.metadata(&saved).map_err(|error| ApiError::Unreachable(error.to_string()))?;
        let Some(account) = saved.account.as_ref() else { return Err(ApiError::NotConnected) };
        let tokens = oauth::refresh(&metadata, &saved.client_id, &account.refresh_token, unix_now()).map_err(|error| match error {
            OAuthError::Refused(_) => ApiError::Unauthorized,
            other => ApiError::Unreachable(other.to_string()),
        })?;
        let spent = account.refresh_token.clone();
        let access = tokens.access.clone();
        // Only the tokens, and only on the sign-in they came from: anything else changed meanwhile stays.
        let kept = self
            .change(|now| {
                let Some(account) = now.account.as_mut().filter(|account| account.refresh_token == spent) else { return false };
                account.access_token = tokens.access;
                account.refresh_token = tokens.refresh;
                account.expires_at = tokens.expires_at;
                true
            })
            .map_err(|error| ApiError::Unreachable(error.to_string()))?;
        if kept { Ok(access) } else { Err(ApiError::NotConnected) }
    }

    fn metadata(&self, saved: &DissolveSettings) -> Result<Metadata, OAuthError> {
        if let Some(known) = self.0.metadata.lock().ok().and_then(|cached| cached.clone()) {
            return Ok(known);
        }
        let found = oauth::discover(saved.server())?;
        if let Ok(mut cached) = self.0.metadata.lock() {
            *cached = Some(found.clone());
        }
        Ok(found)
    }

    /// Changes the settings: read, edited and saved under one lock, so a change made meanwhile elsewhere is never lost.
    /// Never call anything slow inside `edit`. When the save fails, nothing has changed.
    pub(super) fn change<T>(&self, edit: impl FnOnce(&mut DissolveSettings) -> T) -> Result<T, AppError> {
        let mut settings = self.0.settings.lock()?;
        let mut next = settings.clone();
        let result = edit(&mut next);
        settings::save(&self.0.config_folder, &next)?;
        *settings = next;
        Ok(result)
    }

    /// Shows the workspace with a folder per inbox while connected or holding mail; takes it away otherwise.
    pub(super) fn show_workspace(&self) -> Result<(), AppError> {
        let saved = self.0.settings.lock()?.clone();
        if saved.account.is_none() && saved.inboxes.is_empty() {
            return self.0.mailbox.withdraw_workspace(WORKSPACE);
        }
        let mut inboxes: Vec<&KnownInbox> = saved.inboxes.values().collect();
        inboxes.sort_by(|a, b| a.ended.cmp(&b.ended).then_with(|| b.expires_at.cmp(&a.expires_at)));
        let folders: Vec<String> = inboxes.iter().map(|known| known.address.clone()).collect();
        self.0.mailbox.provide_workspace(ProvidedWorkspace {
            id: WORKSPACE.to_owned(),
            name: "dissolve.email".to_owned(),
            icon: Some("dissolve".to_owned()),
            addresses: folders.clone(),
            folders,
        })
    }

    pub(super) fn announce(&self, arrived: &[MessageDto]) {
        if let Some(app) = &self.0.app {
            events::mail_arrived(app, arrived);
            events::mail_changed(app);
        }
    }
}

/// Notes an inbox the server listed, keeping what was already collected from it.
fn remember(saved: &mut DissolveSettings, inbox: &RemoteInbox) {
    let known = saved.inboxes.entry(inbox.id.clone()).or_default();
    known.address.clone_from(&inbox.address);
    known.custom_name.clone_from(&inbox.custom_name);
    known.expires_at.clone_from(&inbox.expires_at);
    known.ended = false;
    if let Some(found) = extensions_of(inbox) {
        known.extensions = Some(found);
    }
}

/// An inbox's extensions, when the answer reported any.
fn extensions_of(inbox: &RemoteInbox) -> Option<Extensions> {
    let reported = inbox.extension_count.is_some() || inbox.max_extensions.is_some() || inbox.can_extend.is_some() || inbox.lifetime_ends_at.is_some();
    reported.then(|| Extensions {
        used: inbox.extension_count,
        limit: inbox.max_extensions,
        can_extend: inbox.can_extend,
        available_at: inbox.extend_available_at.clone(),
        left: inbox.extends_left,
        lifetime_ends_at: inbox.lifetime_ends_at.clone(),
        lifetime_reached: inbox.lifetime_reached,
    })
}

/// True when a reset time has passed, so a count read before it no longer holds.
fn passed(reset_at: Option<&str>) -> bool {
    reset_at.and_then(unix_of).is_some_and(|at| at <= unix_now())
}

/// The plan's limits and what is used of them, from what dissolve.email reported and what this app counted.
fn limits_of(saved: &DissolveSettings, progress: &Progress) -> DissolveLimitsDto {
    let me = progress.me.as_ref().map(|(me, _)| me);
    let limits = me.map(|me| me.limits.clone()).unwrap_or_default();
    let live = saved.inboxes.values().filter(|known| !known.ended).count();
    let hourly = me
        .and_then(|me| me.usage.hourly_creations.clone())
        .or_else(|| progress.hourly.clone().filter(|seen| !passed(seen.reset_at.as_deref())))
        .unwrap_or(Meter { used: None, limit: limits.hourly_creations, reset_at: None });
    let now = Instant::now();
    let counted = progress.calls.iter().filter(|at| now.duration_since(**at) < CALL_WINDOW).count();
    let requests =
        me.and_then(|me| me.usage.requests.clone()).unwrap_or(Meter { used: i64::try_from(counted).ok(), limit: limits.requests_per_minute, reset_at: None });
    DissolveLimitsDto {
        plan: saved.account.as_ref().map(|account| account.plan.clone()),
        inboxes: Meter { used: i64::try_from(live).ok(), limit: limits.max_inboxes, reset_at: None },
        inbox_minutes: limits.inbox_duration_minutes,
        lifetime_minutes: limits.max_total_lifetime_minutes,
        extensions_per_inbox: limits.max_extensions,
        custom_names: limits.custom_inbox_names,
        hourly_creations: hourly,
        requests,
        message_checks: Meter { used: i64::try_from(POLLS_PER_CHECK).ok(), limit: Some(SERVER_POLLS_PER_MINUTE), reset_at: None },
    }
}

/// Agent identities: the plan's word on them, whether this sign-in may use them, and how many inboxes here have one.
fn identities_of(saved: &DissolveSettings, progress: &Progress) -> DissolveIdentitiesDto {
    let me = progress.me.as_ref().map(|(me, _)| me);
    let granted = match me.and_then(|me| me.connection.as_ref()) {
        Some(connection) => connection.scopes.iter().any(|scope| scope == "identities:write"),
        None => saved.identities,
    };
    let live = saved.inboxes.values().filter(|known| !known.ended && known.identity.is_some()).count();
    DissolveIdentitiesDto {
        plan: me.and_then(|me| me.limits.agent_identities),
        granted: granted && saved.account.is_some(),
        live: Meter { used: i64::try_from(live).ok(), limit: me.and_then(|me| me.limits.max_agent_identities), reset_at: None },
        with_new: saved.identity_with_new.unwrap_or(true),
    }
}

/// Only `https`, or plain `http` to this computer, so a token never crosses the network in the clear.
fn check_server(server: &str) -> Result<(), String> {
    let lowered = server.to_ascii_lowercase();
    let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"].iter().any(|prefix| lowered.starts_with(prefix));
    if lowered.starts_with("https://") || local { Ok(()) } else { Err("the server must use https (plain http only to this computer)".to_owned()) }
}

/// A message for one whose original dissolve.email did not keep: its sender, subject and text, so it still reads.
fn stand_in(message: &RemoteMessage, address: &str) -> Vec<u8> {
    let text =
        message.body_text.clone().filter(|text| !text.trim().is_empty()).unwrap_or_else(|| "(dissolve.email did not keep this message's original.)".to_owned());
    build(&Outgoing {
        from: Contact { name: message.from_name.clone(), address: message.from_address.clone() },
        to: vec![Contact { name: None, address: address.to_owned() }],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        subject: message.subject.clone().unwrap_or_default(),
        text,
        in_reply_to: None,
        references: Vec::new(),
        message_id: format!("{}@dissolve.email", message.id),
        date: unix_of(&message.received_at).unwrap_or_else(unix_now),
        attachments: Vec::new(),
    })
}
