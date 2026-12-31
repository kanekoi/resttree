//! The File View's search language and the largest-files query.
use crate::index::Index;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort { Name, Folder, Size, Alloc, Modified }

#[derive(Default)]
pub struct Filter {}

impl Filter {
    /// STUB. `include` / `exclude` as typed; empty = no restriction. Err: what is wrong with the text, for the user.
    pub fn parse(_include: &str, _exclude: &str) -> Result<Self, String> { Ok(Self {}) }
}

/// The first `max` matches in the wanted order, and the totals of ALL matches.
#[derive(Default)]
pub struct Found { pub nodes: Vec<u32>, pub matches: u64, pub size: u64, pub alloc: u64 }

/// STUB. Searches files (and folders when `folders`) in parallel over the whole index.
pub fn find(index: &Index, _filter: &Filter, _sort: Sort, _descending: bool, max: usize, _folders: bool) -> Found {
    let mut nodes: Vec<u32> = (1..index.nodes.len() as u32).filter(|&i| !index.nodes[i as usize].is_dir()).collect();
    nodes.sort_unstable_by_key(|&i| std::cmp::Reverse(index.nodes[i as usize].alloc));
    let matches = nodes.len() as u64;
    nodes.truncate(max);
    Found { nodes, matches, size: 0, alloc: 0 }
}
