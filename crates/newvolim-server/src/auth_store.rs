use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use newvolim_protocol::{AuthSession, JobDetail, ViewSessionId};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// The passwordless guest account. Its stored password hash is empty, which no password
/// verifies, so the only way in is [`AuthStore::login_guest`] while the account is enabled.
pub const GUEST_USERNAME: &str = "guest";

#[derive(Clone)]
pub struct AuthStore {
    accounts: AccountStore,
    authentication: AuthenticationService,
    login_work: LoginWorkLimiter,
    view_sessions: ViewSessionStore,
    audit_events: AuditEventStore,
    job_clears: JobClearStore,
}

#[derive(Clone)]
struct AuthDatabase(Arc<Mutex<Connection>>);

/// Administrative account persistence. It cannot authenticate requests or mutate job history.
#[derive(Clone)]
pub struct AccountStore {
    database: AuthDatabase,
    audit: AuditEventStore,
}

/// Login, durable browser-session and CSRF authority. Inputs and outputs are transport-neutral;
/// HTTP cookie parsing and formatting belongs to the route adapter.
#[derive(Clone)]
pub struct AuthenticationService {
    database: AuthDatabase,
    accounts: AccountStore,
    required: bool,
    secure_cookie: bool,
    session_lifetime_ms: u64,
    view_sessions: ViewSessionStore,
    login_attempts: Arc<Mutex<BoundedRateRegistry>>,
}

/// Explicit per-server authority for admitting expensive password verification work.
///
/// This is deliberately separate from the authentication database and rate registry: callers may
/// construct independent server states with independent capacities, and route handlers cannot fall
/// back to process-global admission state.
#[derive(Clone)]
pub(crate) struct LoginWorkLimiter {
    slots: Arc<tokio::sync::Semaphore>,
}

impl LoginWorkLimiter {
    pub(crate) fn new(capacity: usize) -> Result<Self, String> {
        if capacity == 0 {
            return Err("login worker capacity must be nonzero".into());
        }
        Ok(Self {
            slots: Arc::new(tokio::sync::Semaphore::new(capacity)),
        })
    }

    pub(crate) fn try_acquire(&self) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
        self.slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| "login worker queue is full".to_owned())
    }
}

/// In-memory browser view-scope registry used by render request isolation.
#[derive(Clone)]
pub struct ViewSessionStore {
    sessions: Arc<Mutex<HashMap<String, u64>>>,
    issue_times: Arc<Mutex<BoundedRateRegistry>>,
    lifetime_ms: u64,
}

/// Append-only bounded audit authority.
#[derive(Clone)]
pub struct AuditEventStore(AuthDatabase);

/// Durable record of destructive job-clear operations.
#[derive(Clone)]
pub struct JobClearStore(AuthDatabase);

/// Opaque browser credentials produced by authentication. HTTP adapters decide how these values
/// are transported and are the only code that knows cookie names or syntax.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuedCredentials {
    pub session_token: String,
    pub csrf_token: String,
    pub view_session: ViewSessionId,
}

#[derive(Clone, Debug)]
pub struct IssuedSession {
    pub session: AuthSession,
    pub credentials: IssuedCredentials,
}

/// A session bootstrap result. `issued_view_session` is present only when the caller did not
/// provide a live view scope and therefore needs to persist the new scope in its transport.
#[derive(Clone, Debug)]
pub struct SessionSnapshot {
    pub session: AuthSession,
    pub issued_view_session: Option<ViewSessionId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BrowserCookiePolicy {
    pub secure: bool,
    pub session_max_age_seconds: u64,
    pub view_max_age_seconds: u64,
}

#[derive(Debug)]
struct BoundedRateRegistry {
    entries: HashMap<String, VecDeque<u64>>,
    maximum_keys: usize,
}

impl BoundedRateRegistry {
    fn new(maximum_keys: usize) -> Self {
        Self {
            entries: HashMap::new(),
            maximum_keys,
        }
    }

    fn admit(&mut self, key: &str, now: u64, window_ms: u64, maximum: usize) -> Result<(), String> {
        self.entries.retain(|_, samples| {
            while samples
                .front()
                .is_some_and(|at| now.saturating_sub(*at) >= window_ms)
            {
                samples.pop_front();
            }
            !samples.is_empty()
        });
        if !self.entries.contains_key(key) && self.entries.len() >= self.maximum_keys {
            return Err("admission registry is temporarily full".into());
        }
        let samples = self.entries.entry(key.to_owned()).or_default();
        if samples.len() >= maximum {
            return Err("request rate limit exceeded".into());
        }
        samples.push_back(now);
        Ok(())
    }
}

fn table_columns(connection: &Connection, table: &str) -> Result<Vec<String>, String> {
    if !matches!(table, "users" | "sessions" | "job_tombstones") {
        return Err(format!("refusing to inspect unknown auth table {table}"));
    }
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|error| format!("inspect {table} schema: {error}"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| format!("query {table} schema: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("read {table} schema: {error}"))?;
    Ok(columns)
}

/// Apply old-database upgrades only after proving which columns are absent, then verify the final
/// schema before startup continues. This distinguishes an expected upgrade from corruption or an
/// I/O failure instead of treating every ALTER error as "already applied".
fn migrate_auth_schema(connection: &mut Connection) -> Result<(), String> {
    let transaction = connection
        .transaction()
        .map_err(|error| format!("begin auth schema migration: {error}"))?;
    for (table, column, declaration) in [
        ("sessions", "csrf_hash", "csrf_hash TEXT"),
        ("users", "readonly", "readonly INTEGER NOT NULL DEFAULT 0"),
        (
            "job_tombstones",
            "clear_id",
            "clear_id TEXT NOT NULL DEFAULT ''",
        ),
    ] {
        if !table_columns(&transaction, table)?
            .iter()
            .any(|present| present == column)
        {
            transaction
                .execute(&format!("ALTER TABLE {table} ADD COLUMN {declaration}"), [])
                .map_err(|error| format!("migrate {table}.{column}: {error}"))?;
        }
    }
    for (table, required) in [
        (
            "users",
            &["username", "password_hash", "enabled", "readonly"][..],
        ),
        (
            "sessions",
            &["token_hash", "username", "expires_at_ms", "csrf_hash"][..],
        ),
        (
            "job_tombstones",
            &["job_id", "clear_id", "definition_id", "actor"][..],
        ),
    ] {
        let columns = table_columns(&transaction, table)?;
        if let Some(missing) = required
            .iter()
            .find(|name| !columns.iter().any(|c| c == **name))
        {
            return Err(format!(
                "auth schema verification failed: {table}.{missing} is missing"
            ));
        }
    }
    transaction
        .commit()
        .map_err(|error| format!("commit auth schema migration: {error}"))
}

/// The authenticated actor of a request, as the access gate resolved it.
#[derive(Clone, Debug)]
pub struct Identity(pub String);

/// A one-way capability proving that cheap login admission happened before password hashing.
pub struct LoginAdmission {
    attempt_key: String,
    username: String,
}

/// One account as `users list` shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserRecord {
    pub username: String,
    pub enabled: bool,
    pub readonly: bool,
    /// The guest account in passwordless mode.
    pub passwordless: bool,
}

/// Who a request's session belongs to and what it may do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Principal {
    pub username: String,
    pub readonly: bool,
}

impl ViewSessionStore {
    const MAX_SESSIONS: usize = 16_384;
    const MAX_ISSUES_PER_MINUTE: usize = 128;

    fn issue(&self, authority: &str) -> Result<ViewSessionId, String> {
        let now = now_ms();
        {
            let mut issued = self
                .issue_times
                .lock()
                .map_err(|_| "view-session admission lock was poisoned".to_owned())?;
            issued
                .admit(authority, now, 60_000, Self::MAX_ISSUES_PER_MINUTE)
                .map_err(|_| "view-session issuance is temporarily rate limited".to_owned())?;
        }
        let expires = now.saturating_add(self.lifetime_ms.max(60 * 60 * 1000));
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "view-session registry lock was poisoned".to_owned())?;
        sessions.retain(|_, expiry| *expiry > now);
        if sessions.len() >= Self::MAX_SESSIONS {
            return Err("view-session capacity is temporarily exhausted".into());
        }
        let token = Uuid::new_v4().to_string();
        sessions.insert(token.clone(), expires);
        ViewSessionId::from_server_token(token).map_err(str::to_owned)
    }

    pub fn validate(&self, id: &str) -> Result<ViewSessionId, String> {
        let parsed = ViewSessionId::from_server_token(id.to_owned()).map_err(str::to_owned)?;
        let now = now_ms();
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "view-session registry lock was poisoned".to_owned())?;
        sessions.retain(|_, expiry| *expiry > now);
        let expiry = sessions
            .get_mut(id)
            .ok_or_else(|| "unknown or expired view session".to_owned())?;
        *expiry = now.saturating_add(self.lifetime_ms.max(60 * 60 * 1000));
        Ok(parsed)
    }

    fn revoke(&self, id: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(id);
        }
    }
}

impl AuthDatabase {
    fn connection(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.0
            .lock()
            .map_err(|_| "auth database lock was poisoned".into())
    }
}

impl AuthStore {
    const MAX_RATE_KEYS: usize = 16_384;
    const DEFAULT_LOGIN_WORKER_CAPACITY: usize = 4;

    pub fn accounts(&self) -> AccountStore {
        self.accounts.clone()
    }
    pub fn authentication(&self) -> AuthenticationService {
        self.authentication.clone()
    }
    pub(crate) fn login_work_limiter(&self) -> LoginWorkLimiter {
        self.login_work.clone()
    }
    pub fn view_sessions(&self) -> ViewSessionStore {
        self.view_sessions.clone()
    }
    pub fn audit_events(&self) -> AuditEventStore {
        self.audit_events.clone()
    }
    pub fn job_clears(&self) -> JobClearStore {
        self.job_clears.clone()
    }

    pub fn open(
        path: &Path,
        required: bool,
        secure_cookie: bool,
        session_lifetime_hours: u64,
    ) -> Result<Self, String> {
        Self::open_with_login_worker_capacity(
            path,
            required,
            secure_cookie,
            session_lifetime_hours,
            Self::DEFAULT_LOGIN_WORKER_CAPACITY,
        )
    }

    pub(crate) fn open_with_login_worker_capacity(
        path: &Path,
        required: bool,
        secure_cookie: bool,
        session_lifetime_hours: u64,
        login_worker_capacity: usize,
    ) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("create auth directory {}: {error}", parent.display()))?;
        }
        let mut connection = Connection::open(path)
            .map_err(|error| format!("open auth database {}: {error}", path.display()))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE IF NOT EXISTS users (
                   username TEXT PRIMARY KEY,
                   password_hash TEXT NOT NULL,
                   enabled INTEGER NOT NULL DEFAULT 1,
                   created_at_ms INTEGER NOT NULL,
                   updated_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS sessions (
                   token_hash TEXT PRIMARY KEY,
                   username TEXT NOT NULL REFERENCES users(username),
                   expires_at_ms INTEGER NOT NULL,
                   created_at_ms INTEGER NOT NULL,
                   csrf_hash TEXT
                 );
                 CREATE TABLE IF NOT EXISTS audit_events (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   at_ms INTEGER NOT NULL,
                   actor TEXT NOT NULL,
                   action TEXT NOT NULL,
                   subject TEXT
                 );
                 CREATE TABLE IF NOT EXISTS job_tombstones (
                   job_id TEXT PRIMARY KEY,
                   clear_id TEXT NOT NULL DEFAULT '',
                   definition_id TEXT NOT NULL,
                   submitter TEXT NOT NULL,
                   actor TEXT NOT NULL,
                   submitted_at_ms INTEGER NOT NULL,
                   finished_at_ms INTEGER,
                   outcome TEXT NOT NULL,
                   output_json TEXT NOT NULL,
                   cleared_at_ms INTEGER NOT NULL
                 );",
            )
            .map_err(|error| format!("initialize auth database: {error}"))?;
        migrate_auth_schema(&mut connection)?;
        let database = AuthDatabase(Arc::new(Mutex::new(connection)));
        let audit_events = AuditEventStore(database.clone());
        let accounts = AccountStore {
            database: database.clone(),
            audit: audit_events.clone(),
        };
        let session_lifetime_ms = session_lifetime_hours.saturating_mul(60 * 60 * 1000);
        let view_sessions = ViewSessionStore {
            sessions: Default::default(),
            issue_times: Arc::new(Mutex::new(BoundedRateRegistry::new(Self::MAX_RATE_KEYS))),
            lifetime_ms: session_lifetime_ms,
        };
        let authentication = AuthenticationService {
            database: database.clone(),
            accounts: accounts.clone(),
            required,
            secure_cookie,
            session_lifetime_ms,
            view_sessions: view_sessions.clone(),
            login_attempts: Arc::new(Mutex::new(BoundedRateRegistry::new(Self::MAX_RATE_KEYS))),
        };
        let login_work = LoginWorkLimiter::new(login_worker_capacity)?;
        let store = Self {
            accounts,
            authentication,
            login_work,
            view_sessions,
            audit_events,
            job_clears: JobClearStore(database),
        };
        // Accounts come only from the database, created with the `users` commands: an empty
        // database creates none, so nobody can sign in until an administrator adds one.
        Ok(store)
    }
}

impl AuditEventStore {
    const MAX_EVENTS: u64 = 100_000;

    pub fn record(&self, actor: &str, action: &str, subject: &str) -> Result<(), String> {
        let mut connection = self.0.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin audit transaction: {error}"))?;
        transaction
            .execute(
                "INSERT INTO audit_events(at_ms,actor,action,subject) VALUES (?1,?2,?3,?4)",
                params![now_ms(), actor, action, subject],
            )
            .map_err(|error| format!("record audit event: {error}"))?;
        Self::prune(&transaction)?;
        transaction
            .commit()
            .map_err(|error| format!("commit audit event: {error}"))
    }

    fn prune(connection: &Connection) -> Result<(), String> {
        connection
            .execute(
                "DELETE FROM audit_events WHERE rowid IN (
                    SELECT rowid FROM audit_events ORDER BY rowid DESC LIMIT -1 OFFSET ?1
                 )",
                params![Self::MAX_EVENTS],
            )
            .map_err(|error| format!("prune audit events: {error}"))?;
        Ok(())
    }
}

impl JobClearStore {
    pub fn record(&self, clear_id: &str, detail: &JobDetail, actor: &str) -> Result<(), String> {
        self.record_many(clear_id, std::slice::from_ref(detail), actor)
    }

    /// Record a bulk clear with one SQLite commit instead of two commits per job.
    pub fn record_many(
        &self,
        clear_id: &str,
        details: &[JobDetail],
        actor: &str,
    ) -> Result<(), String> {
        if details.is_empty() {
            return Ok(());
        }
        let mut connection = self.0.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin job tombstone transaction: {error}"))?;
        {
            let mut tombstone = transaction
                .prepare(
                    "INSERT INTO job_tombstones(
                        job_id,clear_id,definition_id,submitter,actor,submitted_at_ms,finished_at_ms,
                        outcome,output_json,cleared_at_ms
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                     ON CONFLICT(job_id) DO UPDATE SET
                        clear_id=excluded.clear_id,actor=excluded.actor,outcome=excluded.outcome,output_json=excluded.output_json,
                        cleared_at_ms=excluded.cleared_at_ms",
                )
                .map_err(|error| format!("prepare job tombstones: {error}"))?;
            let mut audit = transaction
                .prepare(
                    "INSERT INTO audit_events(at_ms,actor,action,subject) VALUES (?1,?2,?3,?4)",
                )
                .map_err(|error| format!("prepare job clear audit: {error}"))?;
            for detail in details {
                let output_json = serde_json::to_string(&serde_json::json!({
                    "target": detail.summary.output,
                    "result": detail.result,
                }))
                .map_err(|error| format!("serialize tombstone output: {error}"))?;
                let cleared_at = now_ms();
                tombstone
                    .execute(params![
                        detail.summary.id,
                        clear_id,
                        detail.summary.definition_id,
                        detail.summary.submitter,
                        actor,
                        detail.summary.submitted_at_ms,
                        detail.summary.finished_at_ms,
                        format!("{:?}", detail.summary.state),
                        output_json,
                        cleared_at,
                    ])
                    .map_err(|error| format!("record job tombstone: {error}"))?;
                audit
                    .execute(params![cleared_at, actor, "job.clear", detail.summary.id])
                    .map_err(|error| format!("record job clear audit: {error}"))?;
            }
        }
        AuditEventStore::prune(&transaction)?;
        transaction
            .commit()
            .map_err(|error| format!("commit job tombstones: {error}"))
    }

    pub fn matches(&self, clear_id: &str, ids: &[String]) -> Result<bool, String> {
        let connection = self.0.connection()?;
        let mut statement = connection
            .prepare("SELECT job_id FROM job_tombstones WHERE clear_id = ?1 ORDER BY job_id")
            .map_err(|error| format!("prepare clear tombstone lookup: {error}"))?;
        let rows = statement
            .query_map(params![clear_id], |row| row.get::<_, String>(0))
            .map_err(|error| format!("query clear tombstones: {error}"))?;
        let mut actual = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("read clear tombstones: {error}"))?;
        let mut expected = ids.to_vec();
        actual.sort();
        expected.sort();
        Ok(actual == expected)
    }
}

impl AccountStore {
    pub fn add_user(&self, username: &str, password: &str, readonly: bool) -> Result<(), String> {
        let username = normalize_username(username)?;
        validate_password(password)?;
        let hash = password_hash(password)?;
        let now = now_ms();
        self.database.connection()?
            .execute(
                "INSERT INTO users(username,password_hash,enabled,readonly,created_at_ms,updated_at_ms)
                 VALUES (?1,?2,1,?3,?4,?4)",
                params![username, hash, readonly, now],
            )
            .map_err(|error| format!("add user: {error}"))?;
        Ok(())
    }

    /// Make an account read-only or lift it. Takes effect on the account's next request:
    /// sessions are checked against the user row every time.
    pub fn set_readonly(&self, username: &str, readonly: bool) -> Result<(), String> {
        let username = normalize_username(username)?;
        let changed = self
            .database
            .connection()?
            .execute(
                "UPDATE users SET readonly=?2,updated_at_ms=?3 WHERE username=?1",
                params![username, readonly, now_ms()],
            )
            .map_err(|error| format!("set read-only: {error}"))?;
        if changed == 0 {
            return Err("user does not exist".into());
        }
        self.audit.record(
            "admin",
            if readonly {
                "set_readonly"
            } else {
                "clear_readonly"
            },
            &username,
        )
    }

    /// Turn the passwordless guest account on or off. Enabling creates it when missing, drops
    /// any password it had, and makes it read-only unless `writable`. Disabling revokes its
    /// sessions.
    pub fn set_guest(&self, enabled: bool, writable: bool) -> Result<(), String> {
        let now = now_ms();
        let mut connection = self.database.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin guest-account transaction: {error}"))?;
        if enabled {
            transaction
                .execute(
                    "INSERT INTO users(username,password_hash,enabled,readonly,created_at_ms,updated_at_ms)
                     VALUES (?1,'',1,?2,?3,?3)
                     ON CONFLICT(username) DO UPDATE SET
                        password_hash='',enabled=1,readonly=excluded.readonly,
                        updated_at_ms=excluded.updated_at_ms",
                    params![GUEST_USERNAME, !writable, now],
                )
                .map_err(|error| format!("enable guest: {error}"))?;
        } else {
            transaction
                .execute(
                    "UPDATE users SET enabled=0,updated_at_ms=?2 WHERE username=?1",
                    params![GUEST_USERNAME, now],
                )
                .map_err(|error| format!("disable guest: {error}"))?;
        }
        transaction
            .execute(
                "DELETE FROM sessions WHERE username=?1",
                params![GUEST_USERNAME],
            )
            .map_err(|error| format!("revoke guest sessions: {error}"))?;
        transaction
            .commit()
            .map_err(|error| format!("commit guest account and revocation: {error}"))?;
        drop(connection);
        self.audit.record(
            "admin",
            if enabled {
                "enable_guest"
            } else {
                "disable_guest"
            },
            if writable { "writable" } else { "readonly" },
        )
    }

    /// Whether the login page may offer passwordless guest access.
    fn passwordless_guest_enabled(&self) -> Result<bool, String> {
        self.database
            .connection()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM users WHERE username=?1 AND enabled=1 AND password_hash='')",
                params![GUEST_USERNAME],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value != 0)
            .map_err(|error| format!("read guest account: {error}"))
    }

    pub fn set_password(&self, username: &str, password: &str) -> Result<(), String> {
        let username = normalize_username(username)?;
        validate_password(password)?;
        let hash = password_hash(password)?;
        let mut connection = self.database.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin password transaction: {error}"))?;
        let changed = transaction
            .execute(
                "UPDATE users SET password_hash=?2,updated_at_ms=?3 WHERE username=?1",
                params![username, hash, now_ms()],
            )
            .map_err(|error| format!("set password: {error}"))?;
        if changed == 0 {
            return Err("user does not exist".into());
        }
        transaction
            .execute("DELETE FROM sessions WHERE username=?1", params![username])
            .map_err(|error| format!("revoke sessions: {error}"))?;
        transaction
            .commit()
            .map_err(|error| format!("commit password and revocation: {error}"))
    }

    pub fn disable_user(&self, username: &str) -> Result<(), String> {
        let username = normalize_username(username)?;
        let mut connection = self.database.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin disable-user transaction: {error}"))?;
        let changed = transaction
            .execute(
                "UPDATE users SET enabled=0,updated_at_ms=?2 WHERE username=?1",
                params![username, now_ms()],
            )
            .map_err(|error| format!("disable user: {error}"))?;
        if changed == 0 {
            return Err("user does not exist".into());
        }
        transaction
            .execute("DELETE FROM sessions WHERE username=?1", params![username])
            .map_err(|error| format!("revoke sessions: {error}"))?;
        transaction
            .commit()
            .map_err(|error| format!("commit disable and revocation: {error}"))
    }

    pub fn users(&self) -> Result<Vec<UserRecord>, String> {
        let connection = self.database.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT username,enabled,readonly,password_hash='' FROM users ORDER BY username",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(UserRecord {
                    username: row.get(0)?,
                    enabled: row.get::<_, i64>(1)? != 0,
                    readonly: row.get::<_, i64>(2)? != 0,
                    passwordless: row.get::<_, i64>(3)? != 0,
                })
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    pub fn enabled_user_count(&self) -> Result<u64, String> {
        self.database
            .connection()?
            .query_row("SELECT COUNT(*) FROM users WHERE enabled=1", [], |row| {
                row.get(0)
            })
            .map_err(|error| error.to_string())
    }
}

// Unit tests keep a compact composition-root fixture while production code can receive only the
// narrow stores above. These forwards are deliberately absent from normal builds.
#[cfg(test)]
impl AuthStore {
    const MAX_VIEW_SESSIONS: usize = ViewSessionStore::MAX_SESSIONS;

    fn connection(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.authentication.database.connection()
    }
    fn view_registry(&self) -> &Arc<Mutex<HashMap<String, u64>>> {
        &self.view_sessions.sessions
    }
    pub fn add_user(&self, username: &str, password: &str, readonly: bool) -> Result<(), String> {
        self.accounts.add_user(username, password, readonly)
    }
    pub fn set_readonly(&self, username: &str, readonly: bool) -> Result<(), String> {
        self.accounts.set_readonly(username, readonly)
    }
    pub fn set_guest(&self, enabled: bool, writable: bool) -> Result<(), String> {
        self.accounts.set_guest(enabled, writable)
    }
    pub fn set_password(&self, username: &str, password: &str) -> Result<(), String> {
        self.accounts.set_password(username, password)
    }
    pub fn users(&self) -> Result<Vec<UserRecord>, String> {
        self.accounts.users()
    }
    pub fn enabled_user_count(&self) -> Result<u64, String> {
        self.accounts.enabled_user_count()
    }
    pub fn guest_available(&self) -> Result<bool, String> {
        self.authentication.guest_available()
    }
    pub fn login(&self, username: &str, password: &str) -> Result<IssuedSession, String> {
        self.authentication.login(username, password)
    }
    pub fn login_guest(&self) -> Result<IssuedSession, String> {
        self.authentication.login_guest()
    }
    pub fn login_guest_at_source(&self, source: &str) -> Result<IssuedSession, String> {
        self.authentication.login_guest_at_source(source)
    }
    pub fn session(
        &self,
        session_token: Option<&str>,
        view_session: Option<&str>,
    ) -> Result<AuthSession, String> {
        self.authentication.session(session_token, view_session)
    }
    pub fn session_at_source(
        &self,
        session_token: Option<&str>,
        view_token: Option<&str>,
        source: &str,
    ) -> Result<SessionSnapshot, String> {
        self.authentication
            .session_at_source(session_token, view_token, source)
    }
    pub fn principal(&self, token: Option<&str>) -> Result<Option<Principal>, String> {
        self.authentication.principal(token)
    }
    pub fn logout(
        &self,
        session_token: Option<&str>,
        view_token: Option<&str>,
    ) -> Result<(), String> {
        self.authentication.logout(session_token, view_token)
    }
    pub fn validate_view_session(&self, id: &str) -> Result<ViewSessionId, String> {
        self.view_sessions.validate(id)
    }
    fn start_session(
        &self,
        username: &str,
        action: &str,
        view_authority: &str,
        verified_password_hash: &str,
    ) -> Result<IssuedSession, String> {
        self.authentication
            .start_session(username, action, view_authority, verified_password_hash)
    }
}

impl AuthenticationService {
    const MAX_LOGIN_ATTEMPTS_PER_MINUTE: usize = 8;
    const MAX_LOGIN_ATTEMPTS_PER_SOURCE_MINUTE: usize = 32;
    const MAX_SESSIONS_GLOBAL: u64 = 65_536;
    const MAX_SESSIONS_PER_USER: u64 = 64;

    fn issue_render_client() -> newvolim_protocol::RenderClientId {
        let value = Uuid::new_v4().as_u128();
        let folded = (value as u64) ^ ((value >> 64) as u64);
        newvolim_protocol::RenderClientId::new(
            std::num::NonZeroU64::new(folded).unwrap_or(std::num::NonZeroU64::MIN),
        )
    }

    pub const fn required(&self) -> bool {
        self.required
    }

    pub fn guest_available(&self) -> Result<bool, String> {
        if !self.required {
            return Ok(false);
        }
        self.accounts.passwordless_guest_enabled()
    }

    #[cfg(test)]
    pub fn login(&self, username: &str, password: &str) -> Result<IssuedSession, String> {
        self.login_at_source("local", username, password)
    }

    #[cfg(test)]
    pub fn login_at_source(
        &self,
        source: &str,
        username: &str,
        password: &str,
    ) -> Result<IssuedSession, String> {
        let admission = self.admit_login(source, username)?;
        self.login_admitted(admission, password)
    }

    /// Perform cheap, bounded admission before a caller occupies a password-hash worker.
    pub fn admit_login(&self, source: &str, username: &str) -> Result<LoginAdmission, String> {
        let username = normalize_username(username)?;
        self.admit_login_attempt_with_limit(
            &format!("source:{source}"),
            Self::MAX_LOGIN_ATTEMPTS_PER_SOURCE_MINUTE,
        )?;
        let attempt_key = format!("{source}\0{username}");
        self.admit_login_attempt(&attempt_key)?;
        Ok(LoginAdmission {
            attempt_key,
            username,
        })
    }

    pub fn login_admitted(
        &self,
        admission: LoginAdmission,
        password: &str,
    ) -> Result<IssuedSession, String> {
        let LoginAdmission {
            attempt_key,
            username,
        } = admission;
        let connection = self.database.connection()?;
        let stored: Option<(String, bool)> = connection
            .query_row(
                "SELECT password_hash,enabled FROM users WHERE username=?1",
                params![&username],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()
            .map_err(|error| format!("read user: {error}"))?;
        let Some((hash, true)) = stored else {
            return Err("invalid username or password".into());
        };
        // Password hashing is deliberately outside the single SQLite mutex; the async handler
        // also executes this method in the bounded blocking pool.
        drop(connection);
        // The passwordless guest has an empty hash: no password opens it.
        let parsed =
            PasswordHash::new(&hash).map_err(|_| "invalid username or password".to_owned())?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map_err(|_| "invalid username or password".to_owned())?;
        self.start_session(&username, "login", &attempt_key, &hash)
    }

    /// Sign in as the passwordless guest, when it is enabled.
    pub fn login_guest_at_source(&self, source: &str) -> Result<IssuedSession, String> {
        if !self.guest_available()? {
            return Err("guest access is not enabled on this server".into());
        }
        let admission = self.admit_login(source, GUEST_USERNAME)?;
        self.start_session(GUEST_USERNAME, "guest_login", &admission.attempt_key, "")
    }

    #[cfg(test)]
    pub fn login_guest(&self) -> Result<IssuedSession, String> {
        self.login_guest_at_source("local")
    }

    fn start_session(
        &self,
        username: &str,
        action: &str,
        view_authority: &str,
        verified_password_hash: &str,
    ) -> Result<IssuedSession, String> {
        let guest_available = self.guest_available()?;
        let no_accounts = self.no_accounts()?;
        // Reserve the bounded in-memory half first. Any later persistence error explicitly
        // returns it, so callers never receive a half-created identity.
        let view_session = self.view_sessions.issue(view_authority)?;
        let rollback_view = || {
            self.view_sessions.revoke(view_session.as_str());
        };
        let mut connection = match self.database.connection() {
            Ok(connection) => connection,
            Err(error) => {
                rollback_view();
                return Err(error);
            }
        };
        let token = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
        let csrf = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
        let session_token_hash = token_hash(&token);
        let now = now_ms();
        let transaction = connection.transaction().map_err(|error| {
            rollback_view();
            format!("begin login transaction: {error}")
        })?;
        let persisted = (|| -> Result<bool, String> {
            // Bind issuance to the exact credential revision that was verified outside the
            // SQLite mutex. Password changes, guest-mode changes, and disable operations cannot
            // race revocation and then mint a fresh session from stale evidence.
            let readonly = transaction
                .query_row(
                    "SELECT readonly FROM users
                     WHERE username=?1 AND enabled=1 AND password_hash=?2",
                    params![username, verified_password_hash],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(|error| format!("revalidate verified credential: {error}"))?
                .ok_or_else(|| "credentials changed before session issuance".to_owned())?
                != 0;
            transaction
                .execute("DELETE FROM sessions WHERE expires_at_ms<=?1", params![now])
                .map_err(|error| format!("prune sessions: {error}"))?;
            let global = transaction
                .query_row("SELECT COUNT(*) FROM sessions", [], |row| {
                    row.get::<_, u64>(0)
                })
                .map_err(|error| format!("count sessions: {error}"))?;
            let per_user = transaction
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE username=?1",
                    params![username],
                    |row| row.get::<_, u64>(0),
                )
                .map_err(|error| format!("count user sessions: {error}"))?;
            if global >= Self::MAX_SESSIONS_GLOBAL || per_user >= Self::MAX_SESSIONS_PER_USER {
                return Err("session capacity is temporarily exhausted".into());
            }
            transaction.execute(
                "INSERT INTO sessions(token_hash,username,expires_at_ms,created_at_ms,csrf_hash)
                 VALUES (?1,?2,?3,?4,?5)",
                params![
                    session_token_hash,
                    username,
                    now.saturating_add(self.session_lifetime_ms),
                    now,
                    token_hash(&csrf),
                ],
            ).map_err(|error| format!("create session: {error}"))?;
            transaction
                .execute(
                    "INSERT INTO audit_events(at_ms,actor,action,subject) VALUES (?1,?2,?3,?2)",
                    params![now, username, action],
                )
                .map_err(|error| format!("audit login: {error}"))?;
            AuditEventStore::prune(&transaction)?;
            transaction
                .commit()
                .map_err(|error| format!("commit login: {error}"))?;
            Ok(readonly)
        })();
        let readonly = match persisted {
            Ok(readonly) => readonly,
            Err(error) => {
                rollback_view();
                return Err(error);
            }
        };
        drop(connection);
        Ok(IssuedSession {
            session: AuthSession {
                required: self.required,
                authenticated: true,
                username: Some(username.to_owned()),
                readonly,
                guest_available,
                no_accounts,
                view_session: view_session.clone(),
                render_client: Self::issue_render_client(),
            },
            credentials: IssuedCredentials {
                session_token: token,
                csrf_token: csrf,
                view_session,
            },
        })
    }

    pub fn logout(
        &self,
        session_token: Option<&str>,
        view_session: Option<&str>,
    ) -> Result<(), String> {
        if let Some(token) = session_token {
            self.database
                .connection()?
                .execute(
                    "DELETE FROM sessions WHERE token_hash=?1",
                    params![token_hash(token)],
                )
                .map_err(|error| format!("revoke session: {error}"))?;
        }
        if let Some(token) = view_session {
            self.view_sessions.revoke(token);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn session(
        &self,
        session_token: Option<&str>,
        view_session: Option<&str>,
    ) -> Result<AuthSession, String> {
        self.session_at_source(session_token, view_session, "local")
            .map(|snapshot| snapshot.session)
    }

    /// Return one stable browser-bound view scope. A normal browser receives the cookie on its
    /// first bootstrap and all later auth polling renews that exact scope instead of minting an
    /// unbounded stream of tokens.
    #[cfg(test)]
    pub fn session_snapshot(
        &self,
        session_token: Option<&str>,
        view_session: Option<&str>,
    ) -> Result<SessionSnapshot, String> {
        self.session_at_source(session_token, view_session, "local")
    }

    pub fn session_at_source(
        &self,
        session_token: Option<&str>,
        view_token: Option<&str>,
        source: &str,
    ) -> Result<SessionSnapshot, String> {
        let principal = self.principal(session_token)?;
        // Complete every fallible database read before minting a browser capability. Otherwise a
        // transient SQLite failure could return no Set-Cookie while retaining an unreachable view
        // scope in memory until expiry.
        let guest_available = self.guest_available()?;
        let no_accounts = self.no_accounts()?;
        let authority = principal
            .as_ref()
            .map(|principal| format!("user:{}", principal.username))
            .unwrap_or_else(|| format!("source:{source}"));
        let (view_session, issued_view_session) = match view_token {
            Some(token) => match self.view_sessions.validate(token) {
                Ok(scope) => (scope, None),
                Err(_) => {
                    let scope = self.view_sessions.issue(&authority)?;
                    (scope.clone(), Some(scope))
                }
            },
            None => {
                let scope = self.view_sessions.issue(&authority)?;
                (scope.clone(), Some(scope))
            }
        };
        Ok(SessionSnapshot {
            session: AuthSession {
                required: self.required,
                authenticated: principal.is_some(),
                readonly: principal.as_ref().is_some_and(|p| p.readonly),
                username: principal.map(|p| p.username),
                guest_available,
                no_accounts,
                view_session,
                render_client: Self::issue_render_client(),
            },
            issued_view_session,
        })
    }

    pub fn browser_cookie_policy(&self) -> BrowserCookiePolicy {
        BrowserCookiePolicy {
            secure: self.secure_cookie,
            session_max_age_seconds: self.session_lifetime_ms / 1000,
            view_max_age_seconds: self.session_lifetime_ms.max(60 * 60 * 1000) / 1000,
        }
    }

    fn admit_login_attempt(&self, authority: &str) -> Result<(), String> {
        self.admit_login_attempt_with_limit(authority, Self::MAX_LOGIN_ATTEMPTS_PER_MINUTE)
    }

    fn admit_login_attempt_with_limit(
        &self,
        authority: &str,
        maximum: usize,
    ) -> Result<(), String> {
        let now = now_ms();
        let mut attempts = self
            .login_attempts
            .lock()
            .map_err(|_| "login admission lock was poisoned".to_owned())?;
        attempts
            .admit(authority, now, 60_000, maximum)
            .map_err(|_| "too many login attempts; wait before retrying".into())
    }

    /// The session's account, or `None` without a valid session. With authentication off every
    /// request is the full-access `anonymous` principal.
    pub fn principal(&self, session_token: Option<&str>) -> Result<Option<Principal>, String> {
        if !self.required {
            return Ok(Some(Principal {
                username: "anonymous".into(),
                readonly: false,
            }));
        }
        let Some(token) = session_token else {
            return Ok(None);
        };
        self.database
            .connection()?
            .query_row(
                "SELECT s.username,u.readonly FROM sessions s JOIN users u ON u.username=s.username
                 WHERE s.token_hash=?1 AND s.expires_at_ms>?2 AND u.enabled=1",
                params![token_hash(token), now_ms()],
                |row| {
                    Ok(Principal {
                        username: row.get(0)?,
                        readonly: row.get::<_, i64>(1)? != 0,
                    })
                },
            )
            .optional()
            .map_err(|error| format!("read session: {error}"))
    }

    pub fn verify_csrf(
        &self,
        session_token: Option<&str>,
        csrf_cookie: Option<&str>,
        csrf_header: Option<&str>,
    ) -> Result<bool, String> {
        if !self.required {
            return Ok(true);
        }
        let Some(session) = session_token else {
            return Ok(false);
        };
        let Some(cookie) = csrf_cookie else {
            return Ok(false);
        };
        let Some(header) = csrf_header else {
            return Ok(false);
        };
        if cookie.as_bytes() != header.as_bytes() {
            return Ok(false);
        }
        self.database.connection()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash=?1 AND csrf_hash=?2 AND expires_at_ms>?3)",
                params![token_hash(session), token_hash(cookie), now_ms()],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value != 0)
            .map_err(|error| format!("verify CSRF token: {error}"))
    }

    /// Login is required and no account can sign in.
    pub fn no_accounts(&self) -> Result<bool, String> {
        Ok(self.required && self.accounts.enabled_user_count()? == 0)
    }
}

fn normalize_username(username: &str) -> Result<String, String> {
    let username = username.trim().to_ascii_lowercase();
    if username.is_empty()
        || username.len() > 64
        || !username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("username must use 1-64 letters, digits, '.', '_' or '-'".into());
    }
    Ok(username)
}

fn validate_password(password: &str) -> Result<(), String> {
    if password.len() < 8 {
        Err("password must contain at least 8 characters".into())
    } else {
        Ok(())
    }
}

fn password_hash(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| format!("hash password: {error}"))
}

fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(required: bool) -> (tempfile::TempDir, AuthStore) {
        let root = tempfile::tempdir().unwrap();
        let store = AuthStore::open(&root.path().join("auth.sqlite3"), required, false, 1).unwrap();
        (root, store)
    }

    #[test]
    fn login_work_limiters_are_configured_and_independent() {
        assert!(LoginWorkLimiter::new(0).is_err());
        let first = LoginWorkLimiter::new(1).unwrap();
        let first_clone = first.clone();
        let second = LoginWorkLimiter::new(1).unwrap();

        let held = first.try_acquire().unwrap();
        assert!(first_clone.try_acquire().is_err());
        let independent = second.try_acquire().unwrap();
        drop((held, independent));
        assert!(first_clone.try_acquire().is_ok());
    }

    #[test]
    fn legacy_auth_schema_is_transactionally_migrated_and_verified() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("legacy.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE users(
                    username TEXT PRIMARY KEY,password_hash TEXT NOT NULL,enabled INTEGER NOT NULL,
                    created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE sessions(
                    token_hash TEXT PRIMARY KEY,username TEXT NOT NULL,expires_at_ms INTEGER NOT NULL,
                    created_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE job_tombstones(
                    job_id TEXT PRIMARY KEY,definition_id TEXT NOT NULL,submitter TEXT NOT NULL,
                    actor TEXT NOT NULL,submitted_at_ms INTEGER NOT NULL,finished_at_ms INTEGER,
                    outcome TEXT NOT NULL,output_json TEXT NOT NULL,cleared_at_ms INTEGER NOT NULL
                 );",
            )
            .unwrap();
        drop(connection);

        let store = AuthStore::open(&path, false, false, 1).unwrap();
        let connection = store.connection().unwrap();
        assert!(table_columns(&connection, "users")
            .unwrap()
            .contains(&"readonly".into()));
        assert!(table_columns(&connection, "sessions")
            .unwrap()
            .contains(&"csrf_hash".into()));
        assert!(table_columns(&connection, "job_tombstones")
            .unwrap()
            .contains(&"clear_id".into()));
    }

    #[test]
    fn anonymous_bootstrap_failure_does_not_issue_an_unreachable_view() {
        let (_root, store) = store(true);
        store
            .connection()
            .unwrap()
            .execute("DROP TABLE users", [])
            .unwrap();
        let before = store.view_registry().lock().unwrap().len();
        assert!(store.session_at_source(None, None, "test-source").is_err());
        assert_eq!(store.view_registry().lock().unwrap().len(), before);
    }

    #[test]
    fn readonly_accounts_are_reported_and_can_be_changed_while_signed_in() {
        let (_root, store) = store(true);
        store.add_user("viewer", "password1", true).unwrap();
        store.add_user("editor", "password2", false).unwrap();
        let issued = store.login("viewer", "password1").unwrap();
        assert!(issued.session.readonly);
        let token = issued.credentials.session_token;
        assert!(store.principal(Some(&token)).unwrap().unwrap().readonly);
        // Lifting the flag applies to the existing session.
        store.set_readonly("viewer", false).unwrap();
        assert!(!store.principal(Some(&token)).unwrap().unwrap().readonly);
        assert!(!store.login("editor", "password2").unwrap().session.readonly);
        assert!(store.set_readonly("nobody", true).is_err());
        let users = store.users().unwrap();
        assert!(users
            .iter()
            .any(|u| u.username == "editor" && !u.readonly && !u.passwordless));
    }

    #[test]
    fn issued_credentials_are_transport_neutral_and_csrf_bound_to_the_session() {
        let (_root, store) = store(true);
        store.add_user("editor", "password1", false).unwrap();
        let issued = store.login("editor", "password1").unwrap();
        let credentials = &issued.credentials;
        assert!(!credentials.session_token.is_empty());
        assert!(!credentials.csrf_token.is_empty());
        assert!(!credentials.session_token.contains('='));
        assert!(!credentials.csrf_token.contains(';'));
        assert!(store
            .authentication()
            .verify_csrf(
                Some(&credentials.session_token),
                Some(&credentials.csrf_token),
                Some(&credentials.csrf_token),
            )
            .unwrap());
        assert!(!store
            .authentication()
            .verify_csrf(
                Some(&credentials.session_token),
                Some(&credentials.csrf_token),
                Some("wrong"),
            )
            .unwrap());
    }

    #[test]
    fn the_passwordless_guest_is_offered_only_while_enabled() {
        let (_root, store) = store(true);
        // An empty database has no accounts at all, guest included, and says so.
        assert_eq!(store.enabled_user_count().unwrap(), 0);
        assert!(store.session(None, None).unwrap().no_accounts);
        assert!(store.users().unwrap().is_empty());
        assert!(!store.guest_available().unwrap());
        assert!(store.login_guest().is_err());

        store.set_guest(true, false).unwrap();
        assert!(store.guest_available().unwrap());
        assert!(store.session(None, None).unwrap().guest_available);
        let issued = store.login_guest().unwrap();
        assert_eq!(issued.session.username.as_deref(), Some(GUEST_USERNAME));
        assert!(
            issued.session.readonly,
            "guest is read-only unless made writable"
        );
        let token = issued.credentials.session_token;
        assert!(store.principal(Some(&token)).unwrap().is_some());
        // No password opens the guest account, not even an empty one.
        assert!(store.login(GUEST_USERNAME, "guest123").is_err());
        assert!(store.login(GUEST_USERNAME, "").is_err());
        assert_eq!(store.enabled_user_count().unwrap(), 1);
        assert!(!store.session(None, None).unwrap().no_accounts);

        // Disabling ends guest sessions and withdraws the offer.
        store.set_guest(false, false).unwrap();
        assert!(store.principal(Some(&token)).unwrap().is_none());
        assert!(!store.guest_available().unwrap());
        assert!(store.login_guest().is_err());

        // A writable guest, and giving the guest a password turns passwordless access off.
        store.set_guest(true, true).unwrap();
        assert!(!store.login_guest().unwrap().session.readonly);
        store
            .set_password(GUEST_USERNAME, "a-real-password")
            .unwrap();
        assert!(!store.guest_available().unwrap());

        // With authentication off the login page has nothing to offer.
        let (_root, open) = self::store(false);
        open.set_guest(true, false).unwrap();
        assert!(!open.guest_available().unwrap());
    }

    #[test]
    fn view_sessions_are_server_issued_and_registry_bound() {
        let (_root, store) = store(false);
        let session = store.session(None, None).unwrap();
        assert_eq!(
            store
                .validate_view_session(session.view_session.as_str())
                .unwrap(),
            session.view_session
        );
        assert!(store
            .validate_view_session("00000000-0000-0000-0000-000000000000")
            .is_err());
        assert!(store.validate_view_session("anonymous").is_err());
    }

    #[test]
    fn browser_view_cookie_reuses_scope_and_logout_revokes_it() {
        let (_root, store) = store(false);
        let first = store.session_at_source(None, None, "127.0.0.1").unwrap();
        let view = first.issued_view_session.clone().unwrap();
        let second = store
            .session_at_source(None, Some(view.as_str()), "127.0.0.1")
            .unwrap();
        assert_eq!(first.session.view_session, second.session.view_session);
        assert!(second.issued_view_session.is_none());
        store.logout(None, Some(view.as_str())).unwrap();
        assert!(store
            .validate_view_session(first.session.view_session.as_str())
            .is_err());
    }

    #[test]
    fn failed_view_allocation_does_not_persist_half_a_login() {
        let (_root, store) = store(true);
        store.set_guest(true, false).unwrap();
        let now = now_ms();
        let mut views = store.view_registry().lock().unwrap();
        for index in 0..AuthStore::MAX_VIEW_SESSIONS {
            views.insert(format!("reserved-{index}"), now + 60_000);
        }
        drop(views);
        assert!(store.login_guest_at_source("capacity-test").is_err());
        let connection = store.connection().unwrap();
        let sessions: u64 = connection
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        let audits: u64 = connection
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE action='guest_login'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((sessions, audits), (0, 0));
    }

    #[test]
    fn stale_verified_credential_cannot_mint_a_session() {
        let (_root, store) = store(true);
        store.add_user("editor", "password1", false).unwrap();
        let old_hash: String = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT password_hash FROM users WHERE username='editor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        store.set_password("editor", "password2").unwrap();

        let result = store.start_session("editor", "login", "test-source", &old_hash);
        assert!(result.is_err());
        let sessions: u64 = store
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 0);
    }

    #[test]
    fn guest_change_rolls_back_when_session_revocation_fails() {
        let (_root, store) = store(true);
        store.set_guest(true, false).unwrap();
        store.login_guest().unwrap();
        store
            .connection()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_guest_revoke
                 BEFORE DELETE ON sessions WHEN OLD.username='guest'
                 BEGIN SELECT RAISE(ABORT, 'injected revocation failure'); END;",
            )
            .unwrap();

        assert!(store.set_guest(false, false).is_err());
        assert!(store.guest_available().unwrap());
        let sessions: u64 = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE username='guest'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sessions, 1);
    }
}
