//! One NTFS file record: what it says about its file. Pure code over raw disk bytes, so every offset read from them is checked.
use crate::index::{DIR, Entry, LINK, NameWriter, SPREAD};

pub const RECORD_MASK: u64 = 0xFFFF_FFFF_FFFF; // a file reference: 48 bits record number, 16 bits sequence number
pub const ROOT: u32 = 5;
const BAD_CLUSTERS: u32 = 8; // $BadClus: a stream that claims every cluster of the volume and holds none
const DOS: u8 = 2; // namespace of a name that is only the 8.3 alias of another one

fn u16_at(b: &[u8], o: usize) -> Option<u16> { Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) }
fn u32_at(b: &[u8], o: usize) -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) }
fn u64_at(b: &[u8], o: usize) -> Option<u64> { Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?)) }

/// Windows file time to seconds since 1970, 0 when older or damaged.
pub fn unix(filetime: u64) -> u32 { u32::try_from((filetime / 10_000_000).saturating_sub(11_644_473_600)).unwrap_or(0) }

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Name { pub parent: u32, pub at: u16, pub units: u8, pub space: u8 }

/// What one record holds. `names[..count]` point into the record's bytes.
pub struct Record { pub base: u32, pub dir: bool, pub list: Option<(usize, usize)>, pub mtime: u32, pub attrs: u32, pub size: u64, pub alloc: u64, pub count: usize, pub names: [Name; 48] }

impl Default for Record {
    fn default() -> Self { Self { base: 0, dir: false, list: None, mtime: 0, attrs: 0, size: 0, alloc: 0, count: 0, names: [Name::default(); 48] } }
}

/// Undoes the update sequence: NTFS replaces the last two bytes of every 512 bytes to detect a half-written record. None: torn.
pub fn fixup(b: &mut [u8]) -> Option<()> {
    let (at, count) = (u16_at(b, 4)? as usize, u16_at(b, 6)? as usize);
    let check = u16_at(b, at)?;
    for i in 1..count {
        let end = i * 512;
        if end > b.len() { break; }
        if u16_at(b, end - 2)? != check { return None; }
        let real = u16_at(b, at + 2 * i)?.to_le_bytes();
        b[end - 2..end].copy_from_slice(&real);
    }
    Some(())
}

pub fn in_use(b: &[u8]) -> bool { b.len() >= 0x30 && &b[..4] == b"FILE" && b[0x16] & 1 != 0 }

/// Reads a record that is in use and whose update sequence is undone. False: nothing usable in it.
pub fn read(b: &[u8], r: &mut Record) -> bool { read_checked(b, r).is_some() }

fn read_checked(b: &[u8], r: &mut Record) -> Option<()> {
    (r.base, r.list, r.mtime, r.attrs, r.size, r.alloc, r.count) = ((u64_at(b, 0x20)? & RECORD_MASK).try_into().ok()?, None, 0, 0, 0, 0, 0);
    r.dir = b[0x16] & 2 != 0;
    let used = (u32_at(b, 0x18)? as usize).min(b.len());
    let mut o = u16_at(b, 0x14)? as usize;
    // attributes are ordered by type: nothing after $DATA (0x80) matters here
    while let Some(kind) = u32_at(b, o).filter(|&k| k <= 0x80) {
        let len = u32_at(b, o + 4)? as usize;
        let end = o.checked_add(len)?;
        if len < 0x18 || end > used { break; }
        let a = &b[o..end];
        let resident = a[8] == 0;
        match kind {
            0x10 if resident => { let v = a.get(u16_at(a, 0x14)? as usize..)?; (r.mtime, r.attrs) = (unix(u64_at(v, 8)?), u32_at(v, 0x20)?); }
            0x20 => r.list = Some((o, end)),
            0x30 if resident => {
                let v = u16_at(a, 0x14)? as usize;
                let (units, space) = (*a.get(v + 0x40)?, *a.get(v + 0x41)?);
                if v + 0x42 + 2 * units as usize <= len && r.count < r.names.len() {
                    r.names[r.count] = Name { parent: u32::try_from(u64_at(a, v)? & RECORD_MASK).unwrap_or(u32::MAX), at: (o + v + 0x42) as u16, units, space };
                    r.count += 1;
                }
            }
            // The size is that of the unnamed stream; disk space is every stream (a file packed by Windows keeps its data in a named one)
            0x80 if resident => if a[9] == 0 { r.size += u32_at(a, 0x10)? as u64; },
            // only the first piece of a stream carries its sizes
            0x80 if u64_at(a, 0x10)? == 0 => {
                let (flags, unit, runs) = (u16_at(a, 0x0C)?, u16_at(a, 0x22)?, u16_at(a, 0x20)?);
                // sparse or compressed: what is really allocated stands in an extra header field
                let holes = (flags & 0x8000 != 0 || flags & 1 != 0 && unit != 0) && runs >= 0x48;
                r.alloc = r.alloc.saturating_add(u64_at(a, if holes { 0x40 } else { 0x28 })?);
                if a[9] == 0 { r.size = r.size.saturating_add(u64_at(a, 0x30)?); }
            }
            _ => {}
        }
        o = end;
    }
    Some(())
}

/// A record of a file that is spread over several records (an attribute list, or an extension record): joined by `join`.
pub struct Piece { pub base: u32, pub id: u32, pub is_base: bool, pub spread: bool, pub dir: bool, pub mtime: u32, pub attrs: u32, pub size: u64, pub alloc: u64, pub names: Vec<PieceName> }

#[derive(Clone, Copy)]
pub struct PieceName { parent: u32, name: u32, len: u16, space: u8 }

/// Where one scanner thread puts what it finds.
pub struct Sink<'a> { pub entries: Vec<Entry>, pub pieces: Vec<Piece>, pub names: NameWriter<'a>, pub rec: Record }

impl<'a> Sink<'a> {
    pub fn new(names: NameWriter<'a>, room: usize) -> Self { Self { entries: Vec::with_capacity(room), pieces: vec![], names, rec: Record::default() } }

    /// Takes over record `id` (bytes with the update sequence undone). None: out of memory.
    pub fn take(&mut self, id: u32, b: &[u8]) -> Option<()> {
        if !read(b, &mut self.rec) { return Some(()); }
        if id == BAD_CLUSTERS { self.rec.alloc = 0; }
        let r = &self.rec;
        let text = |n: &Name| &b[n.at as usize..n.at as usize + 2 * n.units as usize];
        if r.base != 0 || r.list.is_some() {
            let mut names = Vec::with_capacity(r.count);
            for n in &r.names[..r.count] { let (name, len) = self.names.push(text(n))?; names.push(PieceName { parent: n.parent, name, len, space: n.space }); }
            self.pieces.push(Piece { base: if r.base == 0 { id } else { r.base }, id, is_base: r.base == 0, spread: r.list.is_some_and(|(o, _)| b[o + 8] != 0), dir: r.dir, mtime: r.mtime, attrs: r.attrs, size: r.size, alloc: r.alloc, names });
            return Some(());
        }
        let mut flags = r.dir as u16 * DIR;
        for n in r.names[..r.count].iter().filter(|n| n.space != DOS) {
            let (name, name_len) = self.names.push(text(n))?;
            self.entries.push(Entry { size: r.size, alloc: r.alloc, id, parent: n.parent, name, name_len, flags, mtime: r.mtime, attrs: r.attrs });
            flags |= LINK;
        }
        Some(())
    }
}

/// Joins the pieces of files spread over several records into entries.
pub fn join(mut pieces: Vec<Piece>, out: &mut Vec<Entry>) {
    pieces.sort_unstable_by_key(|p| (p.base, !p.is_base, p.id));
    for file in pieces.chunk_by(|a, b| a.base == b.base) {
        let base = &file[0];
        if !base.is_base { continue; } // left over from a deleted file
        let (size, alloc) = file.iter().fold((0u64, 0u64), |(s, a), p| (s.saturating_add(p.size), a.saturating_add(p.alloc)));
        let mut flags = base.dir as u16 * DIR | base.spread as u16 * SPREAD;
        for n in file.iter().flat_map(|p| &p.names).filter(|n| n.space != DOS) {
            out.push(Entry { size, alloc, id: base.base, parent: n.parent, name: n.name, name_len: n.len, flags, mtime: base.mtime, attrs: base.attrs });
            flags |= LINK;
        }
    }
}

/// The other records in a file's attribute list, as (number, sequence number). None: the list is damaged or only partly written.
pub fn list_records(list: &[u8], own: u32) -> Option<Vec<(u32, u16)>> {
    let (mut o, mut out) = (0, vec![]);
    while o < list.len() {
        let (kind, len, r) = (u32_at(list, o)?, u16_at(list, o + 4)? as usize, u64_at(list, o + 0x10)?);
        if len < 0x18 || o + len > list.len() || kind < 0x10 || kind & 15 != 0 { return None; }
        let id = u32::try_from(r & RECORD_MASK).ok()?;
        if id != own { out.push((id, (r >> 48) as u16)); }
        o += len;
    }
    out.sort_unstable();
    out.dedup();
    Some(out)
}

/// Decodes a run list into (first cluster, clusters); holes are left out with cluster u64::MAX. None: damaged.
pub fn runs(b: &[u8]) -> Option<Vec<(u64, u64)>> {
    let le = |o: usize, n: usize| -> Option<u64> { Some(b.get(o..o + n)?.iter().rev().fold(0, |a, &x| a << 8 | x as u64)) };
    let (mut p, mut lcn, mut out) = (0, 0i64, vec![]);
    while let Some(&h) = b.get(p).filter(|&&h| h != 0) {
        let (ln, on) = ((h & 15) as usize, (h >> 4) as usize);
        if ln == 0 || ln > 8 || on > 8 { return None; }
        let clusters = le(p + 1, ln)?;
        if on == 0 { out.push((u64::MAX, clusters)); } else {
            let shift = 64 - 8 * on as u32;
            lcn = lcn.checked_add(((le(p + 1 + ln, on)? << shift) as i64) >> shift)?;
            if lcn < 0 { return None; }
            out.push((lcn as u64, clusters));
        }
        p += 1 + ln + on;
    }
    Some(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::index::Names;

    fn put(b: &mut [u8], o: usize, v: &[u8]) { b[o..o + v.len()].copy_from_slice(v); }

    pub fn resident(kind: u32, name_len: u8, content: &[u8]) -> Vec<u8> {
        let mut a = vec![0u8; (0x18 + content.len()).next_multiple_of(8)];
        let len = a.len() as u32;
        put(&mut a, 0, &kind.to_le_bytes()); put(&mut a, 4, &len.to_le_bytes()); a[9] = name_len;
        put(&mut a, 0x10, &(content.len() as u32).to_le_bytes()); put(&mut a, 0x14, &0x18u16.to_le_bytes()); put(&mut a, 0x18, content);
        a
    }
    pub fn nonresident(name_len: u8, flags: u16, vcn: u64, alloc: u64, size: u64, total: u64) -> Vec<u8> {
        let mut a = vec![0u8; 0x50];
        put(&mut a, 0, &0x80u32.to_le_bytes()); put(&mut a, 4, &0x50u32.to_le_bytes()); a[8] = 1; a[9] = name_len;
        put(&mut a, 0x0C, &flags.to_le_bytes()); put(&mut a, 0x10, &vcn.to_le_bytes()); put(&mut a, 0x20, &(if flags != 0 { 0x48u16 } else { 0x40 }).to_le_bytes());
        put(&mut a, 0x22, &(if flags & 1 != 0 { 4u16 } else { 0 }).to_le_bytes());
        put(&mut a, 0x28, &alloc.to_le_bytes()); put(&mut a, 0x30, &size.to_le_bytes()); if flags != 0 { put(&mut a, 0x40, &total.to_le_bytes()); }
        a
    }
    pub fn info(secs: u64, attrs: u32) -> Vec<u8> {
        let mut c = vec![0u8; 0x48];
        put(&mut c, 8, &((secs + 11_644_473_600) * 10_000_000).to_le_bytes()); put(&mut c, 0x20, &attrs.to_le_bytes());
        resident(0x10, 0, &c)
    }
    pub fn name(parent: u64, space: u8, s: &str) -> Vec<u8> {
        let u: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut c = vec![0u8; 0x42 + u.len()];
        put(&mut c, 0, &(parent | 7 << 48).to_le_bytes()); c[0x40] = (u.len() / 2) as u8; c[0x41] = space; put(&mut c, 0x42, &u);
        resident(0x30, 0, &c)
    }
    /// A 1 KB record as it lies on the disk (update sequence applied). flags: 1 in use, 2 folder.
    pub fn record(flags: u16, base: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0u8; 1024];
        put(&mut b, 0, b"FILE"); put(&mut b, 4, &0x30u16.to_le_bytes()); put(&mut b, 6, &3u16.to_le_bytes());
        put(&mut b, 0x14, &0x38u16.to_le_bytes()); put(&mut b, 0x16, &flags.to_le_bytes()); put(&mut b, 0x20, &base.to_le_bytes());
        let mut o = 0x38;
        for a in attrs { put(&mut b, o, a); o += a.len(); }
        put(&mut b, o, &u32::MAX.to_le_bytes());
        put(&mut b, 0x18, &(o as u32 + 8).to_le_bytes());
        put(&mut b, 0x30, &[0xAB, 0xCD]); // the check value, then the real bytes of both sector ends
        for i in 1..3 { let (x, y) = (b[i * 512 - 2], b[i * 512 - 1]); put(&mut b, 0x30 + 2 * i, &[x, y]); put(&mut b, i * 512 - 2, &[0xAB, 0xCD]); }
        b
    }
    pub fn scan(records: &[(u32, Vec<u8>)]) -> Vec<(u32, u32, String, u16, u64, u64, u32, u32)> {
        let names = Names::new(1 << 16).unwrap();
        let mut s = Sink::new(NameWriter::new(&names), 0);
        for (id, b) in records { let mut b = b.clone(); if in_use(&b) && fixup(&mut b).is_some() { s.take(*id, &b).unwrap(); } }
        let (mut e, p) = (std::mem::take(&mut s.entries), std::mem::take(&mut s.pieces));
        join(p, &mut e);
        e.iter().map(|e| (e.id, e.parent, String::from_utf16_lossy(names.get(e.name, e.name_len)), e.flags, e.size, e.alloc, e.mtime, e.attrs)).collect()
    }

    #[test]
    fn plain_files_links_and_streams() {
        let got = scan(&[
            (40, record(1, 0, &[info(1000, 32), name(5, 1, "big.bin"), name(5, 2, "BIG~1.BIN"), nonresident(0, 0, 0, 8192, 5000, 0)])),
            (41, record(1, 0, &[info(2000, 33), name(60, 0, "a"), name(61, 0, "b"), resident(0x80, 0, &[1; 300]), nonresident(3, 0, 0, 4096, 9, 0)])),
            (42, record(3, 0, &[info(3000, 16), name(5, 3, "dir")])),
            (43, record(1, 0, &[info(1, 0), name(5, 1, "packed"), nonresident(0, 0x8000, 0, 1 << 20, 1 << 20, 0), nonresident(17, 1, 0, 1 << 16, 1 << 16, 4096)])),
            (44, record(0, 0, &[name(5, 1, "deleted")])),
        ]);
        assert_eq!(got, [
            (40, 5, "big.bin".into(), 0, 5000, 8192, 1000, 32),
            (41, 60, "a".into(), 0, 300, 4096, 2000, 33), (41, 61, "b".into(), LINK, 300, 4096, 2000, 33),
            (42, 5, "dir".into(), DIR, 0, 0, 3000, 16),
            (43, 5, "packed".into(), 0, 1 << 20, 4096, 1, 0),
        ]);
    }

    #[test]
    fn a_file_spread_over_records_is_joined() {
        let list = resident(0x20, 0, &[0; 0x20]);
        let got = scan(&[
            (90, record(1, 50 | 3 << 48, &[name(5, 1, "frag.vhdx"), nonresident(0, 0, 0, 1 << 30, 1 << 29, 0)])),
            (91, record(1, 50 | 3 << 48, &[nonresident(0, 0, 777, 0, 0, 0), nonresident(2, 0, 0, 4096, 10, 0)])),
            (50, record(1, 0, &[info(9, 32), list])),
            (92, record(1, 51 | 3 << 48, &[name(5, 1, "leftover")])),
        ]);
        assert_eq!(got, [(50, 5, "frag.vhdx".into(), 0, 1 << 29, (1 << 30) + 4096, 9, 32)]);
    }

    #[test]
    fn damaged_records_never_panic() {
        let good = record(1, 0, &[info(1000, 32), name(5, 1, "x.bin"), nonresident(0, 0x8000, 0, 8192, 5000, 4096)]);
        let mut torn = good.clone(); torn[510] ^= 1;
        assert!(scan(&[(1, torn)]).is_empty());
        // every single byte of the headers set to extreme values, parsed without the check that would reject most of them
        let names = Names::new(1 << 16).unwrap();
        let mut s = Sink::new(NameWriter::new(&names), 0);
        for at in 0..0x140 { for v in [0u8, 1, 0x7F, 0x80, 0xFF] {
            let mut b = good.clone(); b[at] = v;
            let _ = fixup(&mut b.clone());
            if b.len() >= 0x30 { s.take(1, &b).unwrap(); }
        } }
        for n in 0..64 { let mut b = good.clone(); b.truncate(n * 16); let _ = in_use(&b) && fixup(&mut b).is_some() && read(&b, &mut Record::default()); }
        assert_eq!(runs(&[0x11, 2, 0x10, 0x01, 3, 0x11, 1, 0xFF, 0]), Some(vec![(0x10, 2), (u64::MAX, 3), (0xF, 1)]));
        assert_eq!((runs(&[0x09]), runs(&[0x11, 1]), runs(&[0x11, 1, 0xFF]), runs(&[0x91, 1])), (None, None, None, None));
    }

    #[test]
    fn attribute_lists_are_checked() {
        let entry = |kind: u32, r: u64| { let mut e = vec![0u8; 0x20]; e[..4].copy_from_slice(&kind.to_le_bytes()); e[4] = 0x20; e[0x10..0x18].copy_from_slice(&r.to_le_bytes()); e };
        let list = [entry(0x10, 50 | 1 << 48), entry(0x30, 90 | 7 << 48), entry(0x80, 90 | 7 << 48), entry(0x80, 70 | 2 << 48)].concat();
        assert_eq!(list_records(&list, 50), Some(vec![(70, 2), (90, 7)]));
        assert_eq!(list_records(&[list, vec![0; 0x20]].concat(), 50), None, "the new end has not reached the disk");
        assert_eq!(list_records(&[1, 2, 3], 50), None);
    }
}
