//! The File View: the largest files that match the filter boxes, searched on a worker thread while typing.
use super::list::{self, Column, Look, Weight};
use super::theme::*;
use super::{App, Data, WM_FOUND, date, letters, menu, post, work};
use crate::filter::{Filter, Found, Sort, find};
use crate::index::Index;
use crate::treemap::mix;
use crate::util::{commas, human, wide};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const COLUMNS: [Column; 6] = [("Name", 200, false), ("Folder", 420, false), ("Allocated", 92, true), ("Size", 80, true), ("Modified", 126, false), ("Attributes", 76, false)];
const MAX: usize = 10_000;

pub struct Files {
    /// the tree `found` belongs to, which may still be the one before a rescan
    pub data: Option<Arc<Data>>,
    pub found: Found,
    error: Option<String>,
    pub column: usize,
    pub down: bool,
    busy: bool,
    again: bool,
}

impl Default for Files { fn default() -> Self { Self { data: None, found: Found::default(), error: None, column: 2, down: true, busy: false, again: false } } }

pub struct Done { data: Arc<Data>, found: Result<Found, String> }

pub fn typed(h: HWND) -> String {
    unsafe {
        let mut b = vec![0u16; GetWindowTextLengthW(h).max(0) as usize + 1];
        let n = GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&b[..n.min(b.len())])
    }
}

/// Searches again with what the boxes hold now. One search runs at a time; the last request wins.
pub fn request(a: &App) {
    let Some(data) = a.data() else { return };
    let (include, exclude, folders, main) = (typed(a.include), typed(a.exclude), a.folders_too.get(), a.main as usize);
    let (sort, down) = {
        let mut f = a.files_state.borrow_mut();
        if f.busy { f.again = true; return; }
        f.busy = true;
        ([Sort::Name, Sort::Folder, Sort::Alloc, Sort::Size, Sort::Modified][f.column.min(4)], f.down)
    };
    let ok = work(move || {
        let found = Filter::parse(&include, &exclude).map(|f| find(&data.scan.index, &f, sort, down, MAX, folders));
        post(main, WM_FOUND, 0, Done { data, found });
    });
    if !ok { a.files_state.borrow_mut().busy = false; }
}

pub fn done(a: &App, d: Done) {
    let (again, n, old) = {
        let mut f = a.files_state.borrow_mut();
        f.busy = false;
        let old = match d.found {
            Ok(found) => { f.found = found; f.error = None; f.data.replace(d.data) }
            Err(e) => { f.error = Some(e); None }
        };
        (std::mem::take(&mut f.again), f.found.nodes.len(), old)
    };
    a.discard(old);
    list::set_count(a.files, n);
    list::send(a.files, LVM_ENSUREVISIBLE, 0, 0);
    a.redraw();
    if again { request(a); }
}

/// "123,456 matches, 12.3 GB" or what is wrong with the filter.
pub fn summary(a: &App) -> (String, bool) {
    let f = a.files_state.borrow();
    if let Some(e) = &f.error { return (e.clone(), true); }
    if f.data.is_none() { return (String::new(), false); }
    let shown = if f.found.matches > f.found.nodes.len() as u64 { format!("   (the first {} are listed)", commas(f.found.nodes.len() as u64)) } else { String::new() };
    (format!("{} matches, {}{shown}", commas(f.found.matches), human(f.found.alloc.max(f.found.size))), false)
}

/// Opens the File View with one pattern in the include box.
pub fn show_only(a: &App, pattern: &str) {
    a.show_tab(1);
    unsafe { SetWindowTextW(a.include, wide(pattern).as_ptr()) }; // EN_CHANGE starts the search
}

/// The selected file with the tree it belongs to.
pub fn current(a: &App) -> Option<(Arc<Data>, u32)> {
    let i = list::selected(a.files)?;
    let f = a.files_state.borrow();
    Some((f.data.clone()?, *f.found.nodes.get(i)?))
}

fn cell(x: &Index, node: u32, column: usize) -> Vec<u16> {
    let n = &x.nodes[node as usize];
    match column {
        0 => x.name(node).to_vec(),
        1 => x.path(n.parent),
        2 => units(&human(n.alloc)),
        3 => units(&human(n.size)),
        4 => units(&date(n.mtime)),
        _ => units(&letters(n.attrs)),
    }
}

fn draw_cell(l: &Look, d: &Data, node: u32, column: usize, r: RECT) {
    let (x, g) = (&d.scan.index, &l.g);
    let s = cell(x, node, column);
    if column == 1 { return quick(l.dc, g, false, rect(r.left + g.px(8), r.top, r.right - g.px(8), r.bottom), &s, if l.selected { l.t.text } else { l.t.dim }, DT_LEFT | DT_PATH_ELLIPSIS); }
    if column > 0 { return list::cell_text(l, r, &s, COLUMNS[column].2, if column == 2 { Weight::Lead } else { Weight::Dim }); }
    let at = r.left + g.px(14);
    let glyph = rect(at, r.top, (at + g.px(18)).min(r.right), r.bottom);
    if x.nodes[node as usize].is_dir() { folder_icon(l.dc, g, glyph, false, l.t.folder, l.back); } else { icon(l.dc, g, g.icons, glyph, 0xe7c3, mix(d.ext.color(x, node), l.t.text, 40)); }
    quick(l.dc, g, false, rect(at + g.px(23), r.top, r.right - g.px(4), r.bottom), &s, l.t.text, DT_LEFT);
}

pub fn notify(a: &App, hdr: &NMHDR) -> LRESULT {
    let data = a.files_state.borrow().data.clone();
    let Some(d) = data else { return if hdr.code == NM_CUSTOMDRAW { list::waiting(a, unsafe { &*(hdr as *const _ as *const NMCUSTOMDRAW) }) } else { 0 } };
    let x = &d.scan.index;
    let at = |i: i32| a.files_state.borrow().found.nodes.get(i as usize).copied();
    unsafe {
        match hdr.code {
            NM_CUSTOMDRAW => return list::draw(a, &*(hdr as *const _ as *const NMLVCUSTOMDRAW), COLUMNS.len(), |l, i, c, r| if let Some(n) = at(i as i32) { draw_cell(l, &d, n, c, r) }),
            LVN_GETDISPINFOW => {
                let it = &mut (*(hdr as *const _ as *mut NMLVDISPINFOW)).item;
                if let Some(n) = at(it.iItem) { list::give_text(it, &cell(x, n, it.iSubItem as usize)); }
            }
            LVN_ITEMCHANGED => { a.notice.take(); a.status_changed(); }
            LVN_COLUMNCLICK => {
                let c = (*(hdr as *const _ as *const NMLISTVIEW)).iSubItem as usize;
                if c > 4 { return 0; }
                { let mut f = a.files_state.borrow_mut(); f.down = if f.column == c { !f.down } else { c > 1 }; f.column = c; }
                InvalidateRect(list::send(a.files, LVM_GETHEADER, 0, 0) as HWND, std::ptr::null(), 0);
                request(a);
            }
            NM_DBLCLK => if let Some(n) = at((*(hdr as *const _ as *const NMITEMACTIVATE)).iItem) { menu::open(a, &d, n); },
            _ => {}
        }
    }
    0
}
