//! Scanning a drive or a folder into an `Index`.
pub mod mft;
pub mod record;
pub mod snapshot;
pub mod walk;

use crate::index::Index;
use std::{sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering::Relaxed}}, thread::JoinHandle};

/// How a result was obtained, for the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How { Mft, Journal, Walk }

/// Shared with the window while a scan runs.
#[derive(Default)]
pub struct Progress { pub done: AtomicU64, pub total: AtomicU64, pub cancel: AtomicBool }

pub struct Scan { pub index: Arc<Index>, pub how: How, pub seconds: f64 }

/// Scans `target`: a drive root (`C:\\`), any folder, or an MFT image file (a developer aid). NTFS drive roots go through the file table when
/// the process has the rights, everything else through a parallel directory walk. `full`: do not start from the saved snapshot.
pub fn scan(target: &str, full: bool, progress: &Progress) -> Result<Scan, String> {
    let t = std::time::Instant::now();
    finish(); // a snapshot still being written would be read half old
    let done = |index, how| Ok(Scan { index, how, seconds: t.elapsed().as_secs_f64() });
    if target.ends_with(".img") {
        let mut table = mft::Table::open_image(target).map_err(|e| format!("Cannot open {target} (error {e})."))?;
        let found = mft::scan(&mut table, r"C:\".encode_utf16().collect(), true, progress)?;
        return done(Arc::new(found.index), found.how);
    }
    if let Some(drive) = drive_letter(target) && let Ok(mut table) = mft::Table::open(drive) {
        match mft::scan(&mut table, format!(r"{drive}:\").encode_utf16().collect(), full, progress) {
            Ok(found) => {
                let index = Arc::new(found.index);
                let result = done(index.clone(), found.how);
                if let Some(k) = found.keep {
                    // also when nothing is to be written: giving back some 70 MB takes time too, and the window should not wait for it
                    let write = move || if k.due { let _ = snapshot::save(&table, &k, &index); }; // without it the next scan is a full one
                    *SAVING.lock().unwrap_or_else(|e| e.into_inner()) = std::thread::Builder::new().spawn(write).ok();
                }
                return result;
            }
            Err(e) if progress.cancel.load(Relaxed) => return Err(e),
            Err(_) => {} // a damaged table: the directory walk still works
        }
    }
    done(Arc::new(walk::walk(target, progress)?), How::Walk)
}

static SAVING: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// Waits until the snapshot of the last scan is written. Call it before the process ends.
pub fn finish() {
    if let Some(t) = SAVING.lock().unwrap_or_else(|e| e.into_inner()).take() { let _ = t.join(); }
}

/// The letter when `target` is a whole drive: `C:`, `c:\\`.
pub fn drive_letter(target: &str) -> Option<char> {
    match target.as_bytes() { [c, b':'] | [c, b':', b'\\' | b'/'] if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase() as char), _ => None }
}
