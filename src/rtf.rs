//! Compressed RTF ([MS-OXRTFCP]) and conversion of RTF bodies to plain text or their original HTML
//! ([MS-OXRTFEX]).

use crate::text::{encoding_for_codepage, utf16};
use encoding_rs::{Encoding, WINDOWS_1252};
use std::collections::HashMap;

const DICTIONARY: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \
\\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \
\\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

/// Decompress a PidTagRtfCompressed value.
pub fn decompress(src: &[u8]) -> Option<Vec<u8>> {
    let word = |o: usize| Some(u32::from_le_bytes(src.get(o..o + 4)?.try_into().ok()?));
    let size = word(4)? as usize;
    let body = &src[16.min(src.len())..];
    match word(8)? {
        0x414C_454D => return Some(body[..size.min(body.len())].to_vec()), // "MELA": stored
        0x7546_5A4C => {}                                                  // "LZFu"
        _ => return None,
    }
    let mut dict = [b' '; 4096];
    dict[..DICTIONARY.len()].copy_from_slice(DICTIONARY);
    let mut pos = DICTIONARY.len();
    let mut out = Vec::with_capacity(size.min(body.len() * 18));
    let mut input = body.iter().copied();
    'done: while let Some(control) = input.next() {
        for bit in 0..8 {
            if control >> bit & 1 == 0 {
                let Some(b) = input.next() else { break 'done };
                out.push(b);
                dict[pos] = b;
                pos = (pos + 1) % 4096;
                continue;
            }
            let (Some(hi), Some(lo)) = (input.next(), input.next()) else { break 'done };
            let offset = (hi as usize) << 4 | (lo as usize) >> 4;
            if offset == pos {
                break 'done; // end marker
            }
            for i in 0..(lo as usize & 15) + 2 {
                let b = dict[(offset + i) % 4096];
                out.push(b);
                dict[pos] = b;
                pos = (pos + 1) % 4096;
            }
        }
    }
    Some(out)
}

pub enum Body {
    Text(String),
    Html(String),
}

/// Destinations whose text is not part of the document
const SKIPPED: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "footnote",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "datastore",
    "xmlnstbl",
    "fldinst",
    "filetbl",
];

#[derive(Clone)]
struct Group {
    skip: bool,
    fonttbl: bool,
    htmltag: bool,
    htmlrtf: bool,
    unicode_skip: usize,
    font: i32,
}

struct Converter {
    out: String,
    /// Bytes from `\'xx`, decoded together because characters may take several bytes
    bytes: Vec<u8>,
    /// UTF-16 units from `\uN`, joined because emoji come as surrogate pairs
    units: Vec<u8>,
    default_encoding: &'static Encoding,
    fonts: HashMap<i32, &'static Encoding>,
    html: bool,
}

impl Converter {
    fn flush(&mut self, g: &Group) {
        if !self.bytes.is_empty() {
            let enc = self.fonts.get(&g.font).copied().unwrap_or(self.default_encoding);
            // HTML tags use the document's codepage, whatever font is active around them
            let enc = if g.htmltag { self.default_encoding } else { enc };
            self.out.push_str(&enc.decode_without_bom_handling(&self.bytes).0);
            self.bytes.clear();
        }
        if !self.units.is_empty() {
            self.out.push_str(&utf16(&self.units));
            self.units.clear();
        }
    }

    fn visible(&self, g: &Group) -> bool {
        !(g.skip || self.html && g.htmlrtf)
    }

    fn text(&mut self, g: &Group, s: &str) {
        if self.visible(g) {
            self.flush(g);
            self.out.push_str(s);
        }
    }

    fn byte(&mut self, g: &Group, b: u8) {
        if self.visible(g) {
            if !self.units.is_empty() {
                self.flush(g);
            }
            self.bytes.push(b);
        }
    }
}

fn charset_encoding(charset: i32) -> Option<&'static Encoding> {
    encoding_for_codepage(match charset {
        0 => 1252,
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

pub fn convert(rtf: &[u8]) -> Body {
    let head = &rtf[..rtf.len().min(1024)];
    let html = head.windows(9).any(|w| w == b"\\fromhtml");
    let mut c = Converter {
        out: String::with_capacity(rtf.len() / 2),
        bytes: vec![],
        units: vec![],
        default_encoding: WINDOWS_1252,
        fonts: HashMap::new(),
        html,
    };
    let mut g = Group { skip: false, fonttbl: false, htmltag: false, htmlrtf: false, unicode_skip: 1, font: -1 };
    let mut stack: Vec<Group> = Vec::new();
    let mut to_skip = 0usize; // characters still to ignore after \uN
    let mut starred = false;
    let newline = if html { "\r\n" } else { "\n" };
    let mut i = 0;
    while let Some(&b) = rtf.get(i) {
        i += 1;
        match b {
            b'{' => {
                c.flush(&g);
                stack.push(g.clone());
                to_skip = 0;
            }
            b'}' => {
                c.flush(&g);
                to_skip = 0;
                let Some(outer) = stack.pop() else { break };
                g = outer;
            }
            b'\r' | b'\n' | 0 => {}
            b'\\' => {
                let Some(&k) = rtf.get(i) else { break };
                if !k.is_ascii_alphabetic() {
                    i += 1;
                    if k == b'*' {
                        starred = true;
                        continue;
                    }
                    let mut value = k;
                    if k == b'\'' {
                        let hex = |o: usize| (*rtf.get(o)? as char).to_digit(16);
                        let (Some(h), Some(l)) = (hex(i), hex(i + 1)) else { continue };
                        value = (h * 16 + l) as u8;
                        i += 2;
                    }
                    if to_skip > 0 {
                        to_skip -= 1;
                        continue;
                    }
                    match k {
                        b'\'' | b'\\' | b'{' | b'}' => c.byte(&g, value),
                        b'~' => c.text(&g, "\u{a0}"),
                        b'_' => c.text(&g, "-"),
                        b'\r' | b'\n' => c.text(&g, newline),
                        _ => {}
                    }
                    continue;
                }
                let start = i;
                while rtf.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    i += 1;
                }
                let word = std::str::from_utf8(&rtf[start..i]).unwrap_or("");
                let num_start = i;
                if rtf.get(i) == Some(&b'-') {
                    i += 1;
                }
                while rtf.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let param: Option<i32> = std::str::from_utf8(&rtf[num_start..i]).ok().and_then(|s| s.parse().ok());
                if rtf.get(i) == Some(&b' ') {
                    i += 1;
                }
                let was_starred = std::mem::take(&mut starred);
                if word == "bin" {
                    i = i.saturating_add(param.unwrap_or(0).max(0) as usize);
                    continue;
                }
                if to_skip > 0 && word != "u" {
                    to_skip -= 1;
                    continue;
                }
                match word {
                    "htmltag" => {
                        c.flush(&g);
                        g.htmltag = true;
                        g.htmlrtf = false;
                        g.skip |= !html;
                    }
                    _ if was_starred || SKIPPED.contains(&word) => {
                        g.skip = true;
                        g.fonttbl = word == "fonttbl";
                    }
                    "htmlrtf" => {
                        c.flush(&g);
                        g.htmlrtf = param != Some(0);
                    }
                    "ansicpg" => {
                        if let Some(e) = param.and_then(|p| encoding_for_codepage(p as u32)) {
                            c.default_encoding = e;
                        }
                    }
                    "f" => {
                        c.flush(&g);
                        g.font = param.unwrap_or(0);
                    }
                    "fcharset" if g.fonttbl => {
                        if let Some(e) = param.and_then(charset_encoding) {
                            // charset 0 means "ANSI", which is the document's codepage if one is given
                            let e = if param == Some(0) { c.default_encoding } else { e };
                            c.fonts.insert(g.font, e);
                        }
                    }
                    "uc" => g.unicode_skip = param.unwrap_or(1).clamp(0, 16) as usize,
                    "u" => {
                        if let (Some(p), true) = (param, c.visible(&g)) {
                            if !c.bytes.is_empty() {
                                c.flush(&g);
                            }
                            c.units.extend((p as u16).to_le_bytes());
                        }
                        to_skip = g.unicode_skip;
                    }
                    "par" | "line" | "sect" | "page" | "row" => c.text(&g, newline),
                    "tab" | "cell" => c.text(&g, "\t"),
                    "plain" => c.flush(&g),
                    "emdash" => c.text(&g, "—"),
                    "endash" => c.text(&g, "–"),
                    "bullet" => c.text(&g, "•"),
                    "lquote" => c.text(&g, "‘"),
                    "rquote" => c.text(&g, "’"),
                    "ldblquote" => c.text(&g, "“"),
                    "rdblquote" => c.text(&g, "”"),
                    _ => {}
                }
            }
            _ if to_skip > 0 => to_skip -= 1,
            _ => c.byte(&g, b),
        }
    }
    c.flush(&g);
    if html {
        Body::Html(c.out)
    } else {
        Body::Text(c.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rtf: &str) -> String {
        match convert(rtf.as_bytes()) {
            Body::Text(t) => t,
            Body::Html(_) => panic!("expected text"),
        }
    }

    #[test]
    fn decompresses_specification_examples() {
        assert_eq!(DICTIONARY.len(), 207);
        let simple = [
            0x2d, 0, 0, 0, 0x2b, 0, 0, 0, 0x4c, 0x5a, 0x46, 0x75, 0xf1, 0xc5, 0xc7, 0xa7, 0x03, 0x00, 0x0a, 0x00, 0x72,
            0x63, 0x70, 0x67, 0x31, 0x32, 0x35, 0x42, 0x32, 0x0a, 0xf3, 0x20, 0x68, 0x65, 0x6c, 0x09, 0x00, 0x20, 0x62,
            0x77, 0x05, 0xb0, 0x6c, 0x64, 0x7d, 0x0a, 0x80, 0x0f, 0xa0,
        ];
        assert_eq!(decompress(&simple).unwrap(), b"{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n");
        let overlap = [
            0x1a, 0, 0, 0, 0x1c, 0, 0, 0, 0x4c, 0x5a, 0x46, 0x75, 0xe2, 0xd4, 0x4b, 0x51, 0x41, 0x00, 0x04, 0x20, 0x57,
            0x58, 0x59, 0x5a, 0x0d, 0x6e, 0x7d, 0x01, 0x0e, 0xb0,
        ];
        assert_eq!(decompress(&overlap).unwrap(), b"{\\rtf1 WXYZWXYZWXYZWXYZWXYZ}");
        assert!(decompress(&simple[..10]).is_none());
        assert!(decompress(&simple[..30]).is_some());
    }

    #[test]
    fn plain_text() {
        let r = r"{\rtf1\ansi\deff0{\fonttbl{\f0 Arial;}}{\*\generator X;}\f0\fs24 Hello\par \{w\}\tab x}";
        assert_eq!(text(r), "Hello\n{w}\tx");
        assert_eq!(text(r"{\rtf1\ansi Handy \u-10179?\u-8975? ok}"), "Handy 📱 ok");
        assert_eq!(text(r"{\rtf1\ansi\ansicpg1250 P\'f8\'edli\'9a}"), "Příliš");
        assert_eq!(
            text(r"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0\fcharset0 A;}{\f1\fcharset238 B;}}\f0 \'e9\f1\'f8}"),
            "éř"
        );
        assert_eq!(text(r"{\rtf1\ansi\uc2 a\u345\'c5\'99b}"), "ařb");
    }

    #[test]
    fn original_html() {
        let r = r"{\rtf1\ansi\ansicpg1250\fromhtml1 {\*\htmltag19 <html>}{\*\htmltag64 <p>}\htmlrtf {\f0 \htmlrtf0 P\'f8\'edli\'9a &amp; x{\*\htmltag72 </p>}\htmlrtf\par}\htmlrtf0 {\*\htmltag27 </html>}}";
        match convert(r.as_bytes()) {
            Body::Html(h) => assert_eq!(h, "<html><p>Příliš &amp; x</p></html>"),
            Body::Text(_) => panic!("expected HTML"),
        }
    }

    #[test]
    fn malformed_input() {
        for r in ["", "}", "{{{", r"\", r"\'", r"\'f", r"\u", r"{\bin99999999 x", r"\u-99999999999"] {
            convert(r.as_bytes());
        }
    }
}
