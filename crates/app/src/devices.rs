//! Microphones and installing the APO on them, through `apo-ctl` (elevated when changing things).

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows_core::{HSTRING, PCWSTR, w};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub composite: bool,
    #[serde(default)]
    pub default: bool,
}

pub fn apo_ctl() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("apo-ctl.exe")
}

fn default_capture_id() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = en.GetDefaultAudioEndpoint(eCapture, eConsole).ok()?;
        let id = dev.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        // "{0.0.1.00000000}.{guid}" -> "{guid}"
        s.and_then(|s| s.rsplit('.').next().map(str::to_lowercase))
    }
}

pub fn list() -> Result<Vec<Device>, String> {
    let out = Command::new(apo_ctl()).arg("devices").creation_flags(CREATE_NO_WINDOW).output().map_err(|e| format!("apo-ctl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let mut v: Vec<Device> = serde_json::from_slice(&out.stdout).map_err(|e| format!("apo-ctl devices: {e}"))?;
    let def = default_capture_id();
    for d in &mut v {
        d.default = def.as_deref() == Some(d.id.to_lowercase().as_str());
    }
    v.sort_by_key(|d| !d.default);
    Ok(v)
}

/// Runs apo-ctl elevated (one UAC prompt) and waits for it.
fn run_elevated(args: &str) -> Result<(), String> {
    let exe = HSTRING::from(apo_ctl().as_os_str());
    let params = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() { "cancelled".into() } else { e.to_string() });
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if code == 0 { Ok(()) } else { Err(format!("apo-ctl exited with code {code}; see `apo-ctl log`")) }
    }
}

pub fn install(id: &str, composite: bool) -> Result<(), String> {
    let slot = if composite { "cefx" } else { "efx" };
    run_elevated(&format!("install --endpoint {id} --slot {slot} --modes default,communications,speech,raw"))
}

pub fn uninstall(id: &str) -> Result<(), String> {
    run_elevated(&format!("uninstall --endpoint {id}"))
}
