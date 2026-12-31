//! Small shared helpers.

/// UTF-16 with a terminating NUL.
pub fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

/// A plain message box: for problems before there is a window.
pub fn message(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe { MessageBoxW(std::ptr::null_mut(), wide(text).as_ptr(), wide("WizTree-rs").as_ptr(), MB_ICONWARNING) };
}

/// `1536` -> `1.5 KB` (1024 steps, one decimal), as WizTree shows sizes.
pub fn human(b: u64) -> String {
    const U: [&str; 7] = ["Bytes", "KB", "MB", "GB", "TB", "PB", "EB"];
    if b < 1024 { return format!("{b} Bytes"); }
    let (mut v, mut i) = (b as f64, 0);
    while v >= 1024.0 && i < 6 { v /= 1024.0; i += 1; }
    format!("{v:.1} {}", U[i])
}

/// `1234567` -> `1,234,567`.
pub fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() { if i > 0 && (s.len() - i) % 3 == 0 { out.push(','); } out.push(c); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers_read_well() {
        assert_eq!([human(0), human(1023), human(1536), human(3 << 30)], ["0 Bytes", "1023 Bytes", "1.5 KB", "3.0 GB"]);
        assert_eq!([commas(0), commas(999), commas(1000), commas(1234567)], ["0", "999", "1,000", "1,234,567"]);
    }
}
