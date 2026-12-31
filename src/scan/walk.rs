//! Parallel directory walk: folders, drives without an MFT, and runs without administrator rights.
use super::Progress;
use crate::index::*;

/// Walks `root` (a folder or drive root such as `C:\`). STUB: single threaded, std only; to be replaced.
pub fn walk(root: &str, progress: &Progress) -> Result<Index, String> {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    let names = Names::new(1 << 28).ok_or("out of memory")?;
    let (mut part, mut next) = (vec![], 1u32);
    {
        let mut w = NameWriter::new(&names);
        let mut todo = vec![(std::path::PathBuf::from(root), 0u32)];
        while let Some((dir, id)) = todo.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let Ok(m) = e.metadata() else { continue };
                let units: Vec<u16> = e.file_name().encode_wide().collect();
                let (name, name_len) = w.push_units(&units).ok_or("out of memory")?;
                let dir = m.is_dir() && m.file_attributes() & 0x400 == 0;
                part.push(Entry { size: if dir { 0 } else { m.len() }, alloc: if dir { 0 } else { m.len().next_multiple_of(4096) }, id: next, parent: id, name, name_len, flags: if dir { DIR } else { 0 }, mtime: (m.last_write_time() / 10_000_000).saturating_sub(11_644_473_600) as u32, attrs: m.file_attributes() });
                if dir { todo.push((e.path(), next)); }
                next += 1;
                progress.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    let root16: Vec<u16> = root.encode_utf16().collect();
    Ok(Index::build(&[part], names, root16, 0, next as usize))
}
