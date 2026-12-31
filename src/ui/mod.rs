//! The window: creation, messages, layout and what ties its parts together. One thread owns everything here. Scans, searches and
//! treemap pictures are made on worker threads and come back as posted messages, so the window never waits.
//! Rule for the RefCells: no borrow is held across a call that can send messages (selecting, counting, menus, dialogs).
mod files;
mod list;
mod map;
mod menu;
mod state;
mod sys;
mod theme;
mod top;
mod tree;
mod types;

pub use state::{App, Data};
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::Instant;
use theme::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Time::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

// answers of the worker threads; lparam is a Box
const WM_SCANNED: u32 = WM_APP + 1;
const WM_MAP: u32 = WM_APP + 2;
const WM_FOUND: u32 = WM_APP + 3;
const WM_DRIVES: u32 = WM_APP + 4;
const WM_NOTICE: u32 = WM_APP + 5;

const ID_COMBO: usize = 10; const ID_SCAN: usize = 11; const ID_TAB0: usize = 12; const ID_TAB1: usize = 13; const ID_TREE: usize = 14; const ID_TYPES: usize = 15; const ID_INCLUDE: usize = 16; const ID_EXCLUDE: usize = 17; const ID_FOLDERS: usize = 18; const ID_FILES: usize = 19;

thread_local! { static APP: Cell<Option<&'static App>> = const { Cell::new(None) }; }
/// The window's state; None until every child window exists.
fn app() -> Option<&'static App> { APP.with(|a| a.get()) }

/// Timings on stderr for the tests (RESTTREE_TEST=1).
fn trace(what: &str, since: Instant) {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("RESTTREE_TEST").is_some()) { eprintln!("{what}: {:.2} ms", since.elapsed().as_secs_f64() * 1000.0); }
}

/// Runs `f` on its own thread. False: no thread could be started.
fn work(f: impl FnOnce() + Send + 'static) -> bool { std::thread::Builder::new().spawn(f).is_ok() }

/// Hands a worker's result to the window.
fn post<T>(main: usize, msg: u32, wp: usize, result: T) {
    let p = Box::into_raw(Box::new(result));
    // SAFETY: a failed post leaves the box with us
    unsafe { if PostMessageW(main as HWND, msg, wp, p as LPARAM) == 0 { drop(Box::from_raw(p)); } }
}

/// `2026-12-31 18:04` in local time; empty when unknown.
fn date(t: u32) -> String {
    if t == 0 { return String::new(); }
    let ticks = (t as u64 + 11_644_473_600) * 10_000_000;
    let (mut utc, mut l) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let ok = unsafe { FileTimeToSystemTime(&FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(null(), &utc, &mut l) != 0 };
    if ok { format!("{:04}-{:02}-{:02} {:02}:{:02}", l.wYear, l.wMonth, l.wDay, l.wHour, l.wMinute) } else { String::new() }
}

/// Read only, Hidden, System, Archive, Compressed, Encrypted, sParse, Link, Offline.
fn letters(attrs: u32) -> String {
    [(1, 'R'), (2, 'H'), (4, 'S'), (0x20, 'A'), (0x800, 'C'), (0x4000, 'E'), (0x200, 'P'), (0x400, 'L'), (0x1000, 'O')].iter().filter(|b| attrs & b.0 != 0).map(|b| b.1).collect()
}

/// `C:` and `c:/some/dir/` -> `C:\` and `c:\some\dir`. Deleting to the Recycle Bin needs complete paths.
fn clean(target: &str) -> String {
    let t = target.trim().trim_matches('"');
    if t.len() == 2 && t.ends_with(':') { return format!("{}\\", t.to_uppercase()); }
    let full = std::path::absolute(t).map_or_else(|_| t.to_string(), |p| p.to_string_lossy().into_owned());
    if full.len() > 3 { full.trim_end_matches('\\').to_string() } else { full }
}

/// Opens the window and scans `target`, or C:\ without one.
pub fn run(target: Option<String>) {
    let started = Instant::now();
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        sys::use_new_controls();
        // the frame is shown and the scan runs before the controls exist: they take longer than both
        let test = std::env::var_os("RESTTREE_TEST").is_some();
        let main = frame_window(test);
        if !test { SetForegroundWindow(main); } // started by the task of /install it would open behind the others
        trace("window on screen", started);
        let target = clean(target.as_deref().unwrap_or("C:"));
        let job = if main.is_null() { None } else { Some(state::launch(main, 1, &target, false)) };
        let (Some(a), Some(job)) = (controls(main), job) else {
            MessageBoxW(null_mut(), w!("The window could not be created."), w!("RestTree"), MB_ICONERROR);
            return;
        };
        a.scanning(job, 1, target);
        if !test { SetFocus(a.tree); }
        UpdateWindow(main);
        trace("controls ready", started);
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32); // for the folder dialog and the shell
        top::load_drives(a);
        let mut m = MSG::default();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            if matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN) && a.key(m.hwnd, m.wParam as u16) { continue; }
            if IsDialogMessageW(main, &m) != 0 { continue; }
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    crate::scan::finish();
    std::process::exit(0); // Windows takes the memory back faster than we can free it
}

/// The empty main window, on screen. Tests (`test`) get a fixed corner and no focus: someone is using the PC.
unsafe fn frame_window(test: bool) -> HWND {
    unsafe {
        let instance = GetModuleHandleW(null());
        let icon = LoadIconW(instance, 1 as _); // the exe's own icon if it has one
        let icon = if icon.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { icon };
        let t = Theme::current();
        let class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(proc), hInstance: instance, hIcon: icon, hCursor: LoadCursorW(null_mut(), IDC_ARROW), hbrBackground: CreateSolidBrush(rgb(t.bg)), lpszClassName: w!("RestTree"), ..Default::default() };
        RegisterClassW(&class);
        let main = CreateWindowExW(0, w!("RestTree"), w!("RestTree"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, null_mut(), null_mut(), instance, null());
        if main.is_null() { return main; }
        title_bar(main, &t);
        let mut area = rect(0, 0, 0, 0);
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut area as *mut _ as _, 0);
        let dpi = GetDpiForWindow(main).max(96) as i32;
        let (w, h) = ((1280 * dpi / 96).min(area.right - area.left), (820 * dpi / 96).min(area.bottom - area.top));
        let (x, y) = if test { (40, 40) } else { ((area.left + area.right - w) / 2, (area.top + area.bottom - h) / 2) };
        SetWindowPos(main, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        ShowWindow(main, if test { SW_SHOWNOACTIVATE } else { SW_SHOWDEFAULT });
        UpdateWindow(main);
        main
    }
}

/// Dark or light buttons, and the header's colour, so that both are one surface (Windows 10 ignores the colours).
unsafe fn title_bar(main: HWND, t: &Theme) { for (what, v) in [(20, t.dark as u32), (35, rgb(t.bg)), (36, rgb(t.dim))] { unsafe { DwmSetWindowAttribute(main, what, &v as *const _ as _, 4) }; } }

/// Everything inside the main window.
unsafe fn controls(main: HWND) -> Option<&'static App> {
    if main.is_null() { return None; }
    unsafe {
        let instance = GetModuleHandleW(null());
        InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES });
        let from = Instant::now();
        let g = Gfx::new(GetDpiForWindow(main).max(96) as i32);
        trace("  fonts", from);
        // hidden until the layout has placed them
        let child = |class, text, style: u32, id: usize| CreateWindowExW(0, class, text, WS_CHILD | WS_CLIPSIBLINGS | WS_TABSTOP | style, 0, 0, 0, 0, main, id as _, instance, null());
        let button = |text, id| child(w!("BUTTON"), text, BS_OWNERDRAW as u32, id);
        let edit = |text, id| child(w!("EDIT"), text, ES_AUTOHSCROLL as u32, id);
        let combo = button(w!("Drive or folder"), ID_COMBO);
        let scan = button(w!("Scan"), ID_SCAN);
        let tabs = [button(w!("Tree View"), ID_TAB0), button(w!("File View"), ID_TAB1)];
        let tree = list::create(main, ID_TREE, w!("Folders"), &tree::COLUMNS);
        let types = list::create(main, ID_TYPES, w!("File types"), &types::COLUMNS);
        let map = map::create(main, instance);
        let (include, exclude) = (edit(w!(""), ID_INCLUDE), edit(w!(""), ID_EXCLUDE));
        let folders = button(w!("Folders too"), ID_FOLDERS);
        let files = list::create(main, ID_FILES, w!("Files"), &files::COLUMNS);
        if [combo, scan, tabs[0], tabs[1], tree, types, map, include, exclude, folders, files].iter().any(|h| h.is_null()) { return None; }
        list::send(include, EM_SETCUEBANNER, 1, w!("Include: *.mp4 or part of a name") as isize);
        list::send(exclude, EM_SETCUEBANNER, 1, w!("Exclude: what to leave out") as isize);
        let a: &'static App = Box::leak(Box::new(App::new(g, main, combo, scan, tabs, tree, types, map, include, exclude, folders, files)));
        APP.with(|c| c.set(Some(a)));
        trace("  child windows", from);
        apply_look(a);
        trace("  look", from);
        a.show_tab(0);
        trace("  layout", from);
        Some(a)
    }
}

/// The same for the File View, which waits until it is first opened: the start is faster without it.
fn files_look(a: &App) {
    let (t, g) = (a.theme.get(), a.gfx.get());
    for e in [a.include, a.exclude] {
        list::send(e, WM_SETFONT, g.font as usize, 1);
        unsafe { SetWindowTheme(e, if t.dark { w!("DarkMode_CFD") } else { w!("CFD") }, null()) };
    }
    list::style(a, a.files, &files::COLUMNS);
}

/// Fonts, colours and themes of all parts, at the start and after a theme or DPI change.
fn apply_look(a: &App) {
    let t = a.theme.get();
    unsafe {
        title_bar(a.main, &t);
        sys::menus_dark(t.dark);
        list::style(a, a.tree, &tree::COLUMNS);
        list::style(a, a.types, &types::COLUMNS);
        if a.files_seen.get() { files_look(a); }
        DeleteObject(a.field_brush.replace(CreateSolidBrush(rgb(t.field))) as _);
        RedrawWindow(a.main, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
    map::request(a);
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return unsafe { DefWindowProcW(h, msg, wp, lp) } };
    // SAFETY: our own messages carry a box made by `post` with the type named here
    macro_rules! boxed { ($t:ty) => { *Box::from_raw(lp as *mut $t) } }
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                buffered(dc, ps.rcPaint, |dc| top::paint(a, dc));
                EndPaint(h, &ps);
            }
            WM_ERASEBKGND => return 1,
            WM_SIZE => if wp != SIZE_MINIMIZED as usize { a.layout(); },
            WM_GETMINMAXINFO => (*(lp as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: a.gfx.get().px(860), y: a.gfx.get().px(520) },
            WM_DRAWITEM => { top::button(a, &*(lp as *const DRAWITEMSTRUCT)); return 1; }
            WM_NOTIFY => {
                let hdr = &*(lp as *const NMHDR);
                return if hdr.hwndFrom == a.tree { tree::notify(a, hdr) } else if hdr.hwndFrom == a.types { types::notify(a, hdr) } else if hdr.hwndFrom == a.files { files::notify(a, hdr) } else { 0 };
            }
            WM_COMMAND => a.command(wp & 0xffff, (wp >> 16) as u32),
            WM_CONTEXTMENU => {
                let from = wp as HWND;
                if from == a.tree || from == a.files { menu::show(a, from, lp); } else { return DefWindowProcW(h, msg, wp, lp); }
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC => {
                let t = a.theme.get();
                SetTextColor(wp as HDC, rgb(t.text));
                SetBkColor(wp as HDC, rgb(t.field));
                return a.field_brush.get() as LRESULT;
            }
            WM_SETCURSOR => {
                // every child asks us first, which tells what is under the mouse
                let old = a.hot.replace(wp as HWND);
                if old != wp as HWND { for b in [a.combo, a.scan, a.tabs[0], a.tabs[1], a.folders] { if b == old || b == wp as HWND { InvalidateRect(b, null(), 0); } } }
                if wp as HWND == h && (lp & 0xffff) as u32 == HTCLIENT {
                    let mut p = POINT::default();
                    GetCursorPos(&mut p);
                    ScreenToClient(h, &mut p);
                    if let Some(s) = a.splitter_at(p.x, p.y) { SetCursor(LoadCursorW(null_mut(), if s == 1 { IDC_SIZEWE } else { IDC_SIZENS })); return 1; }
                }
                return DefWindowProcW(h, msg, wp, lp);
            }
            WM_LBUTTONDOWN => if let Some(s) = a.splitter_at(lp as i16 as i32, (lp >> 16) as i16 as i32) { a.dragging.set(s); SetCapture(h); } else if let Some(e) = top::clear_at(a, lp as i16 as i32, (lp >> 16) as i16 as i32) { SetWindowTextW(e, w!("")); SetFocus(e); },
            WM_MOUSEMOVE => a.drag(lp as i16 as i32, (lp >> 16) as i16 as i32),
            WM_LBUTTONUP => if a.dragging.replace(0) != 0 { ReleaseCapture(); },
            WM_CAPTURECHANGED => a.dragging.set(0),
            WM_TIMER => { a.ticks.set(a.ticks.get() + 1); a.redraw_top(); if a.data().is_none() { InvalidateRect(a.map, null(), 0); } }
            WM_SETFOCUS => { SetFocus(if a.tab.get() == 0 { a.tree } else { a.files }); }
            WM_DPICHANGED => {
                a.gfx.replace(Gfx::new((wp & 0xffff) as i32)).free();
                apply_look(a);
                let r = &*(lp as *const RECT);
                SetWindowPos(h, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            WM_SETTINGCHANGE => {
                let t = Theme::current();
                if t.dark != a.theme.get().dark { a.theme.set(t); apply_look(a); }
            }
            WM_SCANNED => a.scanned(wp as u32, boxed!(state::Scanned)),
            WM_MAP => map::done(a, boxed!(map::Done)),
            WM_FOUND => files::done(a, boxed!(files::Done)),
            WM_DRIVES => top::fill_drives(a, Some(boxed!(Vec<top::Drive>))),
            WM_NOTICE => a.say(boxed!(String)),
            WM_CLOSE => { a.stop(); DestroyWindow(h); }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_become_complete_paths() {
        assert_eq!([clean("c:"), clean("C:\\"), clean("\"C:/a/b/\""), clean(r"C:\a\..\b")], ["C:\\", "C:\\", r"C:\a\b", r"C:\b"]);
        assert_eq!((letters(1 | 2 | 0x20), date(0)), ("RHA".into(), String::new()));
    }
}
