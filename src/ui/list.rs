//! What the three virtual lists share: creation, selection, row painting and the header.
use super::theme::*;
use super::{App, app, trace};
use crate::treemap::mix;
use crate::util::wide;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

/// title, width at 96 DPI (the first column takes what is left), numbers at the right edge
pub type Column = (&'static str, i32, bool);

/// How a row is painted right now.
#[derive(Clone, Copy)]
pub struct Look { pub dc: HDC, pub t: Theme, pub g: Gfx, pub selected: bool, /** colour of the row */ pub back: u32 }

const ROW: i32 = 24;

pub fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize { unsafe { SendMessageW(h, msg, w, l) } }

pub fn create(parent: HWND, id: usize, title: windows_sys::core::PCWSTR, columns: &[Column]) -> HWND {
    unsafe {
        let style = WS_CHILD | WS_CLIPSIBLINGS | WS_TABSTOP | LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_SHOWSELALWAYS;
        let h = CreateWindowExW(0, WC_LISTVIEWW, title, style, 0, 0, 0, 0, parent, id as _, null_mut(), std::ptr::null());
        if h.is_null() { return h; }
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        send(h, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
        for (i, c) in columns.iter().enumerate() {
            let mut name = wide(c.0);
            let col = LVCOLUMNW { mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM, fmt: if c.2 { LVCFMT_RIGHT } else { LVCFMT_LEFT }, cx: 80, pszText: name.as_mut_ptr(), iSubItem: i as i32, ..Default::default() };
            send(h, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        // the header sends its paint requests to the list, not to us
        let old = SetWindowLongPtrW(h, GWLP_WNDPROC, list_proc as *const () as isize);
        LIST_PROC.store(old, Relaxed);
        h
    }
}

static LIST_PROC: AtomicIsize = AtomicIsize::new(0); // the same for all lists: they share one class

unsafe extern "system" fn list_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NOTIFY && let Some(a) = app() {
            let hdr = &*(lp as *const NMHDR);
            if hdr.code == NM_CUSTOMDRAW && hdr.hwndFrom == send(h, LVM_GETHEADER, 0, 0) as HWND { return header(a, h, &*(lp as *const NMCUSTOMDRAW)); }
        }
        let old: WNDPROC = std::mem::transmute(LIST_PROC.load(Relaxed));
        if msg != WM_PAINT { return CallWindowProcW(old, h, msg, wp, lp); }
        let t = std::time::Instant::now();
        let r = CallWindowProcW(old, h, msg, wp, lp);
        trace("list painted", t);
        r
    }
}

/// Fonts, row height and column widths for the current DPI and colours for the current theme.
pub fn style(a: &App, h: HWND, columns: &[Column]) {
    let (t, g, mut r) = (a.theme.get(), a.gfx.get(), rect(0, 0, 0, 0));
    unsafe {
        GetWindowRect(h, &mut r);
        send(h, WM_SETFONT, g.font as usize, 0);
        // report rows are as high as the small image list
        let old = send(h, LVM_SETIMAGELIST, LVSIL_SMALL as usize, ImageList_Create(1, g.px(ROW), ILC_COLOR, 1, 0) as isize);
        if old != 0 { ImageList_Destroy(old as _); }
        for (i, c) in columns.iter().enumerate().skip(1) { send(h, LVM_SETCOLUMNWIDTH, i, g.px(c.1) as isize); }
        SetWindowTheme(h, if t.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, std::ptr::null()); // the scroll bars; `header` paints every part of the header itself
        for m in [LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR] { send(h, m, 0, rgb(t.list) as isize); }
        send(h, LVM_SETTEXTCOLOR, 0, rgb(t.text) as isize);
    }
    fit(a, h, columns, r);
}

/// Gives the first column the width the others leave. In a narrow window the last columns are hidden rather than cut; they come back with the room.
pub fn fit(a: &App, h: HWND, columns: &[Column], r: RECT) {
    if r.right <= r.left { return; } // not placed yet
    let (g, bar) = (a.gfx.get(), unsafe { GetSystemMetrics(SM_CXVSCROLL) } + 2);
    let (mut room, least, mut full) = (r.right - r.left - bar, g.px(columns[0].1), false);
    for (i, c) in columns.iter().enumerate().skip(1) {
        let now = send(h, LVM_GETCOLUMNWIDTH, i, 0) as i32;
        let want = if now > 0 { now } else { g.px(c.1) }; // a width the user chose stays
        full |= room - want < least;
        let want = if full { 0 } else { want };
        if want != now { send(h, LVM_SETCOLUMNWIDTH, i, want as isize); }
        room -= want;
    }
    let w = room.max(least);
    if send(h, LVM_GETCOLUMNWIDTH, 0, 0) as i32 != w { send(h, LVM_SETCOLUMNWIDTH, 0, w as isize); }
}

pub fn set_count(h: HWND, n: usize) {
    send(h, LVM_SETITEMCOUNT, n, (LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize);
    unsafe { InvalidateRect(h, std::ptr::null(), 0) };
}

pub fn selected(h: HWND) -> Option<usize> { usize::try_from(send(h, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize)).ok() }

pub fn select(h: HWND, i: usize, show: bool) {
    let on = LVIS_SELECTED | LVIS_FOCUSED;
    let it = LVITEMW { state: on, stateMask: on, ..Default::default() };
    send(h, LVM_SETITEMSTATE, i, &it as *const _ as isize);
    if show { send(h, LVM_ENSUREVISIBLE, i, 0); }
}

pub fn top(h: HWND) -> usize { send(h, LVM_GETTOPINDEX, 0, 0).max(0) as usize }

/// Scrolls so that row `i` is the first one.
pub fn scroll_to(a: &App, h: HWND, i: usize) {
    let rows = i as i32 - top(h) as i32;
    if rows != 0 { send(h, LVM_SCROLL, 0, (rows * row_height(a, h)) as isize); }
}

fn row_height(a: &App, h: HWND) -> i32 {
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
    if send(h, LVM_GETITEMRECT, 0, &mut r as *mut _ as isize) != 0 { r.bottom - r.top } else { a.gfx.get().px(ROW) }
}

/// Answers NM_CUSTOMDRAW of a list: paints whole rows; `cell` paints one cell on the finished background.
pub fn draw(a: &App, nm: &NMLVCUSTOMDRAW, columns: usize, cell: impl Fn(&Look, usize, usize, RECT)) -> LRESULT {
    let cd = &nm.nmcd;
    match cd.dwDrawStage {
        CDDS_PREPAINT => {
            let mut w = [0; 12];
            for (c, w) in w.iter_mut().enumerate().take(columns) { *w = send(cd.hdr.hwndFrom, LVM_GETCOLUMNWIDTH, c, 0) as i32; }
            a.widths.set(w);
            return (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT;
        }
        CDDS_POSTPAINT => return below(a, cd),
        CDDS_ITEMPREPAINT => {}
        _ => return CDRF_DODEFAULT as LRESULT,
    }
    let (h, i, t) = (cd.hdr.hwndFrom, cd.dwItemSpec, a.theme.get());
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
    let mut client = rect(0, 0, 0, 0);
    send(h, LVM_GETITEMRECT, i, &mut r as *mut _ as isize);
    unsafe { GetClientRect(h, &mut client) };
    let state = send(h, LVM_GETITEMSTATE, i, (LVIS_SELECTED | LVIS_FOCUSED) as isize) as u32; // uItemState lies for selected rows
    let focus = unsafe { GetFocus() } == h;
    let selected = state & LVIS_SELECTED != 0;
    let (g, ring) = (a.gfx.get(), focus && state & LVIS_FOCUSED != 0);
    let back = if selected { if focus { t.sel } else { t.sel_idle } } else if cd.uItemState & CDIS_HOT != 0 { t.hot } else { t.list };
    fill(cd.hdc, rect(0, r.top, client.right, r.bottom), t.list);
    if back != t.list || ring {
        let b = rect(g.px(4), r.top + 1, client.right - g.px(4), r.bottom - 1);
        round(cd.hdc, b, g.px(5), t.list, (ring as i32, t.accent), back);
        let mid = (r.top + r.bottom) / 2;
        if selected { round(cd.hdc, rect(b.left, mid - g.px(7), b.left + g.px(3), mid + g.px(7)), g.px(2), back, (0, 0), t.accent); }
    }
    let look = Look { dc: cd.hdc, t, g, selected, back };
    let mut x = r.left;
    for (c, &w) in a.widths.get().iter().enumerate().take(columns) {
        if w > 0 && x < client.right && x + w > 0 { cell(&look, i, c, rect(x, r.top, x + w, r.bottom)); }
        x += w;
    }
    CDRF_SKIPDEFAULT as LRESULT
}

/// Clears the space under the last row: the theme draws column lines there.
fn below(a: &App, cd: &NMCUSTOMDRAW) -> LRESULT {
    let h = cd.hdr.hwndFrom;
    let (n, mut r, mut client) = (send(h, LVM_GETITEMCOUNT, 0, 0), RECT { left: LVIR_BOUNDS as i32, ..Default::default() }, rect(0, 0, 0, 0));
    if n == 0 || send(h, LVM_GETITEMRECT, n as usize - 1, &mut r as *mut _ as isize) == 0 { unsafe { GetClientRect(send(h, LVM_GETHEADER, 0, 0) as HWND, &mut r) }; }
    unsafe { GetClientRect(h, &mut client) };
    if r.bottom < client.bottom { fill(cd.hdc, rect(0, r.bottom, client.right, client.bottom), a.theme.get().list); }
    CDRF_DODEFAULT as LRESULT
}

/// What a list has instead of rows before the first scan has ended: grey shapes where they will be. Nothing when no scan runs.
pub fn waiting(a: &App, cd: &NMCUSTOMDRAW) -> LRESULT {
    if cd.dwDrawStage == CDDS_PREPAINT { return CDRF_NOTIFYPOSTPAINT as LRESULT; }
    if cd.dwDrawStage != CDDS_POSTPAINT { return CDRF_DODEFAULT as LRESULT; }
    let (t, g, h) = (a.theme.get(), a.gfx.get(), cd.hdr.hwndFrom);
    let (mut head, mut client) = (rect(0, 0, 0, 0), rect(0, 0, 0, 0));
    unsafe { GetClientRect(send(h, LVM_GETHEADER, 0, 0) as HWND, &mut head); GetClientRect(h, &mut client); }
    fill(cd.hdc, rect(0, head.bottom, client.right, client.bottom), t.list);
    if a.job.borrow().is_none() { return CDRF_DODEFAULT as LRESULT; }
    let (rows, shift) = ((client.bottom - head.bottom) / g.px(ROW), if h == a.tree { g.px(26) } else { 0 });
    for i in 0..rows {
        let c = mix(t.list, t.track, (256 - 256 * i / rows.max(1)) as u32); // fades out downwards
        let y = head.bottom + g.px(ROW) * i + g.px(ROW) / 2;
        let bar = |x: i32, w: i32, high: i32| round(cd.hdc, rect(x, y - g.px(high) / 2, x + w, y + g.px(high) / 2), g.px(4), t.list, (0, 0), c);
        let left = g.px(12) + if i > 0 { shift } else { shift / 2 };
        bar(left, g.px(14), 14);
        bar(left + g.px(22), g.px([110, 74, 96, 128, 62, 88, 116, 70][i as usize % 8]), 8);
        for k in 1..=2 { bar(client.right - g.px(16 + 84 * k), g.px([52, 44, 58, 48, 40][(i + k) as usize % 5]), 8); }
    }
    CDRF_DODEFAULT as LRESULT
}

/// How much a cell matters: the figure that counts is bold, the rest steps back.
#[derive(Clone, Copy, PartialEq)]
pub enum Weight { Lead, Plain, Dim }

/// A text cell with the usual side space.
pub fn cell_text(l: &Look, r: RECT, s: &[u16], right: bool, weight: Weight) {
    let pad = l.g.px(8);
    quick(l.dc, &l.g, weight == Weight::Lead, rect(r.left + pad, r.top, r.right - pad, r.bottom), s, if weight == Weight::Dim && !l.selected { l.t.dim } else { l.t.text }, if right { DT_RIGHT } else { DT_LEFT });
}

/// A share as a slim bar, warmer the longer it is, and its number.
pub fn cell_bar(l: &Look, r: RECT, share: f64) {
    let (g, mid) = (&l.g, (r.top + r.bottom) / 2);
    let b = rect(r.left + g.px(10), mid - g.px(3), r.right - g.px(58), mid + g.px(3));
    let w = b.right - b.left;
    if w > g.px(12) {
        round(l.dc, b, g.px(3), l.back, (0, 0), if l.selected { mix(l.back, l.t.text, 36) } else { l.t.track });
        let full = (w as f64 * share.clamp(0.0, 1.0)).round() as i32;
        shape(l.dc, rect(b.left, b.top, b.left + full, b.bottom), g.px(3), l.t.track, (0, 0), |x, _| heat(x as f32 / w as f32));
    }
    quick(l.dc, g, false, rect(r.left, r.top, r.right - g.px(8), r.bottom), &units(&percent(share)), if share < 0.001 && !l.selected { l.t.dim } else { l.t.text }, DT_RIGHT);
}

pub fn percent(share: f64) -> String { format!("{:.1} %", share * 100.0) }

pub fn share(part: u64, whole: u64) -> f64 { if whole == 0 { 0.0 } else { part as f64 / whole as f64 } }

/// Fills the text buffer of LVN_GETDISPINFOW: screen readers and column auto-size ask for it even though rows are custom drawn.
pub fn give_text(it: &mut LVITEMW, s: &[u16]) {
    if it.mask & LVIF_TEXT == 0 || it.pszText.is_null() || it.cchTextMax < 1 { return; }
    let n = s.len().min(it.cchTextMax as usize - 1);
    unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), it.pszText, n); *it.pszText.add(n) = 0; }
}

fn header(a: &App, list: HWND, cd: &NMCUSTOMDRAW) -> LRESULT {
    let (t, g, (columns, sort, down)) = (a.theme.get(), a.gfx.get(), a.columns_of(list));
    match cd.dwDrawStage {
        CDDS_PREPAINT => {
            let mut r = rect(0, 0, 0, 0);
            unsafe { GetClientRect(cd.hdr.hwndFrom, &mut r) };
            fill(cd.hdc, r, t.list);
            fill(cd.hdc, rect(0, r.bottom - 1, r.right, r.bottom), t.line);
            (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT
        }
        CDDS_ITEMPREPAINT => {
            let (i, r) = (cd.dwItemSpec, cd.rc);
            let Some(c) = columns.get(i) else { return CDRF_DODEFAULT as LRESULT };
            let hot = cd.uItemState & (CDIS_HOT | CDIS_SELECTED) != 0;
            fill(cd.hdc, r, if hot { t.hot } else { t.list });
            if hot { fill(cd.hdc, rect(r.right - 1, r.top + g.px(6), r.right, r.bottom - g.px(6)), t.faint); } // where the width can be dragged
            fill(cd.hdc, rect(r.left, r.bottom - 1, r.right, r.bottom), t.line);
            let (pad, font) = (g.px(if i == 0 { 14 } else { 8 }), if i == sort { g.bold } else { g.font });
            let name = rect(r.left + pad, r.top, r.right - g.px(8), r.bottom);
            str_in(cd.hdc, font, name, c.0, if i == sort { t.text } else { t.dim }, if c.2 { DT_RIGHT } else { DT_LEFT });
            if i == sort {
                // beside the title, on the side where the column has room
                let w = width(cd.hdc, font, &units(c.0));
                let x = if c.2 { name.right - w - g.px(13) } else { name.left + w + g.px(5) };
                if x >= r.left { icon(cd.hdc, &g, g.small_icons, rect(x, r.top + 1, (x + g.px(12)).min(r.right), r.bottom + 1), if down { 0xe70d } else { 0xe70e }, t.accent); }
            }
            CDRF_SKIPDEFAULT as LRESULT
        }
        CDDS_POSTPAINT => {
            // right of the last column
            let (mut r, mut last) = (rect(0, 0, 0, 0), rect(0, 0, 0, 0));
            unsafe { GetClientRect(cd.hdr.hwndFrom, &mut r) };
            send(cd.hdr.hwndFrom, HDM_GETITEMRECT, columns.len() - 1, &mut last as *mut _ as isize);
            r.left = last.right;
            if r.right > r.left { fill(cd.hdc, r, t.list); fill(cd.hdc, rect(r.left, r.bottom - 1, r.right, r.bottom), t.line); }
            CDRF_DODEFAULT as LRESULT
        }
        _ => CDRF_DODEFAULT as LRESULT,
    }
}
