//! Parallel directory walk: folders, drives without an MFT, and runs without administrator rights.
//!
//! Each folder costs a few trips through the file system filter stack (open, list, close), so all the work here is about making few
//! trips and having many under way: folders open relative to their parent's handle, one listing call returns everything an `Entry`
//! needs, and threads without work take waiting folders from busy ones.
use super::Progress;
use crate::index::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;

/// Threads and listing buffer (bytes). 8 to 24 threads and 32 to 256 KB timed the same within the noise of a busy PC; see `walk_with`.
const THREADS: usize = 16;
const BUFFER: usize = 64 << 10;

#[repr(C)]
struct ObjectAttributes { length: u32, root: HANDLE, name: *const UNICODE_STRING, attributes: u32, security: *const u8, quality: *const u8 }
#[repr(C)]
#[derive(Default)]
struct IoStatus { status: usize, information: usize }

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(handle: *mut HANDLE, access: u32, attributes: *const ObjectAttributes, io: *mut IoStatus, share: u32, options: u32) -> NTSTATUS;
    fn NtQueryDirectoryFile(file: HANDLE, event: HANDLE, apc: *const u8, context: *const u8, io: *mut IoStatus, buffer: *mut u8, length: u32,
        class: i32, single: u8, name: *const UNICODE_STRING, restart: u8) -> NTSTATUS;
}

const FILE_DIRECTORY_FILE: u32 = 0x1;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;
const FILE_OPEN_REPARSE_POINT: u32 = 0x20_0000;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Tags with this bit stand for another name (junction, symlink); the others (OneDrive, WOF, dedup) are ordinary folders with extras.
const NAME_SURROGATE: u32 = 0x2000_0000;

/// A listing class: its number and where the name starts. Both share one layout up to the EA size / reparse tag at 64.
#[derive(Clone, Copy)]
struct Class { number: i32, name: usize }
const ID_FULL: Class = Class { number: 38, name: 80 }; // FileIdFullDirectoryInformation: the file id is at 72
const FULL: Class = Class { number: 2, name: 68 }; // FileFullDirectoryInformation: for file systems that have no ids

/// An open folder.
struct Dir(HANDLE);
unsafe impl Send for Dir {}
unsafe impl Sync for Dir {}
impl Drop for Dir { fn drop(&mut self) { unsafe { CloseHandle(self.0) }; } }

impl Dir {
    /// Opens a folder inside this one. The name comes from a listing, so it matches exactly, also in case sensitive (WSL) folders.
    fn open(&self, name: &[u16]) -> Result<Dir, NTSTATUS> {
        let bytes = (name.len() * 2) as u16;
        let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: name.as_ptr() as *mut u16 };
        let attributes = ObjectAttributes { length: size_of::<ObjectAttributes>() as u32, root: self.0, name: &name, attributes: 0, security: std::ptr::null(), quality: std::ptr::null() };
        // OPEN_REPARSE_POINT: a folder swapped for a junction after the listing is not followed, and cloud folders need no provider
        let options = FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_OPEN_REPARSE_POINT;
        let (mut handle, mut io) = (std::ptr::null_mut(), IoStatus::default());
        let status = unsafe { NtOpenFile(&mut handle, FILE_LIST_DIRECTORY | SYNCHRONIZE, &attributes, &mut io, SHARE_ALL, options) };
        if status < 0 { Err(status) } else { Ok(Dir(handle)) }
    }

    /// The next entries of this folder, as a byte count in `buffer`; 0 = no more.
    fn list(&self, class: Class, buffer: &mut [u64]) -> Result<usize, NTSTATUS> {
        let mut io = IoStatus::default();
        let status = unsafe {
            NtQueryDirectoryFile(self.0, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), &mut io, buffer.as_mut_ptr() as *mut u8, size_of_val(buffer) as u32,
                class.number, 0, std::ptr::null(), 0)
        };
        match status {
            STATUS_NO_MORE_FILES | STATUS_NO_SUCH_FILE => Ok(0),
            s if s < 0 => Err(s),
            _ => Ok(io.information.min(size_of_val(buffer))),
        }
    }
}

/// A folder still to be listed. Its name is in `Names`; the parent's handle closes when the last of its subfolders has been opened.
/// Threads work depth first, so the open handles stay near threads x depth.
struct Job { parent: Arc<Dir>, name: u32, name_len: u16, id: u32 }

struct Queue { jobs: Vec<Job>, idle: usize, stop: bool }

/// One bit per MFT record, in chunks made on first use: which files were already seen under another name.
struct Seen(Vec<OnceLock<Box<[AtomicU64]>>>);

impl Seen {
    const CHUNK: u64 = 1 << 20;
    fn new() -> Self { Self((0..(1u64 << 32) / Self::CHUNK).map(|_| OnceLock::new()).collect()) }
    /// Marks the file; true when it was marked before.
    fn again(&self, file_id: u64) -> bool {
        if file_id == 0 { return false; } // not a real NTFS: some drivers only claim to be one
        let record = file_id & 0xFFFF_FFFF_FFFF;
        let Some(chunk) = self.0.get((record / Self::CHUNK) as usize) else { return false };
        let bits = chunk.get_or_init(|| (0..Self::CHUNK / 64).map(|_| AtomicU64::new(0)).collect());
        let bit = 1u64 << (record % 64);
        bits[(record % Self::CHUNK / 64) as usize].fetch_or(bit, Relaxed) & bit != 0
    }
}

struct Walk<'a> {
    progress: &'a Progress,
    names: &'a Names,
    class: Class,
    /// Set on local NTFS only, where the low 48 bits of a file id are its MFT record.
    seen: Option<Seen>,
    threads: usize,
    buffer: usize,
    queue: Mutex<Queue>,
    wake: Condvar,
    /// Threads without work, readable without the lock.
    hungry: AtomicUsize,
    next_id: AtomicU32,
    skipped: AtomicU32,
    no_memory: AtomicBool,
}

impl Walk<'_> {
    fn lock(&self) -> MutexGuard<'_, Queue> { self.queue.lock().unwrap_or_else(PoisonError::into_inner) }

    fn stop(&self) {
        self.lock().stop = true;
        self.wake.notify_all();
    }

    /// Waits for work; None when all threads are out of it or the walk was stopped.
    fn take(&self, local: &mut Vec<Job>) -> Option<Job> {
        let mut q = self.lock();
        q.idle += 1;
        loop {
            if q.stop { return None; }
            if !q.jobs.is_empty() {
                let share = q.jobs.len().div_ceil(q.idle);
                q.idle -= 1;
                self.hungry.store(q.idle, Relaxed);
                let from = q.jobs.len() - share;
                local.extend(q.jobs.drain(from..));
                return local.pop();
            }
            // nobody holds work and the queue is empty: that is the end. Counted under the lock, so no wakeup can be missed.
            if q.idle == self.threads {
                q.stop = true;
                self.wake.notify_all();
                return None;
            }
            self.hungry.store(q.idle, Relaxed);
            q = self.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Hands the older half of this thread's folders (the ones nearest the root, so the biggest) to threads without work.
    fn give(&self, local: &mut Vec<Job>) {
        if local.len() < 2 || self.hungry.load(Relaxed) == 0 { return; }
        let half = local.len() / 2;
        self.lock().jobs.extend(local.drain(..half));
        if half == 1 { self.wake.notify_one() } else { self.wake.notify_all() }
    }

    /// One thread's work, starting with the root folder if it gets it. Returns its share of the entries, in chunks that never move.
    fn run(&self, root: Option<Dir>) -> Vec<Vec<Entry>> {
        let mut t = Thread { walk: self, names: NameWriter::new(self.names), parts: vec![], part: vec![], jobs: vec![], id: 0, id_end: 0 };
        let mut buffer = vec![0u64; self.buffer / 8];
        let mut next = root.map(|dir| (dir, 0));
        loop {
            if let Some((dir, id)) = next.take() && t.folder(Arc::new(dir), id, &mut buffer).is_none() {
                self.no_memory.store(true, Relaxed);
                self.stop();
                break;
            }
            let Some(job) = t.jobs.pop().or_else(|| self.take(&mut t.jobs)) else { break };
            if self.progress.cancel.load(Relaxed) { self.stop(); break; }
            match job.parent.open(self.names.get(job.name, job.name_len)) {
                Ok(dir) => next = Some((dir, job.id)),
                Err(_) => { self.skipped.fetch_add(1, Relaxed); }
            }
        }
        t.parts.push(t.part);
        t.parts
    }
}

struct Thread<'a> { walk: &'a Walk<'a>, names: NameWriter<'a>, parts: Vec<Vec<Entry>>, part: Vec<Entry>, jobs: Vec<Job>, id: u32, id_end: u32 }

const PART: usize = 1 << 14; // entries

impl Thread<'_> {
    /// Lists one folder and queues its subfolders. None: out of memory.
    fn folder(&mut self, dir: Arc<Dir>, id: u32, buffer: &mut [u64]) -> Option<()> {
        loop {
            match dir.list(self.walk.class, buffer) {
                Ok(0) => return Some(()),
                Ok(bytes) => self.entries(&dir, id, unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, bytes) })?,
                Err(_) => { self.walk.skipped.fetch_add(1, Relaxed); return Some(()); }
            }
            self.walk.give(&mut self.jobs);
        }
    }

    /// Turns one filled buffer into entries. Every offset is checked: the data can come from a server or a third party file system.
    fn entries(&mut self, dir: &Arc<Dir>, parent: u32, data: &[u8]) -> Option<()> {
        let class = self.walk.class;
        let (mut at, mut count) = (0, 0);
        while let Some(head) = data.get(at..at + class.name) {
            let u32_at = |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
            let u64_at = |o: usize| u32_at(o) as u64 | (u32_at(o + 4) as u64) << 32;
            let Some(name) = data.get(at + class.name..at + class.name + u32_at(60) as usize) else { break };
            if name != b".\0" && name != b".\0.\0" {
                let (attrs, tag) = (u32_at(56), u32_at(64));
                let folder = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
                if self.id_end - self.id < 2 {
                    self.id = self.walk.next_id.fetch_add(1024, Relaxed);
                    self.id_end = self.id + 1024;
                }
                // The id after a folder stays unused: `Index::build` ends a folder's range at the next id's start, which it
                // overwrites when that next id is a folder entered earlier (an empty folder then showed another one's files).
                let id = self.id;
                self.id += 1 + folder as u32;
                let (name, name_len) = self.names.push(name)?;
                let link = !folder && self.walk.seen.as_ref().is_some_and(|s| s.again(u64_at(72)));
                if self.part.len() == self.part.capacity() { self.parts.push(std::mem::replace(&mut self.part, Vec::with_capacity(PART))); }
                self.part.push(Entry {
                    size: if folder { 0 } else { u64_at(40) }, alloc: if folder { 0 } else { u64_at(48) }, id, parent, name, name_len,
                    flags: if folder { DIR } else if link { LINK } else { 0 }, mtime: unix_time(u64_at(24)), attrs,
                });
                // the EA size field holds the reparse tag only when the attribute says so
                if folder && (attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 || tag & NAME_SURROGATE == 0) {
                    self.jobs.push(Job { parent: dir.clone(), name, name_len, id });
                }
                count += 1;
            }
            match u32_at(0) { 0 => break, next => at += next as usize }
        }
        self.walk.progress.done.fetch_add(count, Relaxed);
        Some(())
    }
}

/// FILETIME to seconds since 1970; 0 when older.
fn unix_time(filetime: u64) -> u32 { ((filetime / 10_000_000) as i64 - 11_644_473_600).clamp(0, u32::MAX as i64) as u32 }

/// The clean absolute path of what the user gave: `C:\` for a drive, no trailing backslash for a folder, no `\\?\`.
fn clean(root: &str) -> Result<String, String> {
    if root.is_empty() { return Err("No folder was given".into()); }
    let mut path = match root.strip_prefix(r"\\?\UNC\") { Some(p) => format!(r"\\{p}"), None => root.strip_prefix(r"\\?\").unwrap_or(root).to_string() };
    // Windows takes a bare `C:` as the current folder of that drive
    if path.len() == 2 && path.ends_with(':') { path.push('\\'); }
    let path = std::path::absolute(&path).map_err(|e| format!("Cannot use the path {root}: {e}"))?;
    let bare = path.to_str().ok_or_else(|| format!("Cannot use the path {root}"))?.trim_end_matches('\\');
    Ok(if bare.ends_with(':') { format!(r"{bare}\") } else { bare.to_string() })
}

/// Opens the folder the walk starts from. A junction given as the root is followed: the user asked for it.
fn open_root(path: &[u16]) -> std::io::Result<Dir> {
    let handle = unsafe { CreateFileW(path.as_ptr(), FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE, SHARE_ALL, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if handle == INVALID_HANDLE_VALUE { Err(std::io::Error::last_os_error()) } else { Ok(Dir(handle)) }
}

/// Only there a file id is known to hold the MFT record number. Servers can say NTFS too, with ids of their own.
/// shortcut: hard links on ReFS and network drives count twice, compare full 128 bit ids there when someone needs it
fn is_local_ntfs(dir: &Dir) -> bool {
    let (mut fs, mut remote): ([u16; 16], FILE_REMOTE_PROTOCOL_INFO) = ([0; 16], unsafe { std::mem::zeroed() });
    let known = unsafe { GetVolumeInformationByHandleW(dir.0, std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), fs.as_mut_ptr(), 16) } != 0;
    let is_remote = unsafe { GetFileInformationByHandleEx(dir.0, FileRemoteProtocolInfo, &mut remote as *mut _ as _, size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u32) } != 0;
    known && !is_remote && fs[..5] == [b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0]
}

/// Walks `root`: a drive (`C:\` or `C:`), a folder or a network path, of any length.
pub fn walk(root: &str, progress: &Progress) -> Result<Index, String> { walk_with(root, progress, THREADS, BUFFER) }

/// `walk` with a chosen number of threads and listing buffer size in bytes.
pub fn walk_with(root: &str, progress: &Progress, threads: usize, buffer: usize) -> Result<Index, String> {
    let root = clean(root)?;
    // the `\\?\` form has no length limit. The closing backslash is needed by share roots, and free space wants it too.
    let long = match root.strip_prefix(r"\\") { Some(unc) => format!(r"\\?\UNC\{unc}\"), None => format!(r"\\?\{}\", root.trim_end_matches('\\')) };
    let long = crate::util::wide(&long);
    let fail = |e: std::io::Error| format!("Cannot open {root}: {e}");
    let dir = open_root(&long).map_err(fail)?;
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandleEx(dir.0, FileBasicInfo, &mut info as *mut _ as _, size_of::<FILE_BASIC_INFO>() as u32) } == 0 { return Err(fail(std::io::Error::last_os_error())); }
    if info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 { return Err(format!("{root} is a file, not a folder")); }

    // which listing the file system knows; asked on a handle of its own, because asking moves the cursor
    let mut class = ID_FULL;
    match open_root(&long).map_err(fail)?.list(class, &mut [0u64; 512]) {
        Err(STATUS_INVALID_INFO_CLASS | STATUS_INVALID_PARAMETER | STATUS_NOT_SUPPORTED | STATUS_NOT_IMPLEMENTED) => class = FULL,
        Err(status) => return Err(fail(std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32))),
        Ok(_) => {}
    }

    let names = Names::new(u32::MAX as u64).ok_or("Out of memory")?;
    let threads = threads.max(1);
    let walk = Walk {
        progress, names: &names, class, seen: (class.number == ID_FULL.number && is_local_ntfs(&dir)).then(Seen::new), threads, buffer,
        queue: Mutex::new(Queue { jobs: vec![], idle: 0, stop: false }), wake: Condvar::new(), hungry: AtomicUsize::new(0),
        next_id: AtomicU32::new(1), skipped: AtomicU32::new(0), no_memory: AtomicBool::new(false),
    };
    // the root's own entry first: `Index::build` looks for it from the front
    let mut parts = vec![vec![Entry { size: 0, alloc: 0, id: 0, parent: NONE, name: 0, name_len: 0, flags: DIR, mtime: unix_time(info.LastWriteTime as u64), attrs: info.FileAttributes }]];
    std::thread::scope(|s| {
        let others: Vec<_> = (1..threads).map(|_| s.spawn(|| walk.run(None))).collect();
        parts.extend(walk.run(Some(dir)));
        for t in others { parts.extend(t.join().unwrap_or_default()); }
    });
    if progress.cancel.load(Relaxed) { return Err("cancelled".into()); }
    if walk.no_memory.load(Relaxed) { return Err(format!("Out of memory while reading {root}")); }

    let (ids, skipped) = (walk.next_id.load(Relaxed) as usize, walk.skipped.load(Relaxed));
    drop(walk);
    let mut index = Index::build(&parts, names, root.encode_utf16().collect(), 0, ids);
    index.skipped = skipped;
    unsafe { GetDiskFreeSpaceExW(long.as_ptr(), std::ptr::null_mut(), &mut index.volume.capacity, &mut index.volume.free) };
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::fs::MetadataExt, path::{Path, PathBuf}};

    /// An empty folder of its own under the crate's target folder.
    fn temp(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("walk-tests").join(format!("{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        PathBuf::from(dir.to_str().unwrap().replace('/', r"\"))
    }

    fn scan(root: &Path) -> Index { walk(root.to_str().unwrap(), &Progress::default()).unwrap() }

    fn paths(x: &Index) -> Vec<String> {
        let mut v: Vec<String> = (1..x.nodes.len() as u32).map(|i| String::from_utf16_lossy(&x.path(i))).collect();
        v.sort();
        v
    }

    fn node(x: &Index, name: &str) -> Node {
        let units: Vec<u16> = name.encode_utf16().collect();
        x.nodes[(1..x.nodes.len() as u32).find(|&i| x.name(i) == units).unwrap() as usize]
    }

    /// Plain single threaded walk: (size, files, folders, paths).
    fn plain(dir: &Path) -> (u64, u32, u32, Vec<String>) {
        let mut out = (0, 0, 0, vec![]);
        for e in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let m = e.metadata().unwrap();
            out.3.push(e.path().to_str().unwrap().to_string());
            if m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 { out.0 += m.len(); out.1 += 1; continue; }
            out.2 += 1;
            if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { continue; }
            let inner = plain(&e.path());
            out = (out.0 + inner.0, out.1 + inner.1, out.2 + inner.2, [out.3, inner.3].concat());
        }
        out.3.sort();
        out
    }

    #[test]
    fn finds_what_a_plain_walk_finds() {
        let t = temp("tree");
        for i in 0..40 {
            let d = t.join(format!("d{}", i % 7)).join(format!("e{i}"));
            fs::create_dir_all(&d).unwrap();
            fs::create_dir(d.join("zz last in its folder, and empty")).unwrap();
            for j in 0..i { fs::write(d.join(format!("file {j} \u{103}\u{219}.txt")), vec![b'x'; i * j * 37]).unwrap(); }
        }
        fs::create_dir(t.join("empty")).unwrap();
        // more than one listing buffer
        fs::create_dir(t.join("many")).unwrap();
        for i in 0..1500 { fs::write(t.join("many").join(format!("a rather long file name to fill the buffer {i:05}")), b"").unwrap(); }
        fs::write(t.join("big.bin"), vec![1u8; 100_000]).unwrap();
        fs::hard_link(t.join("big.bin"), t.join("empty").join("big link.bin")).unwrap();
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(t.join("d1").join("up")).arg(&t).output().unwrap();
        assert!(made.status.success(), "{made:?}");

        let progress = Progress::default();
        let x = walk(t.to_str().unwrap(), &progress).unwrap();
        let (size, files, folders, all) = plain(&t);
        let root = x.nodes[0];
        assert_eq!((root.size, root.files, root.folders, x.skipped), (size, files, folders, 0));
        assert_eq!(paths(&x), all);
        assert_eq!(progress.done.load(Relaxed), all.len() as u64);

        let up = node(&x, "up");
        assert!(up.is_dir() && up.child_count == 0 && up.size == 0 && up.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0);
        assert_eq!(node(&x, "empty").files, 1);
        // the two names of one file: both show the size, only one adds disk space
        let (a, b) = (node(&x, "big.bin"), node(&x, "big link.bin"));
        assert!(a.is_link() != b.is_link() && a.size == 100_000 && b.size == 100_000 && a.alloc == 102_400);
        assert_eq!(root.alloc, x.nodes.iter().skip(1).filter(|n| !n.is_dir() && !n.is_link()).map(|n| n.alloc).sum::<u64>());
        assert_eq!(x.nodes.iter().filter(|n| n.is_link()).count(), 1);
        let secs = fs::metadata(t.join("big.bin")).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(a.mtime as u64, secs);
        assert!(x.volume.capacity > x.volume.free && x.volume.free > 0);
        assert!(root.attrs & FILE_ATTRIBUTE_DIRECTORY != 0);

        // any number of threads and a buffer that holds few names give the same tree
        for (threads, buffer) in [(1, 4096), (3, 4096), (24, 65536)].repeat(20) {
            assert_eq!(paths(&walk_with(t.to_str().unwrap(), &Progress::default(), threads, buffer).unwrap()), all, "{threads} threads");
        }
        fs::remove_dir(t.join("d1").join("up")).unwrap();
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn long_paths_and_every_way_to_write_a_root() {
        let t = temp("long");
        let mut deep = PathBuf::from(format!(r"\\?\{}", t.display()));
        for _ in 0..6 { deep.push("a folder with quite a long name ".repeat(3).trim_end()); }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("end.txt"), b"hello").unwrap();
        let x = scan(&t);
        assert_eq!((x.nodes[0].files, x.nodes[0].folders, x.nodes[0].size, x.skipped), (1, 6, 5, 0));
        let plain_deep = deep.to_str().unwrap()[4..].to_string();
        assert!(plain_deep.len() > 260);
        for root in [plain_deep.clone(), format!(r"{plain_deep}\"), deep.to_str().unwrap().to_string(), plain_deep.replace('\\', "/")] {
            let x = walk(&root, &Progress::default()).unwrap();
            assert_eq!((String::from_utf16_lossy(&x.root), x.nodes[0].files), (plain_deep.clone(), 1), "{root}");
            assert!(x.volume.capacity > 0, "{root}");
        }
        fs::remove_dir_all(format!(r"\\?\{}", t.display())).unwrap();

        assert_eq!([clean("C:").unwrap(), clean(r"C:\").unwrap(), clean("c:/").unwrap()], [r"C:\", r"C:\", r"c:\"]);
        assert_eq!([clean(r"C:\a\.\b\..\").unwrap(), clean(r"\\?\UNC\srv\share\").unwrap(), clean(r"\\srv\share\x\").unwrap()], [r"C:\a", r"\\srv\share", r"\\srv\share\x"]);
    }

    #[test]
    fn bad_roots_and_cancel_are_errors() {
        let t = temp("bad");
        let fails = |p: &Path| walk(p.to_str().unwrap(), &Progress::default()).err().unwrap();
        let missing = fails(&t.join("not here"));
        assert!(missing.contains("not here") && missing.contains("os error 2"), "{missing}");
        fs::write(t.join("file.txt"), b"x").unwrap();
        assert!(fails(&t.join("file.txt")).contains("file.txt"));
        assert!(walk("", &Progress::default()).is_err());
        fs::create_dir(t.join("sub")).unwrap();
        let progress = Progress::default();
        progress.cancel.store(true, Relaxed);
        assert_eq!(walk(t.to_str().unwrap(), &progress).err().unwrap(), "cancelled");
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn dates_and_seen_files() {
        assert_eq!([unix_time(0), unix_time(116_444_736_000_000_000), unix_time(116_444_736_010_000_000), unix_time(u64::MAX)], [0, 0, 1, u32::MAX]);
        let seen = Seen::new();
        assert_eq!([seen.again(5), seen.again(5 | 3 << 48), seen.again(6), seen.again(u64::MAX), seen.again(u64::MAX)], [false, true, false, false, false]);
    }
}
