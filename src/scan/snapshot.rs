//! Makes every scan after the first one fast: the entries of the last scan are kept in a file, and NTFS's change journal says which
//! records changed since. Only those are read again, through the file system itself, so they are newer than what lies on the disk.
//!
//! A file that stays open while it grows is noted in the journal once, not at every write. Such files are remembered as "open" and read
//! again every time until the journal says they were closed.
use super::{mft::{Handle, Table, ioctl, open, read_at}, record::*};
use crate::{index::*, util::wide};
use std::{fs, io::{Read, Write}, path::PathBuf, ptr::null_mut, sync::atomic::{AtomicUsize, Ordering::Relaxed}};
use windows_sys::Win32::{Foundation::*, Security::*, Storage::FileSystem::*, System::Ioctl::*};

const MAGIC: u64 = u64::from_le_bytes(*b"WTRSv001");
/// How long after a change its record may still be missing on the disk: Windows writes the table back lazily.
const SETTLE: i64 = 180 * 10_000_000;

/// Now, in seconds since 1970.
pub fn seconds() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) }

/// One bit per record.
pub struct Marks(Vec<u64>);
impl Marks {
    pub fn count(&self) -> usize { self.0.iter().map(|w| w.count_ones() as usize).sum() }
    pub fn new(records: usize) -> Self { Self(vec![0; records / 64 + 1]) }
    pub fn set(&mut self, r: u64) { if let Some(w) = self.0.get_mut((r / 64) as usize) { *w |= 1 << (r % 64); } }
    fn clear(&mut self, r: u64) { if let Some(w) = self.0.get_mut((r / 64) as usize) { *w &= !(1 << (r % 64)); } }
    pub fn has(&self, r: u32) -> bool { self.0.get(r as usize / 64).is_some_and(|w| w >> (r % 64) & 1 != 0) }
    pub fn add(&mut self, o: &Marks) { for (a, b) in self.0.iter_mut().zip(&o.0) { *a |= b; } }
    pub fn list(&self) -> Vec<u32> {
        self.0.iter().enumerate().flat_map(|(i, &w)| (0..64).filter(move |b| w >> b & 1 != 0).map(move |b| (i * 64 + b) as u32)).collect()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Journal { pub id: u64, pub first: i64, pub next: i64, pub max: u64 }

pub fn journal(volume: &Handle) -> Result<Journal, u32> {
    let mut j: [USN_JOURNAL_DATA_V0; 2] = unsafe { std::mem::zeroed() };
    ioctl(volume, FSCTL_QUERY_USN_JOURNAL, &(), &mut j)?;
    Ok(Journal { id: j[0].UsnJournalID, first: j[0].FirstUsn, next: j[0].NextUsn, max: j[0].MaximumSize })
}

/// What the journal tells between two positions.
pub struct Changes { pub changed: Marks, pub open: Marks, pub next: i64 }

/// Follows the journal from `from` to its end. Records older than `since` (file time) only count for the open files.
pub fn follow(volume: &Handle, j: &Journal, from: i64, since: i64, mut open: Marks, records: usize) -> Result<Changes, u32> {
    let (mut changed, mut at) = (Marks::new(records), from);
    let mut buf = vec![0u64; (1 << 20) / 8];
    loop {
        let ask = READ_USN_JOURNAL_DATA_V0 { StartUsn: at, ReasonMask: u32::MAX, ReturnOnlyOnClose: 0, Timeout: 0, BytesToWaitFor: 0, UsnJournalID: j.id };
        let n = ioctl(volume, FSCTL_READ_USN_JOURNAL, &ask, &mut buf)?;
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
        at = buf[0] as i64;
        if n <= 8 { return Ok(Changes { changed, open, next: at }); }
        note(&bytes[8..], since, &mut changed, &mut open);
    }
}

/// Marks what a run of version 2 journal records says.
fn note(mut b: &[u8], since: i64, changed: &mut Marks, open: &mut Marks) {
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    while b.len() >= 60 {
        let len = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
        if len < 60 || len > b.len() || b[4] != 2 { break; }
        let (file, folder) = (u64_at(b, 8) & RECORD_MASK, u64_at(b, 16) & RECORD_MASK);
        let reason = u32::from_le_bytes(b[40..44].try_into().unwrap());
        if reason & USN_REASON_CLOSE != 0 { open.clear(file); } else { open.set(file); }
        if u64_at(b, 32) as i64 >= since { changed.set(file); changed.set(folder); } // the folder's own date changes with it
        b = &b[len..];
    }
}

/// Reads one record through the file system: up to date even when it is not on the disk yet. None: the record is not in use.
fn fetch<'a>(volume: &Handle, id: u32, buf: &'a mut [u64]) -> Option<&'a [u8]> {
    let n = ioctl(volume, FSCTL_GET_NTFS_FILE_RECORD, &(id as u64), buf).ok()?;
    if buf[0] & RECORD_MASK != id as u64 || n < 12 { return None; } // for a free record NTFS answers with the next lower one in use
    let b = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
    let len = u32::from_le_bytes(b[8..12].try_into().ok()?) as usize;
    b.get(12..(12 + len).min(n)).filter(|b| in_use(b))
}

/// The content of an attribute list attribute.
fn list_content(table: &Table, a: &[u8]) -> Option<Vec<u8>> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(a.get(o..o + 2)?.try_into().ok()?) as usize);
    let u64_at = |o: usize| Some(u64::from_le_bytes(a.get(o..o + 8)?.try_into().ok()?));
    if a.get(8)? == &0 { return Some(a.get(u16_at(0x14)?..)?.to_vec()); }
    let size = usize::try_from(u64_at(0x30)?).ok().filter(|&s| s <= 1 << 20)?;
    let mut out = vec![];
    for (lcn, clusters) in runs(a.get(u16_at(0x20)?..)?)? {
        if lcn == u64::MAX || out.len() >= size { break; }
        let len = (clusters.checked_mul(table.cluster)?).min((size - out.len()) as u64).next_multiple_of(table.cluster) as usize;
        let from = out.len();
        out.resize(from + len, 0);
        table.read_clusters(lcn.checked_mul(table.cluster)?, &mut out[from..])?;
    }
    out.truncate(size);
    Some(out)
}

/// Reads the marked records again and puts what they hold now in the place of what the entries said about them.
pub fn patch(table: &Table, volume: &Handle, names: &Names, parts: &mut Vec<Vec<Entry>>, marks: &Marks) -> Result<usize, String> {
    let ids = marks.list();
    let next = AtomicUsize::new(0);
    let work = || -> Option<(Vec<Entry>, Vec<Piece>)> {
        let (mut sink, mut buf, mut other) = (Sink::new(NameWriter::new(names), 256), vec![0u64; 640], vec![0u64; 640]);
        loop {
            let i = next.fetch_add(16, Relaxed);
            if i >= ids.len() { return Some((sink.entries, sink.pieces)); }
            for &id in &ids[i..(i + 16).min(ids.len())] {
                let Some(b) = fetch(volume, id, &mut buf) else { continue };
                if !read(b, &mut sink.rec) || sink.rec.base != 0 { continue; } // now part of another file, which has its own mark
                let list = sink.rec.list;
                sink.take(id, b)?;
                let Some((from, to)) = list else { continue };
                for r in list_records(&list_content(table, &b[from..to]).unwrap_or_default(), id) {
                    if let Some(b) = fetch(volume, r, &mut other) && read(b, &mut sink.rec) && sink.rec.base == id { sink.take(r, b)?; }
                }
            }
        }
    };
    // waiting for the drive, not computing: more threads than processors
    let threads = (ids.len() / 32).clamp(1, 32);
    let mut pieces = vec![];
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        for p in parts.iter_mut() { s.spawn(|| p.retain(|e| !marks.has(e.id))); }
        let mut fresh = vec![];
        for w in workers { let (e, p) = w.join().unwrap().ok_or("Out of memory.")?; fresh.push(e); pieces.extend(p); }
        Ok::<_, String>(fresh)
    }).map(|fresh| {
        parts.extend(fresh);
        let mut joined = vec![];
        join(pieces, &mut joined);
        parts.push(joined);
        ids.len()
    })
}

/// Marks from the journal for a scan that starts now: what changed too recently to be on the disk for sure, and what is open.
pub fn recent(volume: &Handle, j: &Journal, records: usize) -> Result<Changes, u32> {
    let now = (seconds() as i64 + 11_644_473_600) * 10_000_000;
    follow(volume, j, j.first, now - SETTLE, Marks::new(records), records)
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Head { magic: u64, serial: u64, journal: u64, usn: i64, full: u64, entries: u64, units: u64, open: u64, records: u64, record: u64 }

/// A snapshot file that fits the volume, its head read.
pub struct Saved { path: PathBuf, head: Head, pub open: Marks, pub journal: u64, pub usn: i64, /** when the whole table was last read, seconds since 1970 */ pub full: u64 }

/// The folder for snapshots: %ProgramData%\wiztree-rs, open to administrators only because it lists every file name of the PC.
/// None when someone else made a folder of that name.
fn folder() -> Option<PathBuf> {
    #[link(name = "advapi32")]
    unsafe extern "system" { fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, revision: u32, out: *mut PSECURITY_DESCRIPTOR, len: *mut u32) -> i32; }
    let dir = PathBuf::from(std::env::var_os("ProgramData")?).join("wiztree-rs");
    let path = wide(dir.to_str()?);
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(wide("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)").as_ptr(), 1, &mut sd, null_mut()) == 0 { return None; }
        let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let made = CreateDirectoryW(path.as_ptr(), &sa) != 0;
        LocalFree(sd as _);
        if made { return Some(dir); }
        let attrs = GetFileAttributesW(path.as_ptr());
        if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return None; }
        let (mut sd, mut n, mut owner, mut defaulted) = ([0u64; 64], 0u32, null_mut(), 0);
        let ok = GetFileSecurityW(path.as_ptr(), OWNER_SECURITY_INFORMATION, sd.as_mut_ptr() as _, 512, &mut n) != 0
            && GetSecurityDescriptorOwner(sd.as_mut_ptr() as _, &mut owner, &mut defaulted) != 0
            && !owner.is_null()
            && (IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0 || IsWellKnownSid(owner, WinLocalSystemSid) != 0);
        ok.then_some(dir)
    }
}

fn file(serial: u64) -> Option<PathBuf> { Some(folder()?.join(format!("{serial:016x}.snap"))) }

fn bytes_of<T: Copy>(v: &[T]) -> &[u8] { unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v)) } }

/// Writes the snapshot next to the old one and swaps them, so a half-written one is never read.
pub fn save(table: &Table, j: &Journal, usn: i64, full: u64, parts: &[Vec<Entry>], names: &Names, open: &Marks) -> std::io::Result<()> {
    let Some(path) = file(table.serial) else { return Ok(()) };
    let temp = path.with_extension("tmp");
    let _ = fs::remove_file(&temp);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let open = open.list();
    let count: usize = parts.iter().map(Vec::len).sum();
    let units: u64 = parts.iter().flatten().map(|e| e.name_len as u64).sum();
    let head = Head { magic: MAGIC, serial: table.serial, journal: j.id, usn, full, entries: count as u64, units, open: open.len() as u64, records: table.records() as u64, record: size_of::<Entry>() as u64 };
    f.write_all(bytes_of(&[head]))?;
    f.write_all(bytes_of(&open))?;
    // names are packed one after another in entry order: the gaps between the threads' blocks and replaced names fall away
    let mut at = 0u32;
    let mut block: Vec<Entry> = Vec::with_capacity(1 << 15);
    for e in parts.iter().flatten() {
        block.push(Entry { name: at, ..*e });
        at += e.name_len as u32;
        if block.len() == block.capacity() { f.write_all(bytes_of(&block))?; block.clear(); }
    }
    f.write_all(bytes_of(&block))?;
    let mut text: Vec<u16> = Vec::with_capacity(1 << 20);
    for e in parts.iter().flatten() {
        if text.len() + e.name_len as usize > text.capacity() { f.write_all(bytes_of(&text))?; text.clear(); }
        text.extend_from_slice(names.get(e.name, e.name_len));
    }
    f.write_all(bytes_of(&text))?;
    drop(f);
    fs::rename(&temp, &path)
}

/// The snapshot of this volume, when there is one that fits it. Everything in it is checked: it may be damaged.
pub fn find(table: &Table) -> Option<Saved> {
    let path = file(table.serial)?;
    let mut f = fs::File::open(&path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut head = [unsafe { std::mem::zeroed::<Head>() }];
    f.read_exact(unsafe { std::slice::from_raw_parts_mut(head.as_mut_ptr() as *mut u8, size_of::<Head>()) }).ok()?;
    let h = head[0];
    if h.magic != MAGIC || h.serial != table.serial || h.record != size_of::<Entry>() as u64 { return None; }
    if h.names()?.checked_add(h.units.checked_mul(2)?)? != size || h.units > u32::MAX as u64 / 2 { return None; }
    let mut list = vec![0u32; h.open as usize];
    read_all(&open_read(&path)?, size_of::<Head>() as u64, &mut list)?;
    let mut open = Marks::new(table.records());
    for r in list { open.set(r as u64); }
    Some(Saved { path, head: h, open, journal: h.journal, usn: h.usn, full: h.full })
}

impl Head {
    fn entries_at(&self) -> Option<u64> { self.open.checked_mul(4)?.checked_add(size_of::<Head>() as u64) }
    fn names(&self) -> Option<u64> { self.entries_at()?.checked_add(self.entries.checked_mul(size_of::<Entry>() as u64)?) }
}

impl Saved {
    /// Entries and names, read by several threads straight into their final place.
    pub fn load(&self, records: usize) -> Option<(Vec<Vec<Entry>>, Names)> {
        let (h, handle) = (self.head, open_read(&self.path)?);
        let (at_entries, at_names) = (h.entries_at()?, h.names()?);
        let names = Names::with(h.units as u32, records as u64 * 256)?;
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8) as u64;
        let (per, per_name) = (h.entries.div_ceil(threads).max(1), h.units.div_ceil(threads).max(1));
        let (names_at, handle) = (names.address(), &handle);
        let parts = std::thread::scope(|s| {
            let texts: Vec<_> = (0..threads).map(|t| s.spawn(move || {
                let (a, b) = ((t * per_name).min(h.units), ((t + 1) * per_name).min(h.units));
                // SAFETY: the threads fill separate ranges of the block that `Names::with` committed
                read_all(handle, at_names + a * 2, unsafe { std::slice::from_raw_parts_mut((names_at as *mut u16).add(a as usize), (b - a) as usize) })
            })).collect();
            let parts: Vec<_> = (0..threads).map(|t| s.spawn(move || {
                let (a, b) = ((t * per).min(h.entries), ((t + 1) * per).min(h.entries));
                let mut v: Vec<Entry> = Vec::with_capacity((b - a) as usize);
                read_all(handle, at_entries + a * size_of::<Entry>() as u64, unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr(), (b - a) as usize) })?;
                unsafe { v.set_len((b - a) as usize) }; // SAFETY: read_all filled all of it, and any bytes are a valid Entry
                v.iter().all(|e| e.name as u64 + e.name_len as u64 <= h.units).then_some(v)
            })).collect();
            let ok = texts.into_iter().all(|t| t.join().unwrap().is_some());
            let parts: Option<Vec<_>> = parts.into_iter().map(|p| p.join().unwrap()).collect();
            parts.filter(|_| ok)
        })?;
        Some((parts, names))
    }
}

fn open_read(path: &std::path::Path) -> Option<Handle> { open(path.to_str()?, GENERIC_READ, FILE_FLAG_SEQUENTIAL_SCAN).ok() }

fn read_all<T: Copy>(h: &Handle, at: u64, out: &mut [T]) -> Option<()> {
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, size_of_val(out)) };
    let mut at = at;
    for c in bytes.chunks_mut(4 << 20) { read_at(h, at, c).ok()?; at += c.len() as u64; }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usn(file: u64, folder: u64, time: i64, reason: u32) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[..4].copy_from_slice(&64u32.to_le_bytes()); b[4] = 2;
        b[8..16].copy_from_slice(&(file | 9 << 48).to_le_bytes()); b[16..24].copy_from_slice(&(folder | 3 << 48).to_le_bytes());
        b[32..40].copy_from_slice(&time.to_le_bytes()); b[40..44].copy_from_slice(&reason.to_le_bytes());
        b
    }

    #[test]
    fn the_journal_marks_changes_and_open_files() {
        let (mut changed, mut open) = (Marks::new(200), Marks::new(200));
        open.set(7); // still open since the last snapshot
        let extend = USN_REASON_DATA_EXTEND;
        let log: Vec<u8> = [usn(50, 5, 10, extend), usn(50, 5, 11, extend | USN_REASON_CLOSE), usn(60, 6, 99, extend), usn(150, 6, 100, USN_REASON_FILE_DELETE | USN_REASON_CLOSE), usn(9999, 5, 100, extend)].concat();
        note(&log, 50, &mut changed, &mut open);
        assert_eq!(changed.list(), [5, 6, 60, 150]); // 50 is older than asked for, 9999 lies outside the table but its folder does not
        assert_eq!(open.list(), [7, 60]);
        note(&[usn(7, 5, 101, USN_REASON_CLOSE), vec![1, 2, 3]].concat(), 50, &mut changed, &mut open);
        assert_eq!((changed.list(), open.list()), (vec![5, 6, 7, 60, 150], vec![60]));
    }

    /// The proof for the journal path: after many kinds of changes it must give what reading the whole table gives.
    #[test]
    #[ignore = "needs administrator rights: reads drive C: and works in a folder of its own in the temp folder"]
    fn journal_scan_equals_full_scan() {
        use super::super::{How, Progress, mft};
        use std::collections::HashMap;
        let dir = std::env::temp_dir().join("wiztree-rs-selftest");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("moves/deep")).unwrap();
        let file = |name: &str, n: usize| fs::write(dir.join(name), vec![7u8; n]).unwrap();
        for (n, size) in [("deleted", 9000), ("grown", 5000), ("renamed", 20000), ("cut", 900_000), ("becomes_small", 50_000), ("moves/deep/inside", 12345), ("linked", 30000), ("same", 777)] { file(n, size); }
        for i in 0..70 { fs::hard_link(dir.join("linked"), dir.join(format!("link with a rather long name so that the names need more than one record {i}"))).unwrap(); }
        let mut held = fs::File::create(dir.join("held_open")).unwrap(); // grows while it stays open: the journal says so only once
        held.write_all(&vec![1; 1 << 20]).unwrap();
        held.sync_all().unwrap();
        let run = |full: bool| {
            let t = std::time::Instant::now();
            let table = Table::open('C').expect("needs administrator rights");
            let found = mft::scan(&table, r"C:\".encode_utf16().collect(), full, &Progress::default()).unwrap();
            println!("{:?} {:.0} ms, {} nodes", found.how, t.elapsed().as_secs_f64() * 1e3, found.index.nodes.len());
            (table, found)
        };
        let (table, first) = run(true);
        let k = first.keep.as_ref().unwrap();
        let t = std::time::Instant::now();
        save(&table, &k.journal, k.usn, k.full, &k.parts, &first.index.names, &k.open).unwrap();
        println!("snapshot written in {:.0} ms, {} files open", t.elapsed().as_secs_f64() * 1e3, k.open.count());
        drop(first);

        held.write_all(&vec![2; 6 << 20]).unwrap(); // no new journal record for this one
        fs::remove_file(dir.join("deleted")).unwrap();
        fs::OpenOptions::new().append(true).open(dir.join("grown")).unwrap().write_all(&[1; 70_000]).unwrap();
        fs::rename(dir.join("renamed"), dir.join("renamed to this")).unwrap();
        fs::OpenOptions::new().write(true).open(dir.join("cut")).unwrap().set_len(100).unwrap();
        file("becomes_small", 10);
        fs::create_dir(dir.join("target")).unwrap();
        fs::rename(dir.join("moves"), dir.join("target/moved")).unwrap();
        for i in 0..30 { fs::remove_file(dir.join(format!("link with a rather long name so that the names need more than one record {i}"))).unwrap(); }
        for i in 0..300 { file(&format!("target/new {i}"), i * 97); }
        for i in 0..40 { let f = dir.join(format!("target/short lived {i}")); fs::write(&f, [0; 5000]).unwrap(); fs::remove_file(f).unwrap(); }
        held.sync_all().unwrap();

        let j = journal(table.volume.as_ref().unwrap()).unwrap();
        let (_, quick) = run(false);
        assert_eq!(quick.how, How::Journal);
        let (_, full) = run(true);
        drop(held);
        // what other programs changed between the two scans may differ, nothing else
        let busy = follow(table.volume.as_ref().unwrap(), &j, j.next, i64::MIN, Marks::new(table.records()), table.records()).unwrap();
        let (q, f) = (&quick.index, &full.index);
        let key = |x: &Index, i: u32| { let n = &x.nodes[i as usize]; (n.id, x.nodes[n.parent as usize].id, x.name(i).to_vec()) };
        let facts = |x: &Index, i: u32| { let n = &x.nodes[i as usize]; if n.is_dir() { (0, 0, 0, n.attrs, n.flags) } else { (n.size, n.alloc, n.mtime, n.attrs, n.flags & DIR) } };
        let mut seen: HashMap<_, u32> = (1..q.nodes.len() as u32).map(|i| (key(q, i), i)).collect();
        let (mut unexplained, mut explained, mut same) = (0, 0, 0);
        let ours: Vec<u16> = dir.to_string_lossy().encode_utf16().collect();
        let mut ours_checked = 0;
        let mut judge = |x: &Index, i: u32, what: String| {
            let id = x.nodes[i as usize].id;
            let mine = x.path(i).starts_with(&ours);
            if mine || !(busy.changed.has(id) || busy.open.has(id) || quick_open(&k_open(&quick), id)) { unexplained += 1; if unexplained < 25 { println!("UNEXPLAINED {what}: {} (record {id})", String::from_utf16_lossy(&x.path(i))); } } else { explained += 1; }
        };
        for i in 1..f.nodes.len() as u32 {
            if f.path_starts(i, &ours) { ours_checked += 1; }
            match seen.remove(&key(f, i)) {
                None => judge(f, i, "missing in the journal scan".into()),
                Some(o) if facts(q, o) != facts(f, i) => judge(f, i, format!("journal {:?}, full {:?}", facts(q, o), facts(f, i))),
                Some(_) => same += 1,
            }
        }
        for (_, o) in seen { judge(q, o, "only in the journal scan".into()); }
        println!("{same} entries equal, {explained} changed by other programs meanwhile, {unexplained} unexplained; {ours_checked} test files compared");
        fs::remove_dir_all(&dir).unwrap();
        assert!(ours_checked > 340 && unexplained == 0);
    }

    fn k_open(f: &super::super::mft::Found) -> Option<&Marks> { f.keep.as_ref().map(|k| &k.open) }
    fn quick_open(m: &Option<&Marks>, id: u32) -> bool { m.is_some_and(|m| m.has(id)) }
}
