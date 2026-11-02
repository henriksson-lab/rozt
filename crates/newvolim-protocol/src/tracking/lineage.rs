//! Typed user-defined lineage properties.

use serde::{Deserialize, Serialize};

use crate::{FinitePropertyNumber, PropertyKey, PropertyValue};

/// Explicit compatibility projection for lineage keys written before namespaced properties.
/// The stored spelling is retained verbatim; canonical code sees either the supplied namespaced
/// key, `user:<legacy-key>` for an already-safe simple name, or a reversible hex legacy key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LegacyLineagePropertyKey {
    stored: String,
    canonical: PropertyKey,
}

impl LegacyLineagePropertyKey {
    pub fn read(value: impl Into<String>) -> Result<Self, &'static str> {
        let stored = value.into();
        let trimmed = stored.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err("property key must contain 1–128 bytes");
        }
        let canonical = PropertyKey::new(trimmed.to_owned()).or_else(|_| {
            PropertyKey::new(format!("user:{trimmed}")).or_else(|_| {
                // Canonical keys are intentionally shorter/more restrictive than the old bag.
                // Keep the original spelling for persistence and use a deterministic 128-bit
                // compatibility identity internally, including for a 128-byte legacy key.
                let hash = |offset: u64| {
                    trimmed.as_bytes().iter().fold(offset, |hash, byte| {
                        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
                    })
                };
                PropertyKey::new(format!(
                    "legacy:{:016x}{:016x}",
                    hash(0xcbf29ce484222325),
                    hash(0x84222325cbf29ce4)
                ))
            })
        })?;
        Ok(Self {
            stored: trimmed.to_owned(),
            canonical,
        })
    }

    pub fn stored(&self) -> &str {
        &self.stored
    }

    pub fn canonical(&self) -> &PropertyKey {
        &self.canonical
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyValue {
    Boolean(bool),
    Category(String),
    Number(f64),
    Text(String),
}

impl TryFrom<&LineagePropertyValue> for PropertyValue {
    type Error = &'static str;

    fn try_from(value: &LineagePropertyValue) -> Result<Self, Self::Error> {
        Ok(match value {
            LineagePropertyValue::Boolean(value) => Self::Boolean(*value),
            LineagePropertyValue::Category(value) => Self::Category(value.clone()),
            LineagePropertyValue::Number(value) => Self::Number(FinitePropertyNumber::new(*value)?),
            LineagePropertyValue::Text(value) => Self::Text(value.clone()),
        })
    }
}

impl TryFrom<PropertyValue> for LineagePropertyValue {
    type Error = &'static str;

    fn try_from(value: PropertyValue) -> Result<Self, Self::Error> {
        match value {
            PropertyValue::Boolean(value) => Ok(Self::Boolean(value)),
            PropertyValue::Category(value) => Ok(Self::Category(value)),
            PropertyValue::Number(value) => Ok(Self::Number(value.get())),
            PropertyValue::Text(value) => Ok(Self::Text(value)),
            PropertyValue::Integer(_) => Err("legacy lineage properties do not support integers"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_lineage_wire_shape_is_unchanged() {
        let cases = [
            (
                LineagePropertyValue::Boolean(true),
                r#"{"kind":"boolean","value":true}"#,
            ),
            (
                LineagePropertyValue::Category("mixed".into()),
                r#"{"kind":"category","value":"mixed"}"#,
            ),
            (
                LineagePropertyValue::Number(1.5),
                r#"{"kind":"number","value":1.5}"#,
            ),
            (
                LineagePropertyValue::Text("note".into()),
                r#"{"kind":"text","value":"note"}"#,
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(serde_json::to_string(&value).unwrap(), expected);
            let canonical = PropertyValue::try_from(&value).unwrap();
            assert_eq!(LineagePropertyValue::try_from(canonical).unwrap(), value);
        }
    }

    #[test]
    fn canonical_conversion_rejects_legacy_nonfinite_number() {
        assert!(PropertyValue::try_from(&LineagePropertyValue::Number(f64::NAN)).is_err());
    }

    #[test]
    fn legacy_keys_project_without_changing_the_stored_spelling() {
        let simple = LegacyLineagePropertyKey::read("phenotype").unwrap();
        assert_eq!(simple.stored(), "phenotype");
        assert_eq!(simple.canonical().as_str(), "user:phenotype");
        let unusual = LegacyLineagePropertyKey::read("Old Display Name").unwrap();
        assert_eq!(unusual.stored(), "Old Display Name");
        assert!(unusual.canonical().as_str().starts_with("legacy:"));
    }
}
