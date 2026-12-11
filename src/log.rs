//! Tiny append-only logger: %LOCALAPPDATA%\bootready\log.txt

use std::io::Write;

use windows_sys::Win32::System::SystemInformation::GetLocalTime;

pub fn timestamp() -> String {
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

pub fn log(line: &str) {
    let path = crate::util::data_dir().join("log.txt");
    // Keep the log bounded: truncate when it grows past ~256 KB.
    if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {}", timestamp(), line);
    }
}
