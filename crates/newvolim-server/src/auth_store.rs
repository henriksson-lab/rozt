use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::http::HeaderMap;
use newvolim_protocol::{AuthSession, JobDetail};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const COOKIE_NAME: &str = "rozt_session";
const CSRF_COOKIE_NAME: &str = "rozt_csrf";
pub const CSRF_HEADER_NAME: &str = "x-rozt-csrf";

#[derive(Clone)]
pub struct AuthStore {
    connection: Arc<Mutex<Connection>>,
    required: bool,
    secure_cookie: bool,
    session_lifetime_ms: u64,
}

#[derive(Clone, Debug)]
pub struct Identity(pub String);

impl AuthStore {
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
        // Databases created before CSRF enforcement remain usable.
        let _ = connection.execute("ALTER TABLE sessions ADD COLUMN csrf_hash TEXT", []);
        let store = Self {
            connection: Arc::new(Mutex::new(connection)),
            required,
            secure_cookie,
            session_lifetime_ms: session_lifetime_hours.saturating_mul(60 * 60 * 1000),
        };
        if required && store.user_count()? == 0 {
            store.add_user("guest", "guest123")?;
        }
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
        let output_json = serde_json::to_string(&serde_json::json!({
            "target": detail.summary.output,
            "result": detail.result,
        }))
        .map_err(|error| format!("serialize tombstone output: {error}"))?;
        self.connection()?
            .execute(
                "INSERT INTO job_tombstones(
                    job_id,definition_id,submitter,actor,submitted_at_ms,finished_at_ms,
                    outcome,output_json,cleared_at_ms
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
                 ON CONFLICT(job_id) DO UPDATE SET
                    actor=excluded.actor,outcome=excluded.outcome,output_json=excluded.output_json,
                    cleared_at_ms=excluded.cleared_at_ms",
                params![
                    detail.summary.id,
                    detail.summary.definition_id,
                    detail.summary.submitter,
                    actor,
                    detail.summary.submitted_at_ms,
                    detail.summary.finished_at_ms,
                    format!("{:?}", detail.summary.state),
                    output_json,
                    now_ms(),
                ],
            )
            .map_err(|error| format!("record job tombstone: {error}"))?;
        Ok(())
    }

    pub fn add_user(&self, username: &str, password: &str) -> Result<(), String> {
        let username = normalize_username(username)?;
        validate_password(password)?;
        let hash = password_hash(password)?;
        let now = now_ms();
        self.connection()?
            .execute(
                "INSERT INTO users(username,password_hash,enabled,created_at_ms,updated_at_ms)
                 VALUES (?1,?2,1,?3,?3)",
                params![username, hash, now],
            )
            .map_err(|error| format!("add user: {error}"))?;
        Ok(())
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

    pub fn users(&self) -> Result<Vec<(String, bool)>, String> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT username,enabled FROM users ORDER BY username")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)))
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
        let parsed = PasswordHash::new(&hash).map_err(|_| "stored password hash is invalid")?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map_err(|_| "invalid username or password".to_owned())?;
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
                "INSERT INTO audit_events(at_ms,actor,action,subject) VALUES (?1,?2,'login',?2)",
                params![now, username],
            )
            .map_err(|error| format!("audit login: {error}"))?;
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        let max_age = self.session_lifetime_ms / 1000;
        let session_cookie = format!(
            "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
        );
        let csrf_cookie =
            format!("{CSRF_COOKIE_NAME}={csrf}; Path=/; SameSite=Lax; Max-Age={max_age}{secure}");
        Ok((
            AuthSession {
                required: self.required,
                authenticated: true,
                username: Some(username),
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
        if !self.required {
            return Ok(AuthSession {
                required: false,
                authenticated: true,
                username: Some("anonymous".into()),
            });
        }
        let Some(token) = session_cookie(headers) else {
            return Ok(AuthSession {
                required: true,
                authenticated: false,
                username: None,
            });
        };
        let username = self
            .connection()?
            .query_row(
                "SELECT s.username FROM sessions s JOIN users u ON u.username=s.username
                 WHERE s.token_hash=?1 AND s.expires_at_ms>?2 AND u.enabled=1",
                params![token_hash(token), now_ms()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| format!("read session: {error}"))?;
        Ok(AuthSession {
            required: true,
            authenticated: username.is_some(),
            username,
        })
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

    fn user_count(&self) -> Result<u64, String> {
        self.connection()?
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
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
