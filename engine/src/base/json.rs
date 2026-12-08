//! JSON text exactly as JavaScript's `JSON.stringify`/`JSON.parse` make it, plus the lenient field
//! readers that mirror `typeof x === "string"` checks. Every JSON the engine writes or seals goes
//! through [`to_js_json`] (plan 3.2).
//!
//! What is the same as plain `serde_json` and was checked, not assumed: keys stay in insertion order
//! (`preserve_order`), `/` and non-ASCII are written raw, control characters are escaped as `\b \t \n \f
//! \r` or `\u00xx` with lowercase hex, and floats parse correctly rounded (`float_roundtrip`).
//!
//! What differs from plain `serde_json`, and is fixed here:
//! - number formatting: JS `Number#toString`, not Rust's float format ([`to_js_json`]);
//! - `JSON.parse` accepts three things `serde_json` refuses, and every parse here ([`parse_object`],
//!   [`from_object_text`], [`from_json_text`]) repairs them, only when a straight parse failed, the way
//!   JavaScript reads them: an unpaired surrogate escape (`\ud800`) becomes U+FFFD
//!   (a Rust string cannot hold half a character; plan 5.6 D1), a number too large for a double
//!   (`1e400`, JavaScript's `Infinity`) becomes `null` (what `JSON.stringify(Infinity)` writes back),
//!   and a duplicate key keeps its FIRST slot with its LAST value (a derived struct would otherwise
//!   refuse the whole document).
//!
//! One trap for every caller that edits an open object: `serde_json::Map::remove` SWAPS the last key
//! into the removed slot under `preserve_order`. Removing a key must use [`remove_key`] (a shift), or a
//! patched session record silently reorders.

use std::borrow::Cow;
use std::fmt;
use std::io;

use serde::Serialize;
use serde::de::{self, Deserializer, IgnoredAny, Visitor};

/// The open JSON object, used only where a format really is open: a session record's unknown keys and
/// the blob's caller-supplied extra keys (RUST-STYLE section 3).
pub type JsonObject = serde_json::Map<String, serde_json::Value>;

/// Why a value could not be written as JSON.
#[derive(Debug, thiserror::Error)]
pub enum JsonError {
    #[error("json: {0}")]
    Serialize(#[from] serde_json::Error),
    /// Unreachable in practice (`serde_json` writes only UTF-8); kept as a value, never a panic.
    #[error("json: serializer produced invalid UTF-8")]
    NotUtf8,
}

/// [`to_js_json`] into a buffer of `capacity` bytes. For text that carries a secret (the completed
/// config): a buffer that never grows leaves no unwiped copy behind in freed memory.
///
/// # Errors
///
/// As [`to_js_json`].
pub fn to_js_json_sized<T: Serialize + ?Sized>(
    value: &T,
    capacity: usize,
) -> Result<String, JsonError> {
    let mut out = Vec::with_capacity(capacity);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, JsFormatter);
    value.serialize(&mut ser)?;
    String::from_utf8(out).map_err(|_| JsonError::NotUtf8)
}

/// `JSON.stringify(value)`: no whitespace, JS number formatting.
///
/// # Errors
///
/// Only for a value serde cannot represent as JSON (a map with non-string keys).
pub fn to_js_json<T: Serialize + ?Sized>(value: &T) -> Result<String, JsonError> {
    let mut out = Vec::with_capacity(256);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, JsFormatter);
    value.serialize(&mut ser)?;
    String::from_utf8(out).map_err(|_| JsonError::NotUtf8)
}

/// `JSON.stringify(value, null, 2)`: two-space indent, JS number formatting. For files a person also edits
/// (an agent's `hooks.json` or `config.json`, NOM-340).
///
/// # Errors
///
/// As [`to_js_json`].
pub fn to_js_json_pretty<T: Serialize + ?Sized>(value: &T) -> Result<String, JsonError> {
    let mut out = Vec::with_capacity(1024);
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        JsPrettyFormatter(serde_json::ser::PrettyFormatter::with_indent(b"  ")),
    );
    value.serialize(&mut ser)?;
    String::from_utf8(out).map_err(|_| JsonError::NotUtf8)
}

/// Parse a JSON object (`JSON.parse` that must yield an object). Anything else, including an array,
/// reads as "no object", which every TypeScript caller treats as absent.
///
/// Straight `serde_json` first; only a document it refuses is repaired ([`prepare`]'s lexical half) and
/// parsed again, so the cost of `JSON.parse` parity is paid only by the rare document that needs it.
/// Duplicate keys need nothing here: the ordered map already keeps a key's first slot and last value.
pub fn parse_object(text: &str) -> Option<JsonObject> {
    let value = match from_str_deep::<serde_json::Value>(text) {
        Ok(value) => value,
        Err(_) => match repair_lexically(text) {
            Cow::Borrowed(_) => return None, // nothing to repair: genuinely malformed
            Cow::Owned(fixed) => from_str_deep(&fixed).ok()?,
        },
    };
    match value {
        serde_json::Value::Object(mut map) => {
            js_order_object(&mut map);
            Some(map)
        }
        _ => None,
    }
}

/// Is `key` an ARRAY INDEX in ECMAScript's sense (the canonical decimal of an integer 0 ..= 2^32 − 2)?
/// A JavaScript object enumerates such keys FIRST, in ascending numeric order, before every other key
/// (in insertion order), so `JSON.parse` → `JSON.stringify` moves them. `"01"`, `"-1"`, `"1.0"` and
/// `"4294967295"` are ordinary string keys.
pub fn array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    let canonical = matches!(bytes, [b'0']) || matches!(bytes, [b'1'..=b'9', ..]);
    if !canonical || bytes.len() > 10 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse::<u64>()
        .ok()
        .filter(|n| *n <= 4_294_967_294)
        .and_then(|n| u32::try_from(n).ok())
}

/// Give one object JavaScript's property order: array-index keys first, ascending, then the others in
/// the order they had. Nothing moves (and nothing is allocated) when the object has no index-like key,
/// the normal case, or when its index keys already lead in ascending order.
fn js_order_object(map: &mut JsonObject) {
    for value in map.values_mut() {
        js_property_order(value);
    }
    let mut leading = true;
    let mut last: Option<u32> = None;
    let mut ordered = true;
    for key in map.keys() {
        match array_index(key) {
            Some(n) => {
                if !leading || last.is_some_and(|l| l > n) {
                    ordered = false;
                    break;
                }
                last = Some(n);
            }
            None => leading = false,
        }
    }
    if ordered {
        return;
    }
    let mut entries: Vec<(String, serde_json::Value)> = std::mem::take(map).into_iter().collect();
    // Stable: the ordinary keys keep their insertion order.
    entries.sort_by_key(|(key, _)| array_index(key).map_or((1, 0), |n| (0, n)));
    map.extend(entries);
}

/// Give every object inside `value` JavaScript's property order (see [`array_index`]). Objects read by
/// [`parse_object`] already have it; this is for a value parsed another way that will be written back.
pub fn js_property_order(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => js_order_object(map),
        serde_json::Value::Array(items) => items.iter_mut().for_each(js_property_order),
        _ => {}
    }
}

/// Parse JSON text into a typed struct, but only when the text is an OBJECT. serde's derived structs
/// also accept an array (fields by position), so `["x"]` would read as `{question:"x"}`, where
/// TypeScript's `typeof v === "object"` + property access reads it as absent. Every open input (hook
/// stdin, files on disk, sub-documents such as `tool_input`) goes through this or [`from_json_text`].
///
/// `scratch` is where a repaired copy lives if one is needed; the result borrows from `text` or from it.
pub fn from_object_text<'a, T: serde::Deserialize<'a>>(
    text: &'a str,
    scratch: &'a mut Option<String>,
) -> Option<T> {
    if !text
        .trim_start_matches([' ', '\t', '\n', '\r'])
        .starts_with('{')
    {
        return None;
    }
    from_json_text(text, scratch)
}

/// Parse any JSON text into `T` with `JSON.parse` parity, paying for it only on failure: straight
/// `serde_json` first (no copy, fields borrowed from `text`); if that refuses the document, [`prepare`]
/// repairs what `JSON.parse` would have accepted (an unpaired surrogate escape, a number overflowing a
/// double, a duplicate key, which a derived struct rejects) into `scratch`, and it is parsed once more.
/// A document with nothing to repair is simply malformed: `None`, with no second attempt.
pub fn from_json_text<'a, T: serde::Deserialize<'a>>(
    text: &'a str,
    scratch: &'a mut Option<String>,
) -> Option<T> {
    if let Ok(value) = from_str_deep(text) {
        return Some(value);
    }
    let Cow::Owned(fixed) = prepare(text) else {
        return None; // nothing to repair: genuinely malformed
    };
    from_str_deep(scratch.insert(fixed)).ok()
}

/// `serde_json`'s nesting limit while `disable_recursion_limit` is not called: a document nested this deep
/// or deeper is refused whole.
const SERDE_DEPTH: usize = 128;

/// The deepest document the parses here read (NOM-264). `JSON.parse` has no limit and `serde_json` stops at
/// [`SERDE_DEPTH`], so a hook input whose `tool_input` nested deeper read as no input at all: the hold
/// stepped aside and the phone never saw the card. Raised, not removed, because reading, the duplicate-key
/// scan, ordering ([`js_property_order`]), writing and dropping a `Value` all recurse: about 1 KB of stack per
/// level in a release build (measured; ~4 KB in a debug build), so 512 levels stay inside a quarter of the smallest
/// stack anything here parses on (2 MiB: spawned threads and tokio's blocking pool;
/// `a_document_at_the_depth_limit_round_trips_on_a_small_stack`). Deeper still is refused as before.
pub const MAX_DEPTH: usize = 512;

/// `serde_json::from_str`, reading up to [`MAX_DEPTH`] levels. Only a document serde refused AND that
/// nests past serde's own limit is scanned and read again, so a normal document pays nothing.
fn from_str_deep<'a, T: serde::Deserialize<'a>>(text: &'a str) -> serde_json::Result<T> {
    let first = serde_json::from_str(text);
    if first.is_ok() || !(SERDE_DEPTH..=MAX_DEPTH).contains(&nesting_depth(text)) {
        return first;
    }
    let mut de = serde_json::Deserializer::from_str(text);
    de.disable_recursion_limit();
    let value = T::deserialize(&mut de)?;
    de.end()?;
    Ok(value)
}

/// How deep `text`'s arrays and objects nest (brackets inside strings ignored). One pass, no allocation;
/// for a malformed document only an estimate, which is all [`from_str_deep`] needs (serde decides).
fn nesting_depth(text: &str) -> usize {
    let (mut depth, mut deepest) = (0usize, 0usize);
    let (mut in_string, mut escaped) = (false, false);
    for &b in text.as_bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// Make JSON text parse the way `JSON.parse` reads it (see the module notes): unpaired surrogate escapes
/// become `\ufffd`, numbers that overflow a double become `null`, and duplicate keys collapse to the
/// first slot with the last value. Borrowed when nothing needs changing. Private, and called only after
/// a straight parse failed: no caller can parse an open input around it, and a normal document never pays
/// for its two extra passes.
fn prepare(text: &str) -> Cow<'_, str> {
    let lexical = repair_lexically(text);
    // One normalising round trip through the ordered map, whose insert keeps a key's first slot.
    if has_duplicate_keys(&lexical)
        && let Ok(value) = from_str_deep::<serde_json::Value>(&lexical)
        && let Ok(text) = to_js_json(&value)
    {
        return Cow::Owned(text);
    }
    lexical
}

/// The surrogate and overflow repairs: one pass over the bytes, a copy only when something changes.
fn repair_lexically(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let replace =
        |out: &mut Option<String>, copied: &mut usize, from: usize, to: usize, with: &str| {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(text.get(*copied..from).unwrap_or(""));
            buf.push_str(with);
            *copied = to;
        };
    let hex4 = |at: usize| -> Option<u32> {
        let digits = text.get(at..at + 4)?;
        if digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            u32::from_str_radix(digits, 16).ok()
        } else {
            None
        }
    };
    let (mut i, mut in_string) = (0, false);
    while let Some(&b) = bytes.get(i) {
        if in_string {
            match b {
                b'\\' if bytes.get(i + 1) == Some(&b'u') => {
                    let Some(unit) = hex4(i + 2) else {
                        i += 2;
                        continue;
                    };
                    if (0xD800..=0xDBFF).contains(&unit)
                        && bytes.get(i + 6) == Some(&b'\\')
                        && bytes.get(i + 7) == Some(&b'u')
                        && hex4(i + 8).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low))
                    {
                        i += 12; // a proper pair
                    } else if (0xD800..=0xDFFF).contains(&unit) {
                        replace(&mut out, &mut copied, i, i + 6, "\\ufffd");
                        i += 6;
                    } else {
                        i += 6;
                    }
                }
                b'\\' => i += 2,
                b'"' => {
                    in_string = false;
                    i += 1;
                }
                _ => i += 1,
            }
        } else if b == b'"' {
            in_string = true;
            i += 1;
        } else if b == b'-' || b.is_ascii_digit() {
            let len = bytes
                .get(i..)
                .unwrap_or(&[])
                .iter()
                .take_while(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E'))
                .count();
            let token = text.get(i..i + len).unwrap_or("");
            if token.parse::<f64>().is_ok_and(f64::is_infinite) {
                replace(&mut out, &mut copied, i, i + len, "null");
            }
            i += len.max(1);
        } else {
            i += 1;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(text.get(copied..).unwrap_or(""));
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

/// Does any object in the document repeat a key? (A walk that keeps only key names, up to [`MAX_DEPTH`]
/// levels: it recurses like the parse, inside the stack bound proven for it.)
fn has_duplicate_keys(text: &str) -> bool {
    struct Scan(bool);
    impl<'de> de::Deserialize<'de> for Scan {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(ScanVisitor)
        }
    }
    struct ScanVisitor;
    impl<'de> Visitor<'de> for ScanVisitor {
        type Value = Scan;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Scan, E> {
            Ok(Scan(false))
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Scan, E> {
            Ok(Scan(false))
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Scan, E> {
            Ok(Scan(false))
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Scan, E> {
            Ok(Scan(false))
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Scan, E> {
            Ok(Scan(false))
        }
        fn visit_unit<E: de::Error>(self) -> Result<Scan, E> {
            Ok(Scan(false))
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Scan, A::Error> {
            let mut found = false;
            while let Some(Scan(inner)) = seq.next_element()? {
                found |= inner;
            }
            Ok(Scan(found))
        }
        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Scan, A::Error> {
            let mut seen = std::collections::HashSet::new();
            let mut found = false;
            while let Some(LenientStr(key)) = map.next_key()? {
                let Scan(inner) = map.next_value()?;
                found |= inner || !seen.insert(key.unwrap_or_default());
            }
            Ok(Scan(found))
        }
    }
    // Through the same depth rule as every parse here (NOM-282): with plain serde a document nested past 128
    // that repeats a key was never normalised, and the typed read that needed the repair failed.
    from_str_deep::<Scan>(text).is_ok_and(|s| s.0)
}

/// Insert or replace a key the way `{...obj, key: value}` does: an existing key keeps its slot, a new
/// key goes last; a new ARRAY-INDEX key goes into the object's leading index block at its numeric place,
/// as a JavaScript object enumerates it (see [`array_index`]). The value is put in JavaScript property
/// order too.
pub fn set_key(obj: &mut JsonObject, key: &str, mut value: serde_json::Value) {
    js_property_order(&mut value);
    if let Some(slot) = obj.get_mut(key) {
        *slot = value;
    } else if let Some(n) = array_index(key) {
        let at = obj
            .keys()
            .take_while(|k| array_index(k).is_some_and(|m| m < n))
            .count();
        obj.shift_insert(at, key.to_owned(), value);
    } else {
        obj.insert(key.to_owned(), value);
    }
}

/// Remove a key and keep every other key in place (what `{...obj, key: undefined}` serialises to).
pub fn remove_key(obj: &mut JsonObject, key: &str) -> Option<serde_json::Value> {
    obj.shift_remove(key)
}

/// The largest integer a JavaScript number holds exactly (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// `serde_json`'s compact output with JavaScript number formatting.
struct JsFormatter;

impl serde_json::ser::Formatter for JsFormatter {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(js_number_text(value).as_bytes())
    }

    fn write_f32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
        writer.write_all(js_number_text(f64::from(value)).as_bytes())
    }

    // An integer outside the safe range was a double in the TypeScript engine (`JSON.parse` rounds it),
    // so it is written the way that double prints, never more exactly than TypeScript could.
    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        if value <= MAX_SAFE_INTEGER {
            writer.write_all(value.to_string().as_bytes())
        } else {
            writer.write_all(js_number_text(u64_as_f64(value)).as_bytes())
        }
    }

    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        if value.unsigned_abs() <= MAX_SAFE_INTEGER {
            writer.write_all(value.to_string().as_bytes())
        } else {
            let magnitude = js_number_text(u64_as_f64(value.unsigned_abs()));
            let sign = if value < 0 { "-" } else { "" };
            writer.write_all(format!("{sign}{magnitude}").as_bytes())
        }
    }
}

/// serde's pretty layout (which is `JSON.stringify(v, null, 2)`'s: `"key": value`, `[]` and `{}` for empty
/// ones) with [`JsFormatter`]'s numbers.
struct JsPrettyFormatter<'a>(serde_json::ser::PrettyFormatter<'a>);

impl serde_json::ser::Formatter for JsPrettyFormatter<'_> {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        JsFormatter.write_f64(writer, value)
    }
    fn write_f32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
        JsFormatter.write_f32(writer, value)
    }
    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        JsFormatter.write_u64(writer, value)
    }
    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        JsFormatter.write_i64(writer, value)
    }
    fn begin_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_array(writer)
    }
    fn end_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array(writer)
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_array_value(writer, first)
    }
    fn end_array_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array_value(writer)
    }
    fn begin_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object(writer)
    }
    fn end_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object(writer)
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_object_key(writer, first)
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object_value(writer)
    }
    fn end_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_value(writer)
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "deliberate: this reproduces the rounding a JavaScript number (an f64) applies to an integer above 2^53"
)]
fn u64_as_f64(value: u64) -> f64 {
    value as f64
}

/// ECMAScript `Number::toString(x)` (ECMA-262 6.1.6.1.20), as `JSON.stringify` prints a number.
///
/// Rust's `{:e}` gives the shortest round-trip digit COUNT JS uses; the digits themselves are then the
/// correctly rounded ones at that length, because when two shortest candidates exist (the double sits
/// exactly halfway, e.g. `1793166541739.78125` at 17 digits) ECMAScript takes the one closest to the
/// value and, on a tie, the even one, where `{:e}` rounds the tie up. Only the layout differs otherwise
/// (JS writes `1e+21`, `1.5`, `100`, `1e-7`, and `0` for negative zero). Non-finite values print `null`.
pub fn js_number_text(x: f64) -> String {
    if !x.is_finite() {
        return "null".to_owned();
    }
    if x == 0.0 {
        return "0".to_owned();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let shortest = format!("{:e}", x.abs());
    let count = shortest
        .split_once('e')
        .map_or(shortest.as_str(), |(m, _)| m)
        .chars()
        .filter(char::is_ascii_digit)
        .count();
    // Exact-mode formatting rounds the exact binary value half-to-even at `count` digits.
    let sci = format!("{:.*e}", count.saturating_sub(1), x.abs());
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let k = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let n = exponent + 1; // the position of the decimal point relative to the digits
    let body = if k <= n && n <= 21 {
        format!(
            "{digits}{}",
            "0".repeat(usize::try_from(n - k).unwrap_or(0))
        )
    } else if 0 < n && n <= 21 {
        let split = usize::try_from(n).unwrap_or(0);
        let (int, frac) = digits.split_at(split.min(digits.len()));
        format!("{int}.{frac}")
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat(usize::try_from(-n).unwrap_or(0)))
    } else {
        let e = n - 1;
        let exp_sign = if e >= 0 { '+' } else { '-' };
        let (first, rest) = digits.split_at(1.min(digits.len()));
        if rest.is_empty() {
            format!("{first}e{exp_sign}{}", e.unsigned_abs())
        } else {
            format!("{first}.{rest}e{exp_sign}{}", e.unsigned_abs())
        }
    };
    format!("{sign}{body}")
}

/// A field read the way TypeScript reads it with `typeof v === "string" ? v : undefined`: any JSON value
/// is accepted, and only a string is kept. A typed field would instead reject the whole document when
/// one optional field has the wrong type, which TypeScript never does. Borrowed from the input when the
/// string has no escapes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LenientStr<'a>(pub Option<Cow<'a, str>>);

impl LenientStr<'_> {
    /// The string, if the field held one.
    pub fn get(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// The string when it is non-empty (`typeof v === "string" && v.length > 0`), the most common test.
    pub fn non_empty(&self) -> Option<&str> {
        self.get().filter(|s| !s.is_empty())
    }
}

impl<'de: 'a, 'a> de::Deserialize<'de> for LenientStr<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(LenientVisitor::<StrKind>::default())
            .map(LenientStr)
    }
}

/// `typeof v === "number"` (and finite, which every parsed JSON number is): any JSON value accepted.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct LenientNumber(pub Option<f64>);

impl<'de> de::Deserialize<'de> for LenientNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(LenientVisitor::<NumberKind>::default())
            .map(LenientNumber)
    }
}

/// `v === true`: any JSON value accepted, only the literal `true` counts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LenientTrue(pub bool);

impl<'de> de::Deserialize<'de> for LenientTrue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(LenientVisitor::<BoolKind>::default())
            .map(|b| LenientTrue(b == Some(true)))
    }
}

/// `"key" in obj`: whether the key is present at all, whatever its value (`null`, `""` and `0` count).
/// Used with `#[serde(default)]`, so an absent key reads as `Present(false)`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Present(pub bool);

impl<'de> de::Deserialize<'de> for Present {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        IgnoredAny::deserialize(deserializer).map(|_| Present(true))
    }
}

/// `Array.isArray(v) ? v[0] : undefined` read as [`LenientStr`]: the first element of an array when it is a
/// string; any other value (or element type) reads as absent. The rest of the array is skipped unread.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LenientFirstStr<'a>(pub LenientStr<'a>);

impl<'de: 'a, 'a> de::Deserialize<'de> for LenientFirstStr<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct First<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for First<'a> {
            type Value = LenientStr<'a>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first = seq.next_element::<LenientStr<'a>>()?.unwrap_or_default();
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(first)
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientStr::default())
            }
            fn visit_borrowed_str<E: de::Error>(self, _: &'de str) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientStr::default())
            }
        }
        deserializer
            .deserialize_any(First(std::marker::PhantomData))
            .map(LenientFirstStr)
    }
}

/// Which JSON type a [`LenientVisitor`] keeps; every other type is consumed and dropped.
trait Kind<'de> {
    type Out;
    fn from_str_borrowed(_: &'de str) -> Option<Self::Out> {
        None
    }
    fn from_str_owned(_: &str) -> Option<Self::Out> {
        None
    }
    fn from_f64(_: f64) -> Option<Self::Out> {
        None
    }
    fn from_bool(_: bool) -> Option<Self::Out> {
        None
    }
}

#[derive(Debug, Default)]
struct StrKind;
#[derive(Debug, Default)]
struct NumberKind;
#[derive(Debug, Default)]
struct BoolKind;

impl<'de> Kind<'de> for StrKind {
    type Out = Cow<'de, str>;
    fn from_str_borrowed(s: &'de str) -> Option<Self::Out> {
        Some(Cow::Borrowed(s))
    }
    fn from_str_owned(s: &str) -> Option<Self::Out> {
        Some(Cow::Owned(s.to_owned()))
    }
}

impl Kind<'_> for NumberKind {
    type Out = f64;
    fn from_f64(v: f64) -> Option<f64> {
        Some(v)
    }
}

impl Kind<'_> for BoolKind {
    type Out = bool;
    fn from_bool(v: bool) -> Option<bool> {
        Some(v)
    }
}

struct LenientVisitor<K>(std::marker::PhantomData<K>);

impl<K> Default for LenientVisitor<K> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<'de, K: Kind<'de>> Visitor<'de> for LenientVisitor<K> {
    type Value = Option<K::Out>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(K::from_str_borrowed(v))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(K::from_str_owned(v))
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(K::from_bool(v))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(K::from_f64(v))
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a JSON integer read where TypeScript reads a number: JS holds it as an f64 too"
    )]
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(K::from_f64(v as f64))
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a JSON integer read where TypeScript reads a number: JS holds it as an f64 too"
    )]
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(K::from_f64(v as f64))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

/// Test support for the depth limit: a document nested exactly `levels` deep, and the smallest stack any of the
/// engine's JSON work runs on. Every recursive walk over a parsed value (tool input, phone answers, trace
/// values) proves itself with these (`MAX_DEPTH` allows 512 levels where serde stops at 128).
#[cfg(test)]
pub(crate) mod deep {
    /// `levels` brackets deep, objects and arrays alternating: `{"a":[{"a":[…1…]}]}`.
    pub fn text(levels: usize) -> String {
        let open: String = (0..levels)
            .map(|i| if i % 2 == 0 { "{\"a\":" } else { "[" })
            .collect();
        let close: String = (0..levels)
            .rev()
            .map(|i| if i % 2 == 0 { '}' } else { ']' })
            .collect();
        format!("{open}1{close}")
    }

    /// `levels` arrays deep, `[[[…1…]]]`: what JavaScript's `String(v)` walks (an object stops it).
    pub fn arrays(levels: usize) -> String {
        format!("{}1{}", "[".repeat(levels), "]".repeat(levels))
    }

    /// `{"v": <text>}` parsed the way the engine parses (past serde's 128), and its `v`.
    pub fn value(text: &str) -> serde_json::Value {
        let mut doc = super::parse_object(&format!("{{\"v\":{text}}}")).unwrap();
        doc.shift_remove("v").unwrap()
    }

    /// Run `f` on a 2 MiB thread: the default stack of a spawned thread and of tokio's blocking pool. Test
    /// builds are debug builds, whose frames are about four times a release build's.
    pub fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn array_index_is_the_ecmascript_rule() {
        for (key, want) in [
            ("0", Some(0)),
            ("1", Some(1)),
            ("10", Some(10)),
            ("4294967294", Some(4_294_967_294)),
            ("4294967295", None),
            ("01", None),
            ("-1", None),
            ("1.0", None),
            ("", None),
            ("1a", None),
            ("99999999999", None),
        ] {
            assert_eq!(array_index(key), want, "{key}");
        }
        let mut obj = parse_object(r#"{"b":1,"2":2,"0":3}"#).unwrap();
        assert_eq!(to_js_json(&obj).unwrap(), r#"{"0":3,"2":2,"b":1}"#);
        set_key(&mut obj, "1", serde_json::Value::Null);
        set_key(&mut obj, "c", serde_json::Value::Null);
        assert_eq!(
            to_js_json(&obj).unwrap(),
            r#"{"0":3,"1":null,"2":2,"b":1,"c":null}"#
        );
    }

    #[test]
    fn numbers_print_like_javascript() {
        for (x, js) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.5, "1.5"),
            (100.0, "100"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (1e-7, "1e-7"),
            (1e-6, "0.000001"),
            (0.1 + 0.2, "0.30000000000000004"),
            (123_456_789_012_345_680_000.0, "123456789012345680000"),
            (1.234_5e25, "1.2345e+25"),
            (-2.5e-8, "-2.5e-8"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (f64::NAN, "null"),
        ] {
            assert_eq!(js_number_text(x), js, "{x:e}");
        }
        // Exactly halfway between two 17-digit decimals: ECMAScript picks the even last digit.
        for (x, js) in [
            (1_793_166_541_739.0 + 0.781_25, "1793166541739.7812"),
            (0.5, "0.5"),
            (2.5e-7, "2.5e-7"),
        ] {
            assert_eq!(js_number_text(x), js);
        }
    }

    /// spec/vectors/m2-json.json: `JSON.stringify(JSON.parse(text))` for every number and string trap.
    #[test]
    fn json_vectors() {
        for r in crate::crypto::vectors::rows("m2-json.json") {
            let text = r["input"]["text"].as_str().unwrap();
            let mut scratch = None;
            let value: serde_json::Value = from_json_text(text, &mut scratch).unwrap();
            assert_eq!(
                to_js_json(&value).unwrap(),
                r["expected"]["text"].as_str().unwrap(),
                "{text}"
            );
        }
    }

    #[test]
    fn unsafe_integers_round_like_a_double() {
        let v: serde_json::Value =
            serde_json::from_str("[12345678901234567890,-9007199254740993,9007199254740991]")
                .unwrap_or_default();
        assert_eq!(
            to_js_json(&v).unwrap_or_default(),
            "[12345678901234567000,-9007199254740992,9007199254740991]"
        );
    }

    /// `{"a":{"a":…1…}}`, `levels` objects deep.
    fn nested(levels: usize) -> String {
        format!("{}1{}", "{\"a\":".repeat(levels), "}".repeat(levels))
    }

    #[test]
    fn a_tool_input_nested_past_serdes_limit_is_still_read() {
        #[derive(serde::Deserialize)]
        struct Hook<'a> {
            #[serde(borrow)]
            session_id: &'a str,
            #[serde(borrow)]
            tool_input: &'a serde_json::value::RawValue,
        }
        // A hook input two levels above its tool_input, which nests 300 deep (serde alone stops at 128).
        let deep = format!(
            r#"{{"session_id":"s1","tool_input":{{"deep":{}}}}}"#,
            nested(300)
        );
        assert!(parse_object(&deep).is_some(), "parse_object");
        let mut scratch = None;
        let hook: Hook<'_> = from_object_text(&deep, &mut scratch).expect("from_object_text");
        assert_eq!(hook.session_id, "s1");
        assert!(
            parse_object(hook.tool_input.get()).is_some(),
            "the tool input itself"
        );
        // A repaired document (a lone surrogate) is read past the limit too.
        let repaired = format!(r#"{{"t":"\ud800","d":{}}}"#, nested(300));
        assert!(parse_object(&repaired).is_some(), "repaired");
        // Brackets inside strings are not nesting.
        assert_eq!(nesting_depth(r#"{"a":"[[{{\"]]"}"#), 1);
    }

    #[test]
    fn a_document_at_the_depth_limit_round_trips_on_a_small_stack() {
        // 2 MiB: the default stack of a spawned thread and of tokio's blocking pool, the smallest any parse
        // runs on. A debug build, whose frames are about four times a release build's.
        let at_limit = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                #[derive(serde::Deserialize)]
                struct Probe<'a> {
                    #[serde(borrow, default)]
                    id: LenientStr<'a>,
                }
                let text = nested(MAX_DEPTH);
                let mut value = serde_json::Value::Object(parse_object(&text).unwrap());
                js_property_order(&mut value);
                assert_eq!(to_js_json(&value).unwrap(), text);
                drop(value);
                // NOM-282: a typed read of a document that deep which repeats a key goes through the duplicate
                // scan and its normalising round trip; both must read past serde's 128 too, on this stack.
                let doubled = format!(
                    r#"{{"id":"first","id":"last","v":{}}}"#,
                    nested(MAX_DEPTH - 1)
                );
                let mut scratch = None;
                let probe: Probe<'_> =
                    from_object_text(&doubled, &mut scratch).expect("typed read");
                assert_eq!(probe.id.get(), Some("last"));
                parse_object(&nested(MAX_DEPTH + 1))
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(at_limit.is_none(), "past the limit is refused, as before");
    }

    #[test]
    fn prepare_reads_documents_the_way_json_parse_does() {
        #[derive(serde::Deserialize)]
        struct Probe<'a> {
            #[serde(borrow, default)]
            id: LenientStr<'a>,
        }
        // Unpaired surrogate escapes become U+FFFD; a proper pair, an escaped backslash and plain text stay.
        let text = r#"{"a":"x\ud800y","b":"\udc00","c":"\ud83d\ude80","d":"\ude80\ud83d","e":"\\ud800","f":"\uD800"}"#;
        let got: serde_json::Value = serde_json::from_str(&prepare(text)).unwrap();
        assert_eq!(got["a"], "x\u{FFFD}y");
        assert_eq!(got["b"], "\u{FFFD}");
        assert_eq!(got["c"], "🚀");
        assert_eq!(got["d"], "\u{FFFD}\u{FFFD}");
        assert_eq!(got["e"], "\\ud800", "an escaped backslash is not an escape");
        assert_eq!(got["f"], "\u{FFFD}");
        // A number overflowing a double is JavaScript's Infinity, which JSON.stringify writes as null;
        // the same text inside a string is untouched.
        let obj =
            parse_object(r#"{"big":1e400,"neg":-1e999,"s":"1e400","ok":1e308,"arr":[2e400]}"#)
                .unwrap();
        assert_eq!(
            to_js_json(&obj).unwrap(),
            r#"{"big":null,"neg":null,"s":"1e400","ok":1e+308,"arr":[null]}"#
        );
        // A duplicate key keeps its first slot with its last value, at any depth, also for typed parses.
        assert_eq!(
            prepare(r#"{"a":1,"b":{"k":1,"k":2},"a":3}"#),
            r#"{"a":3,"b":{"k":2}}"#
        );
        let mut scratch = None;
        let doubled: Probe<'_> =
            from_object_text(r#"{"id":"first","id":"last"}"#, &mut scratch).unwrap();
        assert_eq!(doubled.id.get(), Some("last"));
        // A typed parse sees the same repairs, nested documents included.
        let mut scratch = None;
        let surrogate: Probe<'_> = from_object_text(r#"{"id":"x\udc00"}"#, &mut scratch).unwrap();
        assert_eq!(surrogate.id.get(), Some("x\u{FFFD}"));
        let mut scratch = None;
        assert!(
            from_object_text::<Probe<'_>>(r#"{"id":"x"#, &mut scratch).is_none(),
            "malformed stays refused"
        );
        assert!(
            scratch.is_none(),
            "nothing to repair: no copy, no second parse"
        );
        let mut scratch = None;
        assert!(
            from_object_text::<Probe<'_>>(r#"["x"]"#, &mut scratch).is_none(),
            "an array is not an object"
        );
        // Clean documents are borrowed, not copied.
        assert!(matches!(
            prepare(r#"{"a":"\u00e9 ok","n":-1.5e3}"#),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn remove_key_keeps_order_where_map_remove_would_not() {
        let mut obj = parse_object(r#"{"a":1,"b":2,"c":3,"d":4}"#).unwrap_or_default();
        remove_key(&mut obj, "b");
        set_key(&mut obj, "a", serde_json::Value::from(9));
        set_key(&mut obj, "e", serde_json::Value::from(5));
        assert_eq!(
            to_js_json(&obj).unwrap_or_default(),
            r#"{"a":9,"c":3,"d":4,"e":5}"#
        );
    }

    #[test]
    fn lenient_fields_keep_only_their_type() {
        #[derive(serde::Deserialize)]
        struct Probe<'a> {
            #[serde(default, borrow)]
            s: LenientStr<'a>,
            #[serde(default)]
            n: LenientNumber,
            #[serde(default)]
            t: LenientTrue,
        }
        let p: Probe<'_> =
            serde_json::from_str(r#"{"s":{"x":[1]},"n":"3","t":1}"#).unwrap_or(Probe {
                s: LenientStr(Some(Cow::Borrowed("unparsed"))),
                n: LenientNumber(None),
                t: LenientTrue(true),
            });
        assert_eq!((p.s.get(), p.n.0, p.t.0), (None, None, false));
        let p: Probe<'_> =
            serde_json::from_str(r#"{"s":"plain","n":7,"t":true}"#).unwrap_or(Probe {
                s: LenientStr(None),
                n: LenientNumber(None),
                t: LenientTrue(false),
            });
        assert!(matches!(p.s.0, Some(Cow::Borrowed("plain"))));
        assert_eq!((p.n.0, p.t.0), (Some(7.0), true));
    }
}

#[cfg(test)]
mod cost {
    //! Run by hand: `cargo test --release --lib json::cost -- --ignored --nocapture`.
    use std::time::Instant;

    pub(crate) fn write_event(content_len: usize) -> String {
        let content: String = "fn main() { let x = \"line\"; }\n"
            .chars()
            .cycle()
            .take(content_len)
            .collect();
        serde_json::json!({
            "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Write", "cwd": "/Users/x/proj",
            "transcript_path": "/t.jsonl", "tool_input": { "file_path": "/Users/x/proj/big.rs", "content": content }
        })
        .to_string()
    }

    #[expect(
        clippy::print_stderr,
        reason = "a hand-run measurement prints its numbers"
    )]
    fn time(label: &str, runs: u32, mut f: impl FnMut()) {
        f();
        let start = Instant::now();
        for _ in 0..runs {
            f();
        }
        eprintln!(
            "{label}: {:.3} ms",
            start.elapsed().as_secs_f64() * 1000.0 / f64::from(runs)
        );
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn hook_parse_cost() {
        let needs_repair = write_event(1_600_000).replacen("\"s1\"", "\"s\\udc00\"", 1);
        for (name, text) in [
            ("small", write_event(200)),
            ("1.6 MB", write_event(1_600_000)),
            ("1.6 MB with a lone surrogate (repair path)", needs_repair),
        ] {
            time(&format!("{name}: plain serde_json typed parse"), 20, || {
                let _ = serde_json::from_str::<crate::hook::HookInput<'_>>(&text);
            });
            time(&format!("{name}: engine hook parse"), 20, || {
                let text = crate::hook::read_stdin_event(text.as_bytes()).unwrap_or_default();
                let mut scratch = None;
                let input = crate::hook::HookInput::parse(&text, &mut scratch);
                assert!(input.is_some_and(|i| i.session_id.get().is_some()));
            });
        }
    }
}
