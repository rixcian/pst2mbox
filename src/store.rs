//! Finds out which messages to convert: walks the folder tree and lists every folder's messages.

use crate::ltp::{Props, Table};
use crate::ndb::{u32_at, Node, Pst};
use std::collections::{HashMap, HashSet};

const ROOT_FOLDER: u32 = 0x122;
const KIND_FOLDER: u32 = 0x02;
const KIND_MESSAGE: u32 = 0x04;
const KIND_CONTENTS_TABLE: u32 = 0x0E;
const PR_DISPLAY_NAME: u16 = 0x3001;
const MESSAGE_STORE: u32 = 0x21;
const PR_IPM_SUBTREE_ENTRYID: u16 = 0x35E0;
pub const ORPHAN_FOLDER: &str = "Recovered_Orphans";

pub struct Folder {
    /// Names joined with '/', which may occur in names too
    pub path: String,
    /// Names from the outermost folder on, without the container that holds all of Outlook's visible folders
    pub names: Vec<String>,
    pub messages: Vec<Node>,
}

#[derive(Default)]
pub struct Plan {
    pub folders: Vec<Folder>,
    /// Folders whose message table is damaged; their messages were found through the node index
    pub recovered: Vec<String>,
    pub unreadable: Vec<String>,
    /// Messages a folder lists but which do not exist in the file
    pub missing: usize,
    /// Messages which no folder lists (deleted, or left behind by damage)
    pub orphans: Vec<Node>,
}

pub fn plan(pst: &Pst) -> Plan {
    let (nodes, bad_pages) = pst.nodes();
    let find = |nid: u32| nodes.binary_search_by_key(&nid, |n| n.nid).ok().map(|i| nodes[i]);

    let mut subfolders: HashMap<u32, Vec<Node>> = HashMap::new();
    let mut messages: HashMap<u32, Vec<Node>> = HashMap::new();
    for n in &nodes {
        match n.kind() {
            KIND_FOLDER if n.nid != n.parent => subfolders.entry(n.parent).or_default().push(*n),
            KIND_MESSAGE => messages.entry(n.parent).or_default().push(*n),
            _ => {}
        }
    }

    let mut plan = Plan::default();
    if bad_pages > 0 {
        plan.unreadable.push(format!("({bad_pages} damaged index page(s), any folder may be affected)"));
    }
    let mut listed: HashSet<u32> = HashSet::new();
    let mut visited: HashSet<u32> = HashSet::new();
    // An entry id ends with the node id
    let container = find(MESSAGE_STORE)
        .and_then(|n| Props::open(pst, &n))
        .and_then(|p| u32_at(&p.bytes(PR_IPM_SUBTREE_ENTRYID)?, 20));
    type Entry = (u32, Option<Node>, String, Vec<String>);
    let mut stack: Vec<Entry> = vec![(ROOT_FOLDER, find(ROOT_FOLDER), String::new(), Vec::new())];
    while let Some((nid, node, parent_path, mut names)) = stack.pop() {
        if !visited.insert(nid) {
            continue;
        }
        let props = node.and_then(|n| Props::open(pst, &n));
        let mut name = props.as_ref().map(|p| p.string(PR_DISPLAY_NAME)).unwrap_or_default();
        if props.is_none() && nid != ROOT_FOLDER {
            name = format!("Folder_{nid:x}");
        }
        if container == Some(nid) {
            names.clear();
        } else if !name.is_empty() {
            names.push(name.clone());
        }
        let path = match (parent_path.is_empty(), name.is_empty()) {
            (true, _) => name,
            (false, true) => parent_path,
            (false, false) => format!("{parent_path}/{name}"),
        };

        let children = messages.get(&nid).map(Vec::as_slice).unwrap_or_default();
        let table = find((nid & !0x1f) | KIND_CONTENTS_TABLE);
        let found = match table.map(|t| Table::row_ids(pst, &t)) {
            Some(Some(ids)) => {
                let before = ids.len();
                let found: Vec<Node> = ids.into_iter().filter_map(find).filter(|n| n.kind() == KIND_MESSAGE).collect();
                plan.missing += before - found.len();
                found
            }
            _ if !children.is_empty() => {
                plan.recovered.push(path.clone());
                children.to_vec()
            }
            Some(None) => {
                plan.unreadable.push(path.clone());
                Vec::new()
            }
            None => Vec::new(),
        };
        let found: Vec<Node> = found.into_iter().filter(|n| listed.insert(n.nid)).collect();
        if !found.is_empty() {
            plan.folders.push(Folder { path: path.clone(), names: names.clone(), messages: found });
        }
        // Reversed, because the stack hands them back last first
        for f in subfolders.get(&nid).into_iter().flatten().rev() {
            stack.push((f.nid, Some(*f), path.clone(), names.clone()));
        }
    }
    plan.orphans = nodes.iter().filter(|n| n.kind() == KIND_MESSAGE && !listed.contains(&n.nid)).copied().collect();
    plan
}
