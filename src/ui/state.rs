//! The window's state and what its parts do together: scanning, selecting, layout, keys.
use super::list::{self, Column};
use super::theme::*;
use super::*;
use crate::index::{Index, NONE};
use crate::scan::{self, Progress, Scan};
use crate::stats::Extensions;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::Ordering::Relaxed};

/// One finished scan. Shared with the worker threads, never copied.
pub struct Data { pub scan: Scan, pub ext: Extensions, pub target: String }

pub type Scanned = Result<Arc<Data>, String>;

pub struct App {
    pub gfx: Cell<Gfx>, pub theme: Cell<Theme>, pub field_brush: Cell<HBRUSH>,
    pub main: HWND, pub combo: HWND, pub scan: HWND, pub tabs: [HWND; 2], pub tree: HWND, pub types: HWND, pub map: HWND, pub include: HWND, pub exclude: HWND, pub folders: HWND, pub files: HWND,
    data: RefCell<Option<Arc<Data>>>,
    pub tree_state: RefCell<tree::Tree>, pub types_state: RefCell<types::Types>, pub map_state: RefCell<map::MapState>, pub files_state: RefCell<files::Files>,
    pub drives: RefCell<Vec<top::Drive>>,
    pub target: RefCell<String>,
    /// the button under the mouse
    pub hot: Cell<HWND>,
    /// the running scan and its number: answers of older ones are ignored
    pub job: RefCell<Option<Arc<Progress>>>, job_no: Cell<u32>,
    pub tab: Cell<usize>, pub folders_too: Cell<bool>, /** the File View has been open: its parts have fonts and themes */ pub files_seen: Cell<bool>,
    /// selected in the tree and the map; the block under the mouse
    pub sel: Cell<u32>, pub hover: Cell<u32>,
    /// a message for the status bar, until something else is selected
    pub notice: RefCell<String>,
    /// selecting from code: the list's notification is not the user
    pub quiet: Cell<bool>,
    pub ticks: Cell<u32>,
    /// column widths of the list that is being painted
    pub widths: Cell<[i32; 12]>,
    /// 1: between tree and types, 2: above the map; 0: none
    pub dragging: Cell<u8>, split_x: Cell<f64>, split_y: Cell<f64>,
}

/// Starts a scan on its own thread; the answer arrives as WM_SCANNED with `no`.
pub fn launch(main: HWND, no: u32, target: &str, full: bool) -> Arc<Progress> {
    let progress = Arc::new(Progress::default());
    let (main, target, p) = (main as usize, target.to_string(), progress.clone());
    let ok = work(move || {
        let r: Scanned = scan::scan(&target, full, &p).map(|mut s| {
            if let Some(i) = Arc::get_mut(&mut s.index) && i.volume.capacity == 0 { i.volume = top::volume(&target); }
            let ext = Extensions::new(&s.index);
            Arc::new(Data { scan: s, ext, target })
        });
        post(main, WM_SCANNED, no as usize, r);
    });
    if !ok { post::<Scanned>(main, WM_SCANNED, no as usize, Err("Windows is out of memory or threads.".into())); }
    progress
}

#[derive(Clone, Copy)]
pub struct Rects { pub client: RECT, pub top: RECT, /** figures and bar of the drive */ pub usage: RECT, pub tabs: RECT, /** around the two tab buttons */ pub groove: RECT, pub tree: RECT, pub types: RECT, pub map: RECT, pub include: RECT, pub exclude: RECT, pub folders: RECT, pub files: RECT, pub found: RECT, pub status: RECT }

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(g: Gfx, main: HWND, combo: HWND, scan: HWND, tabs: [HWND; 2], tree: HWND, types: HWND, map: HWND, include: HWND, exclude: HWND, folders: HWND, files: HWND) -> Self {
        App {
            gfx: Cell::new(g), theme: Cell::new(Theme::current()), field_brush: Cell::new(null_mut()), main, combo, scan, tabs, tree, types, map, include, exclude, folders, files,
            data: RefCell::default(), tree_state: RefCell::default(), types_state: RefCell::default(), map_state: RefCell::default(), files_state: RefCell::default(),
            drives: RefCell::default(), target: RefCell::default(), hot: Cell::new(null_mut()), job: RefCell::default(), job_no: Cell::new(0), tab: Cell::new(0), folders_too: Cell::new(false), files_seen: Cell::new(false),
            sel: Cell::new(NONE), hover: Cell::new(NONE), notice: RefCell::default(), quiet: Cell::new(false), ticks: Cell::new(0), widths: Cell::new([0; 12]), dragging: Cell::new(0), split_x: Cell::new(0.7), split_y: Cell::new(0.6),
        }
    }

    pub fn data(&self) -> Option<Arc<Data>> { self.data.borrow().clone() }
    pub fn is_shown(&self, d: &Arc<Data>) -> bool { self.data().is_some_and(|x| Arc::ptr_eq(&x, d)) }

    /// What commands act on: the selected row of the visible view.
    pub fn current(&self) -> Option<(Arc<Data>, u32)> {
        if self.tab.get() == 1 { return files::current(self); }
        let n = self.sel.get();
        self.data().filter(|_| n != NONE).map(|d| (d, n))
    }

    pub fn say(&self, s: String) { self.notice.replace(s); self.status_changed(); }

    pub fn selected(&self, node: u32) {
        self.sel.set(node);
        self.notice.take();
        self.status_changed();
        unsafe { InvalidateRect(self.map, null(), 0) };
    }

    pub fn status_changed(&self) { unsafe { InvalidateRect(self.main, &self.rects().status, 0) }; }
    pub fn redraw(&self) { unsafe { InvalidateRect(self.main, null(), 0) }; }
    pub fn redraw_top(&self) {
        let r = self.rects();
        unsafe { InvalidateRect(self.main, &rect(r.top.left, r.top.top, r.top.right, r.tabs.bottom), 0) };
    }

    /// Freeing a million nodes takes a while: not on the window's thread.
    pub fn discard<T: Send + 'static>(&self, old: T) { work(move || drop(old)); }

    // ---- scanning

    pub fn start_scan(&self, target: &str, full: bool) {
        self.stop();
        let (target, no) = (clean(target), self.job_no.get() + 1);
        self.scanning(launch(self.main, no, &target, full), no, target);
    }

    /// Shows that scan number `no` runs.
    pub fn scanning(&self, job: Arc<Progress>, no: u32, target: String) {
        self.job_no.set(no);
        self.job.replace(Some(job));
        self.target.replace(target);
        self.notice.take();
        top::fill_drives(self, None);
        unsafe { SetTimer(self.main, 1, 100, None) };
        self.scan_changed();
    }

    pub fn rescan(&self, full: bool) {
        let shown = self.data().map(|d| d.target.clone());
        let t = shown.unwrap_or_else(|| self.target.borrow().clone());
        self.start_scan(&t, full);
    }

    /// Asks a running scan to stop; its answer still arrives.
    pub fn stop(&self) { if let Some(p) = self.job.borrow().as_ref() { p.cancel.store(true, Relaxed); } }

    fn scan_changed(&self) {
        unsafe { InvalidateRect(self.scan, null(), 0); InvalidateRect(self.map, null(), 0); }
        self.redraw();
    }

    pub fn scanned(&self, no: u32, r: Scanned) {
        if no != self.job_no.get() { return self.discard(r); }
        unsafe { KillTimer(self.main, 1) };
        let stopped = self.job.take().is_some_and(|p| p.cancel.load(Relaxed));
        match r {
            Ok(d) if !stopped => self.show(d),
            Ok(d) => { self.discard(d); self.say("Scan stopped.".into()); }
            Err(e) => {
                self.say(if stopped { "Scan stopped.".into() } else { e });
                // the drop-down goes back to what is shown
                if let Some(d) = self.data() { self.target.replace(d.target.clone()); top::fill_drives(self, None); }
            }
        }
        self.scan_changed();
    }

    /// Puts a new scan on screen. After a rescan of the same place open folders, selection, zoom and scroll position stay.
    fn show(&self, d: Arc<Data>) {
        let t = Instant::now();
        let old = self.data.replace(Some(d.clone()));
        let x = &d.scan.index;
        let (mut open, mut zoom, mut sel, mut top_node) = (HashSet::from([0]), vec![], 0, 0);
        if let Some(o) = &old && o.scan.index.root == x.root {
            let mut f = Follow { old: &o.scan.index, new: x, seen: HashMap::new() };
            let first = list::top(self.tree);
            let tree = self.tree_state.borrow();
            open = tree.open.iter().map(|&n| f.get(n)).filter(|&n| n != NONE).collect();
            zoom = self.map_state.borrow().zoom.iter().map(|&n| f.get(n)).take_while(|&n| n != NONE).collect();
            sel = if self.sel.get() == NONE { 0 } else { f.nearest(self.sel.get()) };
            top_node = tree.rows.get(first).map_or(0, |r| f.nearest(r.node));
        }
        self.tree_state.borrow_mut().load(x, open);
        self.sel.set(sel);
        self.hover.set(NONE);
        map::forget(self, zoom);
        tree::refresh(self, false);
        let at = self.tree_state.borrow().find(top_node);
        list::scroll_to(self, self.tree, at.unwrap_or(0));
        types::load(self);
        map::request(self);
        if self.tab.get() == 1 { files::request(self); }
        self.discard(old);
        trace("scan shown", t);
    }

    // ---- layout

    pub fn rects(&self) -> Rects {
        let g = self.gfx.get();
        let mut c = rect(0, 0, 0, 0);
        unsafe { GetClientRect(self.main, &mut c) };
        let (w, h) = (c.right, c.bottom);
        let top = rect(0, 0, w, g.px(64));
        let tabs = rect(0, top.bottom, w, top.bottom + g.px(36));
        let usage = rect(g.px(364), g.px(8), w - g.px(16), g.px(52));
        let groove = rect(g.px(12), tabs.top, g.px(216), tabs.top + g.px(28));
        let status = rect(0, h - g.px(28), w, h);
        let (gap, y, end) = (g.px(8), tabs.bottom, status.top);
        let cut_y = y + ((end - y) as f64 * self.split_y.get()) as i32;
        let cut_x = (w as f64 * self.split_x.get()) as i32;
        let line = rect(g.px(12), y + g.px(8), 0, y + g.px(40));
        let half = (w - g.px(12 + 8 + 16 + 112)) / 2;
        let include = rect(line.left, line.top, line.left + half, line.bottom);
        let exclude = rect(include.right + g.px(8), line.top, include.right + g.px(8) + half, line.bottom);
        let found = rect(g.px(16), end - g.px(28), w - g.px(16), end);
        Rects { client: c, top, usage, tabs, groove, status, include, exclude, found,
            tree: rect(0, y, cut_x, cut_y), types: rect(cut_x + gap, y, w, cut_y), map: rect(0, cut_y + gap, w, end),
            folders: rect(exclude.right + g.px(16), line.top, w - g.px(6), line.bottom), files: rect(0, line.bottom + g.px(8), w, found.top) }
    }

    pub fn layout(&self) {
        let (r, g, first) = (self.rects(), self.gfx.get(), self.tab.get() == 0);
        let (tab, half) = (inset(r.groove, g.px(2)), (r.groove.left + r.groove.right) / 2);
        let inner = |e: RECT| rect(e.left + g.px(34), e.top + g.px(8), e.right - g.px(28), e.bottom - g.px(6));
        let all = [
            (self.combo, rect(g.px(12), g.px(8), g.px(240), g.px(52)), true),
            (self.scan, rect(g.px(248), g.px(8), g.px(340), g.px(52)), true),
            (self.tabs[0], rect(tab.left, tab.top, half, tab.bottom), true), (self.tabs[1], rect(half, tab.top, tab.right, tab.bottom), true),
            (self.tree, r.tree, first), (self.types, r.types, first), (self.map, r.map, first),
            (self.include, inner(r.include), !first), (self.exclude, inner(r.exclude), !first), (self.folders, r.folders, !first), (self.files, r.files, !first),
        ];
        // before the lists are shown: a visible one repaints for every column that changes
        if first { list::fit(self, self.tree, &tree::COLUMNS, r.tree); list::fit(self, self.types, &types::COLUMNS, r.types); } else { list::fit(self, self.files, &files::COLUMNS, r.files); }
        unsafe {
            let mut p = BeginDeferWindowPos(all.len() as i32);
            for (h, r, on) in all {
                let show = if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
                if !p.is_null() { p = DeferWindowPos(p, h, null_mut(), r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0), SWP_NOZORDER | SWP_NOACTIVATE | show); }
            }
            if !p.is_null() { EndDeferWindowPos(p); }
        }
        self.redraw();
    }

    pub fn show_tab(&self, i: usize) {
        self.tab.set(i);
        self.hover.set(NONE);
        if i == 1 && !self.files_seen.replace(true) { files_look(self); }
        self.layout();
        for h in self.tabs { unsafe { InvalidateRect(h, null(), 0) }; }
        if i == 1 && !self.data().is_some_and(|d| self.files_state.borrow().data.as_ref().is_some_and(|f| Arc::ptr_eq(f, &d))) { files::request(self); }
    }

    /// The splitter at a point of the main window: 1 between tree and types, 2 above the map.
    pub fn splitter_at(&self, x: i32, y: i32) -> Option<u8> {
        if self.tab.get() != 0 { return None; }
        let r = self.rects();
        if y >= r.tree.top && y < r.tree.bottom && x >= r.tree.right && x < r.types.left { Some(1) } else if y >= r.tree.bottom && y < r.map.top { Some(2) } else { None }
    }

    pub fn drag(&self, x: i32, y: i32) {
        let r = self.rects();
        match self.dragging.get() {
            1 => self.split_x.set((x as f64 / r.client.right.max(1) as f64).clamp(0.3, 0.88)),
            2 => self.split_y.set(((y - r.tree.top) as f64 / (r.status.top - r.tree.top).max(1) as f64).clamp(0.15, 0.85)),
            _ => return,
        }
        self.layout();
        unsafe { UpdateWindow(self.main) };
    }

    /// Columns, sorted column and direction of one of the lists, for its header.
    pub fn columns_of(&self, h: HWND) -> (&'static [Column], usize, bool) {
        if h == self.tree { let t = self.tree_state.borrow(); return (&tree::COLUMNS, t.column, t.down); }
        if h == self.types { let t = self.types_state.borrow(); return (&types::COLUMNS, t.column, t.down); }
        let f = self.files_state.borrow();
        (&files::COLUMNS, f.column, f.down)
    }

    // ---- commands and keys

    pub fn command(&self, id: usize, code: u32) {
        match (id, code) {
            (ID_COMBO, BN_CLICKED) => top::pick(self),
            (ID_SCAN, BN_CLICKED) => if self.job.borrow().is_some() { self.stop(); } else { let t = self.target.borrow().clone(); self.start_scan(&t, false); },
            (ID_TAB0, BN_CLICKED) => self.show_tab(0),
            (ID_TAB1, BN_CLICKED) => self.show_tab(1),
            (ID_INCLUDE | ID_EXCLUDE, EN_CHANGE | EN_SETFOCUS | EN_KILLFOCUS) => {
                let r = self.rects();
                for e in [r.include, r.exclude] { unsafe { InvalidateRect(self.main, &e, 0) }; } // ring and "x"
                if code == EN_CHANGE { files::request(self); }
            }
            (ID_FOLDERS, BN_CLICKED) => { self.folders_too.set(!self.folders_too.get()); unsafe { InvalidateRect(self.folders, null(), 0) }; files::request(self); }
            _ => {}
        }
    }

    /// Keys of the whole window, before the focused control sees them. True: handled.
    pub fn key(&self, focus: HWND, key: u16) -> bool {
        let down = |k: u16| unsafe { GetKeyState(k as i32) } < 0;
        let (ctrl, alt) = (down(VK_CONTROL), down(VK_MENU));
        let typing = focus == self.include || focus == self.exclude;
        match key {
            VK_F5 => self.rescan(ctrl),
            VK_DOWN | VK_F4 if focus == self.combo && !(alt && key == VK_F4) => top::pick(self),
            VK_F if ctrl => { self.show_tab(1); unsafe { SetFocus(self.include) }; list::send(self.include, EM_SETSEL, 0, -1); }
            VK_TAB if ctrl => { self.show_tab(1 - self.tab.get()); unsafe { SetFocus(if self.tab.get() == 0 { self.tree } else { self.files }) }; }
            VK_ESCAPE if self.job.borrow().is_some() => self.stop(),
            VK_ESCAPE if self.tab.get() == 1 => for h in [self.include, self.exclude] { if unsafe { GetWindowTextLengthW(h) } > 0 { unsafe { SetWindowTextW(h, w!("")) }; } },
            VK_F10 if !alt => menu::key_command(self, key),
            VK_DOWN if typing => { unsafe { SetFocus(self.files) }; if list::selected(self.files).is_none() { list::select(self.files, 0, true); } }
            VK_C if ctrl && !typing => menu::key_command(self, key),
            VK_DELETE if !typing && [self.tree, self.map, self.files].contains(&focus) => menu::key_command(self, key),
            VK_BACK if focus == self.tree || focus == self.map => map::zoom_out(self),
            VK_RETURN if focus == self.files => menu::key_command(self, key),
            VK_LEFT | VK_RIGHT if focus == self.tree && !ctrl && !alt => tree::step(self, key == VK_RIGHT),
            VK_SPACE if focus == self.tree => if let Some((_, n)) = self.current() { tree::toggle(self, n); },
            VK_RETURN if focus == self.tree => if let Some((d, n)) = self.current() { tree::activate(self, &d, n); },
            VK_RETURN if focus == self.map => if let Some((_, n)) = self.current() { map::zoom_in(self, n); },
            _ => return false,
        }
        true
    }
}

/// Finds nodes of the previous scan in the new one by their path.
struct Follow<'a> { old: &'a Index, new: &'a Index, seen: HashMap<u32, u32> }

impl Follow<'_> {
    /// NONE: no longer there.
    fn get(&mut self, n: u32) -> u32 {
        if n == 0 { return 0; }
        if let Some(&m) = self.seen.get(&n) { return m; }
        let p = self.get(self.old.nodes[n as usize].parent);
        let name = self.old.name(n);
        let m = if p == NONE { NONE } else { self.new.children(p).find(|&c| self.new.name(c) == name).unwrap_or(NONE) };
        self.seen.insert(n, m);
        m
    }
    /// The node, or the closest folder above it that is still there.
    fn nearest(&mut self, mut n: u32) -> u32 {
        loop { let m = self.get(n); if m != NONE { return m; } n = self.old.nodes[n as usize].parent; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::sample;

    #[test]
    fn nodes_are_found_again_after_a_rescan() {
        let old = sample(&[(10, 5, "a", true, 0, 0, false), (11, 10, "b", true, 0, 0, false), (12, 11, "f", false, 1, 1, false), (13, 5, "z", false, 9, 9, false)]);
        let new = sample(&[(13, 5, "z", false, 9, 9, false), (20, 5, "new", true, 0, 0, false), (10, 5, "a", true, 0, 0, false), (11, 10, "b", true, 0, 0, false)]);
        let at = |x: &Index, p: &str| (0..x.nodes.len() as u32).find(|&i| String::from_utf16_lossy(&x.path(i)) == p).unwrap();
        let mut f = Follow { old: &old, new: &new, seen: HashMap::new() };
        assert_eq!(f.get(at(&old, r"C:\a\b")), at(&new, r"C:\a\b"));
        assert_eq!(f.get(at(&old, r"C:\a\b\f")), NONE);
        assert_eq!(f.nearest(at(&old, r"C:\a\b\f")), at(&new, r"C:\a\b"));
        assert_eq!(f.get(0), 0);
    }
}
