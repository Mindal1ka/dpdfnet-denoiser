//! Diagnostics for M0. Never called from `APOProcess`.
//!
//! Lines go to `OutputDebugString` (visible in DebugView) and are appended to
//! `C:\ProgramData\Denoiser\apo.log` (apo-ctl creates the folder writable for audiodg).

use std::fmt::Arguments;
use std::io::Write;

use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows_core::{HSTRING, w};

pub const LOG_PATH: &str = r"C:\ProgramData\Denoiser\apo.log";
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

pub fn line(args: Arguments<'_>) {
    let t = unsafe { GetLocalTime() };
    let msg = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} pid={} {}\r\n",
        t.wYear,
        t.wMonth,
        t.wDay,
        t.wHour,
        t.wMinute,
        t.wSecond,
        t.wMilliseconds,
        unsafe { GetCurrentProcessId() },
        args
    );
    unsafe { OutputDebugStringW(&HSTRING::from(format!("[denoiser-apo] {msg}"))) };
    if std::env::var_os("DPDF_APO_LOG_STDERR").is_some() {
        eprint!("[apo] {msg}");
    }

    let truncate = std::fs::metadata(LOG_PATH).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(!truncate)
        .truncate(truncate)
        .open(LOG_PATH);
    if let Ok(mut f) = file {
        let _ = f.write_all(msg.as_bytes());
    }
}

pub fn process_desc() -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// `HKLM\SOFTWARE\Denoiser\TestGainDb` (REG_DWORD, read as signed): an audible marker that
/// proves our APO is in the signal path. 0 dB when absent.
pub fn read_test_gain_db() -> i32 {
    (read_dword("TestGainDb", 0) as i32).clamp(-60, 20)
}

/// A DWORD under `HKLM\SOFTWARE\Denoiser`, or `default`.
pub fn read_dword(name: &str, default: u32) -> u32 {
    let name = HSTRING::from(name);
    let mut v: u32 = 0;
    let mut cb = size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Denoiser"),
            &name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut cb),
        )
    };
    if r.is_ok() { v } else { default }
}
