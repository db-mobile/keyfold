//! Decoding of string values that are not text as stored (CONCEPT section
//! 6): gzip is inflated, msgpack is written out as JSON text. The server's
//! bytes are never changed; the result is for reading.

use std::fmt::Write as _;
use std::io::Read;

use rmpv::Value;

use crate::value::{Kind, detect};

/// The most a decoded value may grow to.
pub const MAX_DECODED: usize = 32 << 20;

/// A value after its encodings were undone.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// The encodings undone, outermost first: `gzip`, `msgpack`.
    pub steps: Vec<&'static str>,
    /// What the decoded bytes are.
    pub kind: Kind,
    pub bytes: Vec<u8>,
    /// The output was cut at the limit.
    pub truncated: bool,
}

/// Undo gzip and msgpack, in that order, each at most once. `None` when the
/// bytes are neither, or are damaged from the first byte on.
pub fn decode(input: &[u8], limit: usize) -> Option<Decoded> {
    let mut steps = Vec::new();
    let mut truncated = false;
    let mut bytes = None;
    if input.starts_with(&[0x1f, 0x8b]) {
        let (out, cut) = inflate(input, limit)?;
        steps.push("gzip");
        truncated = cut;
        bytes = Some(out);
    }
    let current = bytes.as_deref().unwrap_or(input);
    if !truncated
        && detect(current, true) == Kind::Msgpack
        && let Some((text, cut)) = msgpack_text(current, limit)
    {
        steps.push("msgpack");
        truncated = cut;
        bytes = Some(text.into_bytes());
    }
    let bytes = bytes?;
    let kind = if steps.last() == Some(&"msgpack") {
        Kind::Json
    } else {
        detect(&bytes, !truncated)
    };
    Some(Decoded {
        steps,
        kind,
        bytes,
        truncated,
    })
}

/// Inflate every member of a gzip stream up to `limit` bytes. Damage after
/// some output keeps that output and counts as cut.
fn inflate(input: &[u8], limit: usize) -> Option<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut reader = flate2::read::MultiGzDecoder::new(input).take(limit as u64 + 1);
    let failed = reader.read_to_end(&mut out).is_err();
    if failed && out.is_empty() {
        return None;
    }
    let cut = failed || out.len() > limit;
    out.truncate(limit);
    Some((out, cut))
}

/// One msgpack value that fills the whole input, as indented JSON text.
fn msgpack_text(input: &[u8], limit: usize) -> Option<(String, bool)> {
    let mut rest = input;
    let value = rmpv::decode::read_value(&mut rest).ok()?;
    if !rest.is_empty() {
        return None;
    }
    let mut out = String::new();
    let complete = write_json(&mut out, &value, 0, limit);
    Some((out, !complete))
}

/// Write `v` as JSON; false when the limit stopped it. Binary data and
/// text that is not UTF-8 become strings with `\xNN` for each byte that is
/// not printable ASCII, map keys that are not strings their JSON text.
fn write_json(out: &mut String, v: &Value, depth: usize, limit: usize) -> bool {
    if out.len() > limit {
        return false;
    }
    match v {
        Value::Nil => out.push_str("null"),
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Integer(i) => {
            let _ = write!(out, "{i}");
        }
        Value::F32(f) => write_float(out, f64::from(*f)),
        Value::F64(f) => write_float(out, *f),
        Value::String(s) => match s.as_str() {
            Some(text) => write_string(out, text),
            None => write_bytes(out, s.as_bytes()),
        },
        Value::Binary(b) => write_bytes(out, b),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return true;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                indent(out, depth + 1);
                if !write_json(out, item, depth + 1, limit) {
                    return false;
                }
            }
            out.push('\n');
            indent(out, depth);
            out.push(']');
        }
        Value::Map(pairs) => {
            if pairs.is_empty() {
                out.push_str("{}");
                return true;
            }
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                indent(out, depth + 1);
                match k {
                    Value::String(s) if s.as_str().is_some() => write_string(out, s.as_str().unwrap_or_default()),
                    other => {
                        let mut key = String::new();
                        write_json(&mut key, other, 0, limit);
                        let compact: String = key.split_whitespace().collect::<Vec<_>>().join(" ");
                        write_string(out, &compact);
                    }
                }
                out.push_str(": ");
                if !write_json(out, val, depth + 1, limit) {
                    return false;
                }
            }
            out.push('\n');
            indent(out, depth);
            out.push('}');
        }
        Value::Ext(tag, data) => {
            let _ = write!(out, "{{\"ext\": {tag}, \"data\": ");
            write_bytes(out, data);
            out.push('}');
        }
    }
    true
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_float(out: &mut String, f: f64) {
    if f.is_finite() {
        let _ = write!(out, "{f}");
    } else {
        let _ = write!(out, "\"{f}\"");
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_bytes(out: &mut String, bytes: &[u8]) {
    out.push('"');
    for &b in bytes {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => out.push(b as char),
            _ => {
                let _ = write!(out, "\\\\x{b:02x}");
            }
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn pack(v: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        rmpv::encode::write_value(&mut out, v).unwrap();
        out
    }

    fn sample() -> Value {
        Value::Map(vec![
            (Value::from("name"), Value::from("a \"b\"\n")),
            (Value::from("n"), Value::from(-3)),
            (
                Value::from("list"),
                Value::Array(vec![Value::from(1.5), Value::Nil, Value::Boolean(true)]),
            ),
            (Value::from("raw"), Value::Binary(vec![0, b'A', 0xff])),
            (Value::from(7), Value::Array(vec![])),
        ])
    }

    #[test]
    fn gzip_is_inflated_and_classified() {
        let d = decode(&gzip(b"{\"a\":[1,2]}"), MAX_DECODED).unwrap();
        assert_eq!(d.steps, ["gzip"]);
        assert_eq!(d.kind, Kind::Json);
        assert_eq!(d.bytes, b"{\"a\":[1,2]}");
        assert!(!d.truncated);
        let d = decode(&gzip(b"plain words"), MAX_DECODED).unwrap();
        assert_eq!(d.kind, Kind::Text);
        let d = decode(&gzip(&[0, 159, 146, 150]), MAX_DECODED).unwrap();
        assert_eq!(d.kind, Kind::Binary);
    }

    #[test]
    fn msgpack_becomes_indented_json() {
        let d = decode(&pack(&sample()), MAX_DECODED).unwrap();
        assert_eq!(d.steps, ["msgpack"]);
        assert_eq!(d.kind, Kind::Json);
        let text = String::from_utf8(d.bytes).unwrap();
        assert_eq!(
            text,
            "{\n  \"name\": \"a \\\"b\\\"\\n\",\n  \"n\": -3,\n  \"list\": [\n    1.5,\n    null,\n    true\n  ],\n  \"raw\": \"\\\\x00A\\\\xff\",\n  \"7\": []\n}"
        );
    }

    #[test]
    fn gzip_around_msgpack_takes_both_steps() {
        let d = decode(&gzip(&pack(&sample())), MAX_DECODED).unwrap();
        assert_eq!(d.steps, ["gzip", "msgpack"]);
        assert!(d.bytes.starts_with(b"{\n  \"name\""));
    }

    #[test]
    fn output_stops_at_the_limit() {
        let d = decode(&gzip(&vec![b'a'; 100_000]), 1000).unwrap();
        assert_eq!(d.bytes.len(), 1000);
        assert!(d.truncated);
        let many = Value::Array((0..10_000).map(Value::from).collect());
        let d = decode(&pack(&many), 1000).unwrap();
        assert!(d.truncated);
        assert!(d.bytes.len() < 1100);
    }

    #[test]
    fn what_is_neither_is_left_alone() {
        assert_eq!(decode(b"hello", MAX_DECODED), None);
        assert_eq!(decode(&[0x1f, 0x8b, 1, 2, 3], MAX_DECODED), None);
        let mut trailing = pack(&sample());
        trailing.extend_from_slice(b"more");
        assert_eq!(decode(&trailing, MAX_DECODED), None);
    }

    #[test]
    fn a_cut_gzip_stream_keeps_what_it_gave() {
        let body: Vec<u8> = (0..200_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let z = gzip(&body);
        let d = decode(&z[..z.len() / 2], MAX_DECODED).unwrap();
        assert!(d.truncated);
        assert!(!d.bytes.is_empty());
    }
}
