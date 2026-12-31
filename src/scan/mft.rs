//! Reads a volume's whole file table ($MFT) as fast as the drive delivers it.
//!
//! The drive is the bottleneck, so there are two rules: read only clusters that hold a used record (the table's own bitmap says which),
//! and never let the drive wait. Several threads share one completion port; a thread that gets a finished block first sends the next
//! read off on a spare buffer and only then parses what it got.
use super::{How, Progress, record::*, snapshot::{self, Journal, Marks}};
use crate::{index::*, util::wide};
use std::{ptr::{null, null_mut}, sync::{Mutex, OnceLock, atomic::{AtomicU32, AtomicUsize, Ordering::*}}};
use windows_sys::Win32::{Foundation::*, Storage::FileSystem::*, System::{IO::*, Ioctl::*, Memory::*}};

const CHUNK: usize = 512 << 10; // one read; a multiple of every cluster size up to 512 KB
const DEPTH: usize = 32; // reads in flight
const LARGE: u64 = 64 << 20; // files read again by every scan
const DRIFT: u64 = 1 << 30; // space that may appear or vanish outside of the journal before a scan reads everything
const GAP: u64 = 8 << 10; // unused stretches up to this size are read through: cheaper than one more request

pub struct Handle(pub HANDLE);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Handle { pub fn raw(&self) -> HANDLE { self.0 } }
impl Drop for Handle { fn drop(&mut self) { unsafe { CloseHandle(self.0) }; } }

pub fn open(path: &str, access: u32, flags: u32) -> Result<Handle, u32> {
    let h = unsafe { CreateFileW(wide(path).as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null(), OPEN_EXISTING, flags, null_mut()) };
    if h == INVALID_HANDLE_VALUE { Err(unsafe { GetLastError() }) } else { Ok(Handle(h)) }
}

/// DeviceIoControl with plain memory in and out: the bytes returned, or the error code.
pub fn ioctl<I, O>(h: &Handle, code: u32, input: &I, out: &mut [O]) -> Result<usize, u32> {
    let mut n = 0u32;
    let ok = unsafe { DeviceIoControl(h.0, code, input as *const I as _, size_of::<I>() as u32, out.as_mut_ptr() as _, size_of_val(out) as u32, &mut n, null_mut()) };
    if ok != 0 { Ok(n as usize) } else { Err(unsafe { GetLastError() }) }
}

/// The file table of an open volume, or a copy of one in a file.
pub struct Table {
    /// What to read the table from, and where the volume starts on it: the disk, the volume, or a copy in a file.
    device: (String, u64),
    /// For control codes. None for a copy.
    pub volume: Option<Handle>,
    /// `device` opened for small reads, when somebody needs it.
    data: OnceLock<Option<Handle>>,
    /// (byte offset on the volume, bytes) in table order.
    extents: Vec<(u64, u64)>,
    pub bytes: u64,
    pub record: usize,
    pub cluster: u64,
    /// Where the table's bitmap lies, or its content for a copy.
    bitmap: Bitmap,
    pub space: Volume,
    pub serial: u64,
    /// The volume's own name; a cloned drive has the same serial number but another name. Empty for a copy.
    pub guid: String,
    /// The change journal as it was before anything else was asked. None: the volume has none.
    pub journal: Option<Journal>,
    /// Path of the volume, when `device` is the disk below it.
    volume_path: Option<String>,
}

/// Where the clusters of a file lie: (first cluster, clusters). Works for $MFT, whose content nobody may open.
fn retrieval(path: &str) -> Result<Vec<(u64, u64)>, u32> {
    let h = open(path, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS)?;
    let (mut vcn, mut out) = (0u64, vec![]);
    let mut buf = vec![0u64; 8192];
    loop {
        let more = match ioctl(&h, FSCTL_GET_RETRIEVAL_POINTERS, &vcn, &mut buf) { Ok(_) => false, Err(ERROR_MORE_DATA) => true, Err(e) => return Err(e) };
        let count = (buf[0] as u32 as usize).min(buf.len() / 2 - 1);
        let mut start = buf[1];
        for pair in buf[2..2 + 2 * count].as_chunks::<2>().0 { out.push((pair[1], pair[0].saturating_sub(start))); start = pair[0]; }
        if !more || count == 0 { return Ok(out); }
        vcn = start;
    }
}

pub fn read_at(h: &Handle, offset: u64, buf: &mut [u8]) -> Result<(), u32> {
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    (ov.Anonymous.Anonymous.Offset, ov.Anonymous.Anonymous.OffsetHigh) = (offset as u32, (offset >> 32) as u32);
    let mut n = 0u32;
    let ok = unsafe { ReadFile(h.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, &mut ov) };
    if ok != 0 && n as usize == buf.len() { Ok(()) } else { Err(unsafe { GetLastError() }) }
}

/// The disk a volume lies on and where it starts there. The first read through a volume handle makes Windows write all unsaved data of the
/// volume to the disk first, which was measured at 0.6 to 2 seconds; reads from the disk itself do not wait for that. `table` is where the file
/// table starts: only when its first two records can be read there is the disk used (an encrypted or spanned volume fails this check).
fn disk_below(volume: &Handle, table: u64, record: usize) -> Option<(String, u64)> {
    let mut e: [VOLUME_DISK_EXTENTS; 1] = unsafe { std::mem::zeroed() };
    ioctl(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &(), &mut e).ok()?; // a volume on several disks does not fit in here: an error
    let (path, start) = (format!(r"\\.\PhysicalDrive{}", e[0].Extents[0].DiskNumber), u64::try_from(e[0].Extents[0].StartingOffset).ok()?);
    let mut b = vec![0u8; 8192];
    read_at(&open(&path, GENERIC_READ, 0).ok()?, start.checked_add(table)?, &mut b).ok()?;
    let is = |r: usize| in_use(&b[r * record..]) && b[r * record + 0x2C..r * record + 0x30] == (r as u32).to_le_bytes();
    (is(0) && is(1)).then_some((path, start))
}

/// One bit per record in use.
enum Bitmap { At(Vec<(u64, u64)>), Known(Vec<u8>), Missing }

struct Read { offset: u64, len: u32, first: u32 }

impl Table {
    /// `drive` is a letter. Err(code): no rights (5), not NTFS (1 and others).
    pub fn open(drive: char) -> Result<Self, u32> {
        let device = format!(r"\\.\{drive}:");
        let volume = open(&device, FILE_TRAVERSE, 0)?;
        let journal = snapshot::journal(&volume).ok(); // first, so that nothing created from now on is missed
        let mut v = [unsafe { std::mem::zeroed::<NTFS_VOLUME_DATA_BUFFER>() }; 2]; // newer systems append more than one struct
        ioctl(&volume, FSCTL_GET_NTFS_VOLUME_DATA, &(), &mut v)?;
        let (v, cluster) = (v[0], v[0].BytesPerCluster as u64);
        let (record, bytes) = (v.BytesPerFileRecordSegment as usize, v.MftValidDataLength as u64);
        if !record.is_power_of_two() || !(512..=4096).contains(&record) || !cluster.is_power_of_two() || cluster > CHUNK as u64 || bytes < record as u64 { return Err(ERROR_INVALID_DATA); }
        let to_bytes = |e: Vec<(u64, u64)>| e.into_iter().map(|(lcn, n)| (lcn.saturating_mul(cluster), n.saturating_mul(cluster))).collect::<Vec<_>>();
        let extents = to_bytes(retrieval(&format!(r"\\?\{drive}:\$MFT"))?);
        // records cut in two by an odd extent (clusters smaller than a record): the folder walk does such volumes
        if extents.iter().map(|e| e.1).sum::<u64>() < bytes || extents.iter().any(|e| e.1 % record as u64 != 0) { return Err(ERROR_INVALID_DATA); }
        let bitmap = retrieval(&format!(r"\\?\{drive}:\$MFT::$BITMAP")).map_or(Bitmap::Missing, |e| Bitmap::At(to_bytes(e)));
        let space = Volume { capacity: v.TotalClusters as u64 * cluster, free: v.FreeClusters as u64 * cluster };
        // the disk may lag behind by minutes: only the journal can repair that. Without one Windows has to write everything out first
        let below = journal.and_then(|_| disk_below(&volume, extents[0].0, record));
        let (device, volume_path) = match below { Some(d) => (d, Some(device)), None => ((device, 0), None) };
        let mut guid = [0u16; 64];
        if unsafe { GetVolumeNameForVolumeMountPointW(wide(&format!(r"{drive}:\")).as_ptr(), guid.as_mut_ptr(), 64) } == 0 { guid[0] = 0; }
        let guid = String::from_utf16_lossy(&guid).chars().filter(|c| c.is_ascii_hexdigit() || *c == '-').collect();
        Ok(Self { guid, journal, volume_path, device, volume: Some(volume), data: OnceLock::new(), extents, bytes, record, cluster, bitmap, space, serial: v.VolumeSerialNumber as u64 })
    }

    /// A copy of a file table with 1 KB records; `bitmap.bin` beside it is used when present (developer aid).
    pub fn open_image(path: &str) -> Result<Self, u32> {
        drop(open(path, GENERIC_READ, 0)?);
        let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
        let bitmap = std::fs::read(std::path::Path::new(path).with_file_name("bitmap.bin")).map_or(Bitmap::Missing, Bitmap::Known);
        Ok(Self { guid: String::new(), journal: None, volume_path: None, device: (path.into(), 0), volume: None, data: OnceLock::new(), extents: vec![(0, bytes)], bytes, record: 1024, cluster: 4096, bitmap, space: Volume::default(), serial: 0 })
    }

    /// From now on through the volume instead of the disk below it. False: that was so already.
    fn leave_disk(&mut self) -> bool { self.volume_path.take().map(|v| { self.device = (v, 0); self.data = OnceLock::new(); }).is_some() }

    /// Small reads through the volume: the first one makes Windows write everything out, so what is read is up to date.
    pub fn read_settled(&self, through: &OnceLock<Option<Handle>>, offset: u64, buf: &mut [u8]) -> Option<()> {
        let path = self.volume_path.as_ref().unwrap_or(&self.device.0);
        read_at(through.get_or_init(|| open(path, GENERIC_READ, 0).ok()).as_ref()?, offset, buf).ok()
    }

    /// Small reads of whole clusters.
    pub fn read_clusters(&self, offset: u64, buf: &mut [u8]) -> Option<()> { read_at(self.data.get_or_init(|| open(&self.device.0, GENERIC_READ, 0).ok()).as_ref()?, self.device.1.checked_add(offset)?, buf).ok() }

    fn bits(&self) -> Option<Vec<u8>> {
        let bits = match &self.bitmap {
            Bitmap::Missing => return None,
            Bitmap::Known(b) => b.clone(),
            Bitmap::At(extents) => {
                let mut bits = vec![];
                for &(at, len) in extents {
                    if len > 64 << 20 { return None; }
                    let from = bits.len();
                    bits.resize(from + len as usize, 0);
                    self.read_clusters(at, &mut bits[from..])?;
                }
                bits
            }
        };
        (bits.len() * 8 >= self.records()).then_some(bits)
    }

    /// Used space of the volume that no file accounts for.
    pub fn beyond(&self, index: &Index) -> u64 { (self.space.capacity - self.space.free).saturating_sub(index.nodes[0].alloc) }

    pub fn records(&self) -> usize { (self.bytes / self.record as u64) as usize }

    fn used(&self, bits: &Option<Vec<u8>>) -> usize { bits.as_ref().map_or(self.records(), |b| b.iter().map(|x| x.count_ones() as usize).sum()) }

    /// The reads that cover every used record.
    fn plan(&self, bits: &Option<Vec<u8>>) -> Vec<Read> {
        // shortcut: a record split between two extents (clusters smaller than a record, odd extent) is missed, handle it if such a volume turns up
        let step = self.cluster.max(self.record as u64);
        let (per, mut at, mut out) = (step / self.record as u64, 0u64, vec![]);
        let live = |table: u64| bits.as_ref().is_none_or(|b| {
            let r = table / self.record as u64;
            (r..r + per).any(|r| b.get(r as usize / 8).is_some_and(|x| x >> (r % 8) & 1 != 0))
        });
        for &(offset, len) in &self.extents {
            let len = len.min(self.bytes.saturating_sub(at).next_multiple_of(step));
            let mut open: Option<(u64, u64)> = None; // a read being put together: from, to (relative to the extent)
            let mut flush = |r: Option<(u64, u64)>| if let Some((a, b)) = r { out.push(Read { offset: offset + a, len: (b - a) as u32, first: ((at + a) / self.record as u64) as u32 }) };
            for p in (0..len).step_by(step as usize) {
                if !live(at + p) { continue; }
                open = match open {
                    Some((a, b)) if p - b <= GAP && p + step - a <= CHUNK as u64 => Some((a, p + step)),
                    done => { flush(done); Some((p, p + step)) }
                };
            }
            flush(open);
            at += len;
        }
        out
    }

    /// Reads and parses every used record. Entries come back per thread, together with the pieces of files that need joining.
    pub fn read(&self, names: &Names, progress: &Progress) -> Result<(Vec<Vec<Entry>>, Vec<Piece>), String> {
        const QUIT: usize = 1;
        #[repr(C)]
        struct Op { ov: OVERLAPPED, read: usize }
        let bits = self.bits();
        let (reads, used) = (self.plan(&bits), self.used(&bits));
        let fast = open(&self.device.0, GENERIC_READ, FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED).map_err(|e| format!("Cannot read {} (error {e}).", self.device.0))?;
        progress.total.store(used as u64, Relaxed);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
        let slots = DEPTH + threads;
        let fail = |what: &str, code: u32| format!("Reading the file table failed: {what} (error {code}).");
        let port = Handle(unsafe { CreateIoCompletionPort(fast.0, null_mut(), 0, 0) });
        if port.0.is_null() { let e = unsafe { GetLastError() }; std::mem::forget(port); return Err(fail("completion port", e)); }
        let memory = unsafe { VirtualAlloc(null(), slots * CHUNK, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        if memory == 0 { return Err(fail("no memory for buffers", ERROR_OUTOFMEMORY)); }
        let mut ops: Vec<Op> = (0..slots).map(|_| Op { ov: unsafe { std::mem::zeroed() }, read: 0 }).collect();
        let ops = ops.as_mut_ptr() as usize; // each Op is touched only by whoever holds its slot number
        let strange = AtomicUsize::new(0); // records in use whose bytes are none: encrypted on the disk
        let (next, flying, error) = (AtomicUsize::new(0), AtomicUsize::new(1), AtomicU32::new(0)); // flying starts at 1: this function's own hold
        let spare: Mutex<Vec<usize>> = Mutex::new((DEPTH..slots).collect());
        let land = || if flying.fetch_sub(1, AcqRel) == 1 { for _ in 0..threads { unsafe { PostQueuedCompletionStatus(port.raw(), 0, QUIT, null()) }; } };
        // sends the next read off on `slot`; false: nothing left to read, or a failure
        let issue = |slot: usize| -> bool {
            if error.load(Relaxed) != 0 || progress.cancel.load(Relaxed) { return false; }
            let i = next.fetch_add(1, Relaxed);
            let Some(r) = reads.get(i) else { return false };
            unsafe {
                let op = &mut *(ops as *mut Op).add(slot);
                (op.ov, op.read) = (std::mem::zeroed(), i);
                let at = self.device.1 + r.offset;
                (op.ov.Anonymous.Anonymous.Offset, op.ov.Anonymous.Anonymous.OffsetHigh) = (at as u32, (at >> 32) as u32);
                flying.fetch_add(1, AcqRel);
                if ReadFile(fast.raw(), (memory + slot * CHUNK) as _, r.len, null_mut(), &mut op.ov) == 0 && GetLastError() != ERROR_IO_PENDING {
                    error.store(GetLastError().max(1), Relaxed);
                    land();
                    return false;
                }
            }
            true
        };
        let work = || -> (Vec<Entry>, Vec<Piece>) {
            let mut sink = Sink::new(NameWriter::new(names), used * 5 / 4 / threads);
            loop {
                let (mut n, mut key, mut ov) = (0u32, 0usize, null_mut::<OVERLAPPED>());
                let ok = unsafe { GetQueuedCompletionStatus(port.raw(), &mut n, &mut key, &mut ov, u32::MAX) } != 0;
                if ov.is_null() { break; } // a QUIT packet, or the port is gone
                let code = if ok { 0 } else { unsafe { GetLastError() }.max(1) };
                let slot = (ov as usize - ops) / size_of::<Op>();
                let another = spare.lock().unwrap().pop();
                if let Some(s) = another && !issue(s) { spare.lock().unwrap().push(s); }
                let r = &reads[unsafe { (*(ops as *const Op).add(slot)).read }];
                if code != 0 || n != r.len { error.store(code.max(1), Relaxed); } else {
                    let block = unsafe { std::slice::from_raw_parts_mut((memory + slot * CHUNK) as *mut u8, r.len as usize) };
                    let (before, mut odd) = (sink.entries.len(), 0);
                    for (k, b) in block.chunks_exact_mut(self.record).enumerate() {
                        let id = r.first as usize + k;
                        if &b[..4] != b"FILE" && &b[..4] != b"BAAD" && bits.as_ref().is_some_and(|m| m.get(id / 8).is_some_and(|x| x >> (id % 8) & 1 != 0)) { odd += 1; }
                        if id < self.records() && in_use(b) && fixup(b).is_some() && sink.take(id as u32, b).is_none() { error.store(ERROR_OUTOFMEMORY, Relaxed); }
                    }
                    strange.fetch_add(odd, Relaxed);
                    progress.done.fetch_add((sink.entries.len() - before) as u64, Relaxed);
                }
                spare.lock().unwrap().push(slot);
                land();
            }
            (sink.entries, sink.pieces)
        };
        let (mut parts, mut pieces) = (vec![], vec![]);
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
            for slot in 0..DEPTH { if !issue(slot) { break; } }
            land();
            for w in workers { let (e, p) = w.join().unwrap(); parts.push(e); pieces.extend(p); }
        });
        unsafe { VirtualFree(memory as _, 0, MEM_RELEASE) };
        if progress.cancel.load(Relaxed) { return Err("cancelled".into()); }
        if strange.load(Relaxed) > used / 100 { return Err(fail("unreadable records", ERROR_INVALID_DATA)); }
        match error.load(Relaxed) { 0 => Ok((parts, pieces)), e => Err(fail("read", e)) }
    }
}

/// Space for names: enough for every record to hold the longest name twice over is only address space, not memory.
pub fn name_room(records: usize) -> Result<Names, String> { Names::new((records as u64 * 256).max(1 << 26)).ok_or_else(|| "Out of address space.".to_string()) }

/// What a scan of the table gives: the tree, and what the next one can start from.
pub struct Found { pub index: Index, pub how: How, pub keep: Option<Keep> }
pub struct Keep { pub parts: Vec<Vec<Entry>>, pub open: Marks, pub journal: Journal, pub usn: i64, pub full: u64, /** worth writing a new snapshot */ pub due: bool }

/// Scans the table: from the snapshot and the change journal when they fit together, else by reading all of it.
pub fn scan(table: &mut Table, root: Vec<u16>, full: bool, progress: &Progress) -> Result<Found, String> {
    if !full && let Some(found) = quick(table, &root, progress) { return Ok(found); }
    match whole(table, &root, progress) {
        // unreadable below the volume, or nothing to repair the lag with: once more through the volume
        Err(_) if !progress.cancel.load(Relaxed) && table.leave_disk() => { progress.done.store(0, Relaxed); whole(table, &root, progress) }
        r => r,
    }
}

fn whole(table: &Table, root: &[u16], progress: &Progress) -> Result<Found, String> {
    let mut clock = Clock::new();
    let live = table.volume.as_ref().zip(table.journal);
    let names = name_room(table.records())?;
    let (read, recent) = std::thread::scope(|s| {
        let recent = s.spawn(|| live.and_then(|(v, j)| snapshot::recent(v, &j, table.records()).ok()));
        (table.read(&names, progress), recent.join().unwrap())
    });
    let (mut parts, pieces) = read?;
    clock.lap("read and parse the table");
    let mut joined = vec![];
    join(pieces, &mut joined);
    parts.push(joined);
    clock.lap("join split files");
    // Windows writes the table back lazily: whatever changed in the last minutes is read again through the file system
    let mut keep = None;
    if let Some((volume, journal)) = live {
        let mut c = recent.ok_or("The change journal cannot be read.")?;
        let c2 = snapshot::follow(volume, &journal, c.next, i64::MIN, c.open, table.records()).map_err(|e| format!("The change journal cannot be read (error {e})."))?;
        c.changed.add(&c2.changed);
        c.changed.add(&c2.open);
        let n = snapshot::patch(table, volume, &names, &mut parts, &c.changed)?;
        clock.lap(&format!("read {n} recent records again"));
        // the next scan starts where this one began: records that the table grew by meanwhile are only seen then
        keep = Some((c2.open, journal, journal.next));
    }
    let mut index = Index::build(&parts, names, root.to_vec(), ROOT, table.records());
    index.volume = table.space;
    clock.lap("build the tree");
    Ok(Found { index, how: How::Mft, keep: keep.map(|(open, journal, usn)| Keep { parts, open, journal, usn, full: snapshot::seconds(), due: true }) })
}

/// The scan that starts from the snapshot. None: there is none, or it is too old for the journal.
fn quick(table: &Table, root: &[u16], progress: &Progress) -> Option<Found> {
    let mut clock = Clock::new();
    let (volume, j) = table.volume.as_ref().zip(table.journal)?;
    let saved = snapshot::find(table)?;
    if saved.journal != j.id || saved.usn < j.first || saved.usn > j.next { return None; }
    let mut open = Marks::new(table.records());
    open.add(&saved.open);
    let (loaded, changes) = std::thread::scope(|s| {
        let changes = s.spawn(|| snapshot::follow(volume, &j, saved.usn, i64::MIN, open, table.records()));
        (saved.load(table.records()), changes.join().unwrap())
    });
    let (mut parts, names) = loaded?;
    let mut c = changes.ok()?;
    clock.lap("load the snapshot and the journal");
    c.changed.add(&c.open);
    // Not in the journal: changes of NTFS's own files, and growth of a file that was opened before the journal's oldest record.
    // Such long opened files matter when they are large (disks of virtual machines, databases), so the large ones are always read
    for r in 0..32 { c.changed.set(r); }
    for e in parts.iter().flatten().filter(|e| e.alloc >= LARGE) { c.changed.set(e.id as u64); }
    if c.changed.count() > table.records() / 8 { return None; } // reading everything is faster than that many single records
    progress.total.store(parts.iter().map(Vec::len).sum::<usize>() as u64, Relaxed);
    let n = snapshot::patch(table, volume, &names, &mut parts, &c.changed).ok()?;
    clock.lap(&format!("read {n} changed records"));
    let mut index = Index::build(&parts, names, root.to_vec(), ROOT, table.records());
    index.volume = table.space;
    clock.lap("build the tree");
    // another system may have written to this volume without a word in the journal: then the space no longer adds up
    if table.beyond(&index).abs_diff(saved.beyond) > DRIFT { return None; }
    // written again only when a good part of the journal has gone by: the file is over 100 MB
    let due = c.next - saved.usn > j.max as i64 / 8;
    Some(Found { index, how: How::Journal, keep: Some(Keep { parts, open: c.open, journal: j, usn: j.next, full: saved.full, due }) })
}

/// Prints how long each step took when RESTTREE_TIMES is set.
struct Clock { on: bool, last: std::time::Instant }
impl Clock {
    fn new() -> Self { Self { on: std::env::var_os("RESTTREE_TIMES").is_some(), last: std::time::Instant::now() } }
    fn lap(&mut self, what: &str) {
        if self.on { eprintln!("  {:>5.0} ms  {what}", self.last.elapsed().as_secs_f64() * 1e3); }
        self.last = std::time::Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RESTTREE_IMAGE=<copy of a file table>: reads it for real and checks what must hold for any table.
    #[test]
    #[ignore = "needs a copy of a file table"]
    fn image_is_read_once_and_completely() {
        let table = Table::open_image(&std::env::var("RESTTREE_IMAGE").unwrap()).unwrap();
        let bits = table.bits();
        let plan = table.plan(&bits);
        let covered: usize = plan.iter().map(|r| r.len as usize / 1024).sum();
        let ordered = plan.windows(2).all(|w| w[0].first as u64 + w[0].len as u64 / 1024 <= w[1].first as u64);
        println!("{} reads, {covered} records covered, {} used, ordered {ordered}", plan.len(), table.used(&bits));
        let names = name_room(table.records()).unwrap();
        let (parts, pieces) = table.read(&names, &Progress::default()).unwrap();
        let mut ids: Vec<u32> = parts.iter().flatten().filter(|e| e.flags & LINK == 0).map(|e| e.id).collect();
        let n = ids.len();
        ids.sort_unstable(); ids.dedup();
        println!("{} entries, {n} files and folders, {} different, {} pieces, parts {:?}", parts.iter().map(Vec::len).sum::<usize>(), ids.len(), pieces.len(), parts.iter().map(Vec::len).collect::<Vec<_>>());
        assert!(ordered);
        assert_eq!(n, ids.len(), "a record was parsed twice");
    }

    /// RESTTREE_IMAGE plus RESTTREE_CSV=<WizTree export of the same drive, taken with /exportmftrecno=1>: every file must agree.
    #[test]
    #[ignore = "needs a copy of a file table and WizTree's export of the same moment"]
    fn agrees_with_wiztree() {
        use std::{collections::HashMap, io::{BufRead, BufReader}};
        let mut table = Table::open_image(&std::env::var("RESTTREE_IMAGE").unwrap()).unwrap();
        let x = scan(&mut table, r"C:\".encode_utf16().collect(), true, &Progress::default()).unwrap().index;
        let cut = std::env::var("RESTTREE_BEFORE").unwrap(); // compare files last modified before this moment only
        let mut ours: HashMap<(u32, u32, String), u32> = (0..x.nodes.len() as u32).map(|i| { let n = &x.nodes[i as usize]; ((n.id, if i == 0 { 0 } else { x.nodes[n.parent as usize].id }, String::from_utf16_lossy(x.name(i))), i) }).collect();
        let mut bad: HashMap<&str, (usize, u64, Vec<String>)> = HashMap::new();
        let mut note = |kind: &'static str, bytes: u64, text: String| { let e = bad.entry(kind).or_default(); e.0 += 1; e.1 += bytes; if e.2.len() < 6 { e.2.push(text.chars().take(230).collect()); } };
        let (mut rows, mut same) = (0, 0);
        for line in BufReader::new(std::fs::File::open(std::env::var("RESTTREE_CSV").unwrap()).unwrap()).split(b'\n').skip(2) {
            let line = String::from_utf8_lossy(&line.unwrap()).trim_end().to_string();
            let Some(q) = line.rfind("\",") else { continue };
            let (path, f) = (&line[1..q], line[q + 2..].split(',').collect::<Vec<_>>());
            rows += 1;
            let dir = path.ends_with('\\');
            let name = if path.len() <= 3 { "" } else { path.trim_end_matches('\\').rsplit('\\').next().unwrap() };
            let (size, link, alloc) = (f[0].parse::<u64>().unwrap(), f[1].len() > 1 && f[1].starts_with('0'), f[1].parse::<u64>().unwrap());
            let Some(i) = ours.remove(&(f[6].parse().unwrap(), f[7].parse().unwrap(), name.to_string())) else { if f[2] < cut.as_str() { note("only WizTree has it", alloc, line.clone()); } continue };
            let n = &x.nodes[i as usize];
            if f[2] >= cut.as_str() { continue; }
            let mut ok = true;
            let mut differ = |yes: bool, kind, by: u64, our: String| if yes { ok = false; note(kind, by, format!("ours {our} | {line}")); };
            if !dir {
                differ(n.size != size, "size", n.size.abs_diff(size), n.size.to_string());
                differ(n.alloc != alloc, "allocated", n.alloc.abs_diff(alloc), n.alloc.to_string());
                differ(n.is_link() != link, "which link counts", alloc, n.is_link().to_string());
            } else {
                differ((n.files, n.folders) != (f[4].parse().unwrap(), f[5].parse().unwrap()), "folder counts", 0, format!("{} {}", n.files, n.folders));
                differ(n.size != size, "folder size", n.size.abs_diff(size), n.size.to_string());
                differ(n.alloc != alloc, "folder allocated", n.alloc.abs_diff(alloc), n.alloc.to_string());
            }
            differ(n.attrs.to_string() != f[3], "attributes", 0, n.attrs.to_string());
            same += ok as usize;
        }
        for (_, i) in ours { let n = &x.nodes[i as usize]; note(if n.is_dir() { "folder only we have" } else { "file only we have" }, n.alloc, format!("{} rec {} size {} alloc {}", String::from_utf16_lossy(&x.path(i)), n.id, n.size, n.alloc)); }
        println!("{rows} rows in the CSV, {} nodes here, {same} agree in everything", x.nodes.len());
        let mut bad: Vec<_> = bad.into_iter().collect();
        bad.sort_by_key(|b| std::cmp::Reverse(b.1.0));
        for (kind, (n, bytes, examples)) in bad { println!("== {kind}: {n}, {bytes} bytes"); for e in examples { println!("   {e}"); } }
    }

    /// Best of several runs, so other programs do not count.
    #[test]
    #[ignore = "timing, needs a copy of a file table"]
    fn tree_speed() {
        let table = Table::open_image(&std::env::var("RESTTREE_IMAGE").unwrap()).unwrap();
        let names = name_room(table.records()).unwrap();
        let (mut parts, pieces) = table.read(&names, &Progress::default()).unwrap();
        let best = |f: &mut dyn FnMut()| (0..12).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed().as_secs_f64() * 1e3 }).fold(f64::MAX, f64::min);
        let t = std::time::Instant::now();
        let mut joined = vec![];
        join(pieces, &mut joined);
        println!("join {:.0} ms for {} entries", t.elapsed().as_secs_f64() * 1e3, joined.len());
        parts.push(joined);
        println!("tree {:.0} ms", best(&mut || { std::hint::black_box(Index::build(&parts, Names::new(1).unwrap(), vec![], ROOT, table.records()).nodes.len()); }));
    }

    #[test]
    #[ignore = "needs administrator rights: how long each way to open drive C: takes"]
    fn opening_times() {
        for round in 0..3 {
            for (what, path, access, flags) in [("control only", r"\\.\C:", FILE_TRAVERSE, 0), ("read", r"\\.\C:", GENERIC_READ, 0), ("read, unbuffered", r"\\.\C:", GENERIC_READ, FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED), ("whole disk", r"\\.\PhysicalDrive0", GENERIC_READ, FILE_FLAG_NO_BUFFERING)] {
                let t = std::time::Instant::now();
                let h = open(path, access, flags);
                let opened = t.elapsed();
                let j = h.as_ref().ok().map(snapshot::journal);
                println!("round {round}: {what}: open {:.1} ms (error {:?}), journal {}", opened.as_secs_f64() * 1e3, h.as_ref().err(), match j { Some(Ok(_)) => "ok".into(), Some(Err(e)) => format!("error {e}"), None => "-".into() });
            }
        }
        let t = std::time::Instant::now();
        let table = Table::open('C').unwrap();
        println!("Table::open {:.1} ms, reads from {:?}", t.elapsed().as_secs_f64() * 1e3, table.device);
        let t = std::time::Instant::now();
        let bits = table.bits();
        println!("bitmap {:.1} ms, {} used", t.elapsed().as_secs_f64() * 1e3, table.used(&bits));
    }
}
