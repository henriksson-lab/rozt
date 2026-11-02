use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoParameters {}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiProblem {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<u64>,
}

impl ApiProblem {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
            current_revision: None,
        }
    }
}

/// Explicit versioned scalar codec for typed values carried by legacy GET query strings.
/// Body-based endpoints serialize `T` directly; this adapter prevents consumers from treating
/// nested JSON as an unvalidated string contract.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryValueV1<T>(pub T);

impl<T: Serialize> QueryValueV1<T> {
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.0).map(|json| format!("json-v1:{json}"))
    }
}

impl<T: Serialize> Serialize for QueryValueV1<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.encode()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for QueryValueV1<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        let json = encoded
            .strip_prefix("json-v1:")
            .ok_or_else(|| serde::de::Error::custom("expected json-v1 query value"))?;
        serde_json::from_str(json)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}
