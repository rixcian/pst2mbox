//! Writes a large Unicode PST that is deliberately hard to convert, for benchmarks:
//!
//!     cargo run --release --example hard_pst -- hard.pst [MESSAGES, default 60000]
//!
//! - "high" (cyclic) encryption, which has to be undone byte by byte
//! - most bodies exist only as compressed RTF: plain with many escapes, or HTML wrapped in RTF
//! - 8-bit text in Czech, Russian, Japanese and Chinese code pages
//! - messages attached to messages, up to four deep
//! - many tiny attachments, some of 1-20 MB, all incompressible
//! - mail without internet headers, with up to 250 recipients and Exchange-internal senders
//! - 400 nested folders whose messages are scattered over the whole file
//!
//! The result is the same on every run. It is not damaged: nothing should be reported as unreadable.

#[allow(dead_code)]
#[path = "../src/tables.rs"]
mod tables;

use encoding_rs::{Encoding, GB18030, KOI8_R, SHIFT_JIS, WINDOWS_1250};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};

type Result<T> = std::io::Result<T>;
/// Block ids of a node's data and subnodes
type Refs = (u64, u64);
type Sub = (u32, u64, u64);

const LEAF: usize = 8176;

fn crc(data: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new_with_initial(u32::MAX);
    h.update(data);
    !h.finalize()
}

fn cyclic(key: u32, data: &mut [u8]) {
    let mut key = (key ^ key >> 16) as u16;
    for b in data {
        let [lo, hi] = key.to_le_bytes();
        let x = tables::S[tables::R[b.wrapping_add(lo) as usize].wrapping_add(hi) as usize];
        *b = tables::I[x.wrapping_sub(hi) as usize].wrapping_sub(lo);
        key = key.wrapping_add(1);
    }
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 32) as usize) % n
    }
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo)
    }
    fn pick<'a, T: ?Sized>(&mut self, of: &[&'a T]) -> &'a T {
        of[self.below(of.len())]
    }
}

// ---------------------------------------------------------------- PST structures

#[derive(Default)]
struct Heap {
    blocks: Vec<Vec<Vec<u8>>>,
    used: usize,
}

impl Heap {
    /// Returns the heap id
    fn add(&mut self, item: Vec<u8>) -> u32 {
        assert!(!item.is_empty() && item.len() <= 3580);
        let size = item.len() + 2;
        if self.blocks.is_empty() || self.used + size > 7900 {
            self.blocks.push(vec![]);
            self.used = 0;
        }
        self.used += size;
        let block = self.blocks.len() - 1;
        self.blocks[block].push(item);
        (block as u32) << 16 | (self.blocks[block].len() as u32) << 5
    }

    fn set(&mut self, hid: u32, item: Vec<u8>) {
        let old = &mut self.blocks[(hid >> 16) as usize][(hid as u16 >> 5) as usize - 1];
        assert_eq!(old.len(), item.len());
        *old = item;
    }

    fn finish(self, signature: u8, root: u32) -> Vec<Vec<u8>> {
        assert!(self.blocks.len() <= 8, "larger heaps need fill level maps");
        let mut out = vec![];
        for (i, items) in self.blocks.iter().enumerate() {
            let mut h = vec![0, 0];
            if i == 0 {
                h.extend_from_slice(&[0xEC, signature]);
                h.extend_from_slice(&root.to_le_bytes());
                h.extend_from_slice(&[0; 4]);
            }
            let mut offsets = vec![];
            for item in items {
                offsets.push(h.len() as u16);
                h.extend_from_slice(item);
            }
            offsets.push(h.len() as u16);
            h.resize(h.len().next_multiple_of(2), 0);
            let map = h.len() as u16;
            h[..2].copy_from_slice(&map.to_le_bytes());
            h.extend_from_slice(&(items.len() as u16).to_le_bytes());
            h.extend_from_slice(&[0, 0]);
            offsets.iter().for_each(|o| h.extend_from_slice(&o.to_le_bytes()));
            out.push(h);
        }
        out
    }
}

enum V {
    Str(String),
    Str8(Vec<u8>),
    Bin(Vec<u8>),
    /// Data that is already stored
    Stored(u64),
    /// Subnode and size
    Obj(u32, u32),
    Int(u32),
    Bool(bool),
    Time(u64),
}

struct Writer {
    file: BufWriter<File>,
    pos: u64,
    /// bid, offset, size
    blocks: Vec<(u64, u64, u16)>,
    /// nid, data, sub, parent
    nodes: Vec<(u32, u64, u64, u32)>,
    next_bid: u64,
}

impl Writer {
    fn block(&mut self, internal: bool, mut data: Vec<u8>) -> Result<u64> {
        assert!(data.len() <= LEAF);
        self.next_bid += 4;
        let bid = self.next_bid | if internal { 2 } else { 0 };
        if !internal {
            cyclic(bid as u32, &mut data);
        }
        let size = data.len();
        let sum = crc(&data);
        let slot = (size + 16).next_multiple_of(64);
        data.resize(slot - 16, 0);
        data.extend_from_slice(&(size as u16).to_le_bytes());
        data.extend_from_slice(&signature(self.pos, bid).to_le_bytes());
        data.extend_from_slice(&sum.to_le_bytes());
        data.extend_from_slice(&bid.to_le_bytes());
        self.file.write_all(&data)?;
        self.blocks.push((bid, self.pos, size as u16));
        self.pos += slot as u64;
        Ok(bid)
    }

    fn data(&mut self, data: &[u8]) -> Result<u64> {
        self.data_blocks(data.chunks(LEAF).map(<[u8]>::to_vec).collect())
    }

    fn data_blocks(&mut self, blocks: Vec<Vec<u8>>) -> Result<u64> {
        let mut level = 0;
        let mut ids = vec![];
        for b in blocks {
            let size = b.len();
            ids.push((self.block(false, b)?, size));
        }
        while ids.len() > 1 {
            level += 1;
            assert!(level <= 2);
            let mut parents = vec![];
            for chunk in ids.chunks(1021) {
                let size: usize = chunk.iter().map(|c| c.1).sum();
                let mut x = vec![1, level];
                x.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
                x.extend_from_slice(&(size as u32).to_le_bytes());
                chunk.iter().for_each(|c| x.extend_from_slice(&c.0.to_le_bytes()));
                parents.push((self.block(true, x)?, size));
            }
            ids = parents;
        }
        Ok(ids[0].0)
    }

    fn subnodes(&mut self, mut subs: Vec<Sub>) -> Result<u64> {
        if subs.is_empty() {
            return Ok(0);
        }
        subs.sort();
        let mut b = vec![2, 0];
        b.extend_from_slice(&(subs.len() as u16).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        for (nid, data, sub) in subs {
            for v in [nid as u64, data, sub] {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        self.block(true, b)
    }

    /// Property context
    fn props(&mut self, mut props: Vec<(u16, V)>, mut subs: Vec<Sub>) -> Result<Refs> {
        props.sort_by_key(|p| p.0);
        let mut heap = Heap::default();
        let header = heap.add(vec![0; 8]);
        let index = heap.add(vec![0; props.len() * 8]);
        let mut records = vec![];
        for (id, v) in props {
            let (kind, value) = match v {
                V::Int(i) => (3u16, Err(i)),
                V::Bool(b) => (0x0b, Err(b as u32)),
                V::Str(s) => (0x1f, Ok(utf16(&s))),
                V::Str8(s) => (0x1e, Ok(s)),
                V::Bin(b) => (0x102, Ok(b)),
                V::Time(t) => (0x40, Ok(t.to_le_bytes().to_vec())),
                V::Obj(nid, size) => (0x0d, Ok([nid.to_le_bytes(), size.to_le_bytes()].concat())),
                V::Stored(bid) => {
                    let nid = (id as u32) << 5 | 0x1f;
                    subs.push((nid, bid, 0));
                    (0x102, Err(nid))
                }
            };
            let value = match value {
                Err(i) => i,
                Ok(b) if b.is_empty() => 0,
                Ok(b) if b.len() > 2000 => {
                    let nid = (id as u32) << 5 | 0x1f;
                    let bid = self.data(&b)?;
                    subs.push((nid, bid, 0));
                    nid
                }
                Ok(b) => heap.add(b),
            };
            records.extend_from_slice(&id.to_le_bytes());
            records.extend_from_slice(&kind.to_le_bytes());
            records.extend_from_slice(&value.to_le_bytes());
        }
        heap.set(index, records);
        heap.set(header, [&[0xB5, 2, 6, 0][..], &index.to_le_bytes()].concat());
        Ok((self.data_blocks(heap.finish(0xBC, header))?, self.subnodes(subs)?))
    }

    /// Table context. Every row consists of its id and one 4-byte value per column.
    fn table(&mut self, columns: &[u32], rows: &[(u32, Vec<Cell>)]) -> Result<Refs> {
        let mut heap = Heap::default();
        // Row id and row version come first, as in every table written by Outlook
        let mut tags: Vec<(u32, u16, u8)> = vec![(0x67F2_0003, 0, 0), (0x67F3_0003, 4, 1)];
        tags.extend(columns.iter().enumerate().map(|(i, &t)| (t, 8 + 4 * i as u16, 2 + i as u8)));
        let fixed = 4 * tags.len() as u16;
        let bitmap = tags.len().div_ceil(8);
        let row_size = fixed + bitmap as u16;
        let present = (0..bitmap).map(|i| match tags.len() - 8 * i {
            n if n >= 8 => 0xFF,
            n => !(0xFFu8 >> n),
        });
        let present: Vec<u8> = present.collect();
        let info = heap.add(vec![0; 22 + 8 * tags.len()]);
        let header = heap.add(vec![0; 8]);
        let mut index = vec![];
        let mut cells = vec![];
        for (i, (id, values)) in rows.iter().enumerate() {
            index.extend_from_slice(&id.to_le_bytes());
            index.extend_from_slice(&(i as u32).to_le_bytes());
            cells.extend_from_slice(&id.to_le_bytes());
            cells.extend_from_slice(&(i as u32 + 1).to_le_bytes());
            assert_eq!(values.len(), columns.len());
            for v in values {
                let v = match v {
                    Cell::Int(i) => *i,
                    Cell::Str(s) if s.is_empty() => 0,
                    Cell::Str(s) => heap.add(utf16(s)),
                };
                cells.extend_from_slice(&v.to_le_bytes());
            }
            cells.extend_from_slice(&present);
        }
        let index_hid = if rows.is_empty() { 0 } else { heap.add(index) };
        heap.set(header, [&[0xB5, 4, 4, 0][..], &index_hid.to_le_bytes()].concat());
        let mut subs = vec![];
        let rows_id = match cells.len() {
            0 => 0,
            n if n <= 3500 => heap.add(cells),
            _ => {
                // Rows never span blocks; the unused end of a block is padding
                let blocks = cells.chunks(LEAF / row_size as usize * row_size as usize);
                let mut blocks: Vec<Vec<u8>> = blocks.map(<[u8]>::to_vec).collect();
                let last = blocks.len() - 1;
                blocks[..last].iter_mut().for_each(|b| b.resize(LEAF, 0));
                subs.push((0x81F, self.data_blocks(blocks)?, 0));
                0x81F
            }
        };
        let mut t = vec![0x7C, tags.len() as u8];
        for end in [fixed, fixed, fixed, row_size] {
            t.extend_from_slice(&end.to_le_bytes());
        }
        for id in [header, rows_id, 0] {
            t.extend_from_slice(&id.to_le_bytes());
        }
        tags.sort();
        for (tag, offset, bit) in tags {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&offset.to_le_bytes());
            t.extend_from_slice(&[4, bit]);
        }
        heap.set(info, t);
        Ok((self.data_blocks(heap.finish(0x7C, info))?, self.subnodes(subs)?))
    }

    fn node(&mut self, nid: u32, r: Refs, parent: u32) {
        self.nodes.push((nid, r.0, r.1, parent));
    }

    /// B-tree of pages; returns the root's (bid, offset)
    fn tree(&mut self, kind: u8, mut entries: Vec<(u64, Vec<u8>)>) -> Result<(u64, u64)> {
        for level in 0.. {
            let size = entries[0].1.len();
            let max = 488 / size;
            let mut parents = vec![];
            for chunk in entries.chunks(max) {
                self.next_bid += 4;
                let bid = self.next_bid;
                let mut p: Vec<u8> = chunk.iter().flat_map(|e| e.1.iter().copied()).collect();
                p.resize(488, 0);
                p.extend_from_slice(&[chunk.len() as u8, max as u8, size as u8, level, 0, 0, 0, 0]);
                let sum = crc(&p);
                p.extend_from_slice(&[kind, kind]);
                p.extend_from_slice(&signature(self.pos, bid).to_le_bytes());
                p.extend_from_slice(&sum.to_le_bytes());
                p.extend_from_slice(&bid.to_le_bytes());
                self.file.write_all(&p)?;
                let e = [chunk[0].0, bid, self.pos].iter().flat_map(|v| v.to_le_bytes()).collect();
                parents.push((chunk[0].0, e, bid, self.pos));
                self.pos += 512;
            }
            if let [(_, _, bid, pos)] = parents[..] {
                return Ok((bid, pos));
            }
            entries = parents.into_iter().map(|p| (p.0, p.1)).collect();
        }
        unreachable!()
    }

    fn finish(mut self) -> Result<u64> {
        let pad = self.pos.next_multiple_of(512) - self.pos;
        self.file.write_all(&vec![0; pad as usize])?;
        self.pos += pad;
        let entries = std::mem::take(&mut self.blocks).into_iter().map(|(bid, offset, size)| {
            let mut e = [bid.to_le_bytes(), offset.to_le_bytes()].concat();
            e.extend_from_slice(&size.to_le_bytes());
            e.extend_from_slice(&[2, 0, 0, 0, 0, 0]);
            (bid, e)
        });
        let entries = entries.collect(); // already sorted
        let bbt = self.tree(0x80, entries)?;
        let mut nodes = std::mem::take(&mut self.nodes);
        nodes.sort();
        let entries = nodes.into_iter().map(|(nid, data, sub, parent)| {
            (nid as u64, [nid as u64, data, sub, parent as u64].iter().flat_map(|v| v.to_le_bytes()).collect())
        });
        let entries = entries.collect();
        let nbt = self.tree(0x81, entries)?;

        let mut h = vec![0u8; 564];
        let mut put = |o: usize, b: &[u8]| h[o..o + b.len()].copy_from_slice(b);
        put(0, b"!BDN");
        put(8, b"SM");
        put(10, &23u16.to_le_bytes());
        put(12, &19u16.to_le_bytes());
        put(14, &[1, 1]);
        put(32, &(self.next_bid + 4).to_le_bytes());
        put(184, &self.pos.to_le_bytes());
        put(216, &nbt.0.to_le_bytes());
        put(224, &nbt.1.to_le_bytes());
        put(232, &bbt.0.to_le_bytes());
        put(240, &bbt.1.to_le_bytes());
        put(256, &[0xFF; 256]);
        put(512, &[0x80, 2]);
        put(516, &(self.next_bid + 4).to_le_bytes());
        let partial = crc(&h[8..8 + 471]);
        h[4..8].copy_from_slice(&partial.to_le_bytes());
        let full = crc(&h[8..8 + 516]);
        h[524..528].copy_from_slice(&full.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&h)?;
        self.file.flush()?;
        Ok(self.pos)
    }
}

enum Cell {
    Int(u32),
    Str(String),
}

fn signature(offset: u64, bid: u64) -> u16 {
    let x = offset as u32 ^ bid as u32;
    (x >> 16) as u16 ^ x as u16
}

// ---------------------------------------------------------------- bodies

const DICTIONARY: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \
\\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \
\\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

/// Compressed RTF ([MS-OXRTFCP])
fn lzfu(data: &[u8]) -> Vec<u8> {
    let text = [DICTIONARY, data].concat();
    let mut last = vec![usize::MAX; 1 << 16];
    let hash = |i: usize| (text[i] as usize) << 8 ^ (text[i + 1] as usize) << 4 ^ text[i + 2] as usize;
    (0..DICTIONARY.len()).filter(|i| i + 2 < text.len()).for_each(|i| last[hash(i)] = i);
    let mut out = vec![];
    let mut i = DICTIONARY.len();
    let mut ended = false;
    while !ended {
        let control = out.len();
        out.push(0);
        for bit in 0..8 {
            if i == text.len() {
                out[control] |= 1 << bit;
                out.extend_from_slice(&(((i % 4096) << 4) as u16).to_be_bytes());
                ended = true;
                break;
            }
            let from = if i + 2 < text.len() { last[hash(i)] } else { usize::MAX };
            let length = if from != usize::MAX && i - from < 4000 {
                (0..17.min(text.len() - i)).take_while(|&n| text[from + n] == text[i + n]).count()
            } else {
                0
            };
            let step = if length >= 2 {
                out[control] |= 1 << bit;
                out.extend_from_slice(&(((from % 4096) << 4 | (length - 2)) as u16).to_be_bytes());
                length
            } else {
                out.push(text[i]);
                1
            };
            (i..i + step).filter(|j| j + 2 < text.len()).for_each(|j| last[hash(j)] = j);
            i += step;
        }
    }
    let mut result = vec![];
    for v in [out.len() as u32 + 12, data.len() as u32, 0x7546_5A4C, crc(&out)] {
        result.extend_from_slice(&v.to_le_bytes());
    }
    result.extend(out);
    result
}

/// Name, code page, words
type Language = (&'static Encoding, u32, &'static [&'static str]);

const LANGUAGES: [Language; 4] = [
    (
        WINDOWS_1250,
        1250,
        &[
            "příliš",
            "žluťoučký",
            "kůň",
            "úpěl",
            "ďábelské",
            "ódy",
            "smlouva",
            "schůzka",
            "v",
            "pondělí",
            "děkuji",
            "řešení",
        ],
    ),
    (
        KOI8_R,
        20866,
        &["съешь", "ещё", "этих", "мягких", "французских", "булок", "договор", "и", "встреча", "спасибо", "отчёт"],
    ),
    (
        SHIFT_JIS,
        932,
        &["会議", "資料", "をお送り", "いたします", "表示", "ソフト", "予定", "確認", "よろしく", "お願い"],
    ),
    (GB18030, 54936, &["会议", "合同", "请查收", "附件", "谢谢", "项目", "报告", "时间", "确认", "您好"]),
];

fn words(rng: &mut Rng, list: &[&'static str], n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        s.push_str(if i == 0 { "" } else { " " });
        s.push_str(rng.pick(list));
        if rng.below(12) == 0 {
            s.push_str(&format!(" {}", rng.below(1_000_000)));
        }
    }
    s
}

/// Text as RTF escapes: code page bytes or UTF-16 units
fn escaped(out: &mut Vec<u8>, s: &str, encoding: &'static Encoding, unicode: bool) {
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c as u8);
        } else if unicode {
            for u in c.encode_utf16(&mut [0; 2]) {
                out.extend_from_slice(format!("\\u{}?", *u as i16).as_bytes());
            }
        } else {
            let mut one = [0; 4];
            for b in encoding.encode(c.encode_utf8(&mut one)).0.iter() {
                out.extend_from_slice(format!("\\'{b:02x}").as_bytes());
            }
        }
    }
}

fn rtf_header(codepage: u32, html: bool) -> Vec<u8> {
    let charset = match codepage {
        1250 => 238,
        20866 => 204,
        932 => 128,
        _ => 134,
    };
    // RTF knows Russian and Chinese text by the Windows code pages
    let from = if html { "\\fromhtml1" } else { "" };
    format!(
        "{{\\rtf1\\ansi\\ansicpg{codepage}{from} \\deff0{{\\fonttbl\r\n{{\\f0\\fswiss\\fcharset{charset} Arial;}}\r\n{{\\f1\\fmodern Courier New;}}}}\r\n\
         {{\\colortbl\\red0\\green0\\blue0;\\red0\\green0\\blue255;}}\r\n\\uc1\\pard\\plain\\deftab360 \\f0\\fs24 "
    )
    .into_bytes()
}

fn plain_rtf(rng: &mut Rng, size: usize) -> Vec<u8> {
    let (encoding, codepage, list) = LANGUAGES[rng.below(4)];
    let mut r = rtf_header(codepage, false);
    let mut p = 0;
    while r.len() < size {
        p += 1;
        r.extend_from_slice(rng.pick(&["{\\b ", "{\\i\\cf1 ", "{\\f0\\fs20 ", "{\\ul\\b\\i "]).as_bytes());
        let (n, unicode) = (rng.range(3, 30), rng.below(3) != 0);
        escaped(&mut r, &words(rng, list, n), encoding, unicode);
        r.extend_from_slice(b"}\\tab ");
        if p % 7 == 0 {
            escaped(&mut r, "\u{1F600}\u{1F4CE} \u{20AC}", encoding, true);
        }
        r.extend_from_slice(b"\\par\r\n");
    }
    r.push(b'}');
    r
}

/// HTML mail as Outlook stores it inside RTF
fn html_rtf(rng: &mut Rng, size: usize) -> Vec<u8> {
    let (encoding, codepage, list) = LANGUAGES[rng.below(4)];
    let mut r = rtf_header(codepage, true);
    r.extend_from_slice(b"{\\*\\htmltag19 <html>}{\\*\\htmltag34 <head>}{\\*\\htmltag161 <style>\\par\r\n");
    for i in 0..60 {
        r.extend_from_slice(
            format!("p.c{i} \\{{margin:{}px;color:#{:06x};\\}}\\par\r\n", i % 9, rng.below(1 << 24)).as_bytes(),
        );
    }
    r.extend_from_slice(b"</style>}{\\*\\htmltag41 </head>}{\\*\\htmltag50 <body>}\\htmlrtf {\\htmlrtf0 \r\n");
    while r.len() < size {
        let tag = format!(
            "{{\\*\\htmltag148 <td width={} class=\"c{}\"><a href=\"https://example.com/?id={}\">}}\\htmlrtf {{\\f0\\cf1 \\htmlrtf0 ",
            rng.below(600),
            rng.below(60),
            rng.next()
        );
        r.extend_from_slice(tag.as_bytes());
        let (n, unicode) = (rng.range(2, 12), rng.below(2) == 0);
        escaped(&mut r, &words(rng, list, n), encoding, unicode);
        r.extend_from_slice(
            b"\\htmlrtf }\\htmlrtf0 {\\*\\htmltag84 &nbsp;}\\htmlrtf \\'a0\\htmlrtf0 {\\*\\htmltag156 </a></td>}\r\n",
        );
    }
    r.extend_from_slice(b"\\htmlrtf }\\htmlrtf0 {\\*\\htmltag58 </body>}{\\*\\htmltag27 </html>}}");
    r
}

// ---------------------------------------------------------------- messages

struct Generator {
    w: Writer,
    rng: Rng,
    rtf: Vec<Vec<u8>>,
    noise: Vec<u8>,
}

const T2010: u64 = 129_067_776_000_000_000;

impl Generator {
    fn attachment_size(&mut self) -> usize {
        match self.rng.below(1000) {
            0..=2 => self.rng.range(5 << 20, 20 << 20),
            3..=60 => self.rng.range(1 << 20, 4 << 20),
            61..=400 => self.rng.range(20_000, 400_000),
            _ => self.rng.range(1, 6_000),
        }
    }

    fn message(&mut self, number: usize, depth: usize) -> Result<Refs> {
        let (encoding, codepage, list) = LANGUAGES[self.rng.below(4)];
        let subject = format!("{number}/{depth} {}", words(&mut self.rng, list, 6));
        let time = T2010 + (self.rng.next() >> 14) % (15 * 365 * 864_000_000_000);
        let mut p = vec![
            (0x001A, V::Str("IPM.Note".into())),
            (0x0E07, V::Int(1)),
            (0x0E06, V::Time(time)),
            (0x0039, V::Time(time)),
            (0x3007, V::Time(time)),
            (0x3008, V::Time(time)),
            (0x3FDE, V::Int(codepage)),
            (0x3FFD, V::Int(codepage)),
        ];
        let mut subs: Vec<Sub> = vec![];

        // Subject and sender
        let internal = self.rng.below(3) == 0;
        if self.rng.below(2) == 0 {
            p.push((0x0037, V::Str(subject.clone())));
        } else {
            p.push((0x0037, V::Str8(encoding.encode(&subject).0.into_owned())));
        }
        p.push((0x0C1A, V::Str(words(&mut self.rng, list, 2))));
        let sender = format!("user{}", self.rng.below(5000));
        if internal {
            p.push((0x0C1E, V::Str("EX".into())));
            p.push((0x0C1F, V::Str(format!("/O=EXAMPLE/OU=EXCHANGE/CN=RECIPIENTS/CN={}", sender.to_uppercase()))));
        } else {
            p.push((0x0C1E, V::Str("SMTP".into())));
            p.push((0x0C1F, V::Str(format!("{sender}@example.com"))));
            let mut h = String::new();
            for hop in 0..self.rng.range(3, 25) {
                h.push_str(&format!(
                    "Received: from mx{hop}.example.com (10.0.{hop}.1) by relay{hop}.example.net\r\n\twith ESMTPS id {:016x}; Fri, 1 Jan 2010 00:00:{hop:02} +0000\r\n",
                    self.rng.next()
                ));
            }
            let word = |s: &str| format!("=?utf-8?B?{}?=", base64_simd::STANDARD.encode_to_string(s.as_bytes()));
            h.push_str(&format!("From: {} <{sender}@example.com>\r\nTo: ", word(list[1])));
            for i in 0..self.rng.range(1, 20) {
                let sep = if i == 0 { "" } else { ",\r\n\t" };
                h.push_str(&format!("{sep}{} <to{}@example.org>", word(self.rng.pick(list)), self.rng.below(9999)));
            }
            h.push_str("\r\nSubject: ");
            let parts: Vec<&str> = subject.split_inclusive(' ').collect();
            h.push_str(&parts.iter().map(|s| word(s)).collect::<Vec<_>>().join("\r\n "));
            h.push_str(&format!("\r\nMessage-ID: <{number}.{depth}.{:x}@example.com>\r\n\r\n", self.rng.next()));
            p.push((0x007D, V::Str(h)));
        }

        // Body
        match self.rng.below(10) {
            0..=7 => {
                let i = self.rng.below(self.rtf.len());
                p.push((0x0E1F, V::Bool(true)));
                p.push((0x1009, V::Bin(self.rtf[i].clone())));
            }
            8 => {
                let n = self.rng.range(50, 4000);
                let text = words(&mut self.rng, list, n).replace(" 1", "\r\nFrom 1");
                p.push((0x1000, V::Str8(encoding.encode(&text).0.into_owned())));
            }
            _ => {
                let n = self.rng.range(50, 4000);
                let html = format!(
                    "<html><body><p>{}</p></body></html>",
                    words(&mut self.rng, list, n).replace(" 2", "<br>2")
                );
                p.push((0x1000, V::Str(words(&mut self.rng, list, n / 2))));
                p.push((0x1013, V::Bin(encoding.encode(&html).0.into_owned())));
            }
        }

        // Recipients
        let n = match self.rng.below(50) {
            0 => self.rng.range(100, 250),
            _ => self.rng.range(1, 12),
        };
        let mut rows = vec![];
        for i in 0..n {
            let name = words(&mut self.rng, list, 2);
            let email = format!("r{}@example.org", self.rng.below(100_000));
            let kind = Cell::Int(1 + i as u32 % 3);
            rows.push((
                i as u32,
                vec![kind, Cell::Str(name), Cell::Str("SMTP".into()), Cell::Str(email.clone()), Cell::Str(email)],
            ));
        }
        let t = self.w.table(&[0x0C15_0003, 0x3001_001F, 0x3002_001F, 0x3003_001F, 0x39FE_001F], &rows)?;
        subs.push((0x692, t.0, t.1));

        // Attachments
        let n = match self.rng.below(100) {
            0 => self.rng.range(30, 100),
            1..=45 => self.rng.range(1, 5),
            _ => 0,
        };
        let mut rows = vec![];
        for i in 0..n {
            let nid = 0x8005 + 0x20 * i as u32;
            let size = self.attachment_size();
            let start = self.rng.below(self.noise.len() - size);
            let bid = self.w.data(&self.noise[start..start + size])?;
            let name = format!("{}_{i}.{}", self.rng.pick(list), self.rng.pick(&["pdf", "docx", "jpg", "zip", "bin"]));
            let props = vec![
                (0x0E20, V::Int(size as u32)),
                (0x3701, V::Stored(bid)),
                (0x3704, V::Str(format!("FILE{i}.BIN"))),
                (0x3705, V::Int(1)),
                (0x3707, V::Str(name.clone())),
                (0x370B, V::Int(u32::MAX)),
            ];
            let r = self.w.props(props, vec![])?;
            subs.push((nid, r.0, r.1));
            rows.push((nid, vec![Cell::Int(size as u32), Cell::Str(name), Cell::Int(1), Cell::Int(u32::MAX)]));
        }
        if depth < 4 && self.rng.below(if depth == 0 { 12 } else { 2 }) == 0 {
            let nid = 0x8005 + 0x20 * n as u32;
            let inner = self.message(number, depth + 1)?;
            let inner_nid = 0x20_0004;
            let name = format!("Forwarded {depth}");
            let props = vec![
                (0x0E20, V::Int(10_000)),
                (0x3001, V::Str(name.clone())),
                (0x3701, V::Obj(inner_nid, 10_000)),
                (0x3705, V::Int(5)),
                (0x370B, V::Int(u32::MAX)),
            ];
            let r = self.w.props(props, vec![(inner_nid, inner.0, inner.1)])?;
            subs.push((nid, r.0, r.1));
            rows.push((nid, vec![Cell::Int(10_000), Cell::Str(name), Cell::Int(5), Cell::Int(u32::MAX)]));
        }
        if !rows.is_empty() {
            let t = self.w.table(&[0x0E20_0003, 0x3704_001F, 0x3705_0003, 0x370B_0003], &rows)?;
            subs.push((0x671, t.0, t.1));
        }
        p.push((0x0E1B, V::Bool(!rows.is_empty())));
        self.w.props(p, subs)
    }
}

fn folder(
    w: &mut Writer,
    nid: u32,
    parent: u32,
    name: &str,
    messages: &[u32],
    children: &[(u32, String)],
) -> Result<()> {
    let props = vec![
        (0x3001, V::Str(name.into())),
        (0x3602, V::Int(messages.len() as u32)),
        (0x3603, V::Int(0)),
        (0x360A, V::Bool(!children.is_empty())),
    ];
    let r = w.props(props, vec![])?;
    w.node(nid, r, parent);
    let base = nid & !0x1f;
    let rows: Vec<_> = children.iter().map(|(id, name)| (*id, vec![Cell::Str(name.clone())])).collect();
    let r = w.table(&[0x3001_001F], &rows)?;
    w.node(base | 0x0D, r, parent);
    let rows: Vec<_> = messages.iter().map(|&id| (id, vec![Cell::Int(1)])).collect();
    let r = w.table(&[0x0E07_0003], &rows)?;
    w.node(base | 0x0E, r, parent);
    let r = w.table(&[0x0E07_0003], &[])?;
    w.node(base | 0x0F, r, parent);
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("Usage: hard_pst FILE [MESSAGES]");
        std::process::exit(2);
    };
    let count: usize = args.next().map_or(60_000, |n| n.parse().expect("number of messages"));
    let mut file = BufWriter::with_capacity(4 << 20, File::create_new(&path)?);
    file.write_all(&[0; 0x4400])?;
    let w = Writer { file, pos: 0x4400, blocks: vec![], nodes: vec![], next_bid: 0 };
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let rtf = (0..300)
        .map(|i| {
            let size = 3000 << rng.below(8);
            lzfu(&if i % 2 == 0 { plain_rtf(&mut rng, size) } else { html_rtf(&mut rng, size) })
        })
        .collect();
    let noise = (0..5 << 20).flat_map(|_| rng.next().to_le_bytes()).collect();
    let mut g = Generator { w, rng, rtf, noise };

    // Message store and named properties
    let store = g
        .w
        .props(vec![(0x3001, V::Str("Hard to convert".into())), (0x35DF, V::Int(0x89)), (0x67FF, V::Int(0))], vec![])?;
    g.w.node(0x21, store, 0);
    // libpff insists on at least one named property
    let names = vec![
        (0x0001, V::Int(251)),
        (0x0002, V::Bin(vec![0; 16])),
        (0x0003, V::Bin(vec![0x01, 0x85, 0, 0, 2, 0, 0, 0])),
        (0x0004, V::Bin(vec![2, 0, 0, 0, b'x', 0, 0, 0])),
    ];
    let names = g.w.props(names, vec![])?;
    g.w.node(0x61, names, 0);

    // Folder 0 is the root; each other one lies in a random earlier one, at most 12 deep
    let folders = (count / 150).clamp(2, 400) + 1;
    let id = |i: usize| if i == 0 { 0x122 } else { 0x8002 + 0x20 * i as u32 };
    let mut parent = vec![0usize];
    let mut level = vec![0];
    for i in 1..folders {
        let p = (0..).map(|_| g.rng.below(i)).find(|&p| level[p] < 12).unwrap();
        parent.push(if i == 1 { 0 } else { p.max(1) });
        level.push(level[parent[i]] + 1);
    }
    let name = |i: usize| match i {
        0 => String::new(),
        1 => "Kořen složek".to_owned(),
        _ => format!("{} {i}", ["Doručená pošta", "Архив", "受信トレイ", "A/B: \"x\"?", "Sent"][i % 5]),
    };
    let mut messages = vec![vec![]; folders];
    for n in 0..count {
        let nid = 0x20_0004 + 0x20 * n as u32;
        let f = 1 + g.rng.below(folders - 1);
        let r = g.message(n, 0)?;
        g.w.node(nid, r, id(f));
        messages[f].push(nid);
    }
    for f in 0..folders {
        let children: Vec<_> = (1..folders).filter(|&c| parent[c] == f).map(|c| (id(c), name(c))).collect();
        folder(&mut g.w, id(f), id(parent[f]), &name(f), &messages[f], &children)?;
    }
    let size = g.w.finish()?;
    println!("{path}: {count} messages in {} folders, {:.2} GB", folders - 1, size as f64 / (1u64 << 30) as f64);
    Ok(())
}
