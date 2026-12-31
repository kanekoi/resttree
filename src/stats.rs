//! Totals per file extension, and the colour each extension has in the treemap and the file type list.
use crate::filter::{fold, parallel, prefetch_name};
use crate::index::Index;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Clone, Debug, PartialEq)]
pub struct ExtStat { /** lower case, without the dot; empty = no extension */ pub ext: String, pub files: u32, pub size: u64, pub alloc: u64, /** 0xRRGGBB */ pub color: u32 }

/// Every extension below the root, largest allocated total first, with a lookup from a node to its colour.
pub struct Extensions { pub list: Vec<ExtStat>, colors: Vec<(ExtKey, u32)> }

/// A lower-cased extension padded with zeros. All zeros: none, longer than 24 units, or with a space in it.
pub type ExtKey = [u16; 24];

/// Folders, files without an extension and all the small types.
pub const NEUTRAL: u32 = 0x737e8f;
/// Alike in lightness and strength, so that no type shouts; neighbours in rank are far apart in hue.
const PALETTE: [u32; 14] = [
    0x5b93e6, 0xe0964f, 0x3fb3a6, 0x9a7fe0, 0xe0706a, 0x62b878, 0xd97bb0, 0xcdb04f, 0x6f7ddd, 0x5fb4d8, 0x9bb654, 0xb065ad, 0xab7a5a, 0x5c94a8,
];

#[inline]
pub fn ext_key(name: &[u16]) -> ExtKey {
    let mut key = [0; 24];
    let tail = &name[name.len().saturating_sub(25)..];
    if let Some(dot) = tail.iter().rposition(|&c| c == b'.' as u16) {
        let ext = &tail[dot + 1..];
        if !ext.contains(&(b' ' as u16)) { for (k, &c) in key.iter_mut().zip(ext) { *k = fold(c); } }
    }
    key
}

/// The fx hash: a few multiplications for the 48 bytes of a key.
#[derive(Default)]
struct Fx(u64);
impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        for w in bytes.as_chunks::<8>().0 { self.0 = (self.0.rotate_left(5) ^ u64::from_ne_bytes(*w)).wrapping_mul(0x517c_c1b7_2722_0a95); }
    }
    fn write_usize(&mut self, _: usize) {} // the length in front of a fixed-size key
    fn finish(&self) -> u64 { self.0 ^ self.0 >> 32 }
}

#[derive(Clone, Copy, Default)]
struct Sum { files: u32, size: u64, alloc: u64 }
impl Sum {
    fn add(&mut self, o: Sum) { self.files += o.files; self.size = self.size.wrapping_add(o.size); self.alloc = self.alloc.wrapping_add(o.alloc); }
}

impl Extensions {
    pub fn new(index: &Index) -> Self {
        type Map = HashMap<ExtKey, Sum, BuildHasherDefault<Fx>>;
        let parts = parallel(index.nodes.len(), 1 << 14, Map::default, |map, range| {
            // neighbours in a folder mostly share their extension: one map access per run of equal ones
            let (mut last, mut sum) = ([0; 24], Sum::default());
            for i in range {
                prefetch_name(index, i + 16);
                let n = &index.nodes[i];
                if n.is_dir() { continue; }
                let key = ext_key(index.names.get(n.name, n.name_len));
                if key != last { map.entry(last).or_default().add(sum); (last, sum) = (key, Sum::default()); }
                sum.add(Sum { files: 1, size: n.size, alloc: if n.is_link() { 0 } else { n.alloc } });
            }
            map.entry(last).or_default().add(sum);
        });
        let all = parts.into_iter().reduce(|a, b| {
            let (mut big, small) = if a.len() >= b.len() { (a, b) } else { (b, a) };
            for (k, s) in small { big.entry(k).or_default().add(s); }
            big
        }).unwrap_or_default();
        let mut all: Vec<(ExtKey, Sum)> = all.into_iter().filter(|(_, s)| s.files > 0).collect();
        all.sort_unstable_by(|(ka, a), (kb, b)| (b.alloc, b.size, ka).cmp(&(a.alloc, a.size, kb)));
        let colors: Vec<(ExtKey, u32)> = all.iter().map(|&(k, _)| k).filter(|k| k[0] != 0).zip(PALETTE).collect();
        let list = all.iter().map(|(k, s)| {
            let len = k.iter().position(|&c| c == 0).unwrap_or(k.len());
            ExtStat { ext: String::from_utf16_lossy(&k[..len]), files: s.files, size: s.size, alloc: s.alloc, color: pick(&colors, k) }
        }).collect();
        Self { list, colors }
    }

    /// 0xRRGGBB of the file's extension (the biggest types get distinct colours, the rest one neutral grey). Folders: grey.
    pub fn color(&self, index: &Index, node: u32) -> u32 {
        let n = &index.nodes[node as usize];
        if n.is_dir() { NEUTRAL } else { pick(&self.colors, &ext_key(index.names.get(n.name, n.name_len))) }
    }
}

fn pick(colors: &[(ExtKey, u32)], key: &ExtKey) -> u32 { colors.iter().find(|(k, _)| k == key).map_or(NEUTRAL, |c| c.1) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::sample;

    #[test]
    fn extensions_are_counted_without_case_and_links_take_no_space() {
        let x = sample(&[
            (10, 5, "a.d", true, 0, 0, false), (11, 10, "1.JPG", false, 10, 4096, false), (12, 10, "2.jpg", false, 20, 4096, false),
            (12, 5, "3.Jpg", false, 20, 4096, true), (13, 5, "x.\u{c4}b", false, 1, 512, false), (14, 5, "none", false, 5, 600, false),
            (15, 5, "a.b c", false, 5, 0, false), (16, 5, "a.0123456789012345678901234", false, 5, 0, false), (17, 5, ".012345678901234567890123", false, 5, 1, false),
        ]);
        let e = Extensions::new(&x);
        let got: Vec<_> = e.list.iter().map(|s| (s.ext.as_str(), s.files, s.size, s.alloc)).collect();
        assert_eq!(got, [("jpg", 3, 50, 8192), ("", 3, 15, 600), ("\u{e4}b", 1, 1, 512), ("012345678901234567890123", 1, 5, 1)]);
        assert_eq!((e.list[0].color, e.list[1].color, e.list[2].color), (PALETTE[0], NEUTRAL, PALETTE[1]));
        for i in 0..x.nodes.len() as u32 {
            let want = if x.nodes[i as usize].is_dir() { NEUTRAL } else {
                let ext = String::from_utf16_lossy(x.ext(i)).to_lowercase();
                e.list.iter().find(|s| s.ext == ext).map_or(NEUTRAL, |s| s.color)
            };
            assert_eq!(e.color(&x, i), want);
        }
    }

    #[test]
    fn an_empty_drive_has_no_types() { assert!(Extensions::new(&sample(&[])).list.is_empty()); }
}
