//! Command line. The export switches are WizTree's, so scripts written for it work: resttree "C:" /export="out.csv" /admin=1
use crate::{export::{self, Order}, filter::Filter, scan, setup, util::wide};
use std::{io::Write, path::Path, ptr::{null, null_mut}};
use windows_sys::Win32::{Foundation::*, Security::*, Storage::FileSystem::QueryDosDeviceW, System::{Console::*, Threading::*}, UI::{Shell::*, WindowsAndMessaging::SW_SHOWNORMAL}};

const HELP: &str = "resttree [drive or folder] [/admin=0]          open the window
resttree <drive or folder> /export=<file.csv>  scan and write a CSV file, with these options:
  /filter=<text> /filterexclude=<text>           only matching files (same language as the File View)
  /exportfiles=0|1 /exportfolders=0|1            leave out files or folders
  /exportmaxdepth=<n>                            0 = everything
  /sortby=0|1|2|3                                inside each folder: name, size, allocated, modified
  /exportmftrecno=1 /exportutctime=1             record numbers; dates in UTC
  /admin=0                                       do not ask for administrator rights (slower for whole drives)
  /full                                          read the whole file table instead of only what changed since the last scan
resttree /install                                open without the rights prompt from now on (asks one last time)
resttree /uninstall                              take that back";

#[derive(Default)]
pub struct Args { pub target: Option<String>, pub export: Option<String>, pub options: export::Options, pub no_admin: bool, pub full: bool, asked: bool, help: bool, install: bool, uninstall: bool, bench: u32 }

/// `args` without the program name.
pub fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args { options: export::Options { order: Order::Name, ..Default::default() }, ..Default::default() };
    let (mut include, mut exclude) = (String::new(), String::new());
    for arg in args {
        let Some(switch) = arg.strip_prefix('/').or_else(|| arg.strip_prefix("--")) else {
            if a.target.replace(arg.trim_matches('"').to_string()).is_some() { return Err(format!("Only one drive or folder can be scanned at a time: {arg}")); }
            continue;
        };
        let (key, raw) = switch.split_once('=').unwrap_or((switch, ""));
        let value = raw.trim_matches('"');
        // quotes mean something in a filter; and of "d:\\temp\\" the C runtime leaves a lone quote where the last backslash was
        let text = || if raw.ends_with('"') && raw.matches('"').count() % 2 == 1 { format!("{}\\", &raw[..raw.len() - 1]) } else { raw.to_string() };
        let on = || match value { "" | "1" => Ok(true), "0" => Ok(false), _ => Err(format!("{arg}: 0 or 1 expected")) };
        let number = || value.parse::<u32>().map_err(|_| format!("{arg}: a number expected"));
        match key.to_ascii_lowercase().as_str() {
            "export" if !value.is_empty() => a.export = Some(value.to_string()),
            "filter" => include = text(),
            "filterexclude" => exclude = text(),
            "exportfiles" => a.options.files = on()?,
            "exportfolders" => a.options.folders = on()?,
            "exportmftrecno" => a.options.record_numbers = on()?,
            "exportutctime" => a.options.utc = on()?,
            "exportmaxdepth" => a.options.max_depth = number()?,
            "sortby" => a.options.order = [Order::Name, Order::Size, Order::Alloc, Order::Modified].get(number()? as usize).copied().ok_or("/sortby: 0 to 3 expected")?,
            "admin" => a.no_admin = !on()?,
            "full" => a.full = on()?,
            "asked" => a.asked = true,
            "install" => a.install = true,
            "uninstall" => a.uninstall = true,
            "bench" => a.bench = number()?,
            "?" | "help" => a.help = true,
            _ => return Err(format!("Unknown switch: {arg}")),
        }
    }
    if !include.is_empty() || !exclude.is_empty() { a.options.filter = Some(Filter::parse(&include, &exclude)?); }
    Ok(a)
}

/// Runs what the command line asks for. None: open the window.
pub fn run(a: &Args) -> Option<i32> {
    if a.install || a.uninstall {
        if !elevated() { return Some(if a.asked { 1 } else { ask(true).unwrap_or(1) }); }
        let (text, code) = match if a.install { setup::install() } else { setup::uninstall() } { Ok(t) => (t, 0), Err(e) => (e, 1) };
        crate::util::message(&text);
        return Some(code);
    }
    let console = a.help || a.export.is_some() || a.bench > 0;
    if !console && a.no_admin || !console && a.asked { return None; }
    // rights help with whole local drives only, and a network drive of this user does not even exist for the copy with rights
    let whole_drive = a.target.as_deref().is_none_or(|t| scan::drive_letter(t).is_some_and(local_disk));
    let reachable = a.export.as_deref().and_then(|f| std::path::absolute(f).ok()).is_none_or(|f| f.to_str().and_then(|f| f.get(..2)).and_then(scan::drive_letter).is_none_or(local_disk));
    if console { unsafe { if GetStdHandle(STD_OUTPUT_HANDLE).is_null() { AttachConsole(ATTACH_PARENT_PROCESS); } } } // before the copy starts: it writes to this console too
    if !console && !a.no_admin && !a.asked && a.target.is_none() && !elevated() && setup::start_installed() { return Some(0); }
    if !a.no_admin && !a.asked && !a.help && whole_drive && reachable && !elevated() && let Some(code) = ask(a.export.is_some()) { return Some(code); }
    if !console { return None; }
    if a.help { say(HELP); return Some(0); }
    let target = a.target.as_deref().unwrap_or(r"C:\");
    let code = match job(a, target) { Ok(()) => 0, Err(e) => { eprintln!("{e}"); 1 } };
    scan::finish();
    Some(code)
}

fn job(a: &Args, target: &str) -> Result<(), String> {
    for _ in 1..a.bench { report(&scan::scan(target, a.full, &Default::default())?); }
    let s = scan::scan(target, a.full, &Default::default())?;
    report(&s);
    if a.export.is_some() && a.options.record_numbers && s.how == scan::How::Walk { return Err("/exportmftrecno needs a whole NTFS drive and administrator rights.".into()); }
    if let Some(file) = &a.export {
        let t = std::time::Instant::now();
        let rows = export::write_csv(&s.index, 0, &a.options, Path::new(file)).map_err(|e| format!("Cannot write {file}: {e}"))?;
        say(&format!("{rows} rows written to {file} in {:.2} s", t.elapsed().as_secs_f64()));
    }
    Ok(())
}

fn report(s: &scan::Scan) {
    let n = s.index.nodes[0];
    let how = match s.how { scan::How::Mft => "whole file table", scan::How::Journal => "snapshot + change journal", scan::How::Walk => "directory walk" };
    say(&format!("{} files, {} folders, {} bytes, {} allocated: {:.3} s ({how})", n.files, n.folders, n.size, n.alloc, s.seconds));
}

/// println! ends the program when nobody reads the output any more; this goes on.
fn say(text: &str) { let _ = writeln!(std::io::stdout(), "{text}"); }

/// A disk of this PC, not a network drive or a letter that stands for a folder.
fn local_disk(letter: char) -> bool {
    let mut to = [0u16; 260];
    let n = unsafe { QueryDosDeviceW(wide(&format!("{letter}:")).as_ptr(), to.as_mut_ptr(), to.len() as u32) };
    String::from_utf16_lossy(&to[..n as usize]).starts_with(r"\Device\Harddisk")
}

/// This process has administrator rights.
pub fn elevated() -> bool {
    unsafe {
        let (mut token, mut e, mut n) = (null_mut(), TOKEN_ELEVATION { TokenIsElevated: 0 }, 0);
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 { return false; }
        let ok = GetTokenInformation(token, TokenElevation, &mut e as *mut _ as _, size_of::<TOKEN_ELEVATION>() as u32, &mut n) != 0;
        CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

/// Starts this program again through the Windows rights prompt, with the same arguments. None: declined, go on without the rights.
fn ask(wait: bool) -> Option<i32> {
    let exe = std::env::current_exe().ok()?;
    let arguments = std::env::args_os().skip(1).map(|a| quoted(&a.to_string_lossy())).chain(["/asked".into()]).collect::<Vec<_>>().join(" ");
    let (verb, file, parameters) = (wide("runas"), wide(exe.to_str()?), wide(&arguments));
    let folder = std::env::current_dir().ok().and_then(|d| Some(wide(d.to_str()?)));
    unsafe {
        let mut e: SHELLEXECUTEINFOW = std::mem::zeroed();
        e.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        (e.fMask, e.nShow) = (SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC, SW_SHOWNORMAL);
        (e.lpVerb, e.lpFile, e.lpParameters, e.lpDirectory) = (verb.as_ptr(), file.as_ptr(), parameters.as_ptr(), folder.as_ref().map_or(null(), |f| f.as_ptr()));
        if ShellExecuteExW(&mut e) == 0 { return None; }
        let mut code = 0;
        if wait && !e.hProcess.is_null() { WaitForSingleObject(e.hProcess, INFINITE); GetExitCodeProcess(e.hProcess, &mut code); }
        if !e.hProcess.is_null() { CloseHandle(e.hProcess); }
        Some(code as i32)
    }
}

/// One argument as the C runtime reads it back.
fn quoted(a: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c { '\\' => slashes += 1, '"' => { out.push_str(&"\\".repeat(slashes + 1)); slashes = 0; } _ => slashes = 0 }
        out.push(c);
    }
    out.push_str(&"\\".repeat(slashes));
    out + "\""
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: &[&str]) -> Result<Args, String> { parse(line.iter().map(|s| s.to_string())) }

    #[test]
    fn wiztree_command_lines_are_understood() {
        let a = p(&["C:", "/export=C:\\out dir\\x.csv", "/admin=1", "/exportFolders=0", "/sortby=2", "/exportmftrecno=1", "/exportMaxDepth=3"]).unwrap();
        assert_eq!((a.target.as_deref(), a.export.as_deref(), a.no_admin), (Some("C:"), Some(r"C:\out dir\x.csv"), false));
        assert!(!a.options.folders && a.options.files && a.options.record_numbers && a.options.max_depth == 3 && a.options.order == Order::Alloc);
        assert!(p(&["/admin=0"]).unwrap().no_admin && p(&[]).unwrap().target.is_none());
        // quotes belong to the filter language; the runtime hands `/filterexclude="d:\temp\"` over with a lone quote at the end
        assert!(p(&["/filterexclude=d:\\temp\""]).unwrap().options.filter.is_some() && p(&["/filter=*.mp3 \"one song\""]).is_ok());
        for bad in [&["C:", "D:"][..], &["/sortby=9"], &["/exportmaxdepth=x"], &["/admin=yes"], &["/nonsense"], &["/export="]] { assert!(p(bad).is_err(), "{bad:?}"); }
    }

    #[test]
    fn arguments_survive_the_restart() {
        assert_eq!([quoted("a b"), quoted(r"C:\"), quoted("say \"x\""), quoted(r#"a\"b"#)], [r#""a b""#, r#""C:\\""#, r#""say \"x\"""#, r#""a\\\"b""#]);
    }
}
