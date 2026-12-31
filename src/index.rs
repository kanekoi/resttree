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

    /// Like `new`, with the first `units` units ready to be filled through `address`; writers go on behind them.
    pub fn with(units: u32, room: u64) -> Option<Self> {
        let mut names = Self::new(room.max(units as u64 * 2))?;
        let used = units.next_multiple_of(BLOCK);
        if used > names.limit || units > 0 && unsafe { VirtualAlloc(names.base as _, used as usize * 2, MEM_COMMIT, PAGE_READWRITE) }.is_null() { return None; }
        *names.next.get_mut() = used;
        Some(names)
    }

    pub fn address(&self) -> usize { self.base as usize }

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
            let at = self.names.next.try_update(Relaxed, Relaxed, |n| n.checked_add(units).filter(|&e| e <= self.names.limit)).ok()?;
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
        let mut last = std::time::Instant::now(); let on = std::env::var_os("WTRS_LAPS").is_some(); let mut lap = |w: &str| { if on { eprint!("{w} {:.0}  ", last.elapsed().as_secs_f64() * 1e3); } last = std::time::Instant::now(); };
        let blocks: Vec<&[Entry]> = parts.iter().flat_map(|p| p.chunks(1 << 14)).collect();
        let belongs = |e: &&Entry| (e.parent as usize) < ids && e.id != root_id;
        // where each folder's children lie in `kids`: count them, add up, then drop every entry into its folder's range
        let mut end: Vec<AtomicU32> = (0..ids).map(|_| AtomicU32::new(0)).collect();
        parallel(blocks.len(), 1, |r| for e in blocks[r].iter().copied().flatten().filter(belongs) { end[e.parent as usize].fetch_add(1, Relaxed); });
        lap("count");
        let mut total = 0;
        let start: Vec<AtomicU32> = end.iter_mut().map(|c| { let at = total; total += *c.get_mut(); *c.get_mut() = at; AtomicU32::new(at) }).collect();
        lap("sum");
        let mut kids: Vec<&Entry> = Vec::with_capacity(total as usize);
        let kids_at = Shared(kids.as_mut_ptr());
        // SAFETY: fetch_add hands out every place below `total` exactly once, so all of `kids` is written, by one thread each
        parallel(blocks.len(), 1, |r| for e in blocks[r].iter().copied().flatten().filter(belongs) { unsafe { kids_at.at(end[e.parent as usize].fetch_add(1, Relaxed) as usize).write(e) }; });
        unsafe { kids.set_len(total as usize) };

        lap("kids");
        let mut nodes: Vec<Node> = Vec::with_capacity(total as usize + 1);
        let root_entry = parts.iter().flatten().find(|e| e.id == root_id);
        nodes.push(Node { flags: DIR, id: root_id, attrs: root_entry.map_or(0, |e| e.attrs), mtime: root_entry.map_or(0, |e| e.mtime), ..Default::default() });
        lap("root");
        let node = Shared(nodes.as_mut_ptr());
        // Level by level. A folder's range is taken by whoever swaps it out first, so damaged parent cycles end by themselves.
        // SAFETY for both blocks: a thread writes only the nodes of its own range, or the children of those, which are nobody else's;
        // `len` never passes `total + 1` because every place in `kids` is taken at most once.
        let (mut levels, mut len) = (vec![0..1usize], 1usize);
        while let Some(level) = levels.last().cloned().filter(|l| !l.is_empty()) {
            parallel(level.len(), 1 << 10, |r| for i in r {
                let n = unsafe { &mut *node.at(level.start + i) };
                if n.is_dir() && (n.id as usize) < ids {
                    let to = end[n.id as usize].load(Relaxed);
                    n.first_child = start[n.id as usize].swap(to, Relaxed); // for now: where its entries lie in `kids`
                    n.child_count = to - n.first_child;
                }
            });
            let from = len;
            let firsts: Vec<u32> = level.clone().map(|i| { let at = len as u32; len += unsafe { (*node.at(i)).child_count } as usize; at }).collect();
            parallel(level.len(), 1 << 8, |r| for i in r {
                let n = unsafe { &mut *node.at(level.start + i) };
                let entries = &kids[n.first_child as usize..(n.first_child + n.child_count) as usize];
                n.first_child = firsts[i];
                for (k, e) in entries.iter().enumerate() {
                    if let Some(ahead) = entries.get(k + 12) { prefetch(*ahead); }
                    unsafe { node.at(firsts[i] as usize + k).write(Node { size: e.size, alloc: e.alloc, parent: (level.start + i) as u32, name: e.name, name_len: e.name_len, flags: e.flags, mtime: e.mtime, attrs: e.attrs, id: e.id, ..Default::default() }) };
                }
            });
            levels.push(from..len);
        }
        lap("nodes");
        // sizes, counts and dates: from the deepest level up, every folder adds up its own children
        for level in levels.iter().rev().skip(1) {
            parallel(level.len(), 1 << 10, |r| for i in r {
                let n = unsafe { &mut *node.at(level.start + i) };
                for c in n.first_child..n.first_child + n.child_count {
                    let c = unsafe { &*node.at(c as usize) };
                    n.size = n.size.wrapping_add(c.size);
                    if !c.is_link() { n.alloc = n.alloc.wrapping_add(c.alloc); }
                    n.mtime = n.mtime.max(c.mtime);
                    if c.is_dir() { n.files += c.files; n.folders += c.folders + 1; } else { n.files += 1; }
                }
            });
        }
        unsafe { nodes.set_len(len) };
        lap("rollup"); if on { eprintln!("levels {}", levels.len()); }
        Self { nodes, names, root, volume: Volume::default(), skipped: 0 }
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

    /// Whether the node's path begins with `prefix`.
    pub fn path_starts(&self, i: u32, prefix: &[u16]) -> bool { self.path(i).starts_with(prefix) }

    /// The extension without the dot, as written; empty for none, for folders and for names such as `.gitignore` it is what follows the dot.
    pub fn ext(&self, i: u32) -> &[u16] {
        if self.nodes[i as usize].is_dir() { return &[]; }
        let name = self.name(i);
        match name.iter().rposition(|&c| c == b'.' as u16) { Some(p) => &name[p + 1..], None => &[] }
    }

    /// Children of `i`, largest first (by allocated size, then size, then name: the order on the disk differs from scan to scan).
    pub fn sorted_children(&self, i: u32) -> Vec<u32> {
        let mut v: Vec<u32> = self.children(i).collect();
        v.sort_unstable_by(|&a, &b| {
            let (x, y) = (&self.nodes[a as usize], &self.nodes[b as usize]);
            (y.alloc, y.size).cmp(&(x.alloc, x.size)).then_with(|| self.name(a).cmp(self.name(b)))
        });
        v
    }
}

/// Runs `work` over 0..n in pieces of `piece` on all processors; small jobs stay on this thread.
pub fn parallel(n: usize, piece: usize, work: impl Fn(Range<usize>) + Sync) {
    let threads = std::thread::available_parallelism().map_or(4, |t| t.get()).min(n.div_ceil(piece));
    if threads <= 1 { return work(0..n); }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let run = || loop {
        let at = next.fetch_add(piece, Relaxed);
        if at >= n { break; }
        work(at..(at + piece).min(n));
    };
    std::thread::scope(|s| { for _ in 1..threads { s.spawn(run); } run(); });
}

/// A pointer that threads may share; each use says why its writes do not meet.
struct Shared<T>(*mut T);
unsafe impl<T> Sync for Shared<T> {}
impl<T> Shared<T> { fn at(&self, i: usize) -> *mut T { self.0.wrapping_add(i) } }

#[inline(always)]
fn prefetch<T>(p: &T) {
    #[cfg(target_arch = "x86_64")]
    unsafe { std::arch::x86_64::_mm_prefetch(p as *const T as *const i8, std::arch::x86_64::_MM_HINT_T0) };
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

    #[test]
    fn folders_with_neighbouring_ids_keep_their_own_children() {
        // folder 21 is entered before folder 20, whose children lie right before those of 21
        let x = sample(&[(21, 5, "outer", true, 0, 0, false), (20, 21, "inner", true, 0, 0, false), (30, 20, "a", false, 1, 1, false), (31, 21, "b", false, 2, 2, false), (32, 21, "c", false, 4, 4, false)]);
        assert_eq!((x.nodes.len(), x.nodes[0].size, x.nodes[0].files, x.nodes[0].folders), (6, 7, 3, 2));
    }
}
