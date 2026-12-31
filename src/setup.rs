//! `/install`: copies the program where only administrators can change it and registers a task that starts it with administrator rights,
//! so it opens at once instead of asking every time. Asked for by the person, never done by itself; `/uninstall` takes all of it back.
use crate::util::known_folder;
use std::{fs, os::windows::process::CommandExt, path::PathBuf, process::Command};
use windows_sys::Win32::UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_ProgramFiles, FOLDERID_System};

const TASK: &str = "resttree";
const NO_WINDOW: u32 = 0x0800_0000;

fn folder() -> Option<PathBuf> { Some(known_folder(&FOLDERID_ProgramFiles)?.join("resttree")) }
fn shortcut() -> Option<PathBuf> { Some(known_folder(&FOLDERID_CommonPrograms)?.join("RestTree.lnk")) }

/// A program of Windows by its full path: an elevated process must not look for it in the current folder or in PATH.
fn system(program: &str) -> Command {
    let mut c = Command::new(known_folder(&FOLDERID_System).unwrap_or_else(|| r"C:\Windows\System32".into()).join(program));
    c.creation_flags(NO_WINDOW);
    c
}

fn run(c: &mut Command, what: &str) -> Result<(), String> {
    let out = c.output().map_err(|e| format!("{what}: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("{what}: {}", String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr }).trim())) }
}

fn xml(text: &str) -> String { text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }

/// The task: started by hand only, for this user while signed in, also on battery, without a time limit and with normal priority
/// (a task's default is below normal, for the drive too).
fn task(user: &str, exe: &str) -> String {
    format!(r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts resttree with administrator rights without asking. Remove it with: resttree /uninstall</Description></RegistrationInfo>
  <Principals><Principal id="Author"><UserId>{}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings><MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>/asked</Arguments></Exec></Actions>
</Task>"#, xml(user), xml(exe))
}

/// Needs administrator rights.
pub fn install() -> Result<String, String> {
    let dir = folder().ok_or("No Program Files folder.")?;
    let exe = dir.join("resttree.exe");
    let own = std::env::current_exe().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if own != exe { fs::copy(&own, &exe).map_err(|e| format!("Cannot copy to {} (is it running?): {e}", exe.display()))?; }
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").map_err(|_| "Unknown user name.")?);
    let file = dir.join("task.xml");
    let text: Vec<u8> = "\u{feff}".encode_utf16().chain(task(&user, &exe.to_string_lossy()).encode_utf16()).flat_map(u16::to_le_bytes).collect();
    fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    let made = run(system("schtasks.exe").args(["/create", "/f", "/tn", TASK, "/xml"]).arg(&file), "The start task could not be created");
    let _ = fs::remove_file(&file);
    made?;
    let link = shortcut().ok_or("No Start menu folder.")?;
    let script = format!("$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:RT_LINK);$s.TargetPath=$env:RT_EXE;$s.WorkingDirectory=$env:RT_DIR;$s.Save()");
    run(system(r"WindowsPowerShell\v1.0\powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &script]).env("RT_LINK", &link).env("RT_EXE", &exe).env("RT_DIR", &dir), "The Start menu entry could not be created")?;
    Ok(format!("Installed in {}. RestTree is in the Start menu now and opens without asking for rights.\nresttree /uninstall removes it again.", dir.display()))
}

/// Needs administrator rights. Also deletes the saved scans.
pub fn uninstall() -> Result<String, String> {
    let task = run(system("schtasks.exe").args(["/delete", "/f", "/tn", TASK]), "The start task could not be removed");
    if let Some(link) = shortcut() { let _ = fs::remove_file(link); }
    crate::scan::snapshot::forget();
    if let Some(dir) = folder() && fs::remove_file(dir.join("resttree.exe")).is_ok() { let _ = fs::remove_dir(dir); }
    task.map(|()| "Removed. If the folder resttree is still in Program Files, delete it: the program cannot delete itself while it runs.".into())
}

/// Starts the installed program through its task. False: this is not the installed copy, or the task is gone.
pub fn start_installed() -> bool {
    let installed = folder().zip(std::env::current_exe().ok()).is_some_and(|(d, own)| own.parent() == Some(d.as_path()));
    if !installed { return false; }
    // the new window may come to the front: this process has that right from the person's click, the task has not
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX) };
    run(system("schtasks.exe").args(["/run", "/tn", TASK]), "").is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_task_is_valid_text_for_odd_names() {
        let t = super::task(r"PC\Tom & <Ann>", r"C:\Program Files\resttree\resttree.exe");
        assert!(t.contains(r"<UserId>PC\Tom &amp; &lt;Ann&gt;</UserId>") && t.contains(r"<Command>C:\Program Files\resttree\resttree.exe</Command>"));
    }
}
