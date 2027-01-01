//! Canonical JSON for catalog keys, byte-compatible with `asm-cache::canonical_json` (and the Python
//! `artifact_cache.canonical_json`):
//! - object keys sorted by code point, no whitespace;
//! - strings escaped like Python `json.dumps(s, ensure_ascii=False)`;
//! - integers as integers; floats as `{:.16e}` with a normalised exponent (`1.5000000000000000e0`); NaN and
//!   infinities rejected.

use serde_json::{Number, Value};
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum CanonError {
    NonFinite(f64),
    UnsupportedNumber(String),
}

impl fmt::Display for CanonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CanonError::NonFinite(x) => write!(f, "non-finite float in catalog key: {x}"),
            CanonError::UnsupportedNumber(s) => {
                write!(f, "unsupported JSON number in catalog key: {s}")
            }
        }
    }
}

impl std::error::Error for CanonError {}

pub fn fmt_float(x: f64) -> Result<String, CanonError> {
    if !x.is_finite() {
        return Err(CanonError::NonFinite(x));
    }
    let s = format!("{:.16e}", x);
    let (mantissa, exponent) = s
        .split_once('e')
        .ok_or_else(|| CanonError::UnsupportedNumber(s.clone()))?;
    let e: i64 = exponent
        .parse()
        .map_err(|_| CanonError::UnsupportedNumber(s.clone()))?;
    Ok(format!("{mantissa}e{e}"))
}

pub fn canonical_json(value: &Value) -> Result<String, CanonError> {
    let mut out = String::new();
    write_value(value, &mut out)?;
    Ok(out)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn write_value(value: &Value, out: &mut String) -> Result<(), CanonError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(n, out)?,
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|x, y| x.0.cmp(y.0));
            out.push('{');
            for (i, &(k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_value(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_number(n: &Number, out: &mut String) -> Result<(), CanonError> {
    if n.is_f64() {
        match n.as_f64() {
            Some(x) => out.push_str(&fmt_float(x)?),
            None => return Err(CanonError::UnsupportedNumber(n.to_string())),
        }
    } else if let Some(u) = n.as_u64() {
        out.push_str(&u.to_string());
    } else if let Some(i) = n.as_i64() {
        out.push_str(&i.to_string());
    } else {
        return Err(CanonError::UnsupportedNumber(n.to_string()));
    }
    Ok(())
}

fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Golden values copied from asm-cache's canonical.rs tests.
    #[test]
    fn spec_example() {
        let v = json!({"b": 1, "a": [1.5, 1e-07, true, null, "x"]});
        assert_eq!(
            canonical_json(&v).unwrap(),
            r#"{"a":[1.5000000000000000e0,9.9999999999999995e-8,true,null,"x"],"b":1}"#
        );
    }

    #[test]
    fn floats() {
        assert_eq!(fmt_float(1.5).unwrap(), "1.5000000000000000e0");
        assert_eq!(fmt_float(1e-7).unwrap(), "9.9999999999999995e-8");
        assert_eq!(fmt_float(-0.0).unwrap(), "-0.0000000000000000e0");
        assert_eq!(fmt_float(0.1).unwrap(), "1.0000000000000001e-1");
        assert_eq!(fmt_float(1e300).unwrap(), "1.0000000000000001e300");
        assert_eq!(fmt_float(5e-324).unwrap(), "4.9406564584124654e-324");
        assert!(fmt_float(f64::NAN).is_err());
    }

    #[test]
    fn ints_and_strings() {
        assert_eq!(canonical_json(&json!(3)).unwrap(), "3");
        assert_eq!(canonical_json(&json!(3.0)).unwrap(), "3.0000000000000000e0");
        assert_eq!(
            canonical_json(&json!(i64::MIN)).unwrap(),
            "-9223372036854775808"
        );
        let v = json!({"\u{08}\u{0c}\r\u{1f}": null});
        assert_eq!(canonical_json(&v).unwrap(), r#"{"\b\f\r\u001f":null}"#);
        let v = json!({"z": 2, "\u{e9}": 1, "Z": 3, "": 0});
        assert_eq!(
            canonical_json(&v).unwrap(),
            "{\"\":0,\"Z\":3,\"z\":2,\"\u{e9}\":1}"
        );
    }
}
