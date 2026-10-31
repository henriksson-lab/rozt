use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::http::HeaderMap;
use newvolim_protocol::{AuthSession, JobDetail, ViewSessionId};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const COOKIE_NAME: &str = "rozt_session";
/// The passwordless guest account. Its stored password hash is empty, which no password
/// verifies, so the only way in is [`AuthStore::login_guest`] while the account is enabled.
pub const GUEST_USERNAME: &str = "guest";
const CSRF_COOKIE_NAME: &str = "rozt_csrf";
pub const CSRF_HEADER_NAME: &str = "x-rozt-csrf";

#[derive(Clone)]
pub struct AuthStore {
    connection: Arc<Mutex<Connection>>,
    required: bool,
    secure_cookie: bool,
    session_lifetime_ms: u64,
    view_sessions: Arc<Mutex<HashMap<String, u64>>>,
}

/// The authenticated actor of a request, as the access gate resolved it.
#[derive(Clone, Debug)]
pub struct Identity(pub String);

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

impl AuthStore {
    const MAX_VIEW_SESSIONS: usize = 16_384;

    fn issue_view_session(&self) -> Result<ViewSessionId, String> {
        let now = now_ms();
        let expires = now.saturating_add(self.session_lifetime_ms.max(60 * 60 * 1000));
        let mut sessions = self
            .view_sessions
            .lock()
            .map_err(|_| "view-session registry lock was poisoned".to_owned())?;
        sessions.retain(|_, expiry| *expiry > now);
        while sessions.len() >= Self::MAX_VIEW_SESSIONS {
            let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, expiry)| **expiry)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            sessions.remove(&oldest);
        }
        let token = Uuid::new_v4().to_string();
        sessions.insert(token.clone(), expires);
        ViewSessionId::from_server_token(token).map_err(str::to_owned)
    }

    pub fn validate_view_session(&self, id: &str) -> Result<ViewSessionId, String> {
        let parsed = ViewSessionId::from_server_token(id.to_owned()).map_err(str::to_owned)?;
        let now = now_ms();
        let mut sessions = self
            .view_sessions
            .lock()
            .map_err(|_| "view-session registry lock was poisoned".to_owned())?;
        sessions.retain(|_, expiry| *expiry > now);
        let expiry = sessions
            .get_mut(id)
            .ok_or_else(|| "unknown or expired view session".to_owned())?;
        *expiry = now.saturating_add(self.session_lifetime_ms.max(60 * 60 * 1000));
        Ok(parsed)
    }

    pub fn open(
        path: &Path,
        required: bool,
        secure_cookie: bool,
        session_lifetime_hours: u64,
    ) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("create auth directory {}: {error}", parent.display()))?;
        }
        let connection = Connection::open(path)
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
        // Databases created before CSRF enforcement or read-only accounts remain usable.
        let _ = connection.execute("ALTER TABLE sessions ADD COLUMN csrf_hash TEXT", []);
        let _ = connection.execute(
            "ALTER TABLE users ADD COLUMN readonly INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let store = Self {
            connection: Arc::new(Mutex::new(connection)),
            required,
            secure_cookie,
            session_lifetime_ms: session_lifetime_hours.saturating_mul(60 * 60 * 1000),
            view_sessions: Default::default(),
        };
        // Accounts come only from the database, created with the `users` commands: an empty
        // database creates none, so nobody can sign in until an administrator adds one.
        Ok(store)
    }

    pub const fn required(&self) -> bool {
        self.required
    }

    pub fn audit(&self, actor: &str, action: &str, subject: &str) -> Result<(), String> {
        self.connection()?
            .execute(
                "INSERT INTO audit_events(at_ms,actor,action,subject) VALUES (?1,?2,?3,?4)",
                params![now_ms(), actor, action, subject],
            )
            .map_err(|error| format!("record audit event: {error}"))?;
        Ok(())
    }

    pub fn record_job_tombstone(&self, detail: &JobDetail, actor: &str) -> Result<(), String> {
        self.record_job_tombstones(std::slice::from_ref(detail), actor)
    }

    /// Record a bulk clear with one SQLite commit instead of two commits per job.
    pub fn record_job_tombstones(&self, details: &[JobDetail], actor: &str) -> Result<(), String> {
        if details.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin job tombstone transaction: {error}"))?;
        {
            let mut tombstone = transaction
                .prepare(
                    "INSERT INTO job_tombstones(
                        job_id,definition_id,submitter,actor,submitted_at_ms,finished_at_ms,
                        outcome,output_json,cleared_at_ms
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
                     ON CONFLICT(job_id) DO UPDATE SET
                        actor=excluded.actor,outcome=excluded.outcome,output_json=excluded.output_json,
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
        transaction
            .commit()
            .map_err(|error| format!("commit job tombstones: {error}"))
    }

    pub fn remove_job_tombstones<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), String> {
        let mut connection = self.connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("begin tombstone rollback: {error}"))?;
        for id in ids {
            transaction
                .execute("DELETE FROM job_tombstones WHERE job_id = ?1", params![id])
                .map_err(|error| format!("roll back job tombstone {id}: {error}"))?;
            transaction
                .execute(
                    "DELETE FROM audit_events WHERE action = 'job.clear' AND subject = ?1",
                    params![id],
                )
                .map_err(|error| format!("roll back job clear audit {id}: {error}"))?;
        }
        transaction
            .commit()
            .map_err(|error| format!("commit tombstone rollback: {error}"))
    }

    pub fn add_user(&self, username: &str, password: &str, readonly: bool) -> Result<(), String> {
        let username = normalize_username(username)?;
        validate_password(password)?;
        let hash = password_hash(password)?;
        let now = now_ms();
        self.connection()?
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
            .connection()?
            .execute(
                "UPDATE users SET readonly=?2,updated_at_ms=?3 WHERE username=?1",
                params![username, readonly, now_ms()],
            )
            .map_err(|error| format!("set read-only: {error}"))?;
        if changed == 0 {
            return Err("user does not exist".into());
        }
        self.audit(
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
        let connection = self.connection()?;
        if enabled {
            connection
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
            connection
                .execute(
                    "UPDATE users SET enabled=0,updated_at_ms=?2 WHERE username=?1",
                    params![GUEST_USERNAME, now],
                )
                .map_err(|error| format!("disable guest: {error}"))?;
        }
        connection
            .execute(
                "DELETE FROM sessions WHERE username=?1",
                params![GUEST_USERNAME],
            )
            .map_err(|error| format!("revoke guest sessions: {error}"))?;
        drop(connection);
        self.audit(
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
    pub fn guest_available(&self) -> Result<bool, String> {
        if !self.required {
            return Ok(false);
        }
        self.connection()?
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
        let connection = self.connection()?;
        let changed = connection
            .execute(
                "UPDATE users SET password_hash=?2,updated_at_ms=?3 WHERE username=?1",
                params![username, hash, now_ms()],
            )
            .map_err(|error| format!("set password: {error}"))?;
        if changed == 0 {
            return Err("user does not exist".into());
        }
        connection
            .execute("DELETE FROM sessions WHERE username=?1", params![username])
            .map_err(|error| format!("revoke sessions: {error}"))?;
        Ok(())
    }

    pub fn disable_user(&self, username: &str) -> Result<(), String> {
        let username = normalize_username(username)?;
        let connection = self.connection()?;
        let changed = connection
            .execute(
                "UPDATE users SET enabled=0,updated_at_ms=?2 WHERE username=?1",
                params![username, now_ms()],
            )
            .map_err(|error| format!("disable user: {error}"))?;
        if changed == 0 {
            return Err("user does not exist".into());
        }
        connection
            .execute("DELETE FROM sessions WHERE username=?1", params![username])
            .map_err(|error| format!("revoke sessions: {error}"))?;
        Ok(())
    }

    pub fn users(&self) -> Result<Vec<UserRecord>, String> {
        let connection = self.connection()?;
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

    pub fn login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(AuthSession, Vec<String>), String> {
        let username = normalize_username(username)?;
        let connection = self.connection()?;
        let stored: Option<(String, bool)> = connection
            .query_row(
                "SELECT password_hash,enabled FROM users WHERE username=?1",
                params![username],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()
            .map_err(|error| format!("read user: {error}"))?;
        let Some((hash, true)) = stored else {
            return Err("invalid username or password".into());
        };
        // The passwordless guest has an empty hash: no password opens it.
        let parsed =
            PasswordHash::new(&hash).map_err(|_| "invalid username or password".to_owned())?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map_err(|_| "invalid username or password".to_owned())?;
        drop(connection);
        self.start_session(&username, "login")
    }

    /// Sign in as the passwordless guest, when it is enabled.
    pub fn login_guest(&self) -> Result<(AuthSession, Vec<String>), String> {
        if !self.guest_available()? {
            return Err("guest access is not enabled on this server".into());
        }
        self.start_session(GUEST_USERNAME, "guest_login")
    }

    fn start_session(
        &self,
        username: &str,
        action: &str,
    ) -> Result<(AuthSession, Vec<String>), String> {
        let connection = self.connection()?;
        let readonly = connection
            .query_row(
                "SELECT readonly FROM users WHERE username=?1",
                params![username],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| format!("read user: {error}"))?
            != 0;
        let token = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
        let csrf = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
        let session_token_hash = token_hash(&token);
        let now = now_ms();
        connection
            .execute(
                "INSERT INTO sessions(token_hash,username,expires_at_ms,created_at_ms,csrf_hash)
                 VALUES (?1,?2,?3,?4,?5)",
                params![
                    session_token_hash,
                    username,
                    now.saturating_add(self.session_lifetime_ms),
                    now,
                    token_hash(&csrf),
                ],
            )
            .map_err(|error| format!("create session: {error}"))?;
        connection
            .execute(
                "INSERT INTO audit_events(at_ms,actor,action,subject) VALUES (?1,?2,?3,?2)",
                params![now, username, action],
            )
            .map_err(|error| format!("audit login: {error}"))?;
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        let max_age = self.session_lifetime_ms / 1000;
        let session_cookie = format!(
            "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
        );
        let csrf_cookie =
            format!("{CSRF_COOKIE_NAME}={csrf}; Path=/; SameSite=Lax; Max-Age={max_age}{secure}");
        drop(connection);
        Ok((
            AuthSession {
                required: self.required,
                authenticated: true,
                username: Some(username.to_owned()),
                readonly,
                guest_available: self.guest_available()?,
                no_accounts: self.no_accounts()?,
                view_session: self.issue_view_session()?,
            },
            vec![session_cookie, csrf_cookie],
        ))
    }

    pub fn logout(&self, headers: &HeaderMap) -> Result<Vec<String>, String> {
        if let Some(token) = session_cookie(headers) {
            self.connection()?
                .execute(
                    "DELETE FROM sessions WHERE token_hash=?1",
                    params![token_hash(token)],
                )
                .map_err(|error| format!("revoke session: {error}"))?;
        }
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        Ok(vec![
            format!("{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure}"),
            format!("{CSRF_COOKIE_NAME}=; Path=/; SameSite=Lax; Max-Age=0{secure}"),
        ])
    }

    pub fn session(&self, headers: &HeaderMap) -> Result<AuthSession, String> {
        let principal = self.principal(headers)?;
        Ok(AuthSession {
            required: self.required,
            authenticated: principal.is_some(),
            readonly: principal.as_ref().is_some_and(|p| p.readonly),
            username: principal.map(|p| p.username),
            guest_available: self.guest_available()?,
            no_accounts: self.no_accounts()?,
            view_session: self.issue_view_session()?,
        })
    }

    /// The session's account, or `None` without a valid session. With authentication off every
    /// request is the full-access `anonymous` principal.
    pub fn principal(&self, headers: &HeaderMap) -> Result<Option<Principal>, String> {
        if !self.required {
            return Ok(Some(Principal {
                username: "anonymous".into(),
                readonly: false,
            }));
        }
        let Some(token) = session_cookie(headers) else {
            return Ok(None);
        };
        self.connection()?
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

    pub fn verify_csrf(&self, headers: &HeaderMap) -> Result<bool, String> {
        if !self.required {
            return Ok(true);
        }
        let Some(session) = named_cookie(headers, COOKIE_NAME) else {
            return Ok(false);
        };
        let Some(cookie) = named_cookie(headers, CSRF_COOKIE_NAME) else {
            return Ok(false);
        };
        let Some(header) = headers
            .get(CSRF_HEADER_NAME)
            .and_then(|value| value.to_str().ok())
        else {
            return Ok(false);
        };
        if cookie.as_bytes() != header.as_bytes() {
            return Ok(false);
        }
        self.connection()?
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
        Ok(self.required && self.enabled_user_count()? == 0)
    }

    /// Accounts that can currently sign in.
    pub fn enabled_user_count(&self) -> Result<u64, String> {
        self.connection()?
            .query_row("SELECT COUNT(*) FROM users WHERE enabled=1", [], |row| {
                row.get(0)
            })
            .map_err(|error| error.to_string())
    }

    fn connection(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.connection
            .lock()
            .map_err(|_| "auth database lock was poisoned".into())
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    named_cookie(headers, COOKIE_NAME)
}

fn named_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(axum::http::header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|item| item.strip_prefix(&format!("{name}=")))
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
    use axum::http::HeaderValue;

    fn store(required: bool) -> (tempfile::TempDir, AuthStore) {
        let root = tempfile::tempdir().unwrap();
        let store = AuthStore::open(&root.path().join("auth.sqlite3"), required, false, 1).unwrap();
        (root, store)
    }

    /// Request headers carrying a login's cookies, as a browser would send them back.
    fn cookie_headers(cookies: &[String]) -> HeaderMap {
        let pairs: Vec<&str> = cookies
            .iter()
            .map(|cookie| cookie.split(';').next().unwrap())
            .collect();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            HeaderValue::from_str(&pairs.join("; ")).unwrap(),
        );
        let csrf = pairs
            .iter()
            .find_map(|pair| pair.strip_prefix(&format!("{CSRF_COOKIE_NAME}=")))
            .unwrap();
        headers.insert(CSRF_HEADER_NAME, HeaderValue::from_str(csrf).unwrap());
        headers
    }

    #[test]
    fn readonly_accounts_are_reported_and_can_be_changed_while_signed_in() {
        let (_root, store) = store(true);
        store.add_user("viewer", "password1", true).unwrap();
        store.add_user("editor", "password2", false).unwrap();
        let (session, cookies) = store.login("viewer", "password1").unwrap();
        assert!(session.readonly);
        let headers = cookie_headers(&cookies);
        assert!(store.principal(&headers).unwrap().unwrap().readonly);
        // Lifting the flag applies to the existing session.
        store.set_readonly("viewer", false).unwrap();
        assert!(!store.principal(&headers).unwrap().unwrap().readonly);
        assert!(!store.login("editor", "password2").unwrap().0.readonly);
        assert!(store.set_readonly("nobody", true).is_err());
        let users = store.users().unwrap();
        assert!(users
            .iter()
            .any(|u| u.username == "editor" && !u.readonly && !u.passwordless));
    }

    #[test]
    fn the_passwordless_guest_is_offered_only_while_enabled() {
        let (_root, store) = store(true);
        // An empty database has no accounts at all, guest included, and says so.
        assert_eq!(store.enabled_user_count().unwrap(), 0);
        assert!(store.session(&HeaderMap::new()).unwrap().no_accounts);
        assert!(store.users().unwrap().is_empty());
        assert!(!store.guest_available().unwrap());
        assert!(store.login_guest().is_err());

        store.set_guest(true, false).unwrap();
        assert!(store.guest_available().unwrap());
        assert!(store.session(&HeaderMap::new()).unwrap().guest_available);
        let (session, cookies) = store.login_guest().unwrap();
        assert_eq!(session.username.as_deref(), Some(GUEST_USERNAME));
        assert!(session.readonly, "guest is read-only unless made writable");
        let headers = cookie_headers(&cookies);
        assert!(store.principal(&headers).unwrap().is_some());
        // No password opens the guest account, not even an empty one.
        assert!(store.login(GUEST_USERNAME, "guest123").is_err());
        assert!(store.login(GUEST_USERNAME, "").is_err());
        assert_eq!(store.enabled_user_count().unwrap(), 1);
        assert!(!store.session(&HeaderMap::new()).unwrap().no_accounts);

        // Disabling ends guest sessions and withdraws the offer.
        store.set_guest(false, false).unwrap();
        assert!(store.principal(&headers).unwrap().is_none());
        assert!(!store.guest_available().unwrap());
        assert!(store.login_guest().is_err());

        // A writable guest, and giving the guest a password turns passwordless access off.
        store.set_guest(true, true).unwrap();
        assert!(!store.login_guest().unwrap().0.readonly);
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
        let session = store.session(&HeaderMap::new()).unwrap();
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
}
