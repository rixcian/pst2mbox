//! Builds small PST files from scratch.
#![allow(dead_code)]

#[path = "../../src/tables.rs"]
mod tables;

use std::fs;
use std::path::PathBuf;

// ---------------------------------------------------------------- PST writer

fn crc(data: &[u8]) -> u32 {
    let mut c = 0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    c
}

pub struct Builder {
    ansi: bool,
    crypt: u8,
    file: Vec<u8>,
    /// bid, offset, size
    blocks: Vec<(u64, u64, u16)>,
    /// nid, data, sub, parent
    nodes: Vec<(u32, u64, u64, u32)>,
    next_bid: u64,
}

pub enum V {
    Str(&'static str),
    Str8(&'static [u8]),
    Bin(Vec<u8>),
    /// Object: reference to a subnode
    Obj(u32),
    Int(u32),
    Time(u64),
}

type Sub = (u32, u64, u64);

impl Builder {
    fn new(ansi: bool, crypt: u8) -> Self {
        Builder { ansi, crypt, file: vec![0; 0x4400], blocks: vec![], nodes: vec![], next_bid: 4 }
    }

    fn id(&self, out: &mut Vec<u8>, v: u64) {
        out.extend_from_slice(&v.to_le_bytes()[..if self.ansi { 4 } else { 8 }]);
    }

    fn raw_block(&mut self, bid: u64, data: Vec<u8>) -> u64 {
        assert!(data.len() <= 8176);
        let offset = self.file.len() as u64;
        let trailer = if self.ansi { 12 } else { 16 };
        let slot = (data.len() + trailer).next_multiple_of(64);
        self.file.extend_from_slice(&data);
        self.file.resize(offset as usize + slot - trailer, 0);
        self.file.extend_from_slice(&(data.len() as u16).to_le_bytes());
        self.file.extend_from_slice(&[0, 0]);
        if self.ansi {
            self.file.extend_from_slice(&(bid as u32).to_le_bytes());
            self.file.extend_from_slice(&crc(&data).to_le_bytes());
        } else {
            self.file.extend_from_slice(&crc(&data).to_le_bytes());
            self.file.extend_from_slice(&bid.to_le_bytes());
        }
        self.blocks.push((bid, offset, data.len() as u16));
        bid
    }

    fn bid(&mut self, internal: bool) -> u64 {
        self.next_bid += 4;
        self.next_bid | if internal { 2 } else { 0 }
    }

    /// Store data, as a tree of blocks if necessary
    fn data(&mut self, data: &[u8]) -> u64 {
        let leaves: Vec<u64> = data
            .chunks(8000)
            .map(|c| {
                let bid = self.bid(false);
                let encoded = match self.crypt {
                    1 => c.iter().map(|&b| tables::R[b as usize]).collect(),
                    2 => cyclic(bid as u32, c),
                    _ => c.to_vec(),
                };
                self.raw_block(bid, encoded)
            })
            .collect();
        if leaves.len() == 1 {
            return leaves[0];
        }
        let mut x = vec![1, 1];
        x.extend_from_slice(&(leaves.len() as u16).to_le_bytes());
        x.extend_from_slice(&(data.len() as u32).to_le_bytes());
        leaves.iter().for_each(|&l| self.id(&mut x, l));
        let bid = self.bid(true);
        self.raw_block(bid, x)
    }

    fn subnodes(&mut self, subs: &[Sub]) -> u64 {
        if subs.is_empty() {
            return 0;
        }
        let mut b = vec![2, 0];
        b.extend_from_slice(&(subs.len() as u16).to_le_bytes());
        if !self.ansi {
            b.extend_from_slice(&[0; 4]);
        }
        for &(nid, data, sub) in subs {
            self.id(&mut b, nid as u64);
            self.id(&mut b, data);
            self.id(&mut b, sub);
        }
        let bid = self.bid(true);
        self.raw_block(bid, b)
    }

    /// Property context; values too large for the heap go into subnodes. Returns (data, sub).
    fn props(&mut self, props: &[(u16, V)], mut subs: Vec<Sub>) -> (u64, u64) {
        let mut items: Vec<Vec<u8>> = vec![vec![0xB5, 2, 6, 0, 0x40, 0, 0, 0], vec![]];
        let mut records = vec![];
        for (id, v) in props {
            let (kind, bytes) = match v {
                V::Int(i) => (3u16, Err(*i)),
                V::Str(s) => (0x1f, Ok(utf16(s))),
                V::Str8(s) => (0x1e, Ok(s.to_vec())),
                V::Bin(b) => (0x102, Ok(b.clone())),
                V::Time(t) => (0x40, Ok(t.to_le_bytes().to_vec())),
                V::Obj(nid) => (0x0d, Ok([nid.to_le_bytes(), [0; 4]].concat())),
            };
            let value = match bytes {
                Err(i) => i,
                Ok(b) if b.is_empty() => 0,
                Ok(b) if b.len() > 2000 => {
                    let nid = 0x8000 | (*id as u32) << 16 >> 11 | 0x1f;
                    let data = self.data(&b);
                    subs.push((nid, data, 0));
                    nid
                }
                Ok(b) => {
                    items.push(b);
                    (items.len() as u32) << 5
                }
            };
            records.extend_from_slice(&id.to_le_bytes());
            records.extend_from_slice(&kind.to_le_bytes());
            records.extend_from_slice(&value.to_le_bytes());
        }
        items[1] = records;
        (self.data(&heap(0xBC, &items)), self.subnodes(&subs))
    }

    /// Contents table without columns: only the row index matters
    fn contents(&mut self, nids: &[u32]) -> u64 {
        let items = self.table_items(&[], nids, 0, vec![]);
        self.data(&heap(0x7C, &items))
    }

    fn table_items(&self, columns: &[u8], ids: &[u32], row_size: u16, rows: Vec<u8>) -> Vec<Vec<u8>> {
        let mut info = vec![0x7C, (columns.len() / 8) as u8];
        for end in [row_size - row_size.min(1), row_size - row_size.min(1), row_size - row_size.min(1), row_size] {
            info.extend_from_slice(&end.to_le_bytes());
        }
        let rows_hid = if rows.is_empty() { 0u32 } else { 4 << 5 };
        for hid in [2u32 << 5, rows_hid, 0] {
            info.extend_from_slice(&hid.to_le_bytes());
        }
        info.extend_from_slice(columns);
        let mut index = vec![];
        for (i, id) in ids.iter().enumerate() {
            index.extend_from_slice(&id.to_le_bytes());
            index.extend_from_slice(&(i as u32).to_le_bytes()[..if self.ansi { 2 } else { 4 }]);
        }
        let header = vec![0xB5, 4, if self.ansi { 2 } else { 4 }, 0, 3 << 5, 0, 0, 0];
        vec![info, header, index, rows]
    }

    /// (type, name, SMTP address)
    fn recipients(&mut self, list: &[(u32, &str, &str)]) -> u64 {
        let mut columns = vec![];
        for (tag, offset, bit) in [(0x0C15_0003u32, 0u16, 0u8), (0x3001_001F, 4, 1), (0x39FE_001F, 8, 2)] {
            columns.extend_from_slice(&tag.to_le_bytes());
            columns.extend_from_slice(&offset.to_le_bytes());
            columns.extend_from_slice(&[4, bit]);
        }
        let mut strings = vec![];
        let mut rows = vec![];
        for (kind, name, email) in list {
            rows.extend_from_slice(&kind.to_le_bytes());
            for s in [name, email] {
                strings.push(utf16(s));
                rows.extend_from_slice(&((4 + strings.len() as u32) << 5).to_le_bytes());
            }
            rows.push(0b1110_0000);
        }
        let ids: Vec<u32> = (0..list.len() as u32).collect();
        let mut items = self.table_items(&columns, &ids, 13, rows);
        items.extend(strings);
        self.data(&heap(0x7C, &items))
    }

    fn node(&mut self, nid: u32, (data, sub): (u64, u64), parent: u32) {
        self.nodes.push((nid, data, sub, parent));
    }

    fn page(&mut self, kind: u8, level: u8, entry: usize, entries: &[Vec<u8>]) -> u64 {
        let offset = self.file.len() as u64;
        let mut p = entries.concat();
        let meta = if self.ansi { 496 } else { 488 };
        assert!(p.len() <= meta);
        p.resize(meta, 0);
        p.extend_from_slice(&[entries.len() as u8, (meta / entry) as u8, entry as u8, level]);
        if !self.ansi {
            p.extend_from_slice(&[0; 4]);
        }
        p.extend_from_slice(&[kind, kind, 0, 0]);
        p.resize(512, 0);
        self.file.extend_from_slice(&p);
        offset
    }

    /// Two-level tree
    fn tree(&mut self, kind: u8, entry: usize, entries: Vec<(u64, Vec<u8>)>) -> u64 {
        let mut children = vec![];
        for chunk in entries.chunks(5) {
            let leaf: Vec<Vec<u8>> = chunk.iter().map(|e| e.1.clone()).collect();
            let offset = self.page(kind, 0, entry, &leaf);
            let mut e = vec![];
            for v in [chunk[0].0, 0, offset] {
                self.id(&mut e, v);
            }
            children.push(e);
        }
        let size = children[0].len();
        self.page(kind, 1, size, &children)
    }

    fn finish(mut self) -> Vec<u8> {
        self.file.resize(self.file.len().next_multiple_of(512), 0);
        let mut blocks = std::mem::take(&mut self.blocks);
        blocks.sort_by_key(|b| b.0 & !1);
        let entries = blocks
            .iter()
            .map(|&(bid, offset, size)| {
                let mut e = vec![];
                self.id(&mut e, bid);
                self.id(&mut e, offset);
                e.extend_from_slice(&size.to_le_bytes());
                e.extend_from_slice(&[2, 0]);
                e.resize(if self.ansi { 12 } else { 24 }, 0);
                (bid, e)
            })
            .collect();
        let bbt = self.tree(0x80, if self.ansi { 12 } else { 24 }, entries);
        let mut nodes = std::mem::take(&mut self.nodes);
        nodes.sort();
        let entries = nodes
            .iter()
            .map(|&(nid, data, sub, parent)| {
                let mut e = vec![];
                for v in [nid as u64, data, sub, parent as u64] {
                    self.id(&mut e, v);
                }
                (nid as u64, e)
            })
            .collect();
        let nbt = self.tree(0x81, if self.ansi { 16 } else { 32 }, entries);
        let f = &mut self.file;
        f[..4].copy_from_slice(b"!BDN");
        f[8..10].copy_from_slice(b"SM");
        f[10] = if self.ansi { 14 } else { 23 };
        if self.ansi {
            f[188..192].copy_from_slice(&(nbt as u32).to_le_bytes());
            f[196..200].copy_from_slice(&(bbt as u32).to_le_bytes());
            f[461] = self.crypt;
        } else {
            f[224..232].copy_from_slice(&nbt.to_le_bytes());
            f[240..248].copy_from_slice(&bbt.to_le_bytes());
            f[513] = self.crypt;
        }
        self.file
    }
}

fn cyclic(key: u32, data: &[u8]) -> Vec<u8> {
    let mut key = (key ^ key >> 16) as u16;
    let mut out = vec![];
    for &b in data {
        let (lo, hi) = (key as u8, (key >> 8) as u8);
        let b = tables::S[tables::R[b.wrapping_add(lo) as usize].wrapping_add(hi) as usize];
        out.push(tables::I[b.wrapping_sub(hi) as usize].wrapping_sub(lo));
        key = key.wrapping_add(1);
    }
    out
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Single-block heap whose root is the first item
fn heap(signature: u8, items: &[Vec<u8>]) -> Vec<u8> {
    let mut h = vec![0, 0, 0xEC, signature, 0x20, 0, 0, 0, 0, 0, 0, 0];
    let mut offsets = vec![];
    for i in items {
        offsets.push(h.len() as u16);
        h.extend_from_slice(i);
    }
    offsets.push(h.len() as u16);
    if h.len() % 2 == 1 {
        h.push(0);
    }
    let map = h.len() as u16;
    h[..2].copy_from_slice(&map.to_le_bytes());
    h.extend_from_slice(&(items.len() as u16).to_le_bytes());
    h.extend_from_slice(&[0, 0]);
    offsets.iter().for_each(|o| h.extend_from_slice(&o.to_le_bytes()));
    h
}

const T2020: u64 = 132_223_104_000_000_000; // 2020-01-01
const DAY: u64 = 864_000_000_000;

pub fn big_file() -> Vec<u8> {
    (0..30_000u32).map(|i| (i * 31 % 251) as u8).collect()
}

/// Inbox: a received mail with attachments and an RTF mail with a forwarded one. Sent: a mail without
/// transport headers. Broken: a folder with a damaged message table. Plus one orphan.
pub fn sample(ansi: bool, crypt: u8, with_unreadable: bool) -> Vec<u8> {
    let mut b = Builder::new(ansi, crypt);
    for (nid, name) in [(0x122, ""), (0x8022, "Inbox"), (0x8042, "Odeslaná/pošta"), (0x8062, "Broken")] {
        let p = b.props(&[(0x3001, V::Str(name))], vec![]);
        b.node(nid, p, 0x122);
    }

    // Received mail
    let file =
        b.props(&[(0x3701, V::Bin(big_file())), (0x3705, V::Int(1)), (0x3707, V::Str("C:\\dir\\přehled.pdf"))], vec![]);
    let image = b.props(
        &[(0x3701, V::Bin(b"\x89PNG....".to_vec())), (0x3704, V::Str("logo.png")), (0x3712, V::Str("logo@1"))],
        vec![],
    );
    let headers = "Received: x\r\nFrom: =?utf-8?q?Ji=C5=99=C3=AD?= <jiri@example.cz>\r\nTo: \"Doe, John\" <john@example.com>,\r\n\
                   \tpetr@example.cz\r\nMessage-ID: <orig-1@example.cz>\r\nSubject: =?iso-8859-2?Q?P=F8=EDloha?=\r\n\r\nSubject: inner\r\n";
    let p = b.props(
        &[
            (0x007D, V::Str(headers)),
            (0x0E06, V::Time(T2020)),
            (0x1000, V::Str("Dobrý den\r\nFrom here on\r\n")),
            (0x1013, V::Bin(b"<p>Dobr\xfd <img src=\"cid:logo@1\"></p>".to_vec())),
            (0x3FDE, V::Int(1250)),
        ],
        vec![(0x8025, file.0, file.1), (0x8045, image.0, image.1)],
    );
    b.node(0x200004, p, 0x8022);

    // RTF mail with an attached message
    let inner = b.props(
        &[(0x0037, V::Str("\u{1}\u{5}FW: Inner")), (0x1000, V::Str("inner body")), (0x0E06, V::Time(T2020 - DAY))],
        vec![],
    );
    let att = b.props(
        &[(0x3701, V::Obj(0x200024)), (0x3705, V::Int(5)), (0x3001, V::Str("Inner"))],
        vec![(0x200024, inner.0, inner.1)],
    );
    let rtf = br"{\rtf1\ansi\ansicpg1250 Ahoj \u-10179?\u-8975? sv\'ecte\par}";
    let mut mela = vec![];
    for v in [rtf.len() as u32 + 12, rtf.len() as u32, 0x414C_454D, 0] {
        mela.extend_from_slice(&v.to_le_bytes());
    }
    mela.extend_from_slice(rtf);
    let p = b.props(
        &[
            (0x0037, V::Str8(b"P\xf8edm\xect")),
            (0x3FFD, V::Int(1250)),
            (0x0C1A, V::Str("Karel IV")),
            (0x0C1F, V::Str("/O=ORG/CN=RECIPIENTS/CN=KAREL")),
            (0x1009, V::Bin(mela)),
            (0x0E06, V::Time(T2020 + 10 * DAY + 5)),
        ],
        vec![(0x8025, att.0, att.1)],
    );
    b.node(0x200044, p, 0x8022);
    let mut inbox = vec![0x200044, 0x200004];
    if with_unreadable {
        b.node(0x2000A4, (0x7FF0, 0), 0x8022);
        inbox.push(0x2000A4);
    }
    let t = b.contents(&inbox);
    b.node(0x802E, (t, 0), 0x8022);

    // Sent mail
    let r = b.recipients(&[
        (1, "Alice", "alice@example.com"),
        (2, "Žofie", "zofie@example.cz"),
        (3, "", "bcc@example.com"),
    ]);
    let p = b.props(
        &[
            (0x0037, V::Str("Sent, \"quoted\"")),
            (0x0039, V::Time(T2020 + 20 * DAY)),
            (0x1000, V::Str("needle")),
            (0x5D01, V::Str("me@example.com")),
            (0x0C1A, V::Str("Me")),
        ],
        vec![(0x692, r, 0)],
    );
    b.node(0x200064, p, 0x8042);
    let t = b.contents(&[0x200064]);
    b.node(0x804E, (t, 0), 0x8042);

    // Damaged folder and orphan
    for (nid, subject, parent) in [(0x200084, "Rescued", 0x8062), (0x2000C4, "Orphan", 0x9992)] {
        let p = b.props(&[(0x0037, V::Str(subject)), (0x0E06, V::Time(T2020))], vec![]);
        b.node(nid, p, parent);
    }
    let garbage = b.data(b"garbage");
    b.node(0x806E, (garbage, 0), 0x8062);
    b.finish()
}

// ---------------------------------------------------------------- helpers

pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("pst2mbox-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    pub fn pst(&self, data: &[u8]) -> PathBuf {
        let p = self.0.join("in.pst");
        fs::write(&p, data).unwrap();
        p
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
