//! Colours, fonts and the few drawing helpers every part uses. Colours are 0xRRGGBB everywhere except in GDI calls.
use super::sys;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::core::w;

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool, pub bg: u32, pub list: u32, pub head: u32, pub text: u32, pub dim: u32, pub line: u32, pub accent: u32, pub on_accent: u32, pub sel: u32, pub sel_idle: u32,
    pub hot: u32, pub bar: u32, pub track: u32, pub field: u32, pub folder: u32, pub error: u32, pub map_back: u32, pub map_frame: u32,
}

const DARK: Theme = Theme { dark: true, bg: 0x202124, list: 0x18191b, head: 0x202124, text: 0xe8eaed, dim: 0x9aa0a6, line: 0x35373b, accent: 0x5b9bf3, on_accent: 0x0b1420, sel: 0x264a78, sel_idle: 0x33363b,
    hot: 0x222427, bar: 0x355e97, track: 0x26282b, field: 0x2a2c30, folder: 0xe0b04c, error: 0xff8a80, map_back: 0x18191b, map_frame: 0x3a3d42 };
const LIGHT: Theme = Theme { dark: false, bg: 0xf4f5f7, list: 0xffffff, head: 0xf4f5f7, text: 0x1c1d1f, dim: 0x5f6670, line: 0xdcdfe4, accent: 0x2563c9, on_accent: 0xffffff, sel: 0xcfe1fb, sel_idle: 0xe4e7ec,
    hot: 0xf3f6fa, bar: 0xa8c7f5, track: 0xeceff3, field: 0xffffff, folder: 0xd79a1e, error: 0xb3261e, map_back: 0xffffff, map_frame: 0xd3d8df };

impl Theme {
    /// Follows Windows; RESTTREE_THEME=dark|light overrides it.
    pub fn current() -> Theme {
        let dark = match std::env::var("RESTTREE_THEME").as_deref() { Ok("dark") => true, Ok("light") => false, _ => sys::windows_is_dark() };
        if dark { DARK } else { LIGHT }
    }
}

#[derive(Clone, Copy)]
pub struct Gfx { pub dpi: i32, pub font: HFONT, pub bold: HFONT, pub icons: HFONT, pub small_icons: HFONT, /** widths of the ASCII characters in `font` */ ascii: &'static [i32; 128], /** line heights of `font`, `icons`, `small_icons` */ high: [i32; 3] }

impl Gfx {
    pub fn new(dpi: i32) -> Self {
        let font = |points10: i32, weight: u32, face| unsafe {
            CreateFontW(-(points10 * dpi + 360) / 720, 0, 0, 0, weight as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, face)
        };
        // the icon font of Windows 10 and 11
        let (text, icons, small_icons) = (font(90, FW_NORMAL, w!("Segoe UI")), font(105, FW_NORMAL, w!("Segoe MDL2 Assets")), font(60, FW_NORMAL, w!("Segoe MDL2 Assets")));
        let (mut ascii, mut high) = ([i32::MAX / 4096; 128], [0; 3]); // unknown widths: too wide for the quick way
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            for (i, f) in [icons, small_icons, text].into_iter().enumerate() {
                SelectObject(dc, f as _);
                let mut m = TEXTMETRICW::default();
                GetTextMetricsW(dc, &mut m);
                high[(i + 1) % 3] = m.tmHeight;
            }
            GetCharWidth32W(dc, 32, 126, ascii[32..].as_mut_ptr());
            DeleteDC(dc);
        }
        // leaks half a kilobyte per DPI change
        Self { dpi, font: text, bold: font(90, FW_SEMIBOLD, w!("Segoe UI")), icons, small_icons, ascii: Box::leak(Box::new(ascii)), high }
    }
    pub fn free(&self) { for f in [self.font, self.bold, self.icons, self.small_icons] { unsafe { DeleteObject(f as _) }; } }
    /// Pixels for a size given for a 96 DPI screen.
    pub fn px(&self, v: i32) -> i32 { (v * self.dpi + 48) / 96 }
}

/// 0xRRGGBB -> COLORREF
pub fn rgb(c: u32) -> COLORREF { (c & 0xff) << 16 | c & 0xff00 | c >> 16 & 0xff }

pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT { RECT { left, top, right, bottom } }

/// Solid fill; opaque empty text needs no brush object.
pub fn fill(dc: HDC, r: RECT, c: u32) { unsafe { SetBkColor(dc, rgb(c)); ExtTextOutW(dc, 0, 0, ETO_OPAQUE, &r, null(), 0, null()); } }

/// One line, vertically centred, cut with an ellipsis. `flags`: DT_LEFT, DT_RIGHT, DT_CENTER, DT_PATH_ELLIPSIS.
pub fn text(dc: HDC, mut r: RECT, s: &[u16], c: u32, flags: u32) {
    if s.is_empty() || r.right <= r.left { return; }
    unsafe { SetBkMode(dc, TRANSPARENT as i32); SetTextColor(dc, rgb(c)); DrawTextW(dc, s.as_ptr(), s.len() as i32, &mut r, flags | DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX); }
}

/// `text` for list cells in the normal font: most are plain ASCII that fits, which needs no measuring and no script analysis (10 times faster).
pub fn quick(dc: HDC, g: &Gfx, r: RECT, s: &[u16], c: u32, flags: u32) {
    let w = s.iter().try_fold(0, |w, &u| g.ascii.get(u as usize).map(|x| w + x)).filter(|&w| w <= r.right - r.left);
    let Some(w) = w else { return text(dc, r, s, c, flags) };
    let x = if flags & DT_RIGHT != 0 { r.right - w } else { r.left };
    unsafe { SetBkMode(dc, TRANSPARENT as i32); SetTextColor(dc, rgb(c)); ExtTextOutW(dc, x, (r.top + r.bottom - g.high[0]) / 2, ETO_IGNORELANGUAGE, null(), s.as_ptr(), s.len() as u32, null()); }
}

/// One glyph of the icon fonts at the left of `r`, cut at its right.
pub fn icon(dc: HDC, g: &Gfx, small: bool, r: RECT, glyph: u16, c: u32) {
    if r.right <= r.left { return; }
    let (font, high) = if small { (g.small_icons, g.high[2]) } else { (g.icons, g.high[1]) };
    unsafe {
        let old = SelectObject(dc, font as _);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(c));
        ExtTextOutW(dc, r.left, (r.top + r.bottom - high) / 2, ETO_IGNORELANGUAGE | ETO_CLIPPED, &r, &glyph, 1, null());
        SelectObject(dc, old);
    }
}

pub fn str(dc: HDC, r: RECT, s: &str, c: u32, flags: u32) { text(dc, r, &units(s), c, flags) }

/// Text in another font.
pub fn str_in(dc: HDC, font: HFONT, r: RECT, s: &str, c: u32, flags: u32) {
    let old = unsafe { SelectObject(dc, font as _) };
    str(dc, r, s, c, flags);
    unsafe { SelectObject(dc, old) };
}

pub fn width(dc: HDC, s: &str) -> i32 {
    let (u, mut z) = (units(s), SIZE { cx: 0, cy: 0 });
    unsafe { GetTextExtentPoint32W(dc, u.as_ptr(), u.len() as i32, &mut z) };
    z.cx
}

pub fn units(s: &str) -> Vec<u16> { s.encode_utf16().collect() }

pub fn frame(dc: HDC, r: RECT, thick: i32, c: u32) {
    let t = thick.min((r.right - r.left) / 2).min((r.bottom - r.top) / 2).max(1);
    for e in [rect(r.left, r.top, r.right, r.top + t), rect(r.left, r.bottom - t, r.right, r.bottom), rect(r.left, r.top, r.left + t, r.bottom), rect(r.right - t, r.top, r.right, r.bottom)] { fill(dc, e, c); }
}

pub fn round(dc: HDC, r: RECT, radius: i32, inside: u32, border: u32) {
    unsafe {
        let (b, p) = (SelectObject(dc, GetStockObject(DC_BRUSH)), SelectObject(dc, GetStockObject(DC_PEN)));
        SetDCBrushColor(dc, rgb(inside));
        SetDCPenColor(dc, rgb(border));
        RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, b);
        SelectObject(dc, p);
    }
}

/// Draws `r` off screen and shows it in one step, so nothing flickers. Falls back to drawing directly.
pub fn buffered(dc: HDC, r: RECT, draw: impl FnOnce(HDC)) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 { return; }
    unsafe {
        let mem = CreateCompatibleDC(dc);
        let bmp = if mem.is_null() { null_mut() } else { CreateCompatibleBitmap(dc, w, h) };
        if bmp.is_null() { if !mem.is_null() { DeleteDC(mem); } return draw(dc); }
        let old = SelectObject(mem, bmp as _);
        SetViewportOrgEx(mem, -r.left, -r.top, null_mut());
        draw(mem);
        SetViewportOrgEx(mem, 0, 0, null_mut());
        BitBlt(dc, r.left, r.top, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        DeleteObject(bmp as _);
        DeleteDC(mem);
    }
}
