//! Node database layer ([MS-PST] 2.2): header, B-trees and blocks of a memory-mapped PST/OST.
//!
//! Everything here takes `&self` and shares nothing mutable, so any number of threads can read at once.
//! Offsets and sizes come from an untrusted file: every access is bounds checked and yields `None`.

use crate::tables;
use anyhow::{bail, Result};
use std::borrow::Cow;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o.checked_add(2)?)?.try_into().ok()?))
}
pub fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?))
}
pub fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o.checked_add(8)?)?.try_into().ok()?))
}

/// CRC variant used by PST: the zlib polynomial, but starting at 0 and without the final inversion.
pub fn pst_crc(data: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new_with_initial(u32::MAX);
    h.update(data);
    !h.finalize()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// Outlook 97-2002: 32-bit offsets
    Ansi,
    /// Outlook 2003 and later: 64-bit offsets
    Unicode,
    /// Outlook 2013 and later OST: 4 KiB pages, compressed blocks
    Unicode4k,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub nid: u32,
    pub data: u64,
    pub sub: u64,
    pub parent: u32,
}

impl Node {
    pub fn kind(&self) -> u32 {
        self.nid & 0x1f
    }
}

/// Node contents. Heaps address their items by block, so block boundaries are kept.
#[derive(Default)]
pub struct Data {
    pub bytes: Vec<u8>,
    pub ends: Vec<usize>,
}

impl Data {
    pub fn block(&self, i: usize) -> Option<&[u8]> {
        let start = if i == 0 { 0 } else { *self.ends.get(i - 1)? };
        self.bytes.get(start..*self.ends.get(i)?)
    }
}

struct Page<'a> {
    bytes: &'a [u8],
    count: usize,
    entry: usize,
    level: u8,
}

pub struct Pst<'a> {
    file: &'a [u8],
    pub format: Format,
    crypt: u8,
    nbt: u64,
    bbt: u64,
    /// Blocks and pages whose stored checksum does not match their content
    pub checksum_errors: AtomicU64,
}

const PAGE_BBT: u8 = 0x80;
const PAGE_NBT: u8 = 0x81;

impl<'a> Pst<'a> {
    pub fn open(file: &'a [u8]) -> Result<Self> {
        if file.get(..4) != Some(b"!BDN") {
            bail!("not a PST/OST file (signature missing)");
        }
        let version = u16_at(file, 10).unwrap_or(0);
        let format = match version {
            14 | 15 => Format::Ansi,
            36.. => Format::Unicode4k,
            23.. => Format::Unicode,
            _ => bail!("unsupported PST version {version}"),
        };
        let header = || -> Option<(u64, u64, u8)> {
            Some(match format {
                Format::Ansi => (u32_at(file, 188)?.into(), u32_at(file, 196)?.into(), *file.get(461)?),
                _ => (u64_at(file, 224)?, u64_at(file, 240)?, *file.get(513)?),
            })
        };
        let Some((nbt, bbt, crypt)) = header() else { bail!("file is truncated (incomplete header)") };
        if crypt > 2 {
            bail!("unsupported encryption method {crypt:#x} (Windows Information Protection?)");
        }
        let pst = Pst { file, format, crypt, nbt, bbt, checksum_errors: AtomicU64::new(0) };
        if pst.page(nbt, PAGE_NBT).is_none() || pst.page(bbt, PAGE_BBT).is_none() {
            bail!("the index of this file is damaged or truncated; repair it with scanpst.exe first");
        }
        Ok(pst)
    }

    /// Size of block and page ids, and of file offsets
    fn id_size(&self) -> usize {
        if self.format == Format::Ansi {
            4
        } else {
            8
        }
    }

    fn id(&self, b: &[u8], o: usize) -> Option<u64> {
        if self.format == Format::Ansi {
            u32_at(b, o).map(u64::from)
        } else {
            u64_at(b, o)
        }
    }

    fn slice(&self, offset: u64, len: usize) -> Option<&'a [u8]> {
        let o = usize::try_from(offset).ok()?;
        self.file.get(o..o.checked_add(len)?)
    }

    fn page(&self, offset: u64, kind: u8) -> Option<Page<'a>> {
        let (size, meta, trailer) = match self.format {
            Format::Ansi => (512, 496, 500),
            Format::Unicode => (512, 488, 496),
            Format::Unicode4k => (4096, 4056, 4072),
        };
        let bytes = self.slice(offset, size)?;
        let (count, entry, level) = if self.format == Format::Unicode4k {
            (u16_at(bytes, meta)? as usize, bytes[meta + 4] as usize, bytes[meta + 5])
        } else {
            (bytes[meta] as usize, bytes[meta + 2] as usize, bytes[meta + 3])
        };
        (bytes[trailer] == kind && count * entry <= meta).then_some(Page { bytes, count, entry, level })
    }

    /// Locate a block: (file offset, stored size, inflated size)
    fn find_block(&self, bid: u64) -> Option<(u64, usize, usize)> {
        let w = self.id_size();
        let bid = bid & !1;
        let mut offset = self.bbt;
        let mut max_level = u8::MAX;
        loop {
            let p = self.page(offset, PAGE_BBT)?;
            if p.level >= max_level {
                return None; // corrupt: levels must decrease
            }
            max_level = p.level;
            let (mut lo, mut hi) = (0, p.count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if self.id(p.bytes, mid * p.entry)? & !1 <= bid {
                    lo = mid + 1
                } else {
                    hi = mid
                }
            }
            let e = lo.checked_sub(1)? * p.entry;
            if p.level > 0 {
                offset = self.id(p.bytes, e + 2 * w)?;
                continue;
            }
            if self.id(p.bytes, e)? & !1 != bid {
                return None;
            }
            let size = u16_at(p.bytes, e + 2 * w)? as usize;
            let inflated =
                if self.format == Format::Unicode4k { u16_at(p.bytes, e + 2 * w + 2)? as usize } else { size };
            return Some((self.id(p.bytes, e + w)?, size, inflated));
        }
    }

    /// Raw block content (inflated, still encoded)
    fn block(&self, bid: u64) -> Option<Cow<'a, [u8]>> {
        let (offset, size, inflated) = self.find_block(bid)?;
        let raw = self.slice(offset, size)?;
        let (align, trailer_len) = match self.format {
            Format::Ansi => (64, 12),
            Format::Unicode => (64, 16),
            Format::Unicode4k => (512, 24),
        };
        let slot = (size + trailer_len).next_multiple_of(align);
        let crc_at = if self.format == Format::Ansi { 8 } else { 4 };
        let stored = self.slice(offset, slot).and_then(|s| u32_at(s, slot - trailer_len + crc_at));
        if stored != Some(pst_crc(raw)) {
            self.checksum_errors.fetch_add(1, Relaxed);
        }
        if inflated == size {
            return Some(Cow::Borrowed(raw));
        }
        let mut out = Vec::with_capacity(inflated);
        flate2::read::ZlibDecoder::new(raw).take(inflated as u64).read_to_end(&mut out).ok()?;
        (out.len() == inflated).then_some(Cow::Owned(out))
    }

    fn append_decoded(&self, bid: u64, raw: &[u8], out: &mut Vec<u8>) {
        match self.crypt {
            1 => out.extend(raw.iter().map(|&b| tables::I[b as usize])),
            2 => cyclic(bid as u32, raw, out),
            _ => out.extend_from_slice(raw),
        }
    }

    /// Read a complete data tree (single block, XBLOCK or XXBLOCK).
    pub fn read(&self, bid: u64) -> Option<Data> {
        let mut data = Data::default();
        if bid & !1 == 0 {
            return Some(data);
        }
        let block = self.block(bid)?;
        if bid & 2 == 0 {
            self.append_decoded(bid, &block, &mut data.bytes);
            data.ends.push(data.bytes.len());
            return Some(data);
        }
        let total = u32_at(&block, 4)? as usize;
        if total > self.file.len().saturating_mul(16) {
            return None;
        }
        // Reserving is an optimisation only, so do not trust absurd sizes from a corrupt file
        data.bytes.reserve(total.min(1 << 28));
        self.read_tree(&block, 2, total, &mut data)?;
        Some(data)
    }

    fn read_tree(&self, block: &[u8], max_level: u8, total: usize, out: &mut Data) -> Option<()> {
        let level = *block.get(1)?;
        if block[0] != 1 || level == 0 || level > max_level {
            return None;
        }
        for i in 0..u16_at(block, 2)? as usize {
            let bid = self.id(block, 8 + i * self.id_size())?;
            let child = self.block(bid)?;
            if bid & 2 != 0 {
                self.read_tree(&child, level - 1, total, out)?;
            } else {
                if out.bytes.len() + child.len() > total {
                    return None;
                }
                self.append_decoded(bid, &child, &mut out.bytes);
                out.ends.push(out.bytes.len());
            }
        }
        Some(())
    }

    /// Append all entries of a subnode tree. `None` means part of it could not be read.
    pub fn subnodes(&self, bid: u64, out: &mut Vec<Node>) -> Option<()> {
        self.subnode_tree(bid, 1, out)
    }

    fn subnode_tree(&self, bid: u64, max_level: u8, out: &mut Vec<Node>) -> Option<()> {
        if bid & !1 == 0 {
            return Some(());
        }
        let block = self.block(bid)?;
        let w = self.id_size();
        let level = *block.get(1)?;
        if block[0] != 2 || level > max_level {
            return None;
        }
        let start = if self.format == Format::Ansi { 4 } else { 8 };
        let mut complete = Some(());
        for i in 0..u16_at(&block, 2)? as usize {
            if level == 0 {
                let e = start + i * 3 * w;
                out.push(Node {
                    nid: u32_at(&block, e)?,
                    data: self.id(&block, e + w)?,
                    sub: self.id(&block, e + 2 * w)?,
                    parent: 0,
                });
            } else if self.subnode_tree(self.id(&block, start + i * 2 * w + w)?, 0, out).is_none() {
                complete = None;
            }
        }
        complete
    }

    /// All nodes of the file sorted by id, and the number of index pages that could not be read.
    pub fn nodes(&self) -> (Vec<Node>, usize) {
        let mut out = Vec::new();
        let mut bad = 0;
        self.walk_nbt(self.nbt, u8::MAX, &mut out, &mut bad);
        out.sort_by_key(|n| n.nid);
        out.dedup_by_key(|n| n.nid);
        (out, bad)
    }

    fn walk_nbt(&self, offset: u64, max_level: u8, out: &mut Vec<Node>, bad: &mut usize) {
        let w = self.id_size();
        let Some(p) = self.page(offset, PAGE_NBT).filter(|p| p.level < max_level) else {
            *bad += 1;
            return;
        };
        for i in 0..p.count {
            let e = i * p.entry;
            if p.level > 0 {
                match self.id(p.bytes, e + 2 * w) {
                    Some(child) => self.walk_nbt(child, p.level, out, bad),
                    None => *bad += 1,
                }
                continue;
            }
            let node = || {
                Some(Node {
                    nid: u32_at(p.bytes, e)?,
                    data: self.id(p.bytes, e + w)?,
                    sub: self.id(p.bytes, e + 2 * w)?,
                    parent: u32_at(p.bytes, e + 3 * w)?,
                })
            };
            match node() {
                Some(n) => out.push(n),
                None => *bad += 1,
            }
        }
    }
}

/// Cyclic encoding ([MS-PST] 5.2); the same operation encodes and decodes.
pub fn cyclic(key: u32, raw: &[u8], out: &mut Vec<u8>) {
    let mut key = (key ^ (key >> 16)) as u16;
    out.extend(raw.iter().map(|&b| {
        let [lo, hi] = key.to_le_bytes();
        key = key.wrapping_add(1);
        let b = tables::R[b.wrapping_add(lo) as usize];
        let b = tables::S[b.wrapping_add(hi) as usize];
        tables::I[b.wrapping_sub(hi) as usize].wrapping_sub(lo)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_consistent() {
        for i in 0..=255u8 {
            assert_eq!(tables::I[tables::R[i as usize] as usize], i);
            assert_eq!(tables::S[tables::S[i as usize] as usize], i);
        }
    }

    #[test]
    fn cyclic_is_its_own_inverse() {
        let plain: Vec<u8> = (0..1000).map(|i| (i * 7) as u8).collect();
        let (mut enc, mut dec) = (vec![], vec![]);
        cyclic(0x1234_5678, &plain, &mut enc);
        cyclic(0x1234_5678, &enc, &mut dec);
        assert_ne!(enc, plain);
        assert_eq!(dec, plain);
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(Pst::open(b"").is_err());
        assert!(Pst::open(b"!BDN").is_err());
        let mut f = vec![0xff; 2000];
        f[..4].copy_from_slice(b"!BDN");
        for v in [14u16, 23, 36] {
            f[10..12].copy_from_slice(&v.to_le_bytes());
            assert!(Pst::open(&f).is_err());
        }
    }
}
