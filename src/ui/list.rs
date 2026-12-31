//! What the three virtual lists share: creation, selection, row painting and the header.
use super::theme::*;
use super::{App, app, trace};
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
pub struct Look { pub dc: HDC, pub t: Theme, pub g: Gfx, pub selected: bool }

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
    let (t, g) = (a.theme.get(), a.gfx.get());
    unsafe {
        send(h, WM_SETFONT, g.font as usize, 1);
        // report rows are as high as the small image list
        let old = send(h, LVM_SETIMAGELIST, LVSIL_SMALL as usize, ImageList_Create(1, g.px(22), ILC_COLOR, 1, 0) as isize);
        if old != 0 { ImageList_Destroy(old as _); }
        for (i, c) in columns.iter().enumerate().skip(1) { send(h, LVM_SETCOLUMNWIDTH, i, g.px(c.1) as isize); }
        SetWindowTheme(h, if t.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, std::ptr::null());
        let head = send(h, LVM_GETHEADER, 0, 0) as HWND;
        SetWindowTheme(head, if t.dark { w!("DarkMode_ItemsView") } else { w!("ItemsView") }, std::ptr::null());
        for m in [LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR] { send(h, m, 0, rgb(t.list) as isize); }
        send(h, LVM_SETTEXTCOLOR, 0, rgb(t.text) as isize);
    }
    fit(a, h, columns);
}

/// Gives the first column the width the others leave.
pub fn fit(a: &App, h: HWND, columns: &[Column]) {
    let mut r = rect(0, 0, 0, 0);
    unsafe { GetWindowRect(h, &mut r) };
    let rest: i32 = (1..columns.len()).map(|i| send(h, LVM_GETCOLUMNWIDTH, i, 0) as i32).sum();
    let bar = unsafe { GetSystemMetrics(SM_CXVSCROLL) } + 2;
    let w = (r.right - r.left - rest - bar).max(a.gfx.get().px(columns[0].1));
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
    if send(h, LVM_GETITEMRECT, 0, &mut r as *mut _ as isize) != 0 { r.bottom - r.top } else { a.gfx.get().px(22) }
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
    let back = if selected { if focus { t.sel } else { t.sel_idle } } else if cd.uItemState & CDIS_HOT != 0 { t.hot } else { t.list };
    fill(cd.hdc, rect(0, r.top, client.right, r.bottom), back);
    let look = Look { dc: cd.hdc, t, g: a.gfx.get(), selected };
    let mut x = r.left;
    for (c, &w) in a.widths.get().iter().enumerate().take(columns) {
        if x < client.right && x + w > 0 { cell(&look, i, c, rect(x, r.top, x + w, r.bottom)); }
        x += w;
    }
    if focus && state & LVIS_FOCUSED != 0 { frame(cd.hdc, rect(0, r.top, client.right, r.bottom), 1, t.accent); }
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

/// A plain text cell with the usual side space.
pub fn cell_text(l: &Look, r: RECT, s: &[u16], right: bool, dim: bool) {
    let pad = l.g.px(8);
    quick(l.dc, &l.g, rect(r.left + pad, r.top, r.right - pad, r.bottom), s, if dim && !l.selected { l.t.dim } else { l.t.text }, if right { DT_RIGHT } else { DT_LEFT });
}

/// A share as a filled bar with its number.
pub fn cell_bar(l: &Look, r: RECT, share: f64) {
    let b = rect(r.left + l.g.px(6), r.top + l.g.px(4), r.right - l.g.px(6), r.bottom - l.g.px(4));
    if b.right <= b.left { return; }
    fill(l.dc, b, l.t.track);
    fill(l.dc, rect(b.left, b.top, b.left + ((b.right - b.left) as f64 * share.clamp(0.0, 1.0)).round() as i32, b.bottom), l.t.bar);
    quick(l.dc, &l.g, rect(b.left, r.top, b.right - l.g.px(5), r.bottom), &units(&percent(share)), l.t.text, DT_RIGHT);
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
            fill(cd.hdc, r, t.head);
            fill(cd.hdc, rect(0, r.bottom - 1, r.right, r.bottom), t.line);
            (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT
        }
        CDDS_ITEMPREPAINT => {
            let (i, r) = (cd.dwItemSpec, cd.rc);
            let Some(c) = columns.get(i) else { return CDRF_DODEFAULT as LRESULT };
            fill(cd.hdc, r, if cd.uItemState & (CDIS_HOT | CDIS_SELECTED) != 0 { t.sel_idle } else { t.head });
            fill(cd.hdc, rect(r.right - 1, r.top + g.px(5), r.right, r.bottom - g.px(5)), t.line);
            fill(cd.hdc, rect(r.left, r.bottom - 1, r.right, r.bottom), t.line);
            let pad = g.px(8);
            unsafe { SelectObject(cd.hdc, g.font as _) };
            // the arrow sits above the title, as in Explorer
            if i == sort { str_in(cd.hdc, g.small_icons, rect(r.left, r.top, r.right, r.top + g.px(9)), if down { "\u{e70d}" } else { "\u{e70e}" }, t.accent, DT_CENTER); }
            str(cd.hdc, rect(r.left + pad, r.top + g.px(2), r.right - pad, r.bottom), c.0, if i == sort { t.text } else { t.dim }, if c.2 { DT_RIGHT } else { DT_LEFT });
            CDRF_SKIPDEFAULT as LRESULT
        }
        CDDS_POSTPAINT => {
            // right of the last column
            let (mut r, mut last) = (rect(0, 0, 0, 0), rect(0, 0, 0, 0));
            unsafe { GetClientRect(cd.hdr.hwndFrom, &mut r) };
            send(cd.hdr.hwndFrom, HDM_GETITEMRECT, columns.len() - 1, &mut last as *mut _ as isize);
            r.left = last.right;
            if r.right > r.left { fill(cd.hdc, r, t.head); fill(cd.hdc, rect(r.left, r.bottom - 1, r.right, r.bottom), t.line); }
            CDRF_DODEFAULT as LRESULT
        }
        _ => CDRF_DODEFAULT as LRESULT,
    }
}
