//! Zero-dependency RFC 8259 recursive-descent JSON parser and serializer.

use std::fmt::Write as _;

use crate::error::{Error, Result};

const MAX_NESTING_DEPTH: usize = 128;

/// 256-byte lookup table marking bytes that terminate the unescaped string fast-path:
/// control chars (< 0x20), double-quote (0x22), and backslash (0x5C).
const STRING_STOP: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 0x20 {
        t[i] = 1;
        i += 1;
    }
    t[b'"' as usize] = 1;
    t[b'\\' as usize] = 1;
    t
};

#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub fn parse(input: &str) -> Result<Self> {
        let mut parser = Parser::new(input);
        let val = parser.parse_value(0)?;
        parser.skip_ws();
        if parser.pos < parser.bytes.len() {
            return Err(Error::Decode(format!(
                "JSON trailing characters at byte {}",
                parser.pos
            )));
        }
        Ok(val)
    }

    pub fn object(entries: Vec<(&str, JsonValue)>) -> Self {
        let mut pairs = Vec::with_capacity(entries.len());
        for (k, v) in entries {
            pairs.push((k.to_string(), v));
        }
        JsonValue::Object(pairs)
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(pairs) => {
                // Return last occurrence if duplicate keys exist (RFC 8259 convention)
                pairs.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
            }
            _ => None,
        }
    }

    pub fn path(&self, keys: &[&str]) -> Option<&JsonValue> {
        let mut cur = self;
        for k in keys {
            cur = cur.get(k)?;
        }
        Some(cur)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Number(n) => Some(*n),
            JsonValue::String(s) => s.parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            JsonValue::Number(n) if n.is_finite() => {
                if *n >= -9223372036854775808.0 && *n < 9223372036854775808.0 {
                    Some(*n as i64)
                } else {
                    None
                }
            }
            JsonValue::String(s) => s.parse::<i64>().ok(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            JsonValue::Number(n) if n.is_finite() && *n >= 0.0 => {
                if *n < 18446744073709551616.0 {
                    Some(*n as u64)
                } else {
                    None
                }
            }
            JsonValue::String(s) => s.parse::<u64>().ok(),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            JsonValue::Object(pairs) => Some(pairs.as_slice()),
            _ => None,
        }
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(64);
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            JsonValue::Null => out.push_str("null"),
            JsonValue::Bool(true) => out.push_str("true"),
            JsonValue::Bool(false) => out.push_str("false"),
            JsonValue::Number(n) => {
                if !n.is_finite() {
                    out.push_str("null");
                } else if n.fract() == 0.0
                    && *n >= (i64::MIN as f64)
                    && *n <= (i64::MAX as f64)
                    && (*n as i64) as f64 == *n
                {
                    let _ = write!(out, "{}", *n as i64);
                } else {
                    let _ = write!(out, "{}", n);
                }
            }
            JsonValue::String(s) => {
                out.push('"');
                write_escaped_into(s, out);
                out.push('"');
            }
            JsonValue::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            JsonValue::Object(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    write_escaped_into(k, out);
                    out.push('"');
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

/// Escapes a string for embedding inside JSON double quotes (does not include outer quotes).
pub fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write_escaped_into(s, &mut out);
    out
}

/// Appends JSON-escaped `s` into `out` using a fast byte-slice scan (bulk-copies unescaped runs).
#[inline]
pub fn write_escaped_into(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b < 0x20 || b == b'"' || b == b'\\' {
            if i > start {
                out.push_str(&s[start..i]);
            }
            match b {
                b'"' => out.push_str("\\\""),
                b'\\' => out.push_str("\\\\"),
                0x08 => out.push_str("\\b"),
                0x0C => out.push_str("\\f"),
                b'\n' => out.push_str("\\n"),
                b'\r' => out.push_str("\\r"),
                b'\t' => out.push_str("\\t"),
                c => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
            }
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < len {
        out.push_str(&s[start..len]);
    }
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    #[inline]
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    #[inline(always)]
    fn skip_ws(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut i = self.pos;
        while i < len && bytes[i] <= b' ' {
            match bytes[i] {
                b' ' | b'\t' | b'\r' | b'\n' => i += 1,
                _ => break,
            }
        }
        self.pos = i;
    }

    #[inline(always)]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue> {
        if depth > MAX_NESTING_DEPTH {
            return Err(Error::Decode("JSON nesting depth exceeded".into()));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.parse_literal(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.parse_literal(b"null", JsonValue::Null),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(_) => Err(Error::Decode(format!(
                "JSON unexpected byte at {}",
                self.pos
            ))),
            None => Err(Error::Decode("JSON unexpected EOF".into())),
        }
    }

    #[inline]
    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(Error::Decode(format!(
                "JSON invalid literal at {}",
                self.pos
            )))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue> {
        let bytes = self.bytes;
        let len = bytes.len();
        let start = self.pos;
        let mut i = start;
        let mut neg = false;

        if i < len && bytes[i] == b'-' {
            neg = true;
            i += 1;
        }

        let mut int_val: u64 = 0;
        let mut digits: usize;
        if i < len {
            match bytes[i] {
                b'0' => {
                    i += 1;
                    digits = 1;
                }
                b @ b'1'..=b'9' => {
                    int_val = (b - b'0') as u64;
                    digits = 1;
                    i += 1;
                    while i < len {
                        let d = bytes[i];
                        if d.is_ascii_digit() {
                            if digits < 15 {
                                int_val = int_val * 10 + (d - b'0') as u64;
                            }
                            digits += 1;
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                _ => {
                    return Err(Error::Decode(format!(
                        "JSON invalid number at {}",
                        start
                    )));
                }
            }
        } else {
            return Err(Error::Decode(format!(
                "JSON invalid number at {}",
                start
            )));
        }

        let mut is_float = false;
        if i < len && bytes[i] == b'.' {
            is_float = true;
            i += 1;
            if i >= len || !bytes[i].is_ascii_digit() {
                return Err(Error::Decode(format!(
                    "JSON invalid fraction at {}",
                    i
                )));
            }
            i += 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
            is_float = true;
            i += 1;
            if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            if i >= len || !bytes[i].is_ascii_digit() {
                return Err(Error::Decode(format!(
                    "JSON invalid exponent at {}",
                    i
                )));
            }
            i += 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }

        self.pos = i;

        // Fast path: exact integer within f64's 53-bit significand (<= 15 decimal digits)
        if !is_float && digits <= 15 {
            let num = if neg {
                -(int_val as f64)
            } else {
                int_val as f64
            };
            return Ok(JsonValue::Number(num));
        }

        let num = self.src[start..i]
            .parse::<f64>()
            .map_err(|_| Error::Decode(format!("JSON invalid number at {}", start)))?;
        if !num.is_finite() {
            return Err(Error::Decode(format!(
                "JSON non-finite number at {}",
                start
            )));
        }
        Ok(JsonValue::Number(num))
    }

    #[inline]
    fn parse_string(&mut self) -> Result<String> {
        let bytes = self.bytes;
        let len = bytes.len();
        if self.pos >= len || bytes[self.pos] != b'"' {
            return Err(Error::Decode(format!(
                "JSON expected '\"' at {}",
                self.pos
            )));
        }
        let start = self.pos + 1;
        let mut i = start;

        // Fast path: scan raw bytes for closing quote, backslash, or unescaped control char.
        // Because `self.src` is already valid UTF-8, multi-byte UTF-8 bytes are all >= 0x80
        // and never collide with `"` (0x22), `\` (0x5C), or control chars (< 0x20).
        while i < len && STRING_STOP[bytes[i] as usize] == 0 {
            i += 1;
        }
        if i < len && bytes[i] == b'"' {
            self.pos = i + 1;
            return Ok(self.src[start..i].to_owned());
        }

        if i >= len {
            return Err(Error::Decode("JSON unterminated string".into()));
        }
        if bytes[i] < 0x20 {
            return Err(Error::Decode(format!(
                "JSON unescaped control char at {}",
                i
            )));
        }

        // Slow path: string contains at least one backslash escape.
        self.pos = i;
        self.parse_string_escaped(start, i)
    }

    #[cold]
    fn parse_string_escaped(&mut self, start: usize, first_escape: usize) -> Result<String> {
        let mut out = String::with_capacity((first_escape - start) + 16);
        if first_escape > start {
            out.push_str(&self.src[start..first_escape]);
        }

        let bytes = self.bytes;
        let len = bytes.len();

        while self.pos < len {
            let b = bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *bytes
                    .get(self.pos)
                    .ok_or_else(|| Error::Decode("JSON EOF in escape".into()))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate — expect low surrogate \uDC00..\uDFFF
                            if bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10)
                                            | (low as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    } else {
                                        out.push('\u{FFFD}');
                                    }
                                } else {
                                    self.pos = saved;
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push('\u{FFFD}');
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        } else {
                            out.push('\u{FFFD}');
                        }
                    }
                    _ => {
                        return Err(Error::Decode(format!(
                            "JSON invalid escape 0x{:02x} at {}",
                            esc, self.pos
                        )));
                    }
                }
            } else if b < 0x20 {
                return Err(Error::Decode(format!(
                    "JSON unescaped control char at {}",
                    self.pos
                )));
            } else {
                // Bulk-copy literal run up to the next quote, backslash, or control char
                let run_start = self.pos;
                let mut i = run_start + 1;
                while i < len {
                    let nb = bytes[i];
                    if nb == b'"' || nb == b'\\' || nb < 0x20 {
                        break;
                    }
                    i += 1;
                }
                out.push_str(&self.src[run_start..i]);
                self.pos = i;
            }
        }
        Err(Error::Decode("JSON unterminated string".into()))
    }

    fn parse_hex4(&mut self) -> Result<u16> {
        if self.pos + 4 > self.bytes.len() {
            return Err(Error::Decode("JSON short \\uXXXX escape".into()));
        }
        let slice = &self.bytes[self.pos..self.pos + 4];
        let mut val = 0u16;
        for &b in slice {
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => {
                    return Err(Error::Decode(format!(
                        "JSON bad \\uXXXX hex byte 0x{:02x} at {}",
                        b, self.pos
                    )));
                }
            };
            val = (val << 4) | digit;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue> {
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(Vec::new()));
        }
        let first = self.parse_value(depth)?;
        self.skip_ws();
        match self.peek() {
            Some(b']') => {
                self.pos += 1;
                let mut items = Vec::with_capacity(1);
                items.push(first);
                return Ok(JsonValue::Array(items));
            }
            Some(b',') => self.pos += 1,
            _ => {
                return Err(Error::Decode(format!(
                    "JSON expected ',' or ']' at {}",
                    self.pos
                )));
            }
        }
        let mut buf: [Option<JsonValue>; 8] = [None, None, None, None, None, None, None, None];
        buf[0] = Some(first);
        let mut count = 1usize;
        let mut spilled: Option<Vec<JsonValue>> = None;
        loop {
            let item = self.parse_value(depth)?;
            if let Some(ref mut vec) = spilled {
                vec.push(item);
            } else if count < 8 {
                buf[count] = Some(item);
                count += 1;
            } else {
                let mut vec = Vec::with_capacity(16);
                for slot in &mut buf {
                    if let Some(v) = slot.take() {
                        vec.push(v);
                    }
                }
                vec.push(item);
                spilled = Some(vec);
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    let items = match spilled {
                        Some(vec) => vec,
                        None => {
                            let mut vec = Vec::with_capacity(count);
                            for slot in &mut buf[..count] {
                                if let Some(v) = slot.take() {
                                    vec.push(v);
                                }
                            }
                            vec
                        }
                    };
                    return Ok(JsonValue::Array(items));
                }
                _ => {
                    return Err(Error::Decode(format!(
                        "JSON expected ',' or ']' at {}",
                        self.pos
                    )));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue> {
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(Vec::new()));
        }
        let first_key = self.parse_string()?;
        self.skip_ws();
        if self.peek() != Some(b':') {
            return Err(Error::Decode(format!(
                "JSON expected ':' at {}",
                self.pos
            )));
        }
        self.pos += 1;
        let first_val = self.parse_value(depth)?;
        self.skip_ws();
        match self.peek() {
            Some(b'}') => {
                self.pos += 1;
                let mut pairs = Vec::with_capacity(1);
                pairs.push((first_key, first_val));
                return Ok(JsonValue::Object(pairs));
            }
            Some(b',') => self.pos += 1,
            _ => {
                return Err(Error::Decode(format!(
                    "JSON expected ',' or '}}' at {}",
                    self.pos
                )));
            }
        }
        let mut buf: [Option<(String, JsonValue)>; 8] =
            [None, None, None, None, None, None, None, None];
        buf[0] = Some((first_key, first_val));
        let mut count = 1usize;
        let mut spilled: Option<Vec<(String, JsonValue)>> = None;
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(Error::Decode(format!(
                    "JSON expected ':' at {}",
                    self.pos
                )));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            if let Some(ref mut vec) = spilled {
                vec.push((key, val));
            } else if count < 8 {
                buf[count] = Some((key, val));
                count += 1;
            } else {
                let mut vec = Vec::with_capacity(16);
                for slot in &mut buf {
                    if let Some(pair) = slot.take() {
                        vec.push(pair);
                    }
                }
                vec.push((key, val));
                spilled = Some(vec);
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    let pairs = match spilled {
                        Some(vec) => vec,
                        None => {
                            let mut vec = Vec::with_capacity(count);
                            for slot in &mut buf[..count] {
                                if let Some(pair) = slot.take() {
                                    vec.push(pair);
                                }
                            }
                            vec
                        }
                    };
                    return Ok(JsonValue::Object(pairs));
                }
                _ => {
                    return Err(Error::Decode(format!(
                        "JSON expected ',' or '}}' at {}",
                        self.pos
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_nested_and_path() {
        let raw = r#"{
            "track": {
                "name": "Привет, Spotify!",
                "duration_ms": 215400,
                "explicit": false,
                "popularity": -5,
                "rating": 4.75e0,
                "tags": ["rock", null, true]
            }
        }"#;
        let v = JsonValue::parse(raw).unwrap();
        assert_eq!(
            v.path(&["track", "name"]).and_then(JsonValue::as_str),
            Some("Привет, Spotify!")
        );
        assert_eq!(
            v.path(&["track", "duration_ms"]).and_then(JsonValue::as_u64),
            Some(215400)
        );
        assert_eq!(
            v.path(&["track", "popularity"]).and_then(JsonValue::as_i64),
            Some(-5)
        );
        assert_eq!(
            v.path(&["track", "explicit"]).and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            v.path(&["track", "rating"]).and_then(JsonValue::as_f64),
            Some(4.75)
        );
        assert_eq!(
            v.path(&["track", "tags"]).and_then(JsonValue::as_array).map(|a| a.len()),
            Some(3)
        );
        assert!(v.as_object().is_some());

        // Round-trip
        let serialized = v.to_json_string();
        let reparsed = JsonValue::parse(&serialized).unwrap();
        assert_eq!(reparsed, v);
    }

    #[test]
    fn test_utf16_surrogate_pairs_and_escapes() {
        let raw = r#"{"emoji":"\uD83C\uDFB5\uD83D\uDE00","ctrl":"a\nb\tc\"d\\e\/f\bg\fh"}"#;
        let v = JsonValue::parse(raw).unwrap();
        assert_eq!(v.get("emoji").and_then(JsonValue::as_str), Some("🎵😀"));
        assert_eq!(
            v.get("ctrl").and_then(JsonValue::as_str),
            Some("a\nb\tc\"d\\e/f\u{0008}g\u{000C}h")
        );
        assert_eq!(escape_json_str("hi \"there\"\n"), "hi \\\"there\\\"\\n");
    }

    #[test]
    fn test_invalid_json_errors() {
        assert!(JsonValue::parse("").is_err());
        assert!(JsonValue::parse("{1:2}").is_err());
        assert!(JsonValue::parse("[1,2,]").is_err());
        assert!(JsonValue::parse("true false").is_err());
        assert!(JsonValue::parse("{\"a\": -}").is_err());
        // Multi-byte UTF-8 inside \uXXXX must return Err without panicking on char boundary
        assert!(JsonValue::parse("\"\\uПривет\"").is_err());
        assert!(JsonValue::parse("\"\\u00Привет\"").is_err());
    }

    #[test]
    fn test_as_i64_and_as_u64_exact_bounds() {
        // 2^63 must return None for as_i64(); -2^63 is exact i64::MIN
        assert_eq!(JsonValue::Number(9223372036854775808.0).as_i64(), None);
        assert_eq!(JsonValue::Number(-9223372036854775808.0).as_i64(), Some(i64::MIN));
        // 2^64 must return None for as_u64()
        assert_eq!(JsonValue::Number(18446744073709551616.0).as_u64(), None);
        assert_eq!(JsonValue::Number(0.0).as_u64(), Some(0));
        assert_eq!(JsonValue::Number(-1.0).as_u64(), None);
    }
}
