//! Serialises a message as MIME. All bodies are base64, so the output is pure ASCII, has no overlong
//! lines, and no body line can be mistaken for an mbox "From " separator.

use crate::message::{Attachment, Content, Message};
use crate::text::{clean, encode_words};
use chrono::{DateTime, Utc};

fn date_header(d: DateTime<Utc>) -> String {
    d.format("%a, %d %b %Y %H:%M:%S +0000").to_string()
}

/// Write a header, folded at spaces. `value` must be ASCII without line breaks.
fn header(out: &mut Vec<u8>, name: &str, value: &str) {
    if value.is_empty() {
        return;
    }
    out.extend_from_slice(name.as_bytes());
    out.push(b':');
    let mut column = name.len() + 1;
    for (i, word) in value.split(' ').enumerate() {
        if i > 0 && column + 1 + word.len() > 78 {
            out.push(b'\n');
            column = 0;
        }
        out.push(b' ');
        out.extend_from_slice(word.as_bytes());
        column += 1 + word.len();
    }
    out.push(b'\n');
}

fn unstructured(out: &mut Vec<u8>, name: &str, value: &str) {
    let value = clean(value);
    if value.is_ascii() {
        header(out, name, &value);
    } else {
        header(out, name, &encode_words(&value));
    }
}

/// Ids are copied verbatim from the mail, but must not break the header syntax.
fn id_header(out: &mut Vec<u8>, name: &str, value: &str) {
    let ascii: String = clean(value).chars().map(|c| if c.is_ascii() { c } else { '_' }).collect();
    header(out, name, &ascii);
}

pub fn base64_lines(out: &mut Vec<u8>, data: &[u8]) {
    const LINE: usize = 57; // 57 bytes make 76 characters
    out.reserve(data.len().div_ceil(LINE) * 77);
    for chunk in data.chunks(LINE) {
        let start = out.len();
        out.resize(start + chunk.len().div_ceil(3) * 4, 0);
        let _ = base64_simd::STANDARD.encode(chunk, base64_simd::Out::from_slice(&mut out[start..]));
        out.push(b'\n');
    }
}

fn text_part(out: &mut Vec<u8>, subtype: &str, body: &str) {
    out.extend_from_slice(
        format!("Content-Type: text/{subtype}; charset=\"utf-8\"\nContent-Transfer-Encoding: base64\n\n").as_bytes(),
    );
    base64_lines(out, body.as_bytes());
}

fn disposition(out: &mut Vec<u8>, kind: &str, name: &str) {
    let param = if name.is_ascii() {
        format!("filename=\"{}\"", name.replace(['"', '\\'], "_"))
    } else {
        // RFC 2231
        let mut s = String::from("filename*=utf-8''");
        for b in name.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                s.push(b as char);
            } else {
                s.push_str(&format!("%{b:02X}"));
            }
        }
        s
    };
    out.extend_from_slice(format!("Content-Disposition: {kind};\n {param}\n").as_bytes());
}

fn attachment_part(out: &mut Vec<u8>, a: &Attachment, inline: bool, boundary: &str) {
    match &a.content {
        Content::File { data, mime, cid } => {
            out.extend_from_slice(format!("Content-Type: {mime}\nContent-Transfer-Encoding: base64\n").as_bytes());
            disposition(out, if inline { "inline" } else { "attachment" }, &a.name);
            if !cid.is_empty() && cid.bytes().all(|b| b.is_ascii_graphic()) {
                out.extend_from_slice(format!("Content-ID: <{cid}>\n").as_bytes());
            }
            out.push(b'\n');
            base64_lines(out, data);
        }
        Content::Message(m) => {
            out.extend_from_slice(b"Content-Type: message/rfc822\n");
            disposition(out, "attachment", &a.name);
            out.push(b'\n');
            write_message(out, m, None, boundary);
        }
    }
}

struct Multipart(String);

impl Multipart {
    fn begin(out: &mut Vec<u8>, kind: &str, boundary: String) -> Self {
        out.extend_from_slice(format!("Content-Type: multipart/{kind};\n boundary=\"{boundary}\"\n\n").as_bytes());
        Multipart(boundary)
    }
    fn next(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(format!("--{}\n", self.0).as_bytes());
    }
    fn end(self, out: &mut Vec<u8>) {
        out.extend_from_slice(format!("--{}--\n", self.0).as_bytes());
    }
}

fn body(out: &mut Vec<u8>, m: &Message, boundary: &str) {
    match (m.text.is_empty(), m.html.is_empty()) {
        (false, false) => {
            let alt = Multipart::begin(out, "alternative", format!("{boundary}a"));
            alt.next(out);
            text_part(out, "plain", &m.text);
            alt.next(out);
            text_part(out, "html", &m.html);
            alt.end(out);
        }
        (true, false) => text_part(out, "html", &m.html),
        (false, true) => text_part(out, "plain", &m.text),
        (true, true) => text_part(out, "plain", "(No message body)"),
    }
}

/// `prefix` is the enclosing message's boundary, so that nested ones differ from it.
pub fn write_message(out: &mut Vec<u8>, m: &Message, folder: Option<&str>, prefix: &str) {
    unstructured(out, "Subject", &m.subject);
    header(out, "From", &m.from.encoded());
    header(out, "Date", &date_header(m.date));
    header(out, "To", &m.to.encoded());
    header(out, "Cc", &m.cc.encoded());
    header(out, "Bcc", &m.bcc.encoded());
    id_header(out, "Message-ID", &m.message_id);
    id_header(out, "In-Reply-To", &m.in_reply_to);
    id_header(out, "References", &m.references);
    if let Some(f) = folder {
        unstructured(out, "X-Folder", f);
    }
    out.extend_from_slice(b"MIME-Version: 1.0\n");

    // "=_" cannot occur in base64 data; hashing keeps deeply nested boundaries within the 70 characters allowed
    let hash = prefix
        .bytes()
        .chain(m.nid.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    let boundary = format!("=_{hash:016x}");
    // Images shown inside the HTML body belong next to it, everything else is a regular attachment
    let is_inline = |a: &&Attachment| match &a.content {
        Content::File { cid, .. } => !cid.is_empty() && m.html.contains(&format!("cid:{cid}")),
        Content::Message(_) => false,
    };
    let (inline, regular): (Vec<_>, Vec<_>) = m.attachments.iter().partition(is_inline);

    let related = |out: &mut Vec<u8>| {
        if inline.is_empty() {
            return body(out, m, &boundary);
        }
        let rel = Multipart::begin(out, "related", format!("{boundary}r"));
        rel.next(out);
        body(out, m, &boundary);
        for a in &inline {
            rel.next(out);
            attachment_part(out, a, true, &boundary);
        }
        rel.end(out);
    };
    if regular.is_empty() {
        return related(out);
    }
    let mixed = Multipart::begin(out, "mixed", format!("{boundary}m"));
    mixed.next(out);
    related(out);
    for a in &regular {
        mixed.next(out);
        attachment_part(out, a, false, &boundary);
    }
    mixed.end(out);
}

/// Append a message in mbox format, including the "From " separator line. `status` adds Thunderbird's headers for
/// read, replied and flagged mail.
pub fn write_mbox(out: &mut Vec<u8>, m: &Message, folder: &str, status: bool) {
    let sender: String = m.from.email.chars().filter(char::is_ascii_graphic).collect();
    let sender = if sender.is_empty() { "MAILER-DAEMON" } else { &sender };
    out.extend_from_slice(format!("From {sender} {}\n", m.date.format("%a %b %d %H:%M:%S %Y")).as_bytes());
    if status {
        out.extend_from_slice(format!("X-Mozilla-Status: {:04x}\nX-Mozilla-Status2: 00000000\n", m.status).as_bytes());
    }
    write_message(out, m, Some(folder).filter(|f| !f.is_empty()), "");
    out.push(b'\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding() {
        let mut out = vec![];
        header(&mut out, "To", &["someone@example.com,"; 12].join(" "));
        let s = String::from_utf8(out).unwrap();
        assert!(s.lines().all(|l| l.len() <= 78));
        assert!(s.lines().skip(1).all(|l| l.starts_with(' ')));
        assert_eq!(s.replace('\n', "").matches("someone").count(), 12);
    }

    #[test]
    fn base64_wrapping() {
        let mut out = vec![];
        base64_lines(&mut out, &[0; 58]);
        assert_eq!(out, format!("{}\nAA==\n", "A".repeat(76)).as_bytes());
        out.clear();
        base64_lines(&mut out, &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn non_ascii_file_name() {
        let mut out = vec![];
        disposition(&mut out, "attachment", "přehled 1.pdf");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Content-Disposition: attachment;\n filename*=utf-8''p%C5%99ehled%201.pdf\n"
        );
    }
}
