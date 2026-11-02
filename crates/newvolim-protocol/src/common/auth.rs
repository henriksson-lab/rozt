use crate::render::stream::RenderClientId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Opaque server-issued identity for one browser view session. Clients only echo this value;
/// server-side issuance and registration make independently invented scopes invalid.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ViewSessionId(String);

impl ViewSessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_server_token(token: String) -> Result<Self, &'static str> {
        if token.len() == 36
            && token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            Ok(Self(token))
        } else {
            Err("invalid server view-session token")
        }
    }
}

impl TryFrom<String> for ViewSessionId {
    type Error = &'static str;

    fn try_from(token: String) -> Result<Self, Self::Error> {
        Self::from_server_token(token)
    }
}

impl From<ViewSessionId> for String {
    fn from(id: ViewSessionId) -> Self {
        id.0
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthSession {
    pub required: bool,
    pub authenticated: bool,
    pub username: Option<String>,
    /// The account may view and adjust its display, but not change data or run jobs.
    #[serde(default)]
    pub readonly: bool,
    /// The login page may offer passwordless guest access (`POST /v1/auth/guest`).
    #[serde(default)]
    pub guest_available: bool,
    /// Login is required but the account database has no enabled account, so nobody can sign
    /// in until an administrator adds one with the `users` commands.
    #[serde(default)]
    pub no_accounts: bool,
    pub view_session: ViewSessionId,
    pub render_client: RenderClientId,
}

/// What an operation in the server's access policy does. Every API route is one listed
/// operation; a route missing from the policy is refused.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AccessClass {
    /// No session needed: health and signing in.
    Public,
    /// Viewing data, results and job status.
    Read,
    /// Display state (contrast, visibility, render settings, extra layers); no data changes.
    View,
    /// Changing data: annotations, review, SAM, segmentations, dataset rescans.
    Write,
    /// Submitting and controlling jobs.
    Jobs,
}

impl AccessClass {
    /// Whether an account with this read-only flag may perform the operation.
    pub const fn permits(self, readonly: bool) -> bool {
        match self {
            Self::Public | Self::Read | Self::View => true,
            Self::Write | Self::Jobs => !readonly,
        }
    }
}

/// One entry of `GET /v1/auth/policy`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationPolicy {
    pub name: String,
    pub method: String,
    pub path: String,
    pub access: AccessClass,
    /// Every permitted call is written to the audit log.
    pub audited: bool,
    /// Whether the requesting account may perform it.
    pub allowed: bool,
}
