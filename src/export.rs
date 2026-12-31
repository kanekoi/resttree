//! CSV export in WizTree's format.
use crate::{filter::Filter, index::Index};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order { Name, Size, Alloc, Modified }

pub struct Options { pub files: bool, pub folders: bool, pub record_numbers: bool, pub max_depth: u32, pub order: Order, pub utc: bool, pub filter: Option<Filter> }

impl Default for Options {
    fn default() -> Self { Self { files: true, folders: true, record_numbers: false, max_depth: 0, order: Order::Alloc, utc: false, filter: None } }
}

/// STUB. Writes everything below node `from` (and `from` itself) to `path`. Returns the number of rows.
pub fn write_csv(_index: &Index, _from: u32, _options: &Options, _path: &std::path::Path) -> std::io::Result<u64> { Ok(0) }
