//! The treemap pane. Pictures are made on a worker thread; until a new one arrives the old one is stretched.
use super::theme::*;
use super::{App, Data, WM_MAP, app, menu, post, tree, work};
use crate::index::{Index, NONE};
use crate::treemap::{Cell, Map, Style, joins, mix, render, squarify};
use crate::util::{commas, human};
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::{Arc, atomic::Ordering::Relaxed};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

/// height of a folder's name strip
const STRIP: i32 = 16;

#[derive(Default)]
pub struct MapState {
    /// what `cells` and the picture were made from; None: the cells no longer fit the shown tree
    data: Option<Arc<Data>>,
    cells: Vec<Cell>,
    picture: HBITMAPBox,
    w: i32,
    h: i32,
    busy: bool,
    again: bool,
    /// folders zoomed into, the current one last
    pub zoom: Vec<u32>,
}

pub struct HBITMAPBox(HBITMAP);
impl Default for HBITMAPBox { fn default() -> Self { Self(null_mut()) } }
impl Drop for HBITMAPBox { fn drop(&mut self) { if !self.0.is_null() { unsafe { DeleteObject(self.0 as _) }; } } }

pub struct Done { data: Arc<Data>, map: Map }

pub fn create(parent: HWND, instance: HINSTANCE) -> HWND {
    unsafe {
        let class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(proc), hInstance: instance, hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: w!("RestTreeMap"), ..Default::default() };
        RegisterClassW(&class);
        CreateWindowExW(0, w!("RestTreeMap"), w!("Treemap"), WS_CHILD | WS_CLIPSIBLINGS | WS_TABSTOP, 0, 0, 0, 0, parent, null_mut(), instance, null())
    }
}

/// The tree was replaced: old cells must not be used with it.
pub fn forget(a: &App, zoom: Vec<u32>) {
    let mut m = a.map_state.borrow_mut();
    m.data = None;
    m.cells = vec![];
    m.zoom = zoom;
}

pub fn root(a: &App) -> u32 { a.map_state.borrow().zoom.last().copied().unwrap_or(0) }

/// Asks for a new picture for the current size, zoom and colours. One is made at a time; the last request wins.
pub fn request(a: &App) {
    let Some(data) = a.data() else { return };
    let mut r = rect(0, 0, 0, 0);
    unsafe { GetClientRect(a.map, &mut r) };
    if r.right < 4 || r.bottom < 4 { return; }
    let root = root(a);
    {
        let mut m = a.map_state.borrow_mut();
        if m.busy { m.again = true; return; }
        m.busy = true;
    }
    let (t, g, main) = (a.theme.get(), a.gfx.get(), a.main as usize);
    let style = Style { label: g.px(STRIP), back: t.map_back, frame: t.map_frame };
    let ok = work(move || {
        let map = { let (x, e) = (&data.scan.index, &data.ext); render(x, root, r.right, r.bottom, &style, &|n| t.block(e.color(x, n))) };
        post(main, WM_MAP, 0, Done { data, map });
    });
    if !ok { a.map_state.borrow_mut().busy = false; }
}

pub fn done(a: &App, d: Done) {
    let current = a.data().is_some_and(|x| Arc::ptr_eq(&x, &d.data));
    if current && let Some(p) = picture(a, &d) {
        let mut m = a.map_state.borrow_mut();
        (m.picture, m.w, m.h) = (p, d.map.w, d.map.h);
        m.cells = d.map.cells;
        m.data = Some(d.data);
    }
    let again = { let mut m = a.map_state.borrow_mut(); m.busy = false; std::mem::take(&mut m.again) };
    if again || !current { request(a); }
    unsafe { InvalidateRect(a.map, null(), 0) };
}

/// Pixels plus names, kept as one bitmap so that painting is a single copy.
fn picture(a: &App, d: &Done) -> Option<HBITMAPBox> {
    let (m, x, t, g) = (&d.map, &d.data.scan.index, a.theme.get(), a.gfx.get());
    if m.w <= 0 || m.h <= 0 || m.px.len() < m.w as usize * m.h as usize { return None; }
    unsafe {
        let screen = GetDC(a.map);
        let (dc, bmp) = (CreateCompatibleDC(screen), CreateCompatibleBitmap(screen, m.w, m.h));
        ReleaseDC(a.map, screen);
        if dc.is_null() || bmp.is_null() { DeleteDC(dc); return None; }
        let old = SelectObject(dc, bmp as _);
        let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: m.w, biHeight: -m.h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..Default::default() }, ..Default::default() };
        SetDIBitsToDevice(dc, 0, 0, m.w as u32, m.h as u32, 0, 0, 0, m.h as u32, m.px.as_ptr() as _, &bi, DIB_RGB_COLORS);
        SelectObject(dc, g.small as _);
        // a strip names its folder and those inside that fill nearly all of it: "Users › me › AppData"
        let (mut strips, mut owner): (Vec<(&Cell, Vec<u16>)>, HashMap<u32, usize>) = (vec![], HashMap::new());
        let line = g.px(15);
        for c in &m.cells {
            let (w, h) = (c.x1 - c.x0, c.y1 - c.y0);
            let n = &x.nodes[c.node as usize];
            if n.is_dir() {
                if c.label { owner.insert(c.node, strips.len()); strips.push((c, if c.depth == 0 { x.path(c.node) } else { x.name(c.node).to_vec() })); }
                else if c.depth > 0 && joins(x, c.node) && let Some(&i) = owner.get(&n.parent) {
                    owner.insert(c.node, i);
                    strips[i].1.extend(units("  ›  "));
                    strips[i].1.extend(x.name(c.node));
                }
            } else if w > g.px(52) && h > g.px(20) {
                let block = m.px[(c.y0 + h / 2) as usize * m.w as usize + (c.x0 + w / 2) as usize];
                let (ink, r) = (if luma(block) > 112 { 0x0c1018 } else { 0xf5f6f8 }, rect(c.x0 + g.px(6), c.y0 + g.px(3), c.x1 - g.px(5), c.y0 + g.px(3) + line));
                text(dc, r, x.name(c.node), ink, DT_LEFT);
                if h > g.px(40) { str(dc, rect(r.left, r.bottom, r.right, r.bottom + line), &human(n.alloc), mix(ink, block, 80), DT_LEFT); }
            }
        }
        for (c, name) in &strips { text(dc, rect(c.x0 + g.px(6), c.y0, c.x1 - g.px(3), c.y0 + g.px(STRIP) + 1), name, if c.depth < 3 { t.text } else { t.dim }, DT_LEFT); }
        SelectObject(dc, old);
        DeleteDC(dc);
        Some(HBITMAPBox(bmp))
    }
}

fn luma(c: u32) -> u32 { ((c >> 16 & 0xff) * 54 + (c >> 8 & 0xff) * 183 + (c & 0xff) * 19) / 256 }

/// The block of `node`, or of the nearest folder around it that is large enough to have one.
pub fn cell_of<'a>(x: &Index, cells: &'a [Cell], node: u32) -> Option<&'a Cell> {
    let mut n = node;
    loop {
        if let Some(c) = cells.iter().find(|c| c.node == n) { return Some(c); }
        if n == 0 { return None; }
        n = x.nodes[n as usize].parent;
    }
}

fn paint(a: &App, h: HWND, dc: HDC) {
    let mut r = rect(0, 0, 0, 0);
    unsafe { GetClientRect(h, &mut r) };
    let (m, t, g) = (a.map_state.borrow(), a.theme.get(), a.gfx.get());
    if m.picture.0.is_null() { return waiting(a, dc, r); }
    unsafe {
        let mem = CreateCompatibleDC(dc);
        let old = SelectObject(mem, m.picture.0 as _);
        if (m.w, m.h) == (r.right, r.bottom) { BitBlt(dc, 0, 0, m.w, m.h, mem, 0, 0, SRCCOPY); } else {
            SetStretchBltMode(dc, COLORONCOLOR);
            StretchBlt(dc, 0, 0, r.right, r.bottom, mem, 0, 0, m.w, m.h, SRCCOPY);
        }
        SelectObject(mem, old);
        DeleteDC(mem);
    }
    let Some(d) = &m.data else { return };
    let at = |v: i32, new: i32, old: i32| if new == old { v } else { (v as i64 * new as i64 / old.max(1) as i64) as i32 };
    let place = |c: &Cell| rect(at(c.x0, r.right, m.w), at(c.y0, r.bottom, m.h), at(c.x1, r.right, m.w), at(c.y1, r.bottom, m.h));
    let focus = unsafe { GetFocus() } == h;
    if a.sel.get() != NONE && let Some(c) = cell_of(&d.scan.index, &m.cells, a.sel.get()) {
        let o = place(c);
        // an outline around everything says nothing, unless it shows that the keys go here
        if c.depth > 0 {
            for (k, alpha) in [(1, 110), (2, 60), (3, 28)] { glow(dc, inset(o, -g.px(k)), g.px(1), t.accent, alpha); }
            frame(dc, o, g.px(2), if focus { t.accent } else { mix(t.accent, t.text, 128) });
            frame(dc, inset(o, g.px(2)), 1, t.map_back);
        } else if focus { frame(dc, o, g.px(2), t.accent); }
    }
    if a.hover.get() != NONE && let Some(c) = m.cells.iter().find(|c| c.node == a.hover.get() && c.depth > 0) {
        let o = place(c);
        let light = if t.dark { 0xffffff } else { 0x000000 };
        // a folder: only its strip lights up, the blocks in it keep their colours
        let body = if !d.scan.index.nodes[c.node as usize].is_dir() { o } else if c.label { rect(o.left, o.top, o.right, o.top + g.px(STRIP) + 1) } else { rect(0, 0, 0, 0) };
        tint(dc, body, light, 44);
        glow(dc, o, 1, light, 190);
    }
}

/// A frame that lets through what is under it.
fn glow(dc: HDC, r: RECT, thick: i32, c: u32, alpha: u8) {
    for e in [rect(r.left, r.top, r.right, r.top + thick), rect(r.left, r.bottom - thick, r.right, r.bottom), rect(r.left, r.top + thick, r.left + thick, r.bottom - thick), rect(r.right - thick, r.top + thick, r.right, r.bottom - thick)] { tint(dc, e, c, alpha); }
}

/// Before the first picture: calm blocks where the map will be and how far the scan is.
fn waiting(a: &App, dc: HDC, r: RECT) {
    let (t, g) = (a.theme.get(), a.gfx.get());
    fill(dc, r, t.map_back);
    let job = a.job.borrow();
    let Some(p) = job.as_ref() else { return };
    let areas = [22.0, 15.0, 12.0, 10.0, 9.0, 7.0, 6.0, 5.0, 4.0, 3.5, 2.5, 2.0, 1.2, 0.8].map(|v: f64| v / 100.0 * r.right as f64 * r.bottom as f64);
    let mut rects = vec![];
    squarify(&areas, [0.0, 0.0, r.right as f64, r.bottom as f64], &mut rects);
    for (i, b) in rects.iter().enumerate() { round(dc, rect(b[0] as i32 + 1, b[1] as i32 + 1, b[2] as i32 - 1, b[3] as i32 - 1), g.px(4), t.map_back, (0, 0), mix(t.map_back, t.track, 90 + (i as u32 * 53) % 90)); }
    let mid = r.bottom / 2;
    let b = rect(r.right / 2 - g.px(130), mid - g.px(34), r.right / 2 + g.px(130), mid + g.px(34));
    round(dc, b, g.px(10), mix(t.map_back, t.track, 130), (1, t.line), t.bg);
    str_in(dc, g.large, rect(b.left, mid - g.px(25), b.right, mid + g.px(1)), &commas(p.done.load(Relaxed)), t.text, DT_CENTER);
    str_in(dc, g.small, rect(b.left, mid + g.px(3), b.right, mid + g.px(22)), "files and folders read so far", t.dim, DT_CENTER);
}

/// Repaints the block of `node` and a little around it.
fn touch(a: &App, node: u32) {
    let m = a.map_state.borrow();
    let mut r = rect(0, 0, 0, 0);
    unsafe { GetClientRect(a.map, &mut r) };
    if (m.w, m.h) != (r.right, r.bottom) { unsafe { InvalidateRect(a.map, null(), 0) }; return; }
    if let Some(c) = m.cells.iter().find(|c| c.node == node) { unsafe { InvalidateRect(a.map, &rect(c.x0, c.y0, c.x1, c.y1), 0) }; }
}

/// The mouse went to another block, or away (NONE).
fn hover(a: &App, n: u32) {
    let old = a.hover.replace(n);
    if old == n { return; }
    for i in [old, n] { if i != NONE { touch(a, i); } }
    a.status_changed();
}

fn hit(a: &App, lp: LPARAM) -> Option<u32> {
    let m = a.map_state.borrow();
    m.data.as_ref()?;
    let (x, y) = (lp as i16 as i32, (lp >> 16) as i16 as i32);
    m.cells.iter().rev().find(|c| x >= c.x0 && x < c.x1 && y >= c.y0 && y < c.y1).map(|c| c.node)
}

/// Makes folder `node` fill the map (a file: the folder it is in).
pub fn zoom_in(a: &App, node: u32) {
    let Some(d) = a.data() else { return };
    let n = &d.scan.index.nodes[node as usize];
    let node = if n.is_dir() { node } else { n.parent };
    if node == root(a) || d.scan.index.nodes[node as usize].child_count == 0 { return; }
    a.map_state.borrow_mut().zoom.push(node);
    request(a);
}

pub fn zoom_out(a: &App) {
    let popped = a.map_state.borrow_mut().zoom.pop();
    if popped.is_some() { request(a); }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return unsafe { DefWindowProcW(h, msg, wp, lp) } };
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                buffered(dc, ps.rcPaint, |dc| paint(a, h, dc));
                EndPaint(h, &ps);
            }
            WM_ERASEBKGND => return 1,
            WM_SIZE => { request(a); InvalidateRect(h, null(), 0); }
            WM_SETFOCUS | WM_KILLFOCUS => { InvalidateRect(h, null(), 0); }
            WM_GETDLGCODE => return (DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => { SetFocus(h); if let Some(n) = hit(a, lp) { tree::reveal(a, n); } }
            WM_LBUTTONDBLCLK => if let Some(n) = hit(a, lp) { zoom_in(a, n); },
            WM_MOUSEMOVE => {
                hover(a, hit(a, lp).unwrap_or(NONE));
                TrackMouseEvent(&mut TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 });
            }
            WM_MOUSELEAVE => hover(a, NONE),
            WM_CONTEXTMENU => menu::show(a, h, lp),
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::sample;

    #[test]
    fn small_nodes_are_outlined_by_the_folder_around_them() {
        let x = sample(&[(10, 5, "a", true, 0, 0, false), (11, 10, "b", false, 5, 5, false)]);
        let cell = |node, x1| Cell { node, x0: 0, y0: 0, x1, y1: 9, depth: 0, label: false };
        assert_eq!(cell_of(&x, &[cell(0, 90), cell(1, 40)], 2).map(|c| c.x1), Some(40));
        assert_eq!(cell_of(&x, &[cell(0, 90)], 2).map(|c| c.x1), Some(90));
        assert_eq!(cell_of(&x, &[], 2), None);
    }
}
