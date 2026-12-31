//! What can be done with a file or folder: the context menu and its commands.
use super::theme::units;
use super::{App, Data, WM_NOTICE, files, map, post, tree, work};
use crate::export::{Options, write_csv};
use crate::index::NONE;
use crate::util::{commas, human, wide};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows_sys::Win32::System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT};
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

const OPEN: usize = 1; const EXPLORER: usize = 2; const COPY: usize = 3; const ZOOM: usize = 4; const ZOOM_OUT: usize = 5; const RESCAN: usize = 6; const EXPORT: usize = 7; const PROPERTIES: usize = 8; const DELETE: usize = 9; const IN_TREE: usize = 10;

fn path0(d: &Data, node: u32) -> Vec<u16> { let mut p = d.scan.index.path(node); p.push(0); p }

/// The context menu of a list row or a treemap block. `at`: screen position, -1 = from the keyboard.
pub fn show(a: &App, from: HWND, at: LPARAM) {
    // held from here on: a scan may finish while the menu is open
    let Some((d, node)) = a.current() else { return };
    let n = d.scan.index.nodes[node as usize];
    let (mut x, mut y) = (at as i16 as i32, (at >> 16) as i16 as i32);
    unsafe {
        if at == -1 { let mut p = POINT { x: a.gfx.get().px(60), y: a.gfx.get().px(60) }; windows_sys::Win32::Graphics::Gdi::ClientToScreen(from, &mut p); (x, y) = (p.x, p.y); }
        let m = CreatePopupMenu();
        if m.is_null() { return; }
        let add = |id: usize, s: &str, on: bool| { AppendMenuW(m, if on { MF_STRING } else { MF_STRING | MF_GRAYED }, id, wide(s).as_ptr()); };
        let line = || { AppendMenuW(m, MF_SEPARATOR, 0, null()); };
        add(OPEN, "&Open", true);
        add(EXPLORER, "Show in &Explorer", true);
        add(COPY, "&Copy path\tCtrl+C", true);
        if from == a.files { add(IN_TREE, "Show in &tree", true); }
        line();
        add(ZOOM, "&Zoom treemap here\tF10", n.is_dir() && n.child_count > 0);
        add(ZOOM_OUT, "Zoom o&ut\tBackspace", map::root(a) != 0);
        line();
        add(RESCAN, "&Rescan\tF5", true);
        add(EXPORT, "E&xport to CSV...", true);
        line();
        add(PROPERTIES, "&Properties", true);
        add(DELETE, "&Delete to Recycle Bin\tDel", node != 0);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, a.main, null()) as usize;
        DestroyMenu(m);
        match id {
            OPEN => open(a, &d, node),
            EXPLORER => explorer(a, "/select,\"", &d, node),
            COPY => copy(a, &d, node),
            IN_TREE => if a.is_shown(&d) { a.show_tab(0); tree::reveal(a, node); },
            ZOOM => if a.is_shown(&d) { a.show_tab(0); map::zoom_in(a, node); },
            ZOOM_OUT => map::zoom_out(a),
            RESCAN => a.rescan(false),
            EXPORT => export(a, d, node),
            PROPERTIES => { SHObjectProperties(a.main, SHOP_FILEPATH as u32, path0(&d, node).as_ptr(), null()); }
            DELETE => delete(a, &d, node),
            _ => {}
        }
    }
}

fn run(a: &App, file: *const u16, args: *const u16) {
    let r = unsafe { ShellExecuteW(a.main, null(), file, args, null(), SW_SHOWNORMAL) } as isize;
    if r <= 32 { a.say(match r { 2 | 3 => "It is no longer there. Press F5 to rescan.".into(), 5 => "Windows did not allow opening it.".into(), 31 => "No app is set up to open this type of file.".into(), _ => format!("It could not be opened (error {r}).") }); }
}

/// Opens through Explorer: this program often has administrator rights, and what it starts itself would get them too. Explorer passes the
/// request on to the desktop, which has the person's normal rights. Its full path, because a bare name is looked for in the current folder first.
fn explorer(a: &App, before: &str, d: &Data, node: u32) {
    if unsafe { GetFileAttributesW(path0(d, node).as_ptr()) } == INVALID_FILE_ATTRIBUTES { return a.say("It is no longer there. Press F5 to rescan.".into()); }
    let Some(windows) = crate::util::known_folder(&FOLDERID_Windows) else { return };
    let args = [units(before), d.scan.index.path(node), units("\""), vec![0]].concat();
    run(a, wide(&windows.join("explorer.exe").to_string_lossy()).as_ptr(), args.as_ptr());
}

pub fn open(a: &App, d: &Data, node: u32) { explorer(a, "\"", d, node); }

pub fn copy(a: &App, d: &Data, node: u32) {
    let p = path0(d, node);
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, p.len() * 2);
        let to = if mem.is_null() { null_mut() } else { GlobalLock(mem) as *mut u16 };
        if to.is_null() { return a.say("The path could not be copied.".into()); }
        std::ptr::copy_nonoverlapping(p.as_ptr(), to, p.len());
        GlobalUnlock(mem);
        let mut ok = false;
        if OpenClipboard(a.main) != 0 {
            EmptyClipboard();
            ok = !SetClipboardData(CF_UNICODETEXT as u32, mem).is_null(); // the clipboard owns `mem` now
            CloseClipboard();
        }
        if !ok { GlobalFree(mem); }
        a.say(if ok { "Path copied.".into() } else { "Another app is using the clipboard. Try again.".into() });
    }
}

/// Asks, then moves to the Recycle Bin. Never deletes for good: drives without a bin are refused and Windows is told to warn.
pub fn delete(a: &App, d: &Arc<Data>, node: u32) {
    if node == 0 || node == NONE { return; }
    let x = &d.scan.index;
    let (n, path) = (x.nodes[node as usize], String::from_utf16_lossy(&x.path(node)));
    let drive = path.get(..3).filter(|p| p.ends_with(":\\")).map(wide);
    if drive.is_none_or(|p| unsafe { GetDriveTypeW(p.as_ptr()) } != 3) { return a.say("This place has no Recycle Bin, so nothing is deleted here. Use Explorer for it.".into()); }
    let inside = if n.is_dir() { format!(" and the {} files in it", commas(n.files as u64)) } else { String::new() };
    let ask = format!("Move this {}{inside} to the Recycle Bin?\n\n{}\n{}", if n.is_dir() { "folder" } else { "file" }, path, human(n.alloc.max(n.size)));
    unsafe {
        if MessageBoxW(a.main, wide(&ask).as_ptr(), w!("Delete to Recycle Bin"), MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) != IDOK { return; }
    }
    if let Err(e) = recycle(a.main, &x.path(node)) { return a.say(e); }
    // shortcut: the sizes come from a rescan, which the file journal makes quick; take the node out in place if that ever feels slow
    a.rescan(false);
    a.say(format!("Moved to the Recycle Bin: {path}"));
}

/// Names the shell reads as a pattern (`*`, `?`) or as another file (it drops dots and spaces at the end). NTFS allows them, Linux tools make them.
fn ambiguous(path: &[u16]) -> bool {
    let is = |c: u16, any: &[u8]| any.iter().any(|&b| b as u16 == c);
    path.iter().any(|&c| is(c, b"*?")) || path.split(|&c| is(c, b"\\")).any(|p| p.last().is_some_and(|&c| is(c, b". ")))
}

/// Moves one complete path to the Recycle Bin.
fn recycle(owner: HWND, path: &[u16]) -> Result<(), String> {
    if ambiguous(path) { return Err("Windows cannot address this name exactly, so it is not deleted here.".into()); }
    let from = [path, &[0, 0]].concat(); // a list with one entry
    let mut op = SHFILEOPSTRUCTW { hwnd: owner, wFunc: FO_DELETE, pFrom: from.as_ptr(), fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING) as u16, ..Default::default() };
    let r = unsafe { SHFileOperationW(&mut op) };
    if unsafe { GetFileAttributesW(from.as_ptr()) } == INVALID_FILE_ATTRIBUTES { return Ok(()); }
    Err(if op.fAnyOperationsAborted != 0 { "Not deleted.".into() } else { format!("Windows could not move it to the Recycle Bin (error {r}). It may be in use.") })
}

fn export(a: &App, d: Arc<Data>, node: u32) {
    let mut file = [0u16; 1024];
    let name = units("resttree.csv");
    file[..name.len()].copy_from_slice(&name);
    let filter = units("CSV files\0*.csv\0All files\0*.*\0\0");
    let mut o = OPENFILENAMEW { lStructSize: size_of::<OPENFILENAMEW>() as u32, hwndOwner: a.main, lpstrFilter: filter.as_ptr(), lpstrFile: file.as_mut_ptr(), nMaxFile: file.len() as u32, lpstrDefExt: w!("csv"), Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY, ..Default::default() };
    if unsafe { GetSaveFileNameW(&mut o) } == 0 { return; }
    let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let path = std::path::PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&file[..end]));
    let main = a.main as usize;
    a.say("Writing the CSV file...".into());
    work(move || {
        let r = write_csv(&d.scan.index, node, &Options::default(), &path);
        post(main, WM_NOTICE, 0, match r { Ok(n) => format!("{} rows written to {}", commas(n), path.display()), Err(e) => format!("The CSV file could not be written: {e}") });
    });
}

/// The keyboard's way to the same commands.
pub fn key_command(a: &App, key: u16) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let Some((d, node)) = a.current() else { return };
    match key {
        VK_DELETE => delete(a, &d, node),
        VK_C => copy(a, &d, node),
        VK_RETURN if a.tab.get() == 1 => { if let Some((d, n)) = files::current(a) { open(a, &d, n); } }
        VK_F10 => if a.is_shown(&d) { map::zoom_in(a, node); },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_mean_other_files_are_never_deleted() {
        let bad = |s: &str| ambiguous(&units(s));
        assert!([r"C:\a\*.txt", r"C:\a\b?", r"C:\a\report.", r"C:\a \b"].iter().all(|s| bad(s)));
        assert!(![r"C:\a\b.txt", r"C:\.git\x y"].iter().any(|s| bad(s)));
        assert!(recycle(null_mut(), &units(r"C:\nowhere\*")).is_err());
    }

    /// Leaves one tiny file in the Recycle Bin, so it only runs when asked for: cargo test -- --ignored recycle
    #[test]
    #[ignore]
    fn recycle_moves_to_the_bin_and_does_not_erase() {
        let items = || { let mut q = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() }; unsafe { SHQueryRecycleBinW(null(), &mut q) }; q.i64NumItems };
        let file = std::env::current_dir().unwrap().join("target").join("resttree recycle test.txt");
        std::fs::write(&file, "made by a resttree test").unwrap();
        let before = items();
        assert_eq!(recycle(null_mut(), &units(&file.to_string_lossy())), Ok(()));
        assert!(!file.exists());
        assert_eq!(items(), before + 1);
    }
}
