//! Colours, fonts and the few drawing helpers every part uses. Colours are 0xRRGGBB everywhere except in GDI calls.
use super::sys;
use crate::stats::NEUTRAL;
use crate::treemap::mix;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::core::w;

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool, /** window, header and title bar */ pub bg: u32, pub list: u32, pub text: u32, pub dim: u32, /** glyphs and other small matters, never running text */ pub faint: u32, pub line: u32, pub accent: u32, pub on_accent: u32,
    pub sel: u32, pub sel_idle: u32, pub hot: u32, pub track: u32, pub field: u32, /** the chosen tab, a button under the mouse */ pub raised: u32, pub folder: u32, pub error: u32, pub map_back: u32, pub map_frame: u32,
}

const DARK: Theme = Theme { dark: true, bg: 0x1a1c22, list: 0x14161b, text: 0xe9ebf1, dim: 0x9ba3b3, faint: 0x6f7788, line: 0x2b2f39, accent: 0x6aa5ff, on_accent: 0x0a1424,
    sel: 0x23385e, sel_idle: 0x282c36, hot: 0x1d2028, track: 0x272b35, field: 0x22252d, raised: 0x363c49, folder: 0xe8b75c, error: 0xff8a80, map_back: 0x101217, map_frame: 0x2f3541 };
const LIGHT: Theme = Theme { dark: false, bg: 0xf4f6f9, list: 0xffffff, text: 0x161a22, dim: 0x596273, faint: 0x8992a2, line: 0xdde2ea, accent: 0x2b6be0, on_accent: 0xffffff,
    sel: 0xdae7ff, sel_idle: 0xe8ecf3, hot: 0xf3f6fb, track: 0xe4e8f0, field: 0xffffff, raised: 0xffffff, folder: 0xd9942a, error: 0xc0362c, map_back: 0xffffff, map_frame: 0xdfe4ec };

impl Theme {
    /// Follows Windows; RESTTREE_THEME=dark|light overrides it.
    pub fn current() -> Theme {
        let dark = match std::env::var("RESTTREE_THEME").as_deref() { Ok("dark") => true, Ok("light") => false, _ => sys::windows_is_dark() };
        if dark { DARK } else { LIGHT }
    }
    /// Colour of a file type on this background: on white the grey of the small types would weigh more than the colours.
    pub fn block(&self, c: u32) -> u32 { if c == NEUTRAL && !self.dark { 0xa3adbc } else { c } }
}

/// From cool to warm with the share.
pub fn heat(u: f32) -> u32 {
    const STOPS: [(f32, u32); 4] = [(0.0, 0x4d8bf5), (0.5, 0x9279ee), (0.8, 0xe0719a), (1.0, 0xf2955a)];
    let i = STOPS.iter().rposition(|s| s.0 <= u).unwrap_or(0).min(2);
    let ((a, ca), (b, cb)) = (STOPS[i], STOPS[i + 1]);
    mix(ca, cb, (((u - a) / (b - a)).clamp(0.0, 1.0) * 256.0) as u32)
}

#[derive(Clone, Copy)]
pub struct Gfx {
    pub dpi: i32, pub font: HFONT, pub bold: HFONT, /** second lines and names on the map */ pub small: HFONT, /** what the header says first */ pub large: HFONT, pub icons: HFONT, pub small_icons: HFONT, pub large_icons: HFONT,
    /** widths of the ASCII characters in `font` and `bold` */ ascii: &'static [[i32; 128]; 2], /** line heights of `font`, `icons`, `small_icons`, `large_icons` */ high: [i32; 4],
}

impl Gfx {
    pub fn new(dpi: i32) -> Self {
        let font = |points10: i32, weight: u32, face| unsafe {
            CreateFontW(-(points10 * dpi + 360) / 720, 0, 0, 0, weight as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, face)
        };
        let ui = w!("Segoe UI");
        let (text, bold) = (font(90, FW_NORMAL, ui), font(90, FW_SEMIBOLD, ui));
        let (mut ascii, mut high) = ([[i32::MAX / 4096; 128]; 2], [0; 4]); // unknown widths: too wide for the quick way
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            // Windows 11 has the first icon font, Windows 10 the second; a missing font is replaced without a word
            let mut icons = font(105, FW_NORMAL, w!("Segoe Fluent Icons"));
            let (mut name, want) = ([0u16; 32], units("Segoe Fluent Icons"));
            SelectObject(dc, icons as _);
            GetTextFaceW(dc, 32, name.as_mut_ptr());
            let fluent = name.starts_with(&want);
            let face = if fluent { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
            if !fluent { SelectObject(dc, text as _); DeleteObject(icons as _); icons = font(105, FW_NORMAL, face); }
            let (small_icons, large_icons) = (font(68, FW_NORMAL, face), font(165, FW_NORMAL, face));
            for (f, h) in [text, icons, small_icons, large_icons].into_iter().zip(&mut high) {
                SelectObject(dc, f as _);
                let mut m = TEXTMETRICW::default();
                GetTextMetricsW(dc, &mut m);
                *h = m.tmHeight;
            }
            for (f, a) in [text, bold].into_iter().zip(&mut ascii) { SelectObject(dc, f as _); GetCharWidth32W(dc, 32, 126, a[32..].as_mut_ptr()); }
            DeleteDC(dc);
            // leaks a kilobyte per DPI change
            Self { dpi, font: text, bold, small: font(80, FW_NORMAL, ui), large: font(120, FW_SEMIBOLD, ui), icons, small_icons, large_icons, ascii: Box::leak(Box::new(ascii)), high }
        }
    }
    pub fn free(&self) { for f in [self.font, self.bold, self.small, self.large, self.icons, self.small_icons, self.large_icons] { unsafe { DeleteObject(f as _) }; } }
    /// Pixels for a size given for a 96 DPI screen.
    pub fn px(&self, v: i32) -> i32 { (v * self.dpi + 48) / 96 }
}

/// 0xRRGGBB -> COLORREF
pub fn rgb(c: u32) -> COLORREF { (c & 0xff) << 16 | c & 0xff00 | c >> 16 & 0xff }

pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT { RECT { left, top, right, bottom } }

/// `r` made smaller by `by` on every side.
pub fn inset(r: RECT, by: i32) -> RECT { rect(r.left + by, r.top + by, r.right - by, r.bottom - by) }

/// Solid fill; opaque empty text needs no brush object.
pub fn fill(dc: HDC, r: RECT, c: u32) { unsafe { SetBkColor(dc, rgb(c)); ExtTextOutW(dc, 0, 0, ETO_OPAQUE, &r, null(), 0, null()); } }

/// Copies top-down pixels (0xRRGGBB) to the place `x`, `y`.
pub fn put(dc: HDC, x: i32, y: i32, w: i32, h: i32, px: &[u32]) {
    assert!(px.len() >= w as usize * h as usize);
    let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..Default::default() }, ..Default::default() };
    unsafe { SetDIBitsToDevice(dc, x, y, w as u32, h as u32, 0, 0, 0, h as u32, px.as_ptr() as _, &bi, DIB_RGB_COLORS) };
}

/// A box with smooth round corners, which GDI has no call for. `behind` shows at the corners, `ring` is the border (pixels, colour),
/// `inside` gives the colour of the pixel x, y counted from the top left.
pub fn shape(dc: HDC, r: RECT, radius: i32, behind: u32, ring: (i32, u32), inside: impl Fn(i32, i32) -> u32) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 { return; }
    let (hw, hh) = (w as f32 / 2.0, h as f32 / 2.0);
    let rad = (radius as f32).min(hw).min(hh);
    let part = |d: f32| ((0.5 - d).clamp(0.0, 1.0) * 256.0) as u32;
    let mut px = Vec::with_capacity(w as usize * h as usize);
    for y in 0..h {
        let v = (y as f32 + 0.5 - hh).abs() - (hh - rad);
        for x in 0..w {
            let u = (x as f32 + 0.5 - hw).abs() - (hw - rad);
            // distance to the edge, negative inside
            let d = if u > 0.0 && v > 0.0 { (u * u + v * v).sqrt() } else { u.max(v) } - rad;
            let c = if ring.0 > 0 { mix(ring.1, inside(x, y), part(d + ring.0 as f32)) } else { inside(x, y) };
            px.push(mix(behind, c, part(d)));
        }
    }
    put(dc, r.left, r.top, w, h, &px);
}

/// A box in one colour.
pub fn round(dc: HDC, r: RECT, radius: i32, behind: u32, ring: (i32, u32), inside: u32) { shape(dc, r, radius, behind, ring, |_, _| inside) }

/// Lays a colour over what is there, `alpha` of 255 parts.
pub fn tint(dc: HDC, r: RECT, c: u32, alpha: u8) {
    if r.right <= r.left || r.bottom <= r.top { return; }
    unsafe {
        let (mem, bmp) = (CreateCompatibleDC(dc), CreateCompatibleBitmap(dc, 1, 1));
        let old = SelectObject(mem, bmp as _);
        fill(mem, rect(0, 0, 1, 1), c);
        GdiAlphaBlend(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, mem, 0, 0, 1, 1, BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: 0 });
        SelectObject(mem, old);
        DeleteObject(bmp as _);
        DeleteDC(mem);
    }
}

/// One line, vertically centred, cut with an ellipsis. `flags`: DT_LEFT, DT_RIGHT, DT_CENTER, DT_PATH_ELLIPSIS.
pub fn text(dc: HDC, mut r: RECT, s: &[u16], c: u32, flags: u32) {
    if s.is_empty() || r.right <= r.left { return; }
    unsafe { SetBkMode(dc, TRANSPARENT as i32); SetTextColor(dc, rgb(c)); DrawTextW(dc, s.as_ptr(), s.len() as i32, &mut r, flags | DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX); }
}

/// `text` for list cells in the normal or bold font: most are plain ASCII that fits, which needs no measuring and no script analysis (10 times faster).
pub fn quick(dc: HDC, g: &Gfx, bold: bool, r: RECT, s: &[u16], c: u32, flags: u32) {
    let w = s.iter().try_fold(0, |w, &u| g.ascii[bold as usize].get(u as usize).map(|x| w + x)).filter(|&w| w <= r.right - r.left);
    unsafe {
        let old = SelectObject(dc, if bold { g.bold } else { g.font } as _);
        if let Some(w) = w {
            let x = if flags & DT_RIGHT != 0 { r.right - w } else { r.left };
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, rgb(c));
            ExtTextOutW(dc, x, (r.top + r.bottom - g.high[0]) / 2, ETO_IGNORELANGUAGE, null(), s.as_ptr(), s.len() as u32, null());
        } else { text(dc, r, s, c, flags); }
        SelectObject(dc, old);
    }
}

/// One glyph of an icon font (`g.icons` or one of its sizes) at the left of `r`, cut at its right.
pub fn icon(dc: HDC, g: &Gfx, font: HFONT, r: RECT, glyph: u16, c: u32) {
    if r.right <= r.left { return; }
    let high = g.high[if font == g.icons { 1 } else if font == g.small_icons { 2 } else { 3 }];
    unsafe {
        let old = SelectObject(dc, font as _);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(c));
        ExtTextOutW(dc, r.left, (r.top + r.bottom - high) / 2, ETO_IGNORELANGUAGE | ETO_CLIPPED, &r, &glyph, 1, null());
        SelectObject(dc, old);
    }
}

/// The folder glyph in two tones: a soft body and a clear outline.
pub fn folder_icon(dc: HDC, g: &Gfx, r: RECT, open: bool, c: u32, back: u32) {
    if !open { icon(dc, g, g.icons, r, 0xe8d5, mix(back, c, 110)); }
    icon(dc, g, g.icons, r, if open { 0xe838 } else { 0xe8b7 }, c);
}

pub fn str(dc: HDC, r: RECT, s: &str, c: u32, flags: u32) { text(dc, r, &units(s), c, flags) }

/// Text in another font.
pub fn str_in(dc: HDC, font: HFONT, r: RECT, s: &str, c: u32, flags: u32) {
    let old = unsafe { SelectObject(dc, font as _) };
    str(dc, r, s, c, flags);
    unsafe { SelectObject(dc, old) };
}

pub fn width(dc: HDC, font: HFONT, s: &[u16]) -> i32 {
    let mut z = SIZE { cx: 0, cy: 0 };
    unsafe { let old = SelectObject(dc, font as _); GetTextExtentPoint32W(dc, s.as_ptr(), s.len() as i32, &mut z); SelectObject(dc, old); }
    z.cx
}

/// Pieces of one line in their own fonts and colours, on one baseline a quarter above the bottom of `r`. Returns their width; 0 and nothing drawn: they do not fit.
pub fn pieces(dc: HDC, r: RECT, right: bool, parts: &[(HFONT, u32, &str)]) -> i32 {
    let parts: Vec<_> = parts.iter().map(|p| { let u = units(p.2); (p.0, p.1, width(dc, p.0, &u), u) }).collect();
    let all: i32 = parts.iter().map(|p| p.2).sum();
    if all > r.right - r.left { return 0; }
    let mut x = if right { r.right - all } else { r.left };
    unsafe {
        let align = SetTextAlign(dc, TA_BASELINE);
        SetBkMode(dc, TRANSPARENT as i32);
        for (font, c, w, u) in &parts {
            let old = SelectObject(dc, *font as _);
            SetTextColor(dc, rgb(*c));
            ExtTextOutW(dc, x, r.bottom - (r.bottom - r.top) / 4, 0, null(), u.as_ptr(), u.len() as u32, null());
            SelectObject(dc, old);
            x += w;
        }
        SetTextAlign(dc, align);
    }
    all
}

pub fn units(s: &str) -> Vec<u16> { s.encode_utf16().collect() }

pub fn frame(dc: HDC, r: RECT, thick: i32, c: u32) {
    let t = thick.min((r.right - r.left) / 2).min((r.bottom - r.top) / 2).max(1);
    for e in [rect(r.left, r.top, r.right, r.top + t), rect(r.left, r.bottom - t, r.right, r.bottom), rect(r.left, r.top, r.left + t, r.bottom), rect(r.right - t, r.top, r.right, r.bottom)] { fill(dc, e, c); }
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
