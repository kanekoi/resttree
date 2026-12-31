//! The scanned tree, in one flat array.
//!
//! Scanners emit one `Entry` per name (a file with three hard links gives three). `Index::build` renumbers them breadth first, so
//! the children of a folder are one contiguous range and every parent comes before its children: adding sizes up the tree is one
//! backwards pass over sequential memory, and drawing a folder touches one block of it.
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::*;

/// A folder.
pub const DIR: u16 = 1;
/// A further hard link of a file that was already counted: its allocated size is shown but not added to the folders above.
pub const LINK: u16 = 2;

/// Marks "no node".
pub const NONE: u32 = u32::MAX;

/// One name as a scanner found it. `id` and `parent` are the scanner's own numbers (MFT record numbers, or a counter).
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Entry {
    pub size: u64,
    pub alloc: u64,
    pub id: u32,
    pub parent: u32,
    /// Offset of the name in `Names`, in UTF-16 units.
    pub name: u32,
    pub name_len: u16,
    pub flags: u16,
    /// Seconds since 1970 UTC; 0 = unknown or older.
    pub mtime: u32,
    /// FILE_ATTRIBUTE_* bits.
    pub attrs: u32,
}

/// One file or folder. For a folder `size`, `alloc`, `files`, `folders` cover everything below it and `mtime` is the newest inside.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct Node {
    pub size: u64,
    pub alloc: u64,
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    pub name: u32,
    pub name_len: u16,
    pub flags: u16,
    pub mtime: u32,
    pub attrs: u32,
    pub files: u32,
    pub folders: u32,
    /// The scanner's id: the MFT record number on NTFS.
    pub id: u32,
}

impl Node {
    pub fn is_dir(&self) -> bool { self.flags & DIR != 0 }
    pub fn is_link(&self) -> bool { self.flags & LINK != 0 }
}

/// All names in one address range that never moves, filled by many threads in blocks: nothing is copied when the scan ends.
pub struct Names { base: *mut u16, next: AtomicU32, limit: u32 }

unsafe impl Send for Names {}
unsafe impl Sync for Names {}

const BLOCK: u32 = 1 << 18; // UTF-16 units (512 KB) a thread takes at a time

impl Names {
    /// Room for `units` UTF-16 units. Only address space is reserved here; memory is committed as blocks are taken.
    pub fn new(units: u64) -> Option<Self> {
        let limit = units.next_multiple_of(BLOCK as u64).clamp(BLOCK as u64 * 64, u32::MAX as u64 & !(BLOCK as u64 - 1)) as u32;
        let base = unsafe { VirtualAlloc(std::ptr::null(), limit as usize * 2, MEM_RESERVE, PAGE_READWRITE) } as *mut u16;
        (!base.is_null()).then_some(Self { base, next: AtomicU32::new(0), limit })
    }

    pub fn get(&self, at: u32, len: u16) -> &[u16] {
        debug_assert!(at as u64 + len as u64 <= self.limit as u64);
        unsafe { std::slice::from_raw_parts(self.base.add(at as usize), len as usize) }
    }

    /// Committed bytes, for the memory figure in the status bar.
    pub fn bytes(&self) -> usize { self.next.load(Relaxed).min(self.limit) as usize * 2 }
}

impl Drop for Names {
    fn drop(&mut self) { unsafe { VirtualFree(self.base as _, 0, MEM_RELEASE) }; }
}

/// One thread's writer into `Names`.
pub struct NameWriter<'a> { names: &'a Names, at: u32, end: u32 }

impl<'a> NameWriter<'a> {
    pub fn new(names: &'a Names) -> Self { Self { names, at: 0, end: 0 } }

    /// Copies little-endian UTF-16 bytes as they are on the disk. None: out of memory.
    #[inline]
    pub fn push(&mut self, utf16le: &[u8]) -> Option<(u32, u16)> {
        let len = (utf16le.len() / 2) as u32;
        if self.end - self.at < len {
            let units = BLOCK.max(len.next_multiple_of(BLOCK));
            let at = self.names.next.fetch_update(Relaxed, Relaxed, |n| n.checked_add(units).filter(|&e| e <= self.names.limit)).ok()?;
            let p = unsafe { VirtualAlloc(self.names.base.add(at as usize) as _, units as usize * 2, MEM_COMMIT, PAGE_READWRITE) };
            if p.is_null() { return None; }
            (self.at, self.end) = (at, at + units);
        }
        let at = self.at;
        // SAFETY: at..at+len lies in a block this writer alone took from `next`
        unsafe { std::ptr::copy_nonoverlapping(utf16le.as_ptr(), self.names.base.add(at as usize) as *mut u8, len as usize * 2) };
        self.at += len;
        Some((at, len as u16))
    }

    pub fn push_units(&mut self, s: &[u16]) -> Option<(u32, u16)> {
        self.push(unsafe { std::slice::from_raw_parts(s.as_ptr() as *const u8, s.len() * 2) })
    }
}

/// Space on the volume, for the header. All zero when unknown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Volume { pub capacity: u64, pub free: u64 }

pub struct Index {
    /// Breadth first; node 0 is the scanned drive or folder.
    pub nodes: Vec<Node>,
    pub names: Names,
    /// What the scan started from: `C:\` or `D:\some\folder` (UTF-16, no terminator).
    pub root: Vec<u16>,
    pub volume: Volume,
    /// Folders that could not be read (directory walk without rights).
    pub skipped: u32,
}

impl Index {
    /// Builds the tree from the entries of all scanner threads. `root_id` is the id of the scanned folder; ids are below `ids`.
    /// Entries whose parent chain does not reach the root (torn or orphaned records) are left out.
    pub fn build(parts: &[Vec<Entry>], names: Names, root: Vec<u16>, root_id: u32, ids: usize) -> Self {
        // children per folder id, then where each folder's children start in `kids`
        let mut start = vec![0u32; ids + 1];
        for p in parts { for e in p { if (e.parent as usize) < ids && e.id != root_id { start[e.parent as usize + 1] += 1; } } }
        for i in 1..=ids { start[i] += start[i - 1]; }
        let total = start[ids] as usize;
        let mut kids: Vec<(u32, u32)> = vec![(0, 0); total]; // (part, entry)
        let mut fill = start.clone();
        for (pi, p) in parts.iter().enumerate() {
            for (ei, e) in p.iter().enumerate() {
                if (e.parent as usize) < ids && e.id != root_id {
                    let f = &mut fill[e.parent as usize];
                    kids[*f as usize] = (pi as u32, ei as u32);
                    *f += 1;
                }
            }
        }
        drop(fill);
        let mut nodes: Vec<Node> = Vec::with_capacity(total + 1);
        let root_entry = parts.iter().flatten().find(|e| e.id == root_id);
        nodes.push(Node { flags: DIR, id: root_id, attrs: root_entry.map_or(0, |e| e.attrs), mtime: root_entry.map_or(0, |e| e.mtime), ..Default::default() });
        // breadth first: a folder's children are appended in one go. A folder is entered once, so damaged parent cycles never start.
        let mut at = 0;
        while at < nodes.len() {
            let n = nodes[at];
            if n.is_dir() && (n.id as usize) < ids {
                let (a, b) = (start[n.id as usize] as usize, start[n.id as usize + 1] as usize);
                start[n.id as usize] = b as u32; // entered: a second name of the same folder shows no children twice
                nodes[at].first_child = nodes.len() as u32;
                nodes[at].child_count = (b.max(a) - a) as u32;
                nodes.extend(kids[a..b.max(a)].iter().map(|&(p, e)| {
                    let e = &parts[p as usize][e as usize];
                    Node { size: e.size, alloc: e.alloc, parent: at as u32, name: e.name, name_len: e.name_len, flags: e.flags, mtime: e.mtime, attrs: e.attrs, id: e.id, ..Default::default() }
                }));
            }
            at += 1;
        }
        let mut index = Self { nodes, names, root, volume: Volume::default(), skipped: 0 };
        index.roll_up();
        index
    }

    /// Adds sizes, counts and dates to every folder above. Children lie after their parents, so one backwards pass is enough.
    fn roll_up(&mut self) {
        for i in (1..self.nodes.len()).rev() {
            let n = self.nodes[i];
            let p = &mut self.nodes[n.parent as usize];
            p.size = p.size.wrapping_add(n.size);
            if !n.is_link() { p.alloc = p.alloc.wrapping_add(n.alloc); }
            p.mtime = p.mtime.max(n.mtime);
            if n.is_dir() { p.files += n.files; p.folders += n.folders + 1; } else { p.files += 1; }
        }
    }

    pub fn name(&self, i: u32) -> &[u16] {
        let n = &self.nodes[i as usize];
        self.names.get(n.name, n.name_len)
    }

    /// The nodes directly inside folder `i` (empty for a file).
    pub fn children(&self, i: u32) -> Range<u32> {
        let n = &self.nodes[i as usize];
        n.first_child..n.first_child + n.child_count
    }

    /// Full path without a trailing backslash (except for a drive root such as `C:\`).
    pub fn path(&self, i: u32) -> Vec<u16> {
        let mut chain = vec![];
        let mut n = i;
        while n != 0 { chain.push(n); n = self.nodes[n as usize].parent; }
        let mut out = self.root.clone();
        for &n in chain.iter().rev() {
            if out.last() != Some(&(b'\\' as u16)) { out.push(b'\\' as u16); }
            out.extend_from_slice(self.name(n));
        }
        out
    }

    /// The extension without the dot, as written; empty for none, for folders and for names such as `.gitignore` it is what follows the dot.
    pub fn ext(&self, i: u32) -> &[u16] {
        if self.nodes[i as usize].is_dir() { return &[]; }
        let name = self.name(i);
        match name.iter().rposition(|&c| c == b'.' as u16) { Some(p) => &name[p + 1..], None => &[] }
    }

    /// Children of `i`, largest first (by allocated size, then size, then name order on disk).
    pub fn sorted_children(&self, i: u32) -> Vec<u32> {
        let mut v: Vec<u32> = self.children(i).collect();
        v.sort_unstable_by_key(|&c| { let n = &self.nodes[c as usize]; (std::cmp::Reverse(n.alloc), std::cmp::Reverse(n.size), c) });
        v
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small tree for tests: (id, parent, name, dir, size, alloc, link). Id 5 is the root.
    pub fn sample(items: &[(u32, u32, &str, bool, u64, u64, bool)]) -> Index {
        let names = Names::new(1 << 16).unwrap();
        let mut w = NameWriter::new(&names);
        let part: Vec<Entry> = items.iter().map(|&(id, parent, name, dir, size, alloc, link)| {
            let (at, len) = w.push_units(&name.encode_utf16().collect::<Vec<_>>()).unwrap();
            Entry { size, alloc, id, parent, name: at, name_len: len, flags: dir as u16 * DIR | link as u16 * LINK, mtime: id, attrs: 0 }
        }).collect();
        Index::build(&[part], names, r"C:\".encode_utf16().collect(), 5, 100)
    }

    fn s(v: &[u16]) -> String { String::from_utf16_lossy(v) }

    #[test]
    fn sizes_counts_and_dates_add_up_the_tree() {
        let x = sample(&[
            (10, 5, "a", true, 0, 0, false), (11, 10, "b", true, 0, 0, false), (12, 11, "f.txt", false, 100, 4096, false),
            (13, 10, "g.bin", false, 7, 0, false), (14, 5, "h", false, 1, 512, false), (12, 5, "f2.txt", false, 100, 4096, true),
            (20, 99, "orphan", false, 5, 5, false), (30, 31, "p", true, 9, 9, false), (31, 30, "q", true, 9, 9, false),
        ]);
        let root = x.nodes[0];
        // the second link adds its size but not its disk space; orphans and the p<->q cycle are left out
        assert_eq!((root.size, root.alloc, root.files, root.folders, root.mtime), (208, 4608, 4, 2, 14));
        let f = (0..x.nodes.len() as u32).find(|&i| s(x.name(i)) == "f.txt").unwrap();
        assert_eq!((s(&x.path(f)), s(x.ext(f))), (r"C:\a\b\f.txt".into(), "txt".into()));
        assert_eq!(s(&x.path(0)), r"C:\");
        assert!(x.nodes.iter().enumerate().skip(1).all(|(i, n)| (n.parent as usize) < i && x.children(n.parent).contains(&(i as u32))));
        let order: Vec<String> = x.sorted_children(0).iter().map(|&i| s(x.name(i))).collect();
        assert_eq!(order, ["a", "f2.txt", "h"]);
    }
}
