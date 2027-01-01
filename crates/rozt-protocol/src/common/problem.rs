use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const REVISION_CONFLICT_PROBLEM_CODE: &str = "revisionConflict";
pub const UNRENDERABLE_PROBLEM_CODE: &str = "unrenderable";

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

    pub fn revision_conflict(message: impl Into<String>, current_revision: u64) -> Self {
        Self {
            code: REVISION_CONFLICT_PROBLEM_CODE.into(),
            message: message.into(),
            details: None,
            current_revision: Some(current_revision),
        }
    }

    pub fn unrenderable(message: impl Into<String>) -> Self {
        Self::new(UNRENDERABLE_PROBLEM_CODE, message)
    }

    pub fn is_revision_conflict(&self) -> bool {
        self.code == REVISION_CONFLICT_PROBLEM_CODE
    }

    pub fn is_unrenderable(&self) -> bool {
        self.code == UNRENDERABLE_PROBLEM_CODE
    }
}

#[cfg(test)]
mod problem_tests {
    use super::*;

    #[test]
    fn revision_conflict_has_a_distinct_code_and_current_revision() {
        let problem = ApiProblem::revision_conflict("stale edit", 17);
        assert!(problem.is_revision_conflict());
        assert_eq!(problem.current_revision, Some(17));
        assert_eq!(problem.code, REVISION_CONFLICT_PROBLEM_CODE);
    }

    #[test]
    fn unrenderable_has_a_distinct_machine_readable_code() {
        let problem = ApiProblem::unrenderable("cannot render this scene");
        assert!(problem.is_unrenderable());
        assert_eq!(problem.code, UNRENDERABLE_PROBLEM_CODE);
        assert_eq!(problem.message, "cannot render this scene");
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
