//! Character sets, RFC 2047 encoded words, header parsing and address lists.

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use std::borrow::Cow;

pub fn utf16(bytes: &[u8]) -> String {
    let units = bytes.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c));
    char::decode_utf16(units).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

pub fn encoding_for_codepage(cp: u32) -> Option<&'static Encoding> {
    codepage::to_encoding(u16::try_from(cp).ok()?)
}

/// How to read a message's 8-bit strings. The codepage stored in the message is only a hint.
#[derive(Clone, Copy, Default)]
pub struct Charset(Option<&'static Encoding>);

impl Charset {
    pub fn from_codepage(cp: Option<u32>) -> Self {
        Charset(cp.and_then(encoding_for_codepage))
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        let declared = self.0.unwrap_or(WINDOWS_1252);
        // ISO-2022-JP is pure ASCII on the byte level, so it must not be mistaken for UTF-8
        if declared.is_ascii_compatible() {
            if let Ok(s) = std::str::from_utf8(bytes) {
                return s.to_owned();
            }
        }
        let fallback = if declared == UTF_8 { WINDOWS_1252 } else { declared };
        fallback.decode_without_bom_handling(bytes).0.into_owned()
    }
}

/// Collapse whitespace and control characters so that a value is safe on a single header line.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Decode RFC 2047 encoded words (`=?UTF-8?B?...?=`).
pub fn decode_words(s: &str) -> String {
    fn parse(s: &str) -> Option<(&'static Encoding, Vec<u8>, usize)> {
        let body = s.strip_prefix("=?")?;
        let (charset, rest) = body.split_once('?')?;
        let (kind, rest) = rest.split_once('?')?;
        let (data, _) = rest.split_once("?=")?;
        if data.contains([' ', '\t']) && kind.eq_ignore_ascii_case("b") {
            return None;
        }
        let charset = charset.split('*').next()?;
        let encoding = Encoding::for_label(charset.as_bytes()).unwrap_or(WINDOWS_1252);
        let bytes = match kind {
            "b" | "B" => {
                let data: Vec<u8> = data.bytes().filter(|b| *b != b'=').collect();
                base64_simd::forgiving_decode_to_vec(&data).ok()?
            }
            "q" | "Q" => {
                let d = data.as_bytes();
                let hex = |i: usize| (*d.get(i)? as char).to_digit(16);
                let mut out = Vec::with_capacity(d.len());
                let mut i = 0;
                while i < d.len() {
                    match (d[i], hex(i + 1), hex(i + 2)) {
                        (b'=', Some(h), Some(l)) => {
                            out.push((h * 16 + l) as u8);
                            i += 2;
                        }
                        (b'_', ..) => out.push(b' '),
                        (b, ..) => out.push(b),
                    }
                    i += 1;
                }
                out
            }
            _ => return None,
        };
        let len = 2 + body.len() - rest.len() + data.len() + 2;
        Some((encoding, bytes, len))
    }

    let mut out = String::with_capacity(s.len());
    // Bytes are collected across neighbouring words: some mailers split multi-byte characters
    let mut pending: Option<(&'static Encoding, Vec<u8>)> = None;
    let flush = |p: &mut Option<(&'static Encoding, Vec<u8>)>, out: &mut String| {
        if let Some((enc, bytes)) = p.take() {
            out.push_str(&enc.decode_without_bom_handling(&bytes).0);
        }
    };
    let mut rest = s;
    while let Some(at) = rest.find("=?") {
        let (before, tail) = rest.split_at(at);
        let Some((enc, bytes, len)) = parse(tail) else {
            flush(&mut pending, &mut out);
            out.push_str(before);
            out.push_str("=?");
            rest = &tail[2..];
            continue;
        };
        let adjacent = pending.is_some() && before.trim().is_empty();
        if !adjacent {
            flush(&mut pending, &mut out);
            out.push_str(before);
        }
        match &mut pending {
            Some((e, b)) if *e == enc => b.extend(bytes),
            _ => {
                flush(&mut pending, &mut out);
                pending = Some((enc, bytes));
            }
        }
        rest = &tail[len..];
    }
    flush(&mut pending, &mut out);
    out.push_str(rest);
    out
}

/// Encode as RFC 2047 words of at most 75 characters, separated by single spaces (= fold points).
pub fn encode_words(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        let mut n = rest.len().min(45);
        while !rest.is_char_boundary(n) {
            n -= 1;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str("=?utf-8?b?");
        out.push_str(&base64_simd::STANDARD.encode_to_string(&rest.as_bytes()[..n]));
        out.push_str("?=");
        rest = &rest[n..];
    }
    out
}

/// First occurrence of a header in the outermost header block, unfolded but not decoded.
///
/// Stops at the first empty line: some PSTs store the whole MIME message as transport headers, and
/// headers of attached messages must not leak into the outer one.
pub fn header(headers: &str, name: &str) -> Option<String> {
    let mut value: Option<String> = None;
    let mut started = false;
    for line in headers.lines() {
        if line.trim().is_empty() {
            if started {
                break;
            }
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(v) = &mut value {
                v.push(' ');
                v.push_str(line.trim());
            }
            continue;
        }
        if value.is_some() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            started = true;
            if k.trim().eq_ignore_ascii_case(name) {
                value = Some(v.trim().to_owned());
            }
        }
    }
    value.filter(|v| !v.is_empty())
}

/// A name/address pair; either part may be empty.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Address {
    pub name: String,
    pub email: String,
}

impl Address {
    /// Parse a single `Name <address>` entry, decoding encoded words.
    pub fn parse(s: &str) -> Address {
        let s = s.trim();
        let mut quoted = false;
        let mut escaped = false;
        let mut open = None;
        for (i, c) in s.char_indices() {
            match c {
                _ if escaped => escaped = false,
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '<' if !quoted => open = Some(i),
                _ => {}
            }
        }
        if let Some(i) = open {
            let email = s[i + 1..].split('>').next().unwrap_or("").trim().to_owned();
            return Address { name: unquote(&s[..i]), email };
        }
        if s.contains('@') {
            // `address (comment)`
            let (email, comment) = s.split_once('(').unwrap_or((s, ""));
            let email = email.trim().trim_matches('"');
            if !email.contains(' ') {
                return Address { name: unquote(comment.trim_end_matches(')')), email: email.to_owned() };
            }
        }
        Address { name: unquote(s), email: String::new() }
    }

    /// Drop addresses only Exchange understands: X.500 names (`/o=Org/cn=Recipients/cn=jdoe`) or bare
    /// aliases. If there is no display name, take it from the address.
    pub fn without_internal(mut self) -> Address {
        if !self.email.contains('@') {
            let email = std::mem::take(&mut self.email);
            if self.name.is_empty() {
                let cn =
                    email.rsplit('/').find_map(|p| p.split_once('=').filter(|(k, _)| k.eq_ignore_ascii_case("cn")));
                self.name = cn.map_or(email.as_str(), |(_, v)| v).trim().to_owned();
            }
        }
        self
    }

    /// Readable form, used for metadata and filters
    pub fn display(&self) -> String {
        match (self.name.is_empty(), self.email.is_empty()) {
            (false, false) => format!("\"{}\" <{}>", self.name.replace('\\', "\\\\").replace('"', "\\\""), self.email),
            (true, false) => self.email.clone(),
            _ => self.name.clone(),
        }
    }

    /// ASCII-only form for a header
    pub fn encoded(&self) -> String {
        let (name, email) = (clean(&self.name), clean(&self.email).replace(' ', ""));
        let email = if email.is_ascii() { email } else { idna_free_ascii(&email) };
        let name = if !name.is_ascii() {
            encode_words(&name)
        } else if email.is_empty() && !name.contains([',', '"', '<', '>', ':', ';', '(', ')', '@', '\\']) {
            name
        } else if !name.is_empty() {
            format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            name
        };
        match (name.is_empty(), email.is_empty()) {
            (false, false) => format!("{name} <{email}>"),
            (true, false) => email,
            _ => name,
        }
    }
}

/// Addresses must be ASCII; internationalised ones cannot be expressed, so keep them recognisable.
fn idna_free_ascii(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii() { c } else { '_' }).collect()
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let inner = s.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
    let unescaped = match inner {
        Some(i) => {
            let mut out = String::with_capacity(i.len());
            let mut chars = i.chars();
            while let Some(c) = chars.next() {
                out.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
            }
            Cow::Owned(out)
        }
        None => Cow::Borrowed(s),
    };
    clean(&decode_words(&unescaped))
}

/// Split an address list at top-level commas and parse every entry.
pub fn parse_address_list(s: &str) -> Vec<Address> {
    let mut parts = Vec::new();
    let (mut quoted, mut escaped, mut depth, mut start) = (false, false, 0usize, 0);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' | '(' if !quoted => depth += 1,
            '>' | ')' if !quoted => depth = depth.saturating_sub(1),
            ',' if !quoted && depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts.into_iter().filter(|p| !p.trim().is_empty()).map(Address::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_words() {
        assert_eq!(decode_words("=?UTF-8?B?SGVsbG8gV29ybGQg8J+agA==?="), "Hello World 🚀");
        assert_eq!(decode_words("=?ISO-8859-1?Q?Andr=E9?= <a@example.com>"), "André <a@example.com>");
        assert_eq!(decode_words("=?windows-1250?Q?P=F8=EDli=9A?="), "Příliš");
        assert_eq!(decode_words("a =?utf-8?q?b?= =?utf-8?q?_c?= d"), "a b c d");
        // a character split over two words
        assert_eq!(decode_words("=?utf-8?q?=C5?= =?utf-8?q?=99?="), "ř");
        for broken in ["=?", "a =? b", "=?x?b?", "=?utf-8?z?abc?=", "=?utf-8?q?=C"] {
            assert_eq!(decode_words(broken), broken);
        }
        let long = "Příliš žluťoučký kůň úpěl ďábelské ódy 🐎 a pak ještě jednou totéž dokola".repeat(3);
        let enc = encode_words(&long);
        assert!(enc.split(' ').all(|w| w.len() <= 75));
        assert_eq!(decode_words(&enc), long);
    }

    #[test]
    fn header_lookup() {
        let h = "Received: one\r\nSubject: Long\r\n folded\tline\r\nSUBJECT: second\r\n\r\nTo: inner@example.com\r\n";
        assert_eq!(header(h, "subject").as_deref(), Some("Long folded\tline"));
        assert_eq!(header(h, "To"), None);
        assert_eq!(header("", "To"), None);
        assert_eq!(header("\r\n\r\nTo: x", "To").as_deref(), Some("x"));
    }

    #[test]
    fn addresses() {
        let l = parse_address_list(
            r#""Doe, John" <j@x.com>, =?utf-8?q?Ji=C5=99=C3=AD?= <jiri@x.cz>, plain@x.com, k@x.com (Kay)"#,
        );
        assert_eq!(l.len(), 4);
        assert_eq!(l[0], Address { name: "Doe, John".into(), email: "j@x.com".into() });
        assert_eq!(l[1].name, "Jiří");
        assert_eq!(l[2].email, "plain@x.com");
        assert_eq!(l[3], Address { name: "Kay".into(), email: "k@x.com".into() });
        assert_eq!(l[0].encoded(), r#""Doe, John" <j@x.com>"#);
        assert!(l[1].encoded().is_ascii());
        assert_eq!(Address::parse(&l[1].encoded()), l[1]);
        let x = Address { name: String::new(), email: "/O=ORG/OU=X/CN=RECIPIENTS/CN=JDOE".into() }.without_internal();
        assert_eq!(x, Address { name: "JDOE".into(), email: String::new() });
    }

    #[test]
    fn charsets() {
        let cz = Charset::from_codepage(Some(1250));
        assert_eq!(cz.decode(b"P\xf8\xedli\x9a"), "Příliš");
        assert_eq!(cz.decode("Příliš".as_bytes()), "Příliš");
        assert_eq!(Charset::default().decode(b"caf\xe9"), "café");
        assert_eq!(Charset::from_codepage(Some(50220)).decode(b"\x1b$B$\"\x1b(B"), "あ");
        assert_eq!(utf16(&[0x3d, 0xd8, b'a', 0]), "\u{fffd}a");
        assert_eq!(clean(" a\r\n b\u{0}c "), "a b c");
    }
}
