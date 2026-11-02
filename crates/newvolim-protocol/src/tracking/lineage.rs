//! Typed user-defined lineage properties.

use serde::{Deserialize, Serialize};

use crate::{FinitePropertyNumber, PropertyValue};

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
}
