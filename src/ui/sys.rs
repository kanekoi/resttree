//! The few Win32 calls whose windows-sys features are not enabled, declared by hand, and the folder dialog.
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Com::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::core::{GUID, w};

#[repr(C)]
struct ActCtx { size: u32, flags: u32, source: *const u16, arch: u16, lang: u16, dir: *const u16, resource: *const u16, app: *const u16, module: *mut c_void }

#[link(name = "kernel32.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    fn CreateActCtxW(ctx: *const ActCtx) -> HANDLE;
    fn ActivateActCtx(ctx: HANDLE, cookie: *mut usize) -> i32;
    fn GetSystemDirectoryW(buf: *mut u16, len: u32) -> u32;
}

#[link(name = "advapi32.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    fn RegGetValueW(key: *mut c_void, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut c_void, len: *mut u32) -> u32;
}

/// Turns on Common Controls 6 (double buffering, themes) without a manifest in the exe, with the one inside shell32.
/// Does nothing when the exe has its own manifest.
pub fn use_new_controls() {
    unsafe {
        let mut dir = [0u16; 260];
        let n = GetSystemDirectoryW(dir.as_mut_ptr(), 260);
        if n == 0 || n >= 260 { return; }
        // resource name valid | assembly directory valid; for this thread, which makes all our windows
        let ctx = ActCtx { size: size_of::<ActCtx>() as u32, flags: 8 | 4, source: w!("shell32.dll"), arch: 0, lang: 0, dir: dir.as_ptr(), resource: 124 as _, app: null(), module: null_mut() };
        let h = CreateActCtxW(&ctx);
        let mut cookie = 0;
        let ok = h != INVALID_HANDLE_VALUE && ActivateActCtx(h, &mut cookie) != 0;
        if !ok && std::env::var_os("RESTTREE_TEST").is_some() { eprintln!("Common Controls 6 not available: error {}", GetLastError()); }
    }
}

/// The Windows setting "app mode": dark or light.
pub fn windows_is_dark() -> bool {
    let (mut v, mut len) = (1u32, 4u32);
    let hkcu = 0x8000_0001u32 as i32 as isize as *mut c_void;
    let r = unsafe { RegGetValueW(hkcu, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme"), 0x10, null_mut(), &mut v as *mut u32 as _, &mut len) };
    r == 0 && v == 0
}

/// Dark or light popup menus (uxtheme exports this by number only; missing = light menus).
pub fn menus_dark(dark: bool) {
    unsafe {
        let lib = LoadLibraryW(w!("uxtheme.dll"));
        if lib.is_null() { return; }
        if let Some(f) = GetProcAddress(lib, 135 as _) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(if dark { 2 } else { 3 }); // ForceDark, ForceLight
        }
        if let Some(f) = GetProcAddress(lib, 136 as _) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

/// Calls method `i` of a COM object.
macro_rules! call {
    ($obj:expr, $i:expr, ($($t:ty),*), $($a:expr),*) => {{
        let vt = *($obj as *const *const usize);
        let f: unsafe extern "system" fn(*mut c_void $(, $t)*) -> i32 = std::mem::transmute(*vt.add($i));
        f($obj $(, $a)*)
    }};
}

/// The system's "select a folder" dialog. None: cancelled or not available.
pub fn pick_folder(owner: HWND) -> Option<String> {
    const FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
    const IID: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
    unsafe {
        let mut dlg: *mut c_void = null_mut();
        if CoCreateInstance(&FILE_OPEN_DIALOG, null_mut(), CLSCTX_INPROC_SERVER, &IID, &mut dlg) < 0 { return None; }
        call!(dlg, 9, (u32), 0x20 | 0x40); // SetOptions: pick folders, file system only
        let mut out = None;
        if call!(dlg, 3, (HWND), owner) >= 0 { // Show
            let mut item: *mut c_void = null_mut();
            if call!(dlg, 20, (*mut *mut c_void), &mut item) >= 0 { // GetResult
                let mut p: *mut u16 = null_mut();
                if call!(item, 5, (u32, *mut *mut u16), 0x8005_8000, &mut p) >= 0 { // GetDisplayName: file system path
                    let n = (0..).take_while(|&i| *p.add(i) != 0).count();
                    out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                    CoTaskMemFree(p as _);
                }
                call!(item, 2, (),); // Release
            }
        }
        call!(dlg, 2, (),);
        out
    }
}
