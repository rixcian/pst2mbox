//! Lists, tables and properties layer ([MS-PST] 2.3): heaps, property contexts and table contexts.

use crate::ndb::{u16_at, u32_at, u64_at, Data, Format, Node, Pst};
use crate::text::{self, Charset};

/// A node's heap together with its subnodes, where larger values are stored.
struct Heap<'p, 'a> {
    pst: &'p Pst<'a>,
    data: Data,
    subs: Vec<Node>,
    subs_complete: bool,
}

impl<'p, 'a> Heap<'p, 'a> {
    /// Returns the heap and its root item id.
    fn open(pst: &'p Pst<'a>, node: &Node, client_signature: u8) -> Option<(Self, u32)> {
        let data = pst.read(node.data)?;
        if *data.bytes.get(2)? != 0xEC || *data.bytes.get(3)? != client_signature {
            return None;
        }
        let root = u32_at(&data.bytes, 4)?;
        let mut subs = Vec::new();
        let subs_complete = pst.subnodes(node.sub, &mut subs).is_some();
        Some((Heap { pst, data, subs, subs_complete }, root))
    }

    fn item(&self, hid: u32) -> Option<&[u8]> {
        // The 4 KiB format has bigger blocks, hence more bits for the item index
        let (block, index) = match self.pst.format {
            Format::Unicode4k => (hid >> 19, (hid >> 5) & 0x3fff),
            _ => (hid >> 16, (hid >> 5) & 0x7ff),
        };
        let b = self.data.block(block as usize)?;
        let map = u16_at(b, 0)? as usize;
        if index == 0 || index > u16_at(b, map)? as u32 {
            return None;
        }
        let entry = map + 4 + (index as usize - 1) * 2;
        b.get(u16_at(b, entry)? as usize..u16_at(b, entry + 2)? as usize)
    }

    /// Resolve a value stored either in the heap or in a subnode.
    fn value(&self, hnid: u32) -> Option<Data> {
        if hnid == 0 {
            return Some(Data::default());
        }
        if hnid & 0x1f == 0 {
            let bytes = self.item(hnid)?.to_vec();
            let ends = vec![bytes.len()];
            return Some(Data { bytes, ends });
        }
        self.pst.read(self.subs.iter().find(|n| n.nid == hnid)?.data)
    }

    /// Visit the leaf records of a B-tree on heap.
    fn btree(&self, header: u32, key: u8, visit: &mut dyn FnMut(&[u8])) -> Option<()> {
        let h = self.item(header)?;
        if *h.first()? != 0xB5 || *h.get(1)? != key || *h.get(2)? == 0 {
            return None;
        }
        self.btree_level(u32_at(h, 4)?, h[3].min(8), key as usize, h[2] as usize, visit)
    }

    fn btree_level(&self, hid: u32, level: u8, key: usize, val: usize, visit: &mut dyn FnMut(&[u8])) -> Option<()> {
        if hid == 0 {
            return Some(());
        }
        let records = self.item(hid)?;
        if level == 0 {
            records.chunks_exact(key + val).for_each(visit);
            return Some(());
        }
        let mut complete = Some(());
        for r in records.chunks_exact(key + 4) {
            if self.btree_level(u32_at(r, key)?, level - 1, key, val, visit).is_none() {
                complete = None;
            }
        }
        complete
    }
}

pub const T_OBJECT: u16 = 0x000D;
const T_STRING8: u16 = 0x001E;
const T_UNICODE: u16 = 0x001F;

fn is_inline(kind: u16) -> bool {
    matches!(kind, 0x0002 | 0x0003 | 0x0004 | 0x000A | 0x000B)
}

/// The properties of one object: a message, attachment or folder.
pub struct Props<'p, 'a> {
    heap: Heap<'p, 'a>,
    /// (property id, type, value or reference)
    entries: Vec<(u16, u16, u32)>,
    pub charset: Charset,
}

impl<'p, 'a> Props<'p, 'a> {
    pub fn open(pst: &'p Pst<'a>, node: &Node) -> Option<Self> {
        let (heap, root) = Heap::open(pst, node, 0xBC)?;
        let mut entries = Vec::with_capacity(64);
        let read = heap.btree(root, 2, &mut |r| {
            if let (Some(id), Some(kind), Some(value)) = (u16_at(r, 0), u16_at(r, 2), u32_at(r, 4)) {
                entries.push((id, kind, value));
            }
        });
        if read.is_none() && entries.is_empty() {
            return None;
        }
        Some(Props { heap, entries, charset: Charset::default() })
    }

    pub fn pst(&self) -> &'p Pst<'a> {
        self.heap.pst
    }
    pub fn subnodes(&self) -> &[Node] {
        &self.heap.subs
    }
    pub fn subnodes_complete(&self) -> bool {
        self.heap.subs_complete
    }

    fn entry(&self, id: u16) -> Option<(u16, u32)> {
        self.entries.iter().find(|e| e.0 == id).map(|e| (e.1, e.2))
    }

    pub fn kind(&self, id: u16) -> Option<u16> {
        self.entry(id).map(|e| e.0)
    }

    pub fn int(&self, id: u16) -> Option<u32> {
        self.entry(id).filter(|e| is_inline(e.0)).map(|e| e.1)
    }

    pub fn bytes(&self, id: u16) -> Option<Vec<u8>> {
        let (kind, value) = self.entry(id)?;
        if is_inline(kind) {
            return Some(value.to_le_bytes().to_vec());
        }
        Some(self.heap.value(value)?.bytes)
    }

    /// FILETIME value (100 ns ticks since 1601), if set
    pub fn time(&self, id: u16) -> Option<u64> {
        self.entry(id).filter(|e| e.0 == 0x0040)?;
        u64_at(&self.bytes(id)?, 0).filter(|&t| t > 0)
    }

    /// String value; empty if absent or unreadable
    pub fn string(&self, id: u16) -> String {
        self.try_string(id).unwrap_or_default()
    }

    /// `None` if the property exists but its content cannot be read
    pub fn try_string(&self, id: u16) -> Option<String> {
        let Some((kind, _)) = self.entry(id) else { return Some(String::new()) };
        Some(decode_string(kind, &self.bytes(id)?, &self.charset))
    }
}

fn decode_string(kind: u16, bytes: &[u8], charset: &Charset) -> String {
    let mut s = match kind {
        T_UNICODE => text::utf16(bytes),
        _ => charset.decode(bytes),
    };
    s.truncate(s.trim_end_matches('\0').len());
    s
}

/// (row id, position), sorted by position
type RowIndex = Vec<(u32, u32)>;

/// A table context, such as a message's recipients or a folder's contents.
pub struct Table<'p, 'a> {
    heap: Heap<'p, 'a>,
    /// (property id, type, offset, size, existence bit)
    columns: Vec<(u16, u16, usize, usize, usize)>,
    row_size: usize,
    bitmap: usize,
    index: RowIndex,
    rows: Data,
}

impl<'p, 'a> Table<'p, 'a> {
    fn header(pst: &'p Pst<'a>, node: &Node) -> Option<(Heap<'p, 'a>, Vec<u8>, RowIndex)> {
        let (heap, root) = Heap::open(pst, node, 0x7C)?;
        let info = heap.item(root)?.to_vec();
        if *info.first()? != 0x7C {
            return None;
        }
        let mut index = Vec::new();
        heap.btree(u32_at(&info, 10)?, 4, &mut |r| {
            let pos = if r.len() >= 8 { u32_at(r, 4) } else { u16_at(r, 4).map(u32::from) };
            if let (Some(id), Some(pos)) = (u32_at(r, 0), pos) {
                index.push((id, pos));
            }
        })?;
        index.sort_by_key(|&(_, pos)| pos);
        Some((heap, info, index))
    }

    /// Only the row ids in display order. For a folder's contents table these are the message node ids.
    pub fn row_ids(pst: &'p Pst<'a>, node: &Node) -> Option<Vec<u32>> {
        Some(Self::header(pst, node)?.2.into_iter().map(|(id, _)| id).collect())
    }

    pub fn open(pst: &'p Pst<'a>, node: &Node) -> Option<Self> {
        let (heap, info, index) = Self::header(pst, node)?;
        let columns = (0..info[1] as usize)
            .map(|i| {
                let c = 22 + i * 8;
                let tag = u32_at(&info, c)?;
                let offset = u16_at(&info, c + 4)? as usize;
                Some(((tag >> 16) as u16, tag as u16, offset, *info.get(c + 6)? as usize, *info.get(c + 7)? as usize))
            })
            .collect::<Option<Vec<_>>>()?;
        let rows = heap.value(u32_at(&info, 14)?)?;
        let (bitmap, row_size) = (u16_at(&info, 6)? as usize, u16_at(&info, 8)? as usize);
        (row_size > 0).then_some(Table { heap, columns, row_size, bitmap, index, rows })
    }

    /// Row contents in order. Rows never straddle blocks, so each block holds a whole number of them.
    pub fn rows(&self) -> impl Iterator<Item = &[u8]> {
        let per_block = self.rows.block(0).map_or(0, |b| b.len() / self.row_size);
        self.index.iter().filter_map(move |&(_, pos)| {
            let pos = pos as usize;
            let start = pos.checked_rem(per_block)? * self.row_size;
            self.rows.block(pos / per_block)?.get(start..start + self.row_size)
        })
    }

    fn cell<'r>(&self, row: &'r [u8], id: u16) -> Option<(u16, &'r [u8])> {
        let &(_, kind, offset, size, bit) = self.columns.iter().find(|c| c.0 == id)?;
        let present = row.get(self.bitmap + bit / 8)? & (0x80 >> (bit % 8)) != 0;
        present.then_some((kind, row.get(offset..offset + size)?))
    }

    pub fn int(&self, row: &[u8], id: u16) -> Option<u32> {
        u32_at(self.cell(row, id)?.1, 0)
    }

    pub fn string(&self, row: &[u8], id: u16, charset: &Charset) -> String {
        let read = || {
            let (kind, raw) = self.cell(row, id)?;
            if kind != T_UNICODE && kind != T_STRING8 {
                return None;
            }
            Some(decode_string(kind, &self.heap.value(u32_at(raw, 0)?)?.bytes, charset))
        };
        read().unwrap_or_default()
    }
}
