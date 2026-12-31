//! The file type list at the right of the tree.
use super::list::{self, Column, Look, Weight};
use super::theme::*;
use super::{App, files};
use crate::stats::ExtStat;
use crate::util::{commas, human};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::Controls::*;

pub const COLUMNS: [Column; 5] = [("File type", 84, false), ("%", 52, true), ("Allocated", 82, true), ("Size", 66, true), ("Files", 58, true)];

pub struct Types { order: Vec<u32>, pub column: usize, pub down: bool }

impl Default for Types { fn default() -> Self { Self { order: vec![], column: 2, down: true } } }

impl Types {
    fn sort(&mut self, list: &[ExtStat]) {
        self.order = (0..list.len() as u32).collect();
        let (column, l) = (self.column, |i: u32| &list[i as usize]);
        match column {
            0 => self.order.sort_by(|&a, &b| l(a).ext.cmp(&l(b).ext)),
            3 => self.order.sort_by_key(|&i| l(i).size),
            4 => self.order.sort_by_key(|&i| l(i).files),
            _ => self.order.sort_by_key(|&i| l(i).alloc),
        }
        if self.down { self.order.reverse(); }
    }
}

/// Shows the types of a new scan.
pub fn load(a: &App) {
    let Some(d) = a.data() else { return };
    a.types_state.borrow_mut().sort(&d.ext.list);
    a.quiet.set(true);
    list::set_count(a.types, d.ext.list.len());
    a.quiet.set(false);
}

fn cell(e: &ExtStat, all: u64, column: usize) -> Vec<u16> {
    match column {
        0 => units(&if e.ext.is_empty() { "(none)".into() } else { format!(".{}", e.ext) }),
        1 => units(&list::percent(list::share(e.alloc, all))),
        2 => units(&human(e.alloc)),
        3 => units(&human(e.size)),
        _ => units(&commas(e.files as u64)),
    }
}

fn draw_cell(l: &Look, e: &ExtStat, all: u64, column: usize, r: RECT) {
    let s = cell(e, all, column);
    if column > 0 { return list::cell_text(l, r, &s, true, match column { 1 => Weight::Plain, 2 => Weight::Lead, _ => Weight::Dim }); }
    let (x, y, side) = (r.left + l.g.px(14), (r.top + r.bottom) / 2, l.g.px(12));
    round(l.dc, rect(x, y - side / 2, x + side, y - side / 2 + side), l.g.px(3), l.back, (0, 0), l.t.block(e.color));
    list::cell_text(l, rect(x + side, r.top, r.right, r.bottom), &s, false, Weight::Plain);
}

pub fn notify(a: &App, hdr: &NMHDR) -> LRESULT {
    let Some(d) = a.data() else { return if hdr.code == NM_CUSTOMDRAW { list::waiting(a, unsafe { &*(hdr as *const _ as *const NMCUSTOMDRAW) }) } else { 0 } };
    let all = d.scan.index.nodes[0].alloc;
    let at = |i: i32| a.types_state.borrow().order.get(i as usize).and_then(|&e| d.ext.list.get(e as usize));
    unsafe {
        match hdr.code {
            NM_CUSTOMDRAW => return list::draw(a, &*(hdr as *const _ as *const NMLVCUSTOMDRAW), COLUMNS.len(), |l, i, c, r| if let Some(e) = at(i as i32) { draw_cell(l, e, all, c, r) }),
            LVN_GETDISPINFOW => {
                let it = &mut (*(hdr as *const _ as *mut NMLVDISPINFOW)).item;
                if let Some(e) = at(it.iItem) { list::give_text(it, &cell(e, all, it.iSubItem as usize)); }
            }
            LVN_COLUMNCLICK => {
                let c = (*(hdr as *const _ as *const NMLISTVIEW)).iSubItem as usize;
                { let mut t = a.types_state.borrow_mut(); t.down = if t.column == c { !t.down } else { c != 0 }; t.column = c; }
                load(a);
            }
            NM_CLICK | NM_RETURN => {
                let i = if hdr.code == NM_CLICK { (*(hdr as *const _ as *const NMITEMACTIVATE)).iItem } else { list::selected(a.types).map_or(-1, |i| i as i32) };
                // `*.` = names without an extension, as in every Windows file pattern
                if let Some(e) = at(i) { files::show_only(a, &format!("*.{}", e.ext)); }
            }
            _ => {}
        }
    }
    0
}
