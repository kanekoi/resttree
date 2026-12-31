//! What the main window paints itself: the header with the drive and its usage, the tabs, the filter line and the status bar; and the list of drives.
use super::theme::*;
use super::{App, WM_DRIVES, files, letters, list, post, sys, work};
use crate::index::{NONE, Volume};
use crate::scan::How;
use crate::stats::NEUTRAL;
use crate::treemap::mix;
use crate::util::{commas, human, wide};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

pub struct Drive { root: String, label: String, volume: Volume }

pub fn volume(path: &str) -> Volume {
    let mut v = Volume::default();
    let mut mine = 0;
    unsafe { GetDiskFreeSpaceExW(wide(path).as_ptr(), &mut mine, &mut v.capacity, &mut v.free) };
    v
}

/// Reads the drives on a worker thread: labels of sleeping or empty drives can take seconds.
pub fn load_drives(a: &App) {
    let main = a.main as usize;
    work(move || {
        let bits = unsafe { GetLogicalDrives() };
        let mut out = vec![];
        for i in 0..26 {
            let root = format!("{}:\\", (b'A' + i) as char);
            let r = wide(&root);
            if bits >> i & 1 == 0 || !matches!(unsafe { GetDriveTypeW(r.as_ptr()) }, 2 | 3) { continue; } // removable, fixed
            let mut label = [0u16; 64];
            let ok = unsafe { GetVolumeInformationW(r.as_ptr(), label.as_mut_ptr(), 64, null_mut(), null_mut(), null_mut(), null_mut(), 0) } != 0;
            if !ok { continue; } // no card in the reader
            let n = label.iter().position(|&c| c == 0).unwrap_or(0);
            let label = if n == 0 { "Local Disk".into() } else { String::from_utf16_lossy(&label[..n]) };
            out.push(Drive { volume: volume(&root), root, label });
        }
        post(main, WM_DRIVES, 0, out);
    });
}

/// The drives or the target changed: the drive button and the usage bar show it. The button's text is its name for screen readers.
pub fn fill_drives(a: &App, drives: Option<Vec<Drive>>) {
    if let Some(d) = drives { a.drives.replace(d); }
    let (_, name, more) = face(a);
    unsafe { SetWindowTextW(a.combo, wide(&format!("Drive or folder: {name}, {more}")).as_ptr()); InvalidateRect(a.combo, null(), 0); }
    a.redraw_top();
}

fn is_drive(target: &str) -> bool { target.len() == 3 && target.ends_with(":\\") }

/// What the drive button shows: its glyph, the name and the line below.
fn face(a: &App) -> (u16, String, String) {
    let (target, drives) = (a.target.borrow(), a.drives.borrow());
    if is_drive(&target) {
        let d = drives.iter().find(|d| d.root.eq_ignore_ascii_case(&target));
        return (0xeda2, target[..2].to_string(), d.map_or("Local Disk".into(), |d| format!("{}  ·  {} free", d.label, human(d.volume.free))));
    }
    let (folder, name) = target.rsplit_once('\\').unwrap_or(("", &target));
    (0xe8b7, name.to_string(), folder.to_string())
}

/// The menu under the drive button: the drives, the scanned folder when it is not a drive, "Choose folder...". What is picked is scanned.
pub fn pick(a: &App) {
    let target = a.target.borrow().clone();
    // a copy: the drives may be read again while the menu is open
    let mut items: Vec<(String, String)> = a.drives.borrow().iter().map(|d| (d.root.clone(), format!("{}  {}\t{} free of {}", &d.root[..2], d.label, human(d.volume.free), human(d.volume.capacity)))).collect();
    if !items.iter().any(|i| i.0.eq_ignore_ascii_case(&target)) { items.push((target.clone(), target.clone())); }
    unsafe {
        let m = CreatePopupMenu();
        if m.is_null() { return; }
        for (i, (root, line)) in items.iter().enumerate() { AppendMenuW(m, if root.eq_ignore_ascii_case(&target) { MF_STRING | MF_CHECKED } else { MF_STRING }, i + 1, wide(&line.replace('&', "&&")).as_ptr()); }
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, items.len() + 1, w!("Choose &folder..."));
        let mut r = rect(0, 0, 0, 0);
        GetWindowRect(a.combo, &mut r);
        let id = TrackPopupMenu(m, TPM_RETURNCMD, r.left, r.bottom + a.gfx.get().px(4), 0, a.main, null()) as usize;
        DestroyMenu(m);
        if id == items.len() + 1 { if let Some(p) = sys::pick_folder(a.main) { a.start_scan(&p, false); } } else if id > 0 { a.start_scan(&items[id - 1].0, false); }
    }
}

pub fn paint(a: &App, dc: HDC) {
    let (t, g, r) = (a.theme.get(), a.gfx.get(), a.rects());
    unsafe { SelectObject(dc, g.font as _) };
    fill(dc, rect(0, 0, r.client.right, r.client.bottom), t.bg);
    usage(a, dc, r.usage);
    round(dc, r.groove, g.px(7), t.bg, (0, 0), t.track);
    summary(a, dc, rect(r.groove.right + g.px(20), r.groove.top, r.client.right - g.px(16), r.groove.bottom));
    fill(dc, rect(0, r.tabs.bottom - 1, r.client.right, r.tabs.bottom), t.line);
    progress(a, dc, rect(0, r.tabs.bottom - g.px(2), r.client.right, r.tabs.bottom));
    if a.tab.get() == 1 {
        for (e, edit, glyph) in [(r.include, a.include, 0xe721), (r.exclude, a.exclude, 0xe71c)] {
            let focus = unsafe { GetFocus() } == edit;
            round(dc, e, g.px(6), t.bg, if focus { (g.px(2), t.accent) } else { (1, t.line) }, t.field);
            icon(dc, &g, g.icons, rect(e.left + g.px(10), e.top, e.left + g.px(30), e.bottom), glyph, if focus { t.accent } else { t.faint });
            if unsafe { GetWindowTextLengthW(edit) } > 0 { icon(dc, &g, g.small_icons, rect(e.right - g.px(21), e.top, e.right - g.px(4), e.bottom), 0xe711, t.dim); }
        }
        let (s, bad) = files::summary(a);
        str(dc, r.found, &s, if bad { t.error } else { t.dim }, DT_LEFT);
    }
    status(a, dc, r.status);
}

/// The filter box whose "x" is at a point of the main window.
pub fn clear_at(a: &App, x: i32, y: i32) -> Option<HWND> {
    let (r, w) = (a.rects(), a.gfx.get().px(28));
    [(r.include, a.include), (r.exclude, a.exclude)].iter().find(|(e, _)| a.tab.get() == 1 && x >= e.right - w && x < e.right && y >= e.top && y < e.bottom).map(|e| e.1)
}

/// Used and free space over one wide bar, in which the file types have the colours of the map.
fn usage(a: &App, dc: HDC, r: RECT) {
    let (t, g, d) = (a.theme.get(), a.gfx.get(), a.data().filter(|d| d.target == *a.target.borrow()));
    if r.right - r.left < g.px(120) { return; }
    let line = rect(r.left, r.top, r.right, r.top + g.px(26));
    let known = d.as_ref().map(|d| d.scan.index.volume).filter(|v| v.capacity > 0);
    let v = known.or_else(|| a.drives.borrow().iter().find(|v| v.root.eq_ignore_ascii_case(&a.target.borrow())).map(|v| v.volume)).unwrap_or_default();
    let (whole, used, left, right) = if v.capacity > 0 {
        let used = v.capacity.saturating_sub(v.free);
        let s = list::share(used, v.capacity);
        let free = if s > 0.9 { t.error } else { t.text };
        (v.capacity, used, vec![(g.large, t.text, human(used)), (g.font, t.dim, format!("  used of {}  ({})", human(v.capacity), list::percent(s)))], vec![(g.bold, free, human(v.free)), (g.font, t.dim, format!("  free  ({})", list::percent(1.0 - s)))])
    } else if let Some(d) = &d {
        // a folder has no free space of its own: all of the bar is what is in it
        let n = &d.scan.index.nodes[0];
        (n.alloc, n.alloc, vec![(g.large, t.text, human(n.alloc)), (g.font, t.dim, "  on disk".into())], vec![(g.bold, t.text, human(n.size)), (g.font, t.dim, "  in files".into())])
    } else { (0, 0, vec![], vec![]) };
    let show = |r: RECT, at_right: bool, p: &[(HFONT, u32, String)]| pieces(dc, r, at_right, &p.iter().map(|p| (p.0, p.1, p.2.as_str())).collect::<Vec<_>>());
    if !left.is_empty() {
        let w = show(line, true, &right);
        let room = rect(line.left, line.top, line.right - w - g.px(16), line.bottom);
        if show(room, false, &left) == 0 { show(room, false, &left[..1]); }
    }
    let bar = rect(r.left, r.bottom - g.px(12), r.right, r.bottom);
    let (w, h) = (bar.right - bar.left, bar.bottom - bar.top);
    let at = |v: u64| (w as f64 * list::share(v, whole).min(1.0)) as i32;
    // where each colour ends
    let (mut ends, mut sum): (Vec<(i32, u32)>, u64) = (vec![], 0);
    if let Some(d) = &d {
        for e in d.ext.list.iter().filter(|e| e.color != NEUTRAL) {
            sum += e.alloc;
            if at(sum) - ends.last().map_or(0, |e| e.0) > g.px(4) { ends.push((at(sum), e.color)); }
        }
    }
    ends.push((at(used), if ends.is_empty() { t.accent } else { t.block(NEUTRAL) }));
    shape(dc, bar, g.px(6), t.bg, (0, 0), |x, y| {
        let Some(i) = ends.iter().position(|e| x < e.0) else { return t.track };
        if x + 1 == ends[i].0 && (ends[i].0 < w) { t.bg } else { mix(ends[i].1, 0xffffff, ((h - y) * 40 / h) as u32) }
    });
}

/// What the scan found, or how far it is.
fn summary(a: &App, dc: HDC, r: RECT) {
    let (t, g) = (a.theme.get(), a.gfx.get());
    let (n, w) = (|s: String| (g.bold, t.text, s), |s: &str| (g.font, t.dim, s.to_string()));
    let mut parts = vec![];
    if let Some(p) = a.job.borrow().as_ref() {
        let (done, of) = (p.done.load(Relaxed), p.total.load(Relaxed));
        parts = vec![w("Reading  "), n(commas(if of > 0 { done.min(of) } else { done }))];
        if of > 0 { parts.extend([w(" of "), n(commas(of))]); }
        parts.push(w(" entries"));
    } else if let Some(d) = a.data() {
        let (s, x) = (&d.scan, &d.scan.index.nodes[0]);
        let time = if s.seconds < 0.1 { format!("{:.0} ms", s.seconds * 1000.0) } else { format!("{:.2} s", s.seconds) };
        let how = match s.how { How::Mft => "file table", How::Journal => "changes since last time", How::Walk if is_drive(&d.target) => "folder by folder; much faster as administrator", How::Walk => "folder by folder" };
        parts = vec![n(commas(x.files as u64)), w(" files  ·  "), n(commas(x.folders as u64)), w(" folders  ·  "), n(time), w(&format!("  ·  {how}"))];
        if s.index.skipped > 0 { parts.extend([w("  ·  "), n(commas(s.index.skipped as u64)), w(" folders not readable")]); }
    }
    let parts: Vec<_> = parts.iter().map(|p| (p.0, p.1, p.2.as_str())).collect();
    // too narrow: the end goes first
    for k in [parts.len(), 5, 2] { if k <= parts.len() && pieces(dc, r, true, &parts[..k]) > 0 { return; } }
}

/// A thin line under the tabs while a scan runs: the share read, or a moving piece when the total is unknown.
fn progress(a: &App, dc: HDC, r: RECT) {
    let job = a.job.borrow();
    let Some(p) = job.as_ref() else { return };
    let (n, of, w, t) = (p.done.load(Relaxed), p.total.load(Relaxed), r.right - r.left, a.theme.get());
    let (from, to) = if of > 0 { (0, (w as f64 * list::share(n, of).min(1.0)) as i32) } else { let k = (a.ticks.get() % 40) as i32 * (w + w / 5) / 40 - w / 5; (k, k + w / 5) };
    fill(dc, rect(from.max(0), r.top, to.min(r.right), r.bottom), t.accent);
}

fn status(a: &App, dc: HDC, r: RECT) {
    let (t, g) = (a.theme.get(), a.gfx.get());
    fill(dc, rect(r.left, r.top, r.right, r.top + 1), t.line);
    let hint = if a.job.borrow().is_some() { "Esc: stop" } else if a.tab.get() == 1 { "Double click: open   ·   Esc: clear the filter" } else if super::map::root(a) != 0 { "Backspace: zoom out   ·   F5: rescan   ·   Ctrl+F: find files" } else { "Double click a block: zoom in   ·   F5: rescan   ·   Ctrl+F: find files" };
    let pad = g.px(16);
    let w = width(dc, g.small, &units(hint));
    str_in(dc, g.small, rect(r.right - pad - w, r.top, r.right - pad, r.bottom), hint, t.dim, DT_RIGHT);
    let room = rect(r.left + pad, r.top, r.right - 2 * pad - w, r.bottom);
    let notice = a.notice.borrow();
    if a.hover.get() == NONE && !notice.is_empty() { return str(dc, room, &notice, t.text, DT_LEFT); }
    let hovered = if a.hover.get() != NONE { a.data().map(|d| (d, a.hover.get())) } else { a.current() };
    let Some((d, node)) = hovered else { return };
    let x = &d.scan.index;
    let Some(n) = x.nodes.get(node as usize) else { return };
    let files = if n.is_dir() { format!("   ·   {} files", commas(n.files as u64)) } else { String::new() };
    let attrs = letters(n.attrs);
    let end = format!("     {}   ·   {} on disk{files}{}{attrs}", human(n.size), human(n.alloc), if attrs.is_empty() { "" } else { "   ·   " });
    let path = x.path(node);
    let end_w = width(dc, g.font, &units(&end));
    let split = (room.left + width(dc, g.font, &path) + 2).min(room.right - end_w).max(room.left);
    text(dc, rect(room.left, r.top, split, r.bottom), &path, t.text, DT_LEFT | DT_PATH_ELLIPSIS);
    str(dc, rect(split, r.top, room.right, r.bottom), &end, t.dim, DT_LEFT);
}

/// The drive button, Scan, the two tabs and the "Folders too" box: real buttons, drawn here so that they fit both themes.
pub fn button(a: &App, d: &DRAWITEMSTRUCT) {
    let (t, g, h, r) = (a.theme.get(), a.gfx.get(), d.hwndItem, d.rcItem);
    let (down, focus, hot) = (d.itemState & ODS_SELECTED != 0, d.itemState & ODS_FOCUS != 0 && d.itemState & ODS_NOFOCUSRECT == 0, a.hot.get() == h);
    let mid = (r.top + r.bottom) / 2;
    buffered(d.hDC, r, |dc| {
        fill(dc, r, t.bg);
        if h == a.combo {
            let (glyph, name, more) = face(a);
            let back = if down { t.track } else if hot { t.raised } else { t.field };
            round(dc, r, g.px(8), t.bg, if focus { (g.px(2), t.accent) } else { (1, t.line) }, back);
            icon(dc, &g, g.large_icons, rect(r.left + g.px(12), r.top, r.left + g.px(38), r.bottom), glyph, t.accent);
            let x = r.left + g.px(44);
            str_in(dc, g.large, rect(x, r.top, r.right - g.px(28), r.top + g.px(28)), &name, t.text, DT_LEFT);
            str_in(dc, g.small, rect(x, r.top + g.px(24), r.right - g.px(28), r.bottom - g.px(4)), &more, t.dim, DT_LEFT | DT_PATH_ELLIPSIS);
            icon(dc, &g, g.small_icons, rect(r.right - g.px(22), r.top, r.right - g.px(8), r.bottom), 0xe70d, t.dim);
        } else if h == a.scan {
            let stop = a.job.borrow().is_some();
            // tinted, and full of colour only under the mouse: the figures beside it matter more
            let (back, ink) = if stop { (if hot { t.raised } else { t.field }, t.text) } else if hot || down { (if down { mix(t.accent, t.bg, 70) } else { t.accent }, t.on_accent) } else { (mix(t.field, t.accent, 44), t.accent) };
            round(dc, r, g.px(8), t.bg, if focus { (g.px(2), if hot { t.text } else { t.accent }) } else { (1, if stop { t.line } else { mix(t.line, t.accent, 100) }) }, back);
            let (name, glyph) = if stop { ("Stop", 0xe71a) } else { ("Scan", 0xe72c) };
            let x = r.left + (r.right - r.left - g.px(22) - width(dc, g.bold, &units(name))) / 2;
            icon(dc, &g, g.icons, rect(x, r.top, x + g.px(18), r.bottom), glyph, ink);
            str_in(dc, g.bold, rect(x + g.px(22), r.top, r.right, r.bottom), name, ink, DT_LEFT);
        } else if h == a.folders {
            let side = g.px(16);
            let b = rect(r.left + 2, mid - side / 2, r.left + 2 + side, mid - side / 2 + side);
            let on = a.folders_too.get();
            round(dc, b, g.px(4), t.bg, if focus { (g.px(2), if on { t.text } else { t.accent }) } else if on { (0, 0) } else { (1, if hot { t.dim } else { t.faint }) }, if on { t.accent } else { t.field });
            if on { str_in(dc, g.small_icons, b, "\u{e73e}", t.on_accent, DT_CENTER); }
            str_in(dc, g.font, rect(b.right + g.px(8), r.top, r.right, r.bottom), "Folders too", t.text, DT_LEFT);
        } else {
            let i = (h == a.tabs[1]) as usize;
            let on = a.tab.get() == i;
            fill(dc, r, t.track);
            if on || focus { round(dc, r, g.px(5), t.track, if focus { (g.px(2), t.accent) } else { (1, t.line) }, if on { t.raised } else { t.track }); }
            str_in(dc, if on { g.bold } else { g.font }, r, ["Tree View", "File View"][i], if on || hot { t.text } else { t.dim }, DT_CENTER);
        }
    });
}
