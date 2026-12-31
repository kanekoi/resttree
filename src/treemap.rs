//! Treemap: squarified layout and shaded pixels, computed only for what is large enough to see.
use crate::index::Index;

/// A file or folder on the map, in pixels: x0 <= x < x1, y0 <= y < y1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell { pub node: u32, pub x0: i32, pub y0: i32, pub x1: i32, pub y1: i32, pub depth: u16, /** a folder whose name fits in a strip of `Style::label` pixels at its top */ pub label: bool }

#[derive(Clone, Copy, Debug)]
pub struct Style { /** height of a folder's name strip in pixels, 0 = none */ pub label: i32, /** 0xRRGGBB behind and between the blocks */ pub back: u32, /** 0xRRGGBB of folder frames and name strips */ pub frame: u32 }

pub struct Map { pub w: i32, pub h: i32, /** 0x00RRGGBB, top-down, w * h */ pub px: Vec<u32>, /** parents before children */ pub cells: Vec<Cell> }

/// STUB. Draws folder `root` into a w x h picture. `color` gives a file's 0xRRGGBB.
pub fn render(_index: &Index, _root: u32, w: i32, h: i32, style: &Style, _color: &(dyn Fn(u32) -> u32 + Sync)) -> Map {
    Map { w, h, px: vec![style.back; (w.max(0) * h.max(0)) as usize], cells: vec![] }
}

impl Map {
    /// The deepest cell under the pixel.
    pub fn hit(&self, x: i32, y: i32) -> Option<&Cell> { self.cells.iter().rev().find(|c| x >= c.x0 && x < c.x1 && y >= c.y0 && y < c.y1) }
}
