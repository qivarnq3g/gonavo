const MAX_DEPTH: usize = 128;

pub fn parse(text: &str) -> Option<Value> {
    Json::new(text).value()
}

pub enum Value {
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
    Other,
}

struct Json<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Json<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            text: input,
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Value> {
        self.skip_ws();
        match *self.bytes.get(self.pos)? {
            b'"' => self.string().map(Value::String),
            b'{' => self.nested(Self::object),
            b'[' => self.nested(Self::array),
            _ => {
                self.primitive()?;
                Some(Value::Other)
            }
        }
    }

    fn nested(&mut self, read: fn(&mut Self) -> Option<Value>) -> Option<Value> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let value = read(self);
        self.depth -= 1;
        value
    }

    fn object(&mut self) -> Option<Value> {
        if !self.take(b'{') {
            return None;
        }
        let mut out = Vec::new();
        self.skip_ws();
        if self.take(b'}') {
            return Some(Value::Object(out));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            if !self.take(b':') {
                return None;
            }
            let val = self.value()?;
            out.push((key, val));
            self.skip_ws();
            if self.take(b',') {
                continue;
            }
            if self.take(b'}') {
                return Some(Value::Object(out));
            }
            return None;
        }
    }

    fn array(&mut self) -> Option<Value> {
        if !self.take(b'[') {
            return None;
        }
        let mut out = Vec::new();
        self.skip_ws();
        if self.take(b']') {
            return Some(Value::Array(out));
        }
        loop {
            out.push(self.value()?);
            self.skip_ws();
            if self.take(b',') {
                continue;
            }
            if self.take(b']') {
                return Some(Value::Array(out));
            }
            return None;
        }
    }

    fn string(&mut self) -> Option<String> {
        if !self.take(b'"') {
            return None;
        }
        let mut out = String::new();
        while let Some(&byte) = self.bytes.get(self.pos) {
            self.pos += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&code)
                                && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                            {
                                self.pos += 2;
                                let low = self.hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + ((u32::from(code) - 0xD800) << 10)
                                        + (u32::from(low) - 0xDC00);
                                    if let Some(ch) = char::from_u32(combined) {
                                        out.push(ch);
                                    }
                                    continue;
                                }
                            }
                            if let Some(ch) = char::from_u32(u32::from(code)) {
                                out.push(ch);
                            }
                        }
                        _ => return None,
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    let ch = self.text.get(start..)?.chars().next()?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        None
    }

    fn hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let text = std::str::from_utf8(slice).ok()?;
        let value = u16::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }

    fn primitive(&mut self) -> Option<()> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                break;
            }
            self.pos += 1;
        }
        (self.pos > start).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Vec<(String, Value)> {
        match value {
            Value::Object(fields) => fields,
            _ => panic!("expected an object"),
        }
    }

    #[test]
    fn reads_nested_objects_arrays_and_escapes() {
        let fields = object(
            parse(r#" {"name": "Tr\u01b0\u1eddng \"UTH\"", "n": 12, "ok": true, "list": [ {"a": null}, "x\ny" ] } "#)
                .unwrap(),
        );
        assert!(
            matches!(&fields[0], (key, Value::String(text)) if key == "name" && text == "Trường \"UTH\"")
        );
        assert!(matches!(&fields[1].1, Value::Other));
        assert!(matches!(&fields[2].1, Value::Other));
        let Value::Array(list) = &fields[3].1 else {
            panic!("expected an array");
        };
        assert!(matches!(&list[0], Value::Object(inner) if inner.len() == 1));
        assert!(matches!(&list[1], Value::String(text) if text == "x\ny"));
    }

    #[test]
    fn keeps_raw_non_ascii_text_and_surrogate_pairs() {
        let Some(Value::String(text)) = parse(r#""Dấu trang 书签 \ud83d\ude00""#) else {
            panic!("expected a string");
        };
        assert_eq!(text, "Dấu trang 书签 \u{1f600}");
    }

    #[test]
    fn rejects_truncated_input_and_runaway_nesting() {
        assert!(parse(r#"{"a": [1, 2"#).is_none());
        assert!(parse(r#"{"a" 1}"#).is_none());
        assert!(parse(&"[".repeat(MAX_DEPTH + 1)).is_none());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(parse(&deep).is_some());
    }
}
