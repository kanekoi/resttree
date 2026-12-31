//! Treemap: squarified layout and shaded pixels, computed only for what is large enough to see.
//!
//! One thread opens the few large folders; what is inside them becomes tasks with disjoint rectangles, and each task is laid out and
//! painted in one go by one thread. Children below `MIN_PX` pixels are never sorted or visited: they share one flat rest area.
use crate::index::{Index, LINK, Node};
use std::cmp::Reverse;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// A file or folder on the map, in pixels: x0 <= x < x1, y0 <= y < y1.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Cell { pub node: u32, pub x0: i32, pub y0: i32, pub x1: i32, pub y1: i32, pub depth: u16, /** a folder whose name fits in a strip of `Style::label` pixels at its top */ pub label: bool }

#[derive(Clone, Copy, Debug)]
pub struct Style { /** height of a folder's name strip in pixels, 0 = none */ pub label: i32, /** 0xRRGGBB behind and between the blocks */ pub back: u32, /** 0xRRGGBB of folder frames and name strips */ pub frame: u32 }

pub struct Map { pub w: i32, pub h: i32, /** 0x00RRGGBB, top-down, w * h */ pub px: Vec<u32>, /** parents before children */ pub cells: Vec<Cell> }

/// Pixels a child must cover to get a cell of its own.
const MIN_PX: f64 = 4.0;
/// Folders narrower or lower than this have no frame.
const FRAMED: i32 = 12;
const DEEPEST: u16 = 500;

/// x0, y0, x1, y1.
pub type Rect = [f64; 4];

/// Squarified layout (Bruls, Huizing, van Wijk): cuts `r` into one rectangle per area (in pixels, largest first), as square as possible.
/// Pushes them to `out` in the same order and returns what is left of `r`.
pub fn squarify(areas: &[f64], mut r: Rect, out: &mut Vec<Rect>) -> Rect {
    let mut i = 0;
    while i < areas.len() {
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let (side, big) = (w.min(h), areas[i]);
        if !(side > 0.0 && big > 0.0) { out.extend(areas[i..].iter().map(|_| [r[0], r[1], r[0], r[1]])); break; }
        // add to the row along the short side while its worst aspect ratio gets no worse
        let side2 = side * side;
        let (mut sum, mut worst, mut j) = (big, (side2 / big).max(big / side2), i + 1);
        while j < areas.len() {
            let s = sum + areas[j];
            let next = (side2 * big / (s * s)).max(s * s / (side2 * areas[j]));
            if next > worst { break; }
            (sum, worst, j) = (s, next, j + 1);
        }
        let upright = w >= h; // the row stands at the left edge, else it lies at the top edge
        let thick = (sum / side).min(w.max(h));
        let (mut at, end) = if upright { (r[1], r[3]) } else { (r[0], r[2]) };
        for (k, a) in areas[i..j].iter().enumerate() {
            let to = if i + k + 1 == j { end } else { (at + a / thick).min(end) };
            out.push(if upright { [r[0], at, r[0] + thick, to] } else { [at, r[1], to, r[1] + thick] });
            at = to;
        }
        if upright { r[0] += thick } else { r[1] += thick }
        i = j;
    }
    r
}

/// A folder that is nearly all of its parent gets no name strip of its own: its name joins the strip above it.
pub fn joins(x: &Index, node: u32) -> bool {
    let n = &x.nodes[node as usize];
    node != 0 && n.is_dir() && n.alloc > 0 && n.alloc as f64 >= x.nodes[n.parent as usize].alloc as f64 * 0.85
}

/// Draws folder `root` into a w x h picture. `color` gives a file's 0xRRGGBB. Areas follow `alloc`, or `size` when the root's `alloc` is 0.
pub fn render(index: &Index, root: u32, w: i32, h: i32, style: &Style, color: &(dyn Fn(u32) -> u32 + Sync)) -> Map {
    render_on(index, root, w, h, style, color, std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// `render` with a given number of threads.
pub fn render_on(index: &Index, root: u32, w: i32, h: i32, style: &Style, color: &(dyn Fn(u32) -> u32 + Sync), threads: usize) -> Map {
    let (w, h) = (w.max(0), h.max(0));
    let mut map = Map { w, h, px: vec![0; w as usize * h as usize], cells: vec![] };
    let Some(top) = index.nodes.get(root as usize) else { map.px.fill(style.back); return map };
    if map.px.is_empty() { return map; }
    let shared = Shared { index, by_size: top.alloc == 0, style: *style, color, rest: mix(style.back, 0x7c8798, 96), px: map.px.as_mut_ptr(), w: w as usize };
    let all = w as i64 * h as i64;
    // a small picture is done before other threads have started
    let threads = if all < 30_000 { 1 } else { threads.max(1) };
    let mut first = Worker::new(&shared);
    if threads > 1 { first.split = all / (threads as i64 * 4); }
    first.node(Cell { node: root, x0: 0, y0: 0, x1: w, y1: h, depth: 0, label: false });
    let mut tasks = std::mem::take(&mut first.tasks);
    map.cells = first.cells;
    if !tasks.is_empty() {
        tasks.sort_unstable_by_key(|c| Reverse(c.area()));
        let next = AtomicUsize::new(0);
        let work = || {
            let mut me = Worker::new(&shared);
            while let Some(&c) = tasks.get(next.fetch_add(1, Relaxed)) { me.node(c); }
            me.cells
        };
        std::thread::scope(|s| {
            // a thread that cannot be started leaves its share to the others
            let others: Vec<_> = (1..threads).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, work).ok()).collect();
            map.cells.extend(work());
            for t in others { map.cells.extend(t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))); }
        });
    }
    map
}

impl Cell {
    fn area(&self) -> i64 { (self.x1 - self.x0) as i64 * (self.y1 - self.y0) as i64 }
}

impl Map {
    /// The deepest cell under the pixel. Looks at the cells backwards, about 1 us per 1000.
    #[cfg(test)]
    pub fn hit(&self, x: i32, y: i32) -> Option<&Cell> {
        use std::arch::x86_64::*;
        // SAFETY: SSE2 is part of x86-64, and a Cell is repr(C) with x0, y0, x1, y1 in a row
        unsafe {
            let at = _mm_setr_epi32(x, y, x, y);
            // inside: neither x0 nor y0 is greater than the point, x1 and y1 both are
            self.cells.iter().rev().find(|c| _mm_movemask_ps(_mm_castsi128_ps(_mm_cmpgt_epi32(_mm_loadu_si128(&raw const c.x0 as *const __m128i), at))) == 0b1100)
        }
    }

    /// The cell of a node, if it is large enough to be drawn.
    #[cfg(test)]
    pub fn cell_of(&self, node: u32) -> Option<&Cell> { self.cells.iter().find(|c| c.node == node) }
}

struct Shared<'a> { index: &'a Index, by_size: bool, style: Style, color: &'a (dyn Fn(u32) -> u32 + Sync), /** colour of the rest areas */ rest: u32, px: *mut u32, w: usize }

// SAFETY: threads write through `px` only inside the rectangle of their own task, and those never overlap
unsafe impl Sync for Shared<'_> {}

impl Shared<'_> {
    fn weight(&self, n: &Node) -> u64 { if n.flags & LINK != 0 { 0 } else if self.by_size { n.size } else { n.alloc } }

    #[allow(clippy::mut_from_ref)]
    fn row(&self, y: i32, x0: i32, x1: i32) -> &mut [u32] {
        debug_assert!(y >= 0 && x0 >= 0 && x0 <= x1 && x1 as usize <= self.w);
        unsafe { std::slice::from_raw_parts_mut(self.px.add(y as usize * self.w + x0 as usize), (x1 - x0) as usize) }
    }

    fn fill(&self, x0: i32, y0: i32, x1: i32, y1: i32, rgb: u32) { if x0 < x1 { for y in y0..y1 { self.row(y, x0, x1).fill(rgb); } } }

    /// The file that gives a folder too small to open its colour: the largest child of the largest child and so on.
    /// shortcut: looks at the first 48 children of 8 levels, more would cost time for a block of a few pixels
    fn face(&self, mut i: u32) -> Option<u32> {
        for _ in 0..8 {
            if !self.index.nodes[i as usize].is_dir() { return Some(i); }
            i = self.index.children(i).take(48).max_by_key(|&c| self.weight(&self.index.nodes[c as usize]))?;
        }
        None
    }
}

struct Worker<'a> {
    s: &'a Shared<'a>, cells: Vec<Cell>,
    /** > 0: files, and folders of fewer pixels than this, are put into `tasks` instead of drawn */ split: i64, tasks: Vec<Cell>,
    // used as stacks: a folder's part stays while the folders in it are drawn
    kids: Vec<(u64, u32)>, rects: Vec<Rect>,
    // scratch
    areas: Vec<f64>, shade: Vec<u32>,
}

impl<'a> Worker<'a> {
    fn new(s: &'a Shared<'a>) -> Self { Self { s, cells: vec![], split: 0, tasks: vec![], kids: vec![], rects: vec![], areas: vec![], shade: vec![] } }

    fn node(&mut self, c: Cell) {
        let dir = self.s.index.nodes[c.node as usize].is_dir();
        if self.split > 0 && (!dir || c.area() < self.split) { self.tasks.push(c); }
        else if dir { self.folder(c); }
        else { self.cells.push(c); self.block(&c, (self.s.color)(c.node)); }
    }

    // recursion ends: every framed level loses 2 pixels, and `DEEPEST` stops chains of small folders without a frame
    fn folder(&mut self, mut c: Cell) {
        let s = self.s;
        let (w, h, l) = (c.x1 - c.x0, c.y1 - c.y0, s.style.label);
        // deeper folders must be larger to get a strip: it would cost them too much of their height
        let least = l * (4 + c.depth.min(8) as i32 / 2);
        c.label = l > 0 && h >= least && w >= least && !(c.depth > 0 && joins(s.index, c.node));
        self.cells.push(c);
        if w < 5 || h < 5 || c.depth >= DEEPEST { return self.block(&c, s.face(c.node).map_or(s.rest, s.color)); }
        // small folders have no frame: where they crowd, frames would cover more than the files and look like a grid
        let b = (w.min(h) >= FRAMED) as i32;
        let (x0, y0, x1, y1) = (c.x0 + b, c.y0 + b + if c.label { l } else { 0 }, c.x1 - b, c.y1 - b);
        if b > 0 { self.frame(&c); }

        // the children worth a cell: one pass over consecutive nodes, then only the survivors are sorted
        let node = &s.index.nodes[c.node as usize];
        let kids = s.index.children(c.node);
        let room = (x1 - x0) as f64 * (y1 - y0) as f64;
        let least = ((if s.by_size { node.size } else { node.alloc }) as f64 * (MIN_PX / room)) as u64;
        let (k0, r0, mut total) = (self.kids.len(), self.rects.len(), 0u64);
        for (n, i) in s.index.nodes[kids.start as usize..kids.end as usize].iter().zip(kids) {
            let w = s.weight(n);
            total = total.saturating_add(w);
            if w > least { self.kids.push((w, i)); }
        }
        self.kids[k0..].sort_unstable_by_key(|&(w, i)| (Reverse(w), i));
        let scale = room / total.max(1) as f64;
        self.areas.clear();
        self.areas.extend(self.kids[k0..].iter().map(|k| k.0 as f64 * scale));
        let left = squarify(&self.areas, [x0 as f64, y0 as f64, x1 as f64, y1 as f64], &mut self.rects);
        // neighbours share an edge, so rounding edges (not sizes) leaves no gap and no overlap
        let snap = |v: f64, lo: i32, hi: i32| ((v + 0.5) as i32).clamp(lo, hi);
        s.fill(snap(left[0], x0, x1), snap(left[1], y0, y1), x1, y1, s.rest);
        for i in 0..self.kids.len() - k0 {
            let r = self.rects[r0 + i];
            let k = Cell { node: self.kids[k0 + i].1, x0: snap(r[0], x0, x1), y0: snap(r[1], y0, y1), x1: snap(r[2], x0, x1), y1: snap(r[3], y0, y1), depth: c.depth.saturating_add(1), label: false };
            if k.x0 < k.x1 && k.y0 < k.y1 { self.node(k); }
        }
        self.kids.truncate(k0);
        self.rects.truncate(r0);
    }

    /// The folder's name strip, calmer with every level, and around it one pixel of background that keeps folders apart.
    fn frame(&self, c: &Cell) {
        let (s, style) = (self.s, self.s.style);
        // softer without a strip: such folders lie close together, and hard lines would add up to a black net
        let line = if c.label { style.back } else { mix(style.back, s.rest, 120) };
        s.row(c.y0, c.x0, c.x1).fill(line);
        s.row(c.y1 - 1, c.x0, c.x1).fill(line);
        for y in c.y0 + 1..c.y1 - 1 { s.row(y, c.x0, c.x0 + 1)[0] = line; s.row(y, c.x1 - 1, c.x1)[0] = line; }
        if c.label {
            s.fill(c.x0 + 1, c.y0 + 1, c.x1 - 1, c.y0 + style.label, mix(style.frame, style.back, (c.depth as u32 * 24).min(144)));
            s.row(c.y0 + style.label, c.x0 + 1, c.x1 - 1).fill(style.back);
        }
    }

    /// One block: a soft light from the top left, a thin highlight on top, round corners, and a gap of one pixel at the right and the bottom.
    fn block(&mut self, c: &Cell, rgb: u32) {
        let s = self.s;
        // the smallest blocks fade into the rest area they end in, or a folder of many small files would be coloured noise
        let rgb = mix(rgb, s.rest, (170 - c.area()).max(0) as u32);
        let (w, h) = (c.x1 - c.x0 - 1, c.y1 - c.y0 - 1);
        let small = w.min(h);
        if small < 2 { return s.fill(c.x0, c.y0, c.x1, c.y1, rgb); }
        let gap = mix(rgb, s.style.back, (small as u32 * 20).min(256));
        s.fill(c.x0 + w, c.y0, c.x1, c.y1, gap);
        s.fill(c.x0, c.y0 + h, c.x0 + w, c.y1, gap);
        if small < 7 { return s.fill(c.x0, c.y0, c.x0 + w, c.y0 + h, rgb); }
        // `lit` is the brightest tone, everything else a fraction of it: 65536 is all of it, less `fall` across and down
        let lit = mix(rgb, 0xffffff, 34);
        let fall = |i: i32, per: f32| { let u = ((i as f32 + 0.5) * per - 0.15).max(0.0); (u * u * 9000.0) as u32 };
        let (per_x, per_y) = (1.0 / w as f32, 1.0 / h as f32);
        self.shade.clear();
        self.shade.extend((0..w).map(|x| 65536 - fall(x, per_x)));
        for y in 0..h {
            let row = s.row(c.y0 + y, c.x0, c.x0 + w);
            let (down, dither) = (fall(y, per_y), &DITHER[y as usize & 3]);
            for (p, f) in row.chunks_mut(4).zip(self.shade.chunks(4)) {
                for ((p, f), d) in p.iter_mut().zip(f).zip(dither) { *p = scale(lit, (f - down + d) >> 8); }
            }
            if y == 0 && small >= 12 { for p in row { *p = mix(*p, 0xffffff, 40); } }
        }
        if small < 14 { return; }
        for (i, j, t) in CORNER { for (x, y) in [(i, j), (w - 1 - i, j), (i, h - 1 - j), (w - 1 - i, h - 1 - j)] {
            let p = &mut s.row(c.y0 + y, c.x0 + x, c.x0 + x + 1)[0];
            *p = mix(*p, s.style.back, t);
        } }
    }
}

/// How much of the background shows in the pixels of a round corner: across, down, parts of 256.
const CORNER: [(i32, i32, u32); 5] = [(0, 0, 226), (1, 0, 92), (0, 1, 92), (2, 0, 14), (0, 2, 14)];

/// Added below the last kept digit, so that a slow gradient over a large block shows no steps.
const DITHER: [[u32; 4]; 4] = [[0, 128, 32, 160], [192, 64, 224, 96], [48, 176, 16, 144], [240, 112, 208, 80]];

/// `t` of 256 parts of the colour.
#[inline(always)]
fn scale(c: u32, t: u32) -> u32 { ((c & 0xff00ff) * t >> 8 & 0xff00ff) | ((c & 0x00ff00) * t >> 8 & 0x00ff00) }

/// `a` with `t` of 256 parts of `b`.
#[inline(always)]
pub fn mix(a: u32, b: u32, t: u32) -> u32 { scale(a, 256 - t) + scale(b, t) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{DIR, Entry, NameWriter, Names, tests::sample};

    const STYLE: Style = Style { label: 16, back: 0x1e2128, frame: 0x3a4250 };
    const LIGHT: Style = Style { label: 16, back: 0xf4f6f9, frame: 0xc9d2de };

    /// A skewed random tree: file sizes are log-normal, folders are filled unevenly, one of them with 8 % of all files.
    fn synth(dirs: u32, files: u32) -> Index {
        let names = Names::new(1 << 16).unwrap();
        let mut w = NameWriter::new(&names);
        let named: Vec<_> = ["dll", "exe", "png", "js", "txt", "bin", "mp4", "json", "py", "h", "pdb", "cat"].iter()
            .map(|e| w.push_units(&format!("some file.{e}").encode_utf16().collect::<Vec<_>>()).unwrap()).collect();
        let mut seed = 88172645463325252u64;
        let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 11) as f64 / (1u64 << 53) as f64 };
        let mut part = Vec::with_capacity((dirs + files) as usize);
        let mut add = |id: u32, parent: u32, flags: u16, size: u64, kind: usize| {
            let (name, name_len) = named[kind];
            part.push(Entry { size, alloc: size.next_multiple_of(4096), id, parent, name, name_len, flags, mtime: 0, attrs: 0 });
        };
        // even ids for folders: Index::build also gives a folder the children of id + 1 when that folder was entered before it
        for id in 1..=dirs { add(id * 2, (rnd() * id as f64) as u32 * 2, DIR, 0, 0); }
        for i in 0..files {
            let parent = if rnd() < 0.08 { dirs / 2 } else { (rnd().powi(2) * dirs as f64) as u32 };
            let normal = (-2.0 * rnd().max(1e-12).ln()).sqrt() * (rnd() * std::f64::consts::TAU).cos();
            add(dirs * 2 + 1 + i, parent * 2, 0, (9.0 + 2.6 * normal).exp() as u64, parent as usize * 7 % 5 + (rnd() * 8.0) as usize);
        }
        let x = Index::build(&[part], names, r"C:\".encode_utf16().collect(), 0, (dirs * 2 + files + 1) as usize);
        assert_eq!(x.nodes.len() as u32, dirs + files + 1);
        x
    }

    /// Distinct colours for the larger kinds and grey for the rest, as `stats` hands them out; does the same work per call.
    fn by_ext(x: &Index, i: u32) -> u32 {
        const C: [u32; 12] = [0x4f8fe8, 0xe8894f, 0x5dbb63, 0xd95f8d, 0x9a7be0, 0xe3c04a, 0x4fc1c9, 0xc9705c, 0x8fae3f, 0x6d7fd1, 0x8090a0, 0x8090a0];
        C[x.ext(i).iter().fold(7u32, |h, &c| (h ^ c as u32).wrapping_mul(16777619)) as usize % 12]
    }

    /// Every rule a map must keep; true for any index.
    fn check(x: &Index, m: &Map) {
        let mut seen = std::collections::HashMap::new();
        let mut covered = vec![0u32; m.px.len()];
        for (i, c) in m.cells.iter().enumerate() {
            assert!(c.x0 >= 0 && c.x0 < c.x1 && c.x1 <= m.w && c.y0 >= 0 && c.y0 < c.y1 && c.y1 <= m.h, "{c:?}");
            if i > 0 {
                let p: &Cell = seen.get(&x.nodes[c.node as usize].parent).expect("parent comes first");
                let b = (p.x1 - p.x0).min(p.y1 - p.y0).ge(&FRAMED) as i32;
                assert!(c.x0 >= p.x0 + b && c.x1 <= p.x1 - b && c.y1 <= p.y1 - b && c.y0 >= p.y0 + b + if p.label { STYLE.label } else { 0 } && c.depth == p.depth + 1, "{c:?} in {p:?}");
            }
            // siblings do not overlap: a pixel is covered by at most one cell of each depth
            for y in c.y0..c.y1 { for x in c.x0..c.x1 { let n = &mut covered[(y * m.w + x) as usize]; assert_eq!(*n, c.depth as u32, "{c:?}"); *n += 1; } }
            assert!(seen.insert(c.node, *c).is_none());
        }
        assert!(m.px.iter().all(|&p| p != 0 && p >> 24 == 0), "a pixel was not painted");
    }

    #[test]
    fn squarify_is_proportional_and_fills_the_rectangle() {
        let areas = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
        let mut out = vec![];
        let left = squarify(&areas, [10.0, 20.0, 16.0, 24.0], &mut out);
        assert!((left[2] - left[0]) * (left[3] - left[1]) < 1e-9);
        for (a, r) in areas.iter().zip(&out) {
            let (w, h) = (r[2] - r[0], r[3] - r[1]);
            assert!((w * h - a).abs() < 1e-9 && w.max(h) / w.min(h) < 3.0 && r[0] >= 10.0 && r[1] >= 20.0 && r[2] < 16.0 + 1e-9 && r[3] < 24.0 + 1e-9, "{r:?}");
        }
        for (i, a) in out.iter().enumerate() { for b in &out[..i] {
            assert!((a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0) < 1e-9, "{a:?} overlaps {b:?}");
        } }
        // what the areas do not use is handed back; hopeless input gives empty rectangles
        assert_eq!(squarify(&[50.0], [0.0, 0.0, 10.0, 10.0], &mut out), [5.0, 0.0, 10.0, 10.0]);
        out.clear();
        squarify(&[1.0, 0.0], [0.0; 4], &mut out);
        squarify(&[0.0], [0.0, 0.0, 1.0, 1.0], &mut out);
        assert!(out.len() == 3 && out.iter().all(|r| r[0] == r[2]));
    }

    #[test]
    fn small_tree() {
        let x = sample(&[
            (10, 5, "a", true, 0, 0, false), (11, 10, "big.bin", false, 7500, 7500, false), (12, 10, "mid.txt", false, 2500, 2500, false),
            (13, 5, "f", false, 10000, 10000, false), (14, 5, "link", false, 10000, 10000, true), (15, 5, "tiny", false, 1, 1, false),
        ]);
        let m = render(&x, 0, 402, 219, &STYLE, &|i| by_ext(&x, i));
        check(&x, &m);
        let cell = |id: u32| x.nodes.iter().position(|n| n.id == id).and_then(|i| m.cell_of(i as u32));
        let (a, big, mid, f) = (cell(10).unwrap(), cell(11).unwrap(), cell(12).unwrap(), cell(13).unwrap());
        assert!(cell(14).is_none() && cell(15).is_none(), "links and specks have no cell");
        assert!((a.area() - f.area()).abs() <= 404 && (big.area() - 3 * mid.area()).abs() < 800, "{a:?} {f:?} {big:?} {mid:?}");
        assert!(m.cells[0].label && a.label && !f.label && m.cells[0].node == 0);
        assert_eq!((m.hit(big.x0, big.y0), m.hit(a.x0, a.y0), m.hit(0, 0), m.hit(402, 0), m.hit(-1, 5)), (Some(big), Some(a), Some(&m.cells[0]), None, None));
        // a file as the root is one block
        let one = render(&x, big.node, 50, 40, &STYLE, &|_| 0x336699);
        assert_eq!((one.cells.len(), one.cells[0].area()), (1, 2000));
    }

    #[test]
    fn odd_sizes_and_empty_folders() {
        let x = sample(&[(10, 5, "only size.txt", false, 100, 0, false), (11, 5, "empty", true, 0, 0, false)]);
        let empty = sample(&[(10, 5, "e", true, 0, 0, false), (11, 5, "zero", false, 0, 0, false)]);
        for (w, h) in [(0, 0), (-5, 10), (10, -5), (i32::MIN, i32::MIN), (1, 1), (2, 300), (300, 2), (5, 5), (7, 40), (300, 200)] {
            for x in [&x, &empty] {
                let m = render(x, 0, w, h, &STYLE, &|_| 0x336699);
                assert_eq!((m.px.len(), m.cells.is_empty()), (w.max(0) as usize * h.max(0) as usize, m.px.is_empty()));
                check(x, &m);
            }
        }
        assert!(render(&x, 0, 300, 200, &STYLE, &|_| 0x336699).cells.len() == 2, "no space on disk: the size counts");
        assert!(render(&x, 99, 30, 20, &STYLE, &|_| 0).px.iter().all(|&p| p == STYLE.back), "no such node");
    }

    #[test]
    fn a_chain_of_20000_folders_ends() {
        let part = (1..=20_000).map(|id| Entry { size: 1, alloc: 4096, id, parent: id - 1, name: 0, name_len: 0, flags: if id < 20_000 { DIR } else { 0 }, mtime: 0, attrs: 0 }).collect();
        let x = Index::build(&[part], Names::new(1 << 16).unwrap(), vec![], 0, 20_001);
        for (w, h) in [(9, 9), (1900, 1000)] {
            let m = render(&x, 0, w, h, &STYLE, &|_| 0x336699);
            check(&x, &m);
            assert_eq!(m.cells.len(), DEEPEST as usize + 1);
        }
    }

    #[test]
    fn many_nodes_and_threads() {
        let x = synth(3_000, 30_000);
        let sorted = |m: &Map| { let mut c = m.cells.clone(); c.sort_by_key(|c| c.node); c };
        for (w, h) in [(640, 400), (333, 91), (1200, 700)] {
            let (one, many) = (render_on(&x, 0, w, h, &STYLE, &|i| by_ext(&x, i), 1), render_on(&x, 0, w, h, &STYLE, &|i| by_ext(&x, i), 8));
            check(&x, &one);
            check(&x, &many);
            assert!(one.px == many.px && sorted(&one) == sorted(&many));
        }
    }

    #[test]
    #[ignore = "benchmark: cargo test --profile fast bench_treemap -- --ignored --nocapture"]
    fn bench_treemap() {
        let x = synth(280_000, 1_220_000);
        println!("{} nodes, {} GB", x.nodes.len(), x.nodes[0].alloc >> 30);
        for (w, h) in [(1900, 500), (1900, 1000)] { for threads in [1, 8] {
            let mut ms: Vec<f64> = vec![];
            let mut cells = 0;
            for _ in 0..15 {
                let t = std::time::Instant::now();
                let m = render_on(&x, 0, w, h, &STYLE, &|i| by_ext(&x, i), threads);
                ms.push(t.elapsed().as_secs_f64() * 1e3);
                cells = m.cells.len();
            }
            let first = ms[0];
            ms.sort_by(f64::total_cmp);
            println!("{w}x{h} {threads} threads: first {first:.1} ms, best {:.1}, median {:.1}, worst {:.1}, {cells} cells", ms[0], ms[7], ms[14]);
        } }
        let m = render(&x, 0, 1900, 1000, &STYLE, &|i| by_ext(&x, i));
        let time = |what: &str, at: &dyn Fn(i32) -> (i32, i32)| {
            let mut us: Vec<f64> = (0..200).map(|i| { let ((x, y), t) = (at(i), std::time::Instant::now()); std::hint::black_box(m.hit(x, y)); t.elapsed().as_secs_f64() * 1e6 }).collect();
            us.sort_by(f64::total_cmp);
            println!("hit, {what}: best {:.1} us, median {:.1}, worst {:.1}", us[0], us[100], us[199]);
        };
        time("corner of the root (looks at every cell)", &|_| (0, 0));
        time("all over the map", &|i| (i * 7919 % 1900, i * 104729 % 1000));
    }

    /// Writes the part x, y, w, h of a map, enlarged `zoom` times, as an uncompressed PNG.
    fn png(path: &str, m: &Map, [x, y, w, h]: [usize; 4], zoom: usize) {
        let mut raw = vec![];
        for row in m.px.chunks(m.w as usize).skip(y).take(h) { for _ in 0..zoom {
            raw.push(0);
            for p in &row[x..x + w] { for _ in 0..zoom { raw.extend(&p.to_be_bytes()[1..]); } }
        } }
        let (mut z, blocks) = (vec![0x78, 1], raw.chunks(65535).count());
        for (i, c) in raw.chunks(65535).enumerate() {
            z.push((i + 1 == blocks) as u8);
            z.extend((c.len() as u16).to_le_bytes());
            z.extend((!(c.len() as u16)).to_le_bytes());
            z.extend(c);
        }
        let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), &v| { let a = (a + v as u32) % 65521; (a, (b + a) % 65521) });
        z.extend((b << 16 | a).to_be_bytes());
        let head = [&((w * zoom) as u32).to_be_bytes()[..], &((h * zoom) as u32).to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [(b"IHDR", head), (b"IDAT", z), (b"IEND", vec![])] {
            out.extend((data.len() as u32).to_be_bytes());
            let body = [&kind[..], &data].concat();
            let crc = !body.iter().fold(!0u32, |c, &v| (0..8).fold(c ^ v as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb88320 } else { c >> 1 }));
            out.extend(body);
            out.extend(crc.to_be_bytes());
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    #[ignore = "writes target/map-*.png to look at"]
    fn pictures() {
        let real = crate::scan::walk::walk(&std::env::var("TREEMAP_ROOT").unwrap_or("target".into()), &Default::default()).unwrap();
        let big = synth(280_000, 1_220_000);
        let all = [0, 0, 1400, 700];
        let m = render(&real, 0, 1400, 700, &STYLE, &|i| by_ext(&real, i));
        png("target/map-real.png", &m, all, 1);
        png("target/map-light.png", &render(&real, 0, 1400, 700, &LIGHT, &|i| by_ext(&real, i)), all, 1);
        png("target/map-grey.png", &render(&real, 0, 1400, 700, &STYLE, &|_| 0x8090a0), all, 1);
        let m = render(&big, 0, 1400, 700, &STYLE, &|i| by_ext(&big, i));
        png("target/map-dense.png", &m, all, 1);
        png("target/map-zoom.png", &m, [1050, 500, 350, 200], 4);
        png("target/map-fringe.png", &render(&real, 0, 1400, 700, &STYLE, &|i| by_ext(&real, i)), [40, 230, 200, 100], 6);
    }
}
