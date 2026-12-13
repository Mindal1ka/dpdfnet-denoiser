//! WebView2 runtime check, shared by the app and the setup (`#[path]`-included there).
//! Windows 11 ships the runtime; on Windows 10 it usually comes with Edge, but not on LTSC and
//! trimmed builds. Without it the window cannot be created, so say so in a plain message box.

use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW, SW_SHOWNORMAL};
use windows_core::{HSTRING, PCWSTR, w};

const CLIENT: &str = r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

fn reg_sz(root: HKEY, path: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(root, &HSTRING::from(path), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len))
    };
    if ok.is_err() {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// Windows build number (19045 = Windows 10 22H2, 22000+ = Windows 11).
pub fn windows_build() -> u32 {
    reg_sz(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber").and_then(|s| s.parse().ok()).unwrap_or(0)
}

pub fn installed() -> bool {
    if windows_build() >= 22000 {
        return true; // part of Windows 11
    }
    let ok = |v: Option<String>| v.is_some_and(|s| !s.is_empty() && s != "0.0.0.0");
    ok(reg_sz(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\WOW6432Node\{CLIENT}"), "pv"))
        || ok(reg_sz(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\{CLIENT}"), "pv"))
        || ok(reg_sz(HKEY_CURRENT_USER, &format!(r"Software\{CLIENT}"), "pv"))
}

/// Returns false (after telling the user) when the runtime is missing.
pub fn ensure(what: &str) -> bool {
    if installed() {
        return true;
    }
    let text = HSTRING::from(format!(
        "{what} нужен компонент Microsoft Edge WebView2 Runtime, а в этой Windows его нет.\n\n\
         Это бесплатный компонент Microsoft, обычно он ставится вместе с Edge. Открыть страницу загрузки?"
    ));
    unsafe {
        if MessageBoxW(None, &text, w!("DPDFNet Denoiser"), MB_YESNO | MB_ICONWARNING) == IDYES {
            ShellExecuteW(None, w!("open"), w!("https://go.microsoft.com/fwlink/p/?LinkId=2124703"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        }
    }
    false
}
