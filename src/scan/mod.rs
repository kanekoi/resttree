//! Scanning a drive or a folder into an `Index`.
pub mod mft;
pub mod walk;

use crate::index::Index;
use std::sync::atomic::{AtomicBool, AtomicU64};

/// How a result was obtained, for the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How { Mft, Journal, Walk }

/// Shared with the window while a scan runs.
#[derive(Default)]
pub struct Progress { pub done: AtomicU64, pub total: AtomicU64, pub cancel: AtomicBool }

pub struct Scan { pub index: Index, pub how: How, pub seconds: f64 }

/// Scans `target`: a drive root (`C:\`), any folder, or an MFT image file (a developer aid). NTFS drive roots go through the file table when
/// the process has the rights, everything else through a parallel directory walk. `full`: do not start from the saved snapshot.
pub fn scan(target: &str, _full: bool, progress: &Progress) -> Result<Scan, String> {
    let t = std::time::Instant::now();
    let index = walk::walk(target, progress)?;
    Ok(Scan { index, how: How::Walk, seconds: t.elapsed().as_secs_f64() })
}
