//! The folder tree: a flat list of the visible rows over the index, rebuilt when a folder opens or closes.
use super::list::{self, Column, Look, Weight};
use super::theme::*;
use super::{App, Data, date, letters, trace};
use crate::index::{Index, NONE};
use crate::treemap::mix;
use crate::util::{commas, human};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Globalization::CompareStringOrdinal;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;

pub const COLUMNS: [Column; 9] = [("Folder", 196, false), ("% of Parent", 124, true), ("Allocated", 86, true), ("Size", 72, true), ("Items", 70, true), ("Files", 68, true), ("Folders", 62, true), ("Modified", 118, false), ("Attributes", 68, false)];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row { pub node: u32, pub depth: u32 }

pub struct Tree {
    pub rows: Vec<Row>,
    pub open: HashSet<u32>,
    /// children in display order, made when a folder is first opened
    sorted: HashMap<u32, Rc<[u32]>>,
    pub column: usize,
    pub down: bool,
}

impl Default for Tree {
    fn default() -> Self { Self { rows: vec![], open: HashSet::new(), sorted: HashMap::new(), column: 2, down: true } }
}

impl Tree {
    pub fn load(&mut self, x: &Index, open: HashSet<u32>) {
        self.sorted.clear();
        self.open = open;
        self.rebuild(x);
    }

    fn children(&mut self, x: &Index, n: u32) -> Rc<[u32]> {
        let (column, down) = (self.column, self.down);
        self.sorted.entry(n).or_insert_with(|| order(x, n, column, down).into()).clone()
    }

    pub fn rebuild(&mut self, x: &Index) {
        self.rows.clear();
        self.push(x, 0, 0);
    }

    fn push(&mut self, x: &Index, node: u32, depth: u32) {
        self.rows.push(Row { node, depth });
        if x.nodes[node as usize].child_count == 0 || !self.open.contains(&node) { return; }
        for &k in self.children(x, node).iter() {
            if x.nodes[k as usize].child_count > 0 { self.push(x, k, depth + 1); } else { self.rows.push(Row { node: k, depth: depth + 1 }); }
        }
    }

    pub fn sort(&mut self, x: &Index, column: usize) {
        self.down = if self.column == column { !self.down } else { !matches!(column, 0 | 8) };
        self.column = column;
        self.sorted.clear();
        self.rebuild(x);
    }

    pub fn find(&self, node: u32) -> Option<usize> { self.rows.iter().position(|r| r.node == node) }

    /// Opens every folder above `node`. True: rows changed.
    pub fn reveal(&mut self, x: &Index, node: u32) -> bool {
        let (mut n, mut changed) = (node, false);
        while n != 0 { n = x.nodes[n as usize].parent; changed |= self.open.insert(n); }
        if changed { self.rebuild(x); }
        changed
    }
}

fn order(x: &Index, n: u32, column: usize, down: bool) -> Vec<u32> {
    if column == 0 {
        let mut v: Vec<u32> = x.children(n).collect();
        v.sort_unstable_by(|&a, &b| {
            let (p, q) = (x.name(a), x.name(b));
            let c = unsafe { CompareStringOrdinal(p.as_ptr(), p.len() as i32, q.as_ptr(), q.len() as i32, 1) };
            let o = c.cmp(&2).then(a.cmp(&b));
            if down { o.reverse() } else { o }
        });
        return v;
    }
    // keys first, then sort: the comparisons stay in one small block of memory
    let mut v: Vec<(u64, u64, u32)> = x.children(n).map(|c| {
        let k = &x.nodes[c as usize];
        let key = match column { 3 => k.size, 4 => k.files as u64 + k.folders as u64, 5 => k.files as u64, 6 => k.folders as u64, 7 => k.mtime as u64, 8 => k.attrs as u64, _ => k.alloc };
        (key, k.size, c)
    }).collect();
    if down { v.sort_unstable_by_key(|&(a, b, c)| (Reverse(a), Reverse(b), c)); } else { v.sort_unstable(); }
    v.into_iter().map(|e| e.2).collect()
}

pub fn cell(x: &Index, node: u32, column: usize) -> Vec<u16> {
    let n = &x.nodes[node as usize];
    let count = |v: u64| if n.is_dir() { units(&commas(v)) } else { vec![] };
    match column {
        0 => if node == 0 { x.root.clone() } else { x.name(node).to_vec() },
        1 => units(&list::percent(of_parent(x, node))),
        2 => units(&human(n.alloc)),
        3 => units(&human(n.size)),
        4 => count(n.files as u64 + n.folders as u64),
        5 => count(n.files as u64),
        6 => count(n.folders as u64),
        7 => units(&date(n.mtime)),
        _ => units(&letters(n.attrs)),
    }
}

fn of_parent(x: &Index, node: u32) -> f64 {
    if node == 0 { return 1.0; }
    let n = &x.nodes[node as usize];
    list::share(n.alloc, x.nodes[n.parent as usize].alloc)
}

const STEP: i32 = 14; // indent per level
const EDGE: i32 = 10; // left of the first arrow

fn draw_cell(a: &App, d: &Data, l: &Look, row: Row, column: usize, r: RECT) {
    let x = &d.scan.index;
    if column == 1 { return list::cell_bar(l, r, of_parent(x, row.node)); }
    if column > 0 { return list::cell_text(l, r, &cell(x, row.node, column), COLUMNS[column].2, if column == 2 { Weight::Lead } else { Weight::Dim }); }
    let (n, g) = (&x.nodes[row.node as usize], &l.g);
    let at = r.left + g.px(EDGE + STEP * row.depth as i32);
    let clip = |left: i32, w: i32| rect(left.min(r.right), r.top, (left + g.px(w)).min(r.right), r.bottom);
    let open = n.child_count > 0 && a.tree_state.borrow().open.contains(&row.node);
    if n.child_count > 0 { icon(l.dc, g, g.small_icons, clip(at + g.px(1), 14), if open { 0xe70d } else { 0xe76c }, if l.selected { l.t.text } else { l.t.faint }); }
    let glyph = clip(at + g.px(17), 18);
    // a file's glyph has the colour of its block on the map
    if n.is_dir() { folder_icon(l.dc, g, glyph, open, l.t.folder, l.back); } else { icon(l.dc, g, g.icons, glyph, 0xe7c3, mix(d.ext.color(x, row.node), l.t.text, 40)); }
    quick(l.dc, g, false, rect(at + g.px(40), r.top, r.right - g.px(4), r.bottom), &cell(x, row.node, 0), l.t.text, DT_LEFT);
}

/// Notifications of the tree list.
pub fn notify(a: &App, hdr: &NMHDR) -> LRESULT {
    let Some(d) = a.data() else { return if hdr.code == NM_CUSTOMDRAW { list::waiting(a, unsafe { &*(hdr as *const _ as *const NMCUSTOMDRAW) }) } else { 0 } };
    let x = &d.scan.index;
    let row = |i: i32| a.tree_state.borrow().rows.get(i as usize).copied();
    unsafe {
        match hdr.code {
            NM_CUSTOMDRAW => return list::draw(a, &*(hdr as *const _ as *const NMLVCUSTOMDRAW), COLUMNS.len(), |l, i, c, r| if let Some(w) = row(i as i32) { draw_cell(a, &d, l, w, c, r) }),
            LVN_GETDISPINFOW => {
                let it = &mut (*(hdr as *const _ as *mut NMLVDISPINFOW)).item;
                if let Some(w) = row(it.iItem) { list::give_text(it, &cell(x, w.node, it.iSubItem as usize)); }
            }
            LVN_ITEMCHANGED => {
                let nm = &*(hdr as *const _ as *const NMLISTVIEW);
                if nm.uNewState & LVIS_SELECTED != 0 && nm.uOldState & LVIS_SELECTED == 0 && !a.quiet.get() && let Some(w) = row(nm.iItem) { a.selected(w.node); }
            }
            LVN_COLUMNCLICK => {
                a.tree_state.borrow_mut().sort(x, (*(hdr as *const _ as *const NMLISTVIEW)).iSubItem as usize);
                refresh(a, true);
            }
            LVN_ODFINDITEMW => {
                let f = &*(hdr as *const _ as *const NMLVFINDITEMW);
                return find_typed(a, x, f).map_or(-1, |i| i as isize);
            }
            NM_CLICK => {
                // a click on the arrow opens or closes; elsewhere it only selects
                let nm = &*(hdr as *const _ as *const NMITEMACTIVATE);
                if let Some(w) = row(nm.iItem) && on_arrow(a, w, nm.ptAction.x) { toggle(a, w.node); }
            }
            NM_DBLCLK => {
                let nm = &*(hdr as *const _ as *const NMITEMACTIVATE);
                if let Some(w) = row(nm.iItem) { activate(a, &d, w.node); }
            }
            _ => {}
        }
    }
    0
}

fn on_arrow(a: &App, w: Row, x: i32) -> bool {
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
    list::send(a.tree, LVM_GETITEMRECT, 0, &mut r as *mut _ as isize);
    let g = a.gfx.get();
    let at = r.left + g.px(EDGE - 4 + STEP * w.depth as i32);
    x >= at && x < at + g.px(20)
}

fn find_typed(a: &App, x: &Index, f: &NMLVFINDITEMW) -> Option<usize> {
    if f.lvfi.flags & (LVFI_STRING | LVFI_PARTIAL) == 0 || f.lvfi.psz.is_null() { return None; }
    let typed: Vec<u16> = unsafe { (0..).map(|i| *f.lvfi.psz.add(i)).take_while(|&c| c != 0).collect() };
    let tree = a.tree_state.borrow();
    let n = tree.rows.len();
    let starts = |i: &usize| {
        let name = x.name(tree.rows[*i].node);
        name.len() >= typed.len() && unsafe { CompareStringOrdinal(name.as_ptr(), typed.len() as i32, typed.as_ptr(), typed.len() as i32, 1) } == 2
    };
    let from = f.iStart.max(0) as usize;
    (from..n).chain(0..from.min(n)).find(starts)
}

pub fn toggle(a: &App, node: u32) {
    let (Some(d), t) = (a.data(), std::time::Instant::now()) else { return };
    if d.scan.index.nodes[node as usize].child_count == 0 { return; }
    {
        let mut t = a.tree_state.borrow_mut();
        if !t.open.remove(&node) { t.open.insert(node); }
        t.rebuild(&d.scan.index);
    }
    // a selected row that just disappeared hands over to the folder that was closed
    if a.tree_state.borrow().find(a.sel.get()).is_none() { a.selected(node); }
    refresh(a, false);
    trace("folder toggled", t);
}

/// Double click and Enter: folders open and close, files start.
pub fn activate(a: &App, d: &Data, node: u32) {
    if d.scan.index.nodes[node as usize].is_dir() { toggle(a, node); } else { super::menu::open(a, d, node); }
}

/// Shows changed rows, with the same node selected as before.
pub fn refresh(a: &App, show: bool) {
    let (n, at) = { let t = a.tree_state.borrow(); (t.rows.len(), if a.sel.get() == NONE { None } else { t.find(a.sel.get()) }) };
    a.quiet.set(true);
    list::set_count(a.tree, n);
    if let Some(i) = at { if show || list::selected(a.tree) != Some(i) { list::select(a.tree, i, show); } }
    a.quiet.set(false);
}

/// Selects `node` wherever it is, opening the folders above it.
pub fn reveal(a: &App, node: u32) {
    let Some(d) = a.data() else { return };
    a.tree_state.borrow_mut().reveal(&d.scan.index, node);
    a.selected(node);
    refresh(a, true);
}

/// Left and Right as in every tree: close or go up, open or go in.
pub fn step(a: &App, right: bool) {
    let Some(d) = a.data() else { return };
    let Some(i) = list::selected(a.tree) else { return };
    let Some(w) = a.tree_state.borrow().rows.get(i).copied() else { return };
    let n = &d.scan.index.nodes[w.node as usize];
    let open = n.child_count > 0 && a.tree_state.borrow().open.contains(&w.node);
    match (right, open) {
        (true, true) => list::select(a.tree, i + 1, true),
        (true, false) | (false, true) => toggle(a, w.node),
        (false, false) => {
            let up = a.tree_state.borrow().find(n.parent); // the borrow ends here: selecting comes back to us
            if w.node != 0 && let Some(p) = up { list::select(a.tree, p, true); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::sample;

    fn names(t: &Tree, x: &Index) -> Vec<String> { t.rows.iter().map(|r| format!("{}{}", " ".repeat(r.depth as usize), String::from_utf16_lossy(&cell(x, r.node, 0)))).collect() }

    #[test]
    fn a_folder_with_50000_files_opens_quickly() {
        use crate::index::{DIR, Entry, NameWriter, Names};
        let (names, n) = (Names::new(1 << 24).unwrap(), 50_000u32);
        let mut w = NameWriter::new(&names);
        let mut part = vec![Entry { size: 0, alloc: 0, id: 1, parent: 0, name: 0, name_len: 0, flags: DIR, mtime: 0, attrs: 0 }];
        for i in 0..n {
            let (name, name_len) = w.push_units(&units(&format!("file {:05}.bin", i.wrapping_mul(7919) % n))).unwrap();
            part.push(Entry { size: (i as u64 * 7919) % 100_003, alloc: ((i as u64 * 7919) % 100_003).next_multiple_of(4096), id: i + 2, parent: 1, name, name_len, flags: 0, mtime: i, attrs: 0 });
        }
        let x = Index::build(&[part], names, units("C:\\"), 0, n as usize + 2);
        let mut t = Tree::default();
        t.load(&x, HashSet::from([0]));
        for (what, column) in [("by size", 3), ("by name", 0)] {
            (t.column, t.down) = (column, column != 0);
            t.sorted.clear();
            t.open.insert(1);
            let at = std::time::Instant::now();
            t.rebuild(&x);
            println!("opened {} rows {what}: {:.1} ms", t.rows.len(), at.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(t.rows.len(), n as usize + 2);
            assert!(at.elapsed().as_millis() < 2000);
        }
        assert_eq!(String::from_utf16_lossy(&cell(&x, t.rows[2].node, 0)), "file 00000.bin");
    }

    #[test]
    fn rows_follow_opening_closing_and_sorting() {
        let x = sample(&[(10, 5, "a", true, 0, 0, false), (11, 10, "b.txt", false, 5, 4096, false), (12, 10, "C.txt", false, 90, 8192, false), (13, 5, "big", false, 9, 90000, false)]);
        let mut t = Tree::default();
        t.load(&x, HashSet::from([0]));
        assert_eq!(names(&t, &x), ["C:\\", " big", " a"]);
        let file = t.rows.len() as u32; // b.txt or C.txt: any node below `a`
        assert!(t.reveal(&x, file));
        assert_eq!(names(&t, &x), ["C:\\", " big", " a", "  C.txt", "  b.txt"]);
        t.sort(&x, 0);
        assert_eq!(names(&t, &x), ["C:\\", " a", "  b.txt", "  C.txt", " big"]);
        t.sort(&x, 0);
        assert_eq!(names(&t, &x), ["C:\\", " big", " a", "  C.txt", "  b.txt"]);
        t.open.remove(&0);
        t.rebuild(&x);
        assert_eq!(names(&t, &x), ["C:\\"]);
    }
}
