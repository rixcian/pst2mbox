//! Reads one Outlook message with its bodies, recipients and attachments.

use crate::ltp::{Props, Table, T_OBJECT};
use crate::ndb::{u32_at, Node, Pst};
use crate::rtf;
use crate::text::{self, Address, Charset};
use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const NID_ATTACHMENT_TABLE: u32 = 0x671;
const NID_RECIPIENT_TABLE: u32 = 0x692;
const KIND_ATTACHMENT: u32 = 0x05;
const MAX_NESTING: usize = 16;

/// Problems which cost part of a message but not the message itself
#[derive(Default)]
pub struct Counters {
    pub attachments: AtomicU64,
    pub attachment_bytes: AtomicU64,
    /// Links to files that were never stored in the PST
    pub linked_attachments: AtomicU64,
    pub failed_attachments: AtomicU64,
    pub failed_bodies: AtomicU64,
}

/// To/Cc/Bcc
#[derive(Default, Clone)]
pub struct Recipients {
    pub list: Vec<Address>,
    /// Original header value, preferred for output if it is plain ASCII
    raw: Option<String>,
}

impl Recipients {
    pub fn display(&self) -> String {
        self.list.iter().map(Address::display).collect::<Vec<_>>().join(", ")
    }

    pub fn encoded(&self) -> String {
        match &self.raw {
            Some(raw) if raw.is_ascii() => text::clean(raw),
            _ => self.list.iter().map(Address::encoded).collect::<Vec<_>>().join(", "),
        }
    }
}

pub enum Content {
    File { data: Vec<u8>, mime: String, cid: String },
    Message(Box<Message>),
}

pub struct Attachment {
    pub name: String,
    pub content: Content,
}

pub struct Message {
    pub nid: u32,
    pub subject: String,
    pub from: Address,
    pub to: Recipients,
    pub cc: Recipients,
    pub bcc: Recipients,
    pub date: DateTime<Utc>,
    /// Thunderbird's flags: read, replied, flagged, forwarded
    pub status: u16,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: String,
    pub text: String,
    pub html: String,
    pub attachments: Vec<Attachment>,
}

pub fn filetime(ticks: u64) -> Option<DateTime<Utc>> {
    let micros = i64::try_from(ticks / 10).ok()? - 11_644_473_600_000_000;
    DateTime::from_timestamp_micros(micros)
}

impl Message {
    /// Read everything except attachments, so that filters can reject a message cheaply.
    pub fn read<'p, 'a>(pst: &'p Pst<'a>, node: &Node, counters: &Counters) -> Option<(Message, Props<'p, 'a>)> {
        let mut p = Props::open(pst, node)?;
        // PidTagMessageCodepage, else the codepage meant for the HTML body
        let internet = p.int(0x3FDE);
        p.charset = Charset::from_codepage(p.int(0x3FFD).or(internet));

        let headers = p.string(0x007D);
        let header = |name: &str| text::header(&headers, name);
        // A header line, falling back to the property Outlook keeps for locally written mail
        let header_or = |name: &str, prop: u16| text::clean(&header(name).unwrap_or_else(|| p.string(prop)));

        let mut failed = false;
        let mut body = |prop: u16| {
            p.try_string(prop).unwrap_or_else(|| {
                failed = true;
                String::new()
            })
        };
        let mut text = body(0x1000);
        let mut html = match p.kind(0x1013) {
            Some(0x0102) => match p.bytes(0x1013) {
                Some(b) => {
                    let declared = internet.or(p.int(0x3FFD));
                    Charset::from_codepage(declared).decode(&b).trim_end_matches('\0').to_owned()
                }
                None => body(0x1013),
            },
            _ => body(0x1013),
        };
        if text.is_empty() && html.is_empty() && p.kind(0x1009).is_some() {
            match p.bytes(0x1009).as_deref().and_then(rtf::decompress).map(|r| rtf::convert(&r)) {
                Some(rtf::Body::Text(t)) => text = t,
                Some(rtf::Body::Html(h)) => html = h,
                None => failed = true,
            }
        }
        if failed {
            counters.failed_bodies.fetch_add(1, Relaxed);
        }

        let subject = header("Subject").map(|s| text::decode_words(&s)).unwrap_or_else(|| {
            let s = p.string(0x0037);
            // Outlook marks the length of a "RE: " prefix with two leading characters
            match s.strip_prefix('\u{1}') {
                Some(rest) => rest.chars().skip(1).collect(),
                None => s,
            }
        });
        let mut subject = text::clean(&subject);
        if subject.is_empty() {
            subject = "(No Subject)".into();
        }

        let from = sender(&p, header("From"));
        let [to, cc, bcc] = recipients(&p, &header);

        let date = [0x0E06, 0x0039, 0x3007, 0x3008]
            .iter()
            .find_map(|&id| p.time(id).and_then(filetime))
            .or_else(|| DateTime::parse_from_rfc2822(&header("Date")?).ok().map(|d| d.to_utc()))
            .unwrap_or(DateTime::UNIX_EPOCH);

        let mut message_id = header_or("Message-ID", 0x1035);
        if message_id.is_empty() {
            message_id = generated_id(node.nid, &subject, &from.email, date);
        }
        let message = Message {
            nid: node.nid,
            subject,
            from,
            to,
            cc,
            bcc,
            date,
            status: status(&p),
            message_id,
            in_reply_to: header_or("In-Reply-To", 0x1042),
            references: header_or("References", 0x1039),
            text,
            html,
            attachments: Vec::new(),
        };
        Some((message, p))
    }

    pub fn read_attachments(&mut self, props: &Props, counters: &Counters) {
        self.attachments = attachments(props, counters, 0);
    }

    fn read_embedded(pst: &Pst, node: &Node, counters: &Counters, depth: usize) -> Option<Message> {
        let (mut m, p) = Message::read(pst, node, counters)?;
        m.attachments = attachments(&p, counters, depth + 1);
        Some(m)
    }
}

fn status(p: &Props) -> u16 {
    // PidTagMessageFlags, PidTagFlagStatus and PidTagLastVerbExecuted
    let read = p.int(0x0E07).is_none_or(|f| f & 1 != 0);
    let flagged = p.int(0x1090) == Some(2);
    let verb = p.int(0x1081);
    let (replied, forwarded) = (matches!(verb, Some(102 | 103)), verb == Some(104));
    u16::from(read) | u16::from(replied) << 1 | u16::from(flagged) << 2 | u16::from(forwarded) << 12
}

fn sender(p: &Props, header: Option<String>) -> Address {
    let mut a = header.map(|h| Address::parse(&h)).unwrap_or_default();
    if !a.email.contains('@') {
        // Internal mail has headers like `From: <Lay>,"Kenneth" </O=ORG/CN=KLAY>` or just a name.
        // The message's own properties are more reliable then.
        let name = text::clean(&p.string(0x0C1A));
        a = Address { name: if name.is_empty() { a.name } else { name }, email: String::new() };
    }
    let first =
        |ids: &[u16]| ids.iter().map(|&id| text::clean(&p.string(id))).find(|s| !s.is_empty()).unwrap_or_default();
    if a.name.is_empty() {
        a.name = first(&[0x0C1A, 0x0042]);
    }
    if a.email.is_empty() {
        // The SMTP address properties come first: the generic ones often hold X.500 names
        a.email = first(&[0x5D01, 0x5D02, 0x0C1F, 0x0065]);
    }
    a = a.without_internal();
    if a.email.is_empty() && a.name.is_empty() {
        return Address { name: "Unknown Sender".into(), email: "unknown@pst-archive.local".into() };
    }
    if a.email.is_empty() {
        let local: String = a
            .name
            .to_lowercase()
            .replace(' ', ".")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
            .collect();
        a.email = format!("{}@pst-archive.local", if local.is_empty() { "user" } else { &local });
    }
    a
}

fn recipients(p: &Props, header: &dyn Fn(&str) -> Option<String>) -> [Recipients; 3] {
    let from_headers = ["To", "Cc", "Bcc"].map(|name| {
        header(name).map(|raw| Recipients { list: text::parse_address_list(&raw), raw: Some(raw) }).unwrap_or_default()
    });
    if from_headers.iter().any(|r| !r.list.is_empty()) {
        return from_headers;
    }
    let mut out: [Recipients; 3] = Default::default();
    let table = p.subnodes().iter().find(|n| n.nid == NID_RECIPIENT_TABLE).and_then(|n| Table::open(p.pst(), n));
    if let Some(t) = &table {
        for row in t.rows() {
            let s = |id| text::clean(&t.string(row, id, &p.charset));
            let mut email = s(0x39FE);
            if email.is_empty() {
                email = s(0x3003);
            }
            let mut a = Address { name: s(0x3001), email }.without_internal();
            if a.name == a.email {
                a.name.clear();
            }
            if a != Address::default() {
                let kind = match t.int(row, 0x0C15) {
                    Some(2) => 1,
                    Some(3) => 2,
                    _ => 0,
                };
                out[kind].list.push(a);
            }
        }
    }
    if out.iter().all(|r| r.list.is_empty()) {
        // Last resort: the display strings, "Name One; Name Two"
        for (r, id) in out.iter_mut().zip([0x0E04, 0x0E03, 0x0E02]) {
            let names = p.string(id);
            r.list = names.split(';').map(text::clean).filter(|n| !n.is_empty()).map(|n| Address::parse(&n)).collect();
        }
    }
    out
}

/// Stable across runs, so converting the same file twice yields the same ids
fn generated_id(nid: u32, subject: &str, email: &str, date: DateTime<Utc>) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in subject.bytes().chain(email.bytes()).chain(date.timestamp_micros().to_le_bytes()) {
        hash = (hash ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    let domain = email.rsplit('@').next().filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_graphic()));
    format!("<{hash:016x}.{nid:x}@{}>", domain.unwrap_or("pst-archive.local"))
}

fn attachments(p: &Props, counters: &Counters, depth: usize) -> Vec<Attachment> {
    let mut out = Vec::new();
    let nodes: Vec<&Node> = p.subnodes().iter().filter(|n| n.kind() == KIND_ATTACHMENT).collect();
    let listed = p.subnodes().iter().find(|n| n.nid == NID_ATTACHMENT_TABLE).and_then(|n| Table::row_ids(p.pst(), n));
    // Attachments listed in the table but absent from the file, or hidden by a damaged subnode tree
    let missing = listed.iter().flatten().filter(|id| !nodes.iter().any(|n| n.nid == **id)).count();
    let missing = missing.max(usize::from(!p.subnodes_complete()));
    counters.failed_attachments.fetch_add(missing as u64, Relaxed);
    for (i, node) in nodes.into_iter().enumerate() {
        match attachment(p, node, i, counters, depth) {
            Ok(Some(a)) => {
                counters.attachments.fetch_add(1, Relaxed);
                if let Content::File { data, .. } = &a.content {
                    counters.attachment_bytes.fetch_add(data.len() as u64, Relaxed);
                }
                out.push(a);
            }
            Ok(None) => {
                counters.linked_attachments.fetch_add(1, Relaxed);
            }
            Err(()) => {
                counters.failed_attachments.fetch_add(1, Relaxed);
            }
        }
    }
    out
}

/// `Ok(None)` for links without content
fn attachment(m: &Props, node: &Node, i: usize, counters: &Counters, depth: usize) -> Result<Option<Attachment>, ()> {
    let mut p = Props::open(m.pst(), node).ok_or(())?;
    p.charset = m.charset;
    let mut name =
        [0x3707, 0x3704, 0x3001].iter().map(|&id| p.string(id)).find(|s| !s.trim().is_empty()).unwrap_or_default();
    let method = p.int(0x3705).unwrap_or(1);

    if method == 5 {
        if depth >= MAX_NESTING {
            return Err(());
        }
        let nid = p.bytes(0x3701).and_then(|b| u32_at(&b, 0)).ok_or(())?;
        let inner = p.subnodes().iter().find(|n| n.nid == nid).ok_or(())?;
        let inner = Message::read_embedded(m.pst(), inner, counters, depth).ok_or(())?;
        let name = format!("{}.eml", sanitize(if name.is_empty() { &inner.subject } else { &name }));
        return Ok(Some(Attachment { name, content: Content::Message(Box::new(inner)) }));
    }

    let data = match p.kind(0x3701) {
        Some(T_OBJECT) => {
            // An OLE object: the value refers to the subnode with its storage
            let nid = p.bytes(0x3701).and_then(|b| u32_at(&b, 0)).ok_or(())?;
            let inner = p.subnodes().iter().find(|n| n.nid == nid).ok_or(())?;
            m.pst().read(inner.data).ok_or(())?.bytes
        }
        Some(_) => p.bytes(0x3701).ok_or(())?,
        None if matches!(method, 2..=4 | 7) => return Ok(None),
        None => Vec::new(), // an empty file
    };
    // Only the last path component is wanted
    name = sanitize(name.rsplit(['/', '\\']).next().unwrap_or(""));
    if name.is_empty() {
        let ext = match &data[..] {
            [b'%', b'P', b'D', b'F', ..] => "pdf",
            [0xff, 0xd8, ..] => "jpg",
            [0x89, b'P', b'N', b'G', ..] => "png",
            _ => "bin",
        };
        name = format!("attachment_{}.{ext}", i + 1);
    }
    let mut mime = p.string(0x370E).trim().to_ascii_lowercase();
    let token = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b));
    let valid = mime.split_once('/').is_some_and(|(a, b)| token(a) && token(b));
    // Composite types would need a different transfer encoding, and generic ones are worth a guess
    if !valid || mime.starts_with("multipart/") || mime.starts_with("message/") || mime == "application/octet-stream" {
        mime = mime_guess::from_path(&name).first_raw().unwrap_or("application/octet-stream").to_owned();
        if mime.starts_with("message/") || mime.starts_with("multipart/") {
            mime = "application/octet-stream".into();
        }
    }
    let cid = text::clean(&p.string(0x3712)).trim_matches(['<', '>']).to_owned();
    Ok(Some(Attachment { name, content: Content::File { data, mime, cid } }))
}

/// Make a file name valid on every platform.
pub fn sanitize(name: &str) -> String {
    let s: String =
        name.trim().chars().map(|c| if c.is_control() || "\\/*?:\"<>|".contains(c) { '_' } else { c }).collect();
    // Windows drops trailing dots and spaces
    let mut s = s.trim_end_matches(['.', ' ']).to_owned();
    // File systems allow 255 bytes; leave room for suffixes, and keep the extension
    const MAX: usize = 200;
    if s.len() > MAX {
        let ext = s.rfind('.').filter(|&i| s.len() - i <= 16).map(|i| s[i..].to_owned()).unwrap_or_default();
        let mut n = MAX - ext.len();
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
        s.push_str(&ext);
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if device {
        format!("_{s}")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(sanitize("a:b?.txt "), "a_b_.txt");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("COM1"), "_COM1");
        assert_eq!(sanitize("console.txt"), "console.txt");
        assert_eq!(sanitize("..."), "");
        let long = sanitize(&format!("{}.pdf", "ř".repeat(300)));
        assert!(long.len() <= 200 && long.ends_with(".pdf"));
    }

    #[test]
    fn filetimes() {
        assert_eq!(filetime(116_444_736_000_000_000).unwrap().to_rfc3339(), "1970-01-01T00:00:00+00:00");
        assert_eq!(filetime(133_000_000_000_000_000).unwrap().to_rfc3339(), "2022-06-18T04:26:40+00:00");
        assert!(filetime(u64::MAX).is_none() || filetime(u64::MAX).is_some()); // must not panic
    }
}
