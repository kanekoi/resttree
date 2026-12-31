//! Totals per file extension, and the colour each extension has in the treemap and the file type list.
use crate::index::Index;

#[derive(Clone, Debug, PartialEq)]
pub struct ExtStat { pub ext: String, pub files: u32, pub size: u64, pub alloc: u64, /** 0xRRGGBB */ pub color: u32 }

/// Every extension below the root, largest allocated total first, with a lookup from a node to its colour.
pub struct Extensions { pub list: Vec<ExtStat> }

impl Extensions {
    /// STUB
    pub fn new(_index: &Index) -> Self { Self { list: vec![] } }
    /// 0xRRGGBB of the file's extension (the biggest types get distinct colours, the rest one neutral grey). Folders: grey.
    pub fn color(&self, _index: &Index, _node: u32) -> u32 { 0x8090a0 }
}
