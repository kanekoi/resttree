//! What the main window paints itself: the bar at the top, the tabs, the filter line and the status bar; and the list of drives.
use super::theme::*;
use super::{App, WM_DRIVES, files, letters, list, post, sys, work};
use crate::index::{NONE, Volume};
use crate::scan::How;
use crate::util::{commas, human, wide};
use std::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub struct Drive { root: String, text: String }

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
            let ok = unsafe { GetVolumeInformationW(r.as_ptr(), label.as_mut_ptr(), 64, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) } != 0;
            if !ok { continue; } // no card in the reader
            let n = label.iter().position(|&c| c == 0).unwrap_or(0);
            let (label, v) = (String::from_utf16_lossy(&label[..n]), volume(&root));
            let text = format!("{}:  {}  ({} free of {})", &root[..1], if label.is_empty() { "Local Disk" } else { &label }, human(v.free), human(v.capacity));
            out.push(Drive { root, text });
        }
        post(main, WM_DRIVES, 0, out);
    });
}

/// Fills the drop-down: the drives, the scanned folder when it is not a drive, "Choose folder...".
pub fn fill_drives(a: &App, drives: Option<Vec<Drive>>) {
    if let Some(d) = drives { a.drives.replace(d); }
    let target = a.target.borrow().clone();
    let mut items: Vec<(Option<String>, String)> = a.drives.borrow().iter().map(|d| (Some(d.root.clone()), d.text.clone())).collect();
    let at = items.iter().position(|i| i.0.as_ref().is_some_and(|r| r.eq_ignore_ascii_case(&target)));
    let at = at.unwrap_or_else(|| { items.push((Some(target.clone()), target.clone())); items.len() - 1 });
    items.push((None, "Choose folder...".into()));
    list::send(a.combo, CB_RESETCONTENT, 0, 0);
    for i in &items { list::send(a.combo, CB_ADDSTRING, 0, wide(&i.1).as_ptr() as isize); }
    list::send(a.combo, CB_SETCURSEL, at, 0);
    a.places.replace(items.into_iter().map(|i| i.0).collect());
}

/// The drive or folder chosen in the drop-down. Opens the folder dialog for "Choose folder...".
pub fn chosen(a: &App) {
    let i = list::send(a.combo, CB_GETCURSEL, 0, 0);
    let place = a.places.borrow().get(i as usize).cloned();
    match place {
        Some(Some(p)) => { a.target.replace(p); }
        Some(None) => match sys::pick_folder(a.main) {
            Some(p) => a.start_scan(&p, false),
            None => fill_drives(a, None),
        },
        None => {}
    }
}

pub fn paint(a: &App, dc: HDC) {
    let (t, g, r) = (a.theme.get(), a.gfx.get(), a.rects());
    unsafe { SelectObject(dc, g.font as _) };
    fill(dc, rect(0, 0, r.client.right, r.client.bottom), t.bg);
    figures(a, dc, r.top);
    fill(dc, rect(0, r.tabs.bottom - 1, r.client.right, r.tabs.bottom), t.line);
    progress(a, dc, rect(0, r.tabs.bottom - g.px(2), r.client.right, r.tabs.bottom));
    if a.tab.get() == 1 {
        for (e, name) in [(r.include, "Include"), (r.exclude, "Exclude")] {
            str(dc, rect(e.left - g.px(56), e.top, e.left - g.px(8), e.bottom), name, t.dim, DT_RIGHT);
            round(dc, e, g.px(6), t.field, t.line);
        }
        let (s, bad) = files::summary(a);
        str(dc, r.found, &s, if bad { t.error } else { t.dim }, DT_LEFT);
    }
    status(a, dc, r.status);
}

/// Total, used, free, the usage bar and what the scan found.
fn figures(a: &App, dc: HDC, r: RECT) {
    let (t, g) = (a.theme.get(), a.gfx.get());
    let (left, right) = (r.left + g.px(480), r.right - g.px(14));
    let line = g.px(18);
    let y = r.top + g.px(7);
    let d = a.data();
    let v = match &d { Some(d) => d.scan.index.volume, None => Volume::default() };
    if v.capacity > 0 {
        let used = v.capacity.saturating_sub(v.free);
        let s = list::share(used, v.capacity);
        let text = format!("Total {}     Used {} ({})     Free {} ({})", human(v.capacity), human(used), list::percent(s), human(v.free), list::percent(1.0 - s));
        str(dc, rect(left, y, right, y + line), &text, t.text, DT_RIGHT);
        let w = (width(dc, &text)).min(right - left);
        let b = rect(right - w, y + line + g.px(3), right, y + line + g.px(7));
        fill(dc, b, t.track);
        fill(dc, rect(b.left, b.top, b.left + (w as f64 * s) as i32, b.bottom), if s > 0.9 { t.error } else { t.accent });
    }
    let text = if let Some(p) = a.job.borrow().as_ref() {
        let (n, of) = (p.done.load(Relaxed), p.total.load(Relaxed));
        if of > 0 { format!("Reading: {} of {} entries", commas(n.min(of)), commas(of)) } else { format!("Reading: {} entries", commas(n)) }
    } else if let Some(d) = &d {
        let (s, n) = (&d.scan, &d.scan.index.nodes[0]);
        let how = match s.how { How::Mft => "file table", How::Journal => "changes since last time", How::Walk if d.target.len() == 3 => "folder by folder; much faster as administrator", How::Walk => "folder by folder" };
        let time = if s.seconds < 0.1 { format!("{:.0} ms", s.seconds * 1000.0) } else { format!("{:.2} s", s.seconds) };
        let skipped = if s.index.skipped > 0 { format!(", {} folders not readable", commas(s.index.skipped as u64)) } else { String::new() };
        format!("{} files, {} folders in {time} ({how}{skipped})", commas(n.files as u64), commas(n.folders as u64))
    } else { String::new() };
    str(dc, rect(left, y + line + g.px(9), right, y + 2 * line + g.px(9)), &text, t.dim, DT_RIGHT);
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
    let hint = if a.job.borrow().is_some() { "Esc: stop" } else if a.tab.get() == 1 { "Double click: open     Esc: clear the filter" } else if super::map::root(a) != 0 { "Backspace: zoom out     F5: rescan     Ctrl+F: find files" } else { "Double click a block: zoom in     F5: rescan     Ctrl+F: find files" };
    let pad = g.px(12);
    let w = width(dc, hint);
    str(dc, rect(r.right - pad - w, r.top, r.right - pad, r.bottom), hint, t.dim, DT_RIGHT);
    let room = rect(r.left + pad, r.top, r.right - 2 * pad - w, r.bottom);
    let notice = a.notice.borrow();
    if a.hover.get() == NONE && !notice.is_empty() { return str(dc, room, &notice, t.text, DT_LEFT); }
    let hovered = if a.hover.get() != NONE { a.data().map(|d| (d, a.hover.get())) } else { a.current() };
    let Some((d, node)) = hovered else { return };
    let x = &d.scan.index;
    let Some(n) = x.nodes.get(node as usize) else { return };
    let files = if n.is_dir() { format!("     {} files", commas(n.files as u64)) } else { String::new() };
    let end = format!("     {}     {} on disk{files}     {}", human(n.size), human(n.alloc), letters(n.attrs));
    let path = x.path(node);
    let end_w = width(dc, &end);
    let mut z = SIZE { cx: 0, cy: 0 };
    unsafe { GetTextExtentPoint32W(dc, path.as_ptr(), path.len() as i32, &mut z) };
    let split = (room.left + z.cx + 2).min(room.right - end_w).max(room.left);
    text(dc, rect(room.left, r.top, split, r.bottom), &path, t.text, DT_LEFT | DT_PATH_ELLIPSIS);
    str(dc, rect(split, r.top, room.right, r.bottom), &end, t.dim, DT_LEFT);
}

/// The Scan button, the two tabs and the "Folders too" box: real buttons, drawn here so that they fit both themes.
pub fn button(a: &App, d: &DRAWITEMSTRUCT) {
    let (t, g, h, r) = (a.theme.get(), a.gfx.get(), d.hwndItem, d.rcItem);
    let (down, focus) = (d.itemState & ODS_SELECTED != 0, d.itemState & ODS_FOCUS != 0 && d.itemState & ODS_NOFOCUSRECT == 0);
    buffered(d.hDC, r, |dc| {
        fill(dc, r, t.bg);
        if h == a.scan {
            let stop = a.job.borrow().is_some();
            round(dc, r, g.px(6), if stop { t.sel_idle } else if down { t.sel } else { t.accent }, if focus { t.text } else if stop { t.line } else { t.accent });
            str_in(dc, g.bold, r, if stop { "Stop" } else { "Scan" }, if stop || down { t.text } else { t.on_accent }, DT_CENTER);
        } else if h == a.folders {
            let (side, y) = (g.px(15), (r.top + r.bottom) / 2);
            let b = rect(r.left + 2, y - side / 2, r.left + 2 + side, y - side / 2 + side);
            let on = a.folders_too.get();
            round(dc, b, g.px(4), if on { t.accent } else { t.field }, if focus { t.text } else if on { t.accent } else { t.dim });
            if on { str_in(dc, g.small_icons, b, "\u{e73e}", t.on_accent, DT_CENTER); }
            str_in(dc, g.font, rect(b.right + g.px(6), r.top, r.right, r.bottom), "Folders too", t.text, DT_LEFT);
        } else {
            let i = (h == a.tabs[1]) as usize;
            let on = a.tab.get() == i;
            str_in(dc, if on { g.bold } else { g.font }, r, ["Tree View", "File View"][i], if on { t.text } else { t.dim }, DT_CENTER);
            if on { fill(dc, rect(r.left + g.px(10), r.bottom - g.px(3), r.right - g.px(10), r.bottom), t.accent); }
        }
        if focus && h != a.scan { let f = rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1); unsafe { SetTextColor(dc, rgb(t.text)); SetBkColor(dc, rgb(t.bg)); DrawFocusRect(dc, &f); } }
    });
}
