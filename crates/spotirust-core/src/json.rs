//! Zero-dependency RFC 8259 recursive-descent JSON parser and serializer.

use crate::error::{Error, Result};

const MAX_NESTING_DEPTH: usize = 128;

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
                if *n >= (i64::MIN as f64) && *n <= (i64::MAX as f64) {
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
                if *n <= (u64::MAX as f64) {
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
        let mut out = String::new();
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
                    out.push_str(&(*n as i64).to_string());
                } else {
                    out.push_str(&n.to_string());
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

fn write_escaped_into(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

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
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(Error::Decode(format!(
                    "JSON invalid number at {}",
                    start
                )));
            }
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(Error::Decode(format!(
                    "JSON invalid fraction at {}",
                    self.pos
                )));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(Error::Decode(format!(
                    "JSON invalid exponent at {}",
                    self.pos
                )));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let num = self.src[start..self.pos]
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

    fn parse_string(&mut self) -> Result<String> {
        if self.peek() != Some(b'"') {
            return Err(Error::Decode(format!(
                "JSON expected '\"' at {}",
                self.pos
            )));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .bytes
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
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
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
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| Error::Decode("JSON invalid UTF-8".into()))?;
                out.push(ch);
                self.pos += ch.len_utf8();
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
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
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
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(pairs));
        }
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
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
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
}
