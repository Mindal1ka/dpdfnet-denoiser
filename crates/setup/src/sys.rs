//! Windows plumbing for the setup: folders, shortcuts, processes, elevation, microphones.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetExitCodeProcess, INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SetEvent, TerminateProcess,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, IShellLinkW, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC,
    SEE_MASK_NOCLOSEPROCESS, SHCreateItemFromParsingName, SHELLEXECUTEINFOW, SHGetKnownFolderPath, SIGDN_FILESYSPATH, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows_core::{GUID, HSTRING, Interface, PCWSTR, w};

use crate::reg;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const APP_EXE: &str = "dpdfnet-denoiser.exe";
pub const PRODUCT: &str = "DPDFNet Denoiser";
pub const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DPDFNetDenoiser";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const MARKER: &str = ".installed";

pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

pub fn create_shortcut(lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<(), String> {
    com_init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        link.SetPath(&HSTRING::from(target.as_os_str())).map_err(|e| e.to_string())?;
        link.SetArguments(&HSTRING::from(args)).map_err(|e| e.to_string())?;
        link.SetDescription(&HSTRING::from(desc)).map_err(|e| e.to_string())?;
        if let Some(d) = target.parent() {
            link.SetWorkingDirectory(&HSTRING::from(d.as_os_str())).map_err(|e| e.to_string())?;
        }
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0).map_err(|e| e.to_string())?;
        let pf: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        if let Some(d) = lnk.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        pf.Save(&HSTRING::from(lnk.as_os_str()), true).map_err(|e| format!("{}: {e}", lnk.display()))
    }
}

/// Free bytes on the volume of `path` (or of its closest existing parent).
pub fn free_space(path: &Path) -> Option<u64> {
    let mut p = Some(path);
    while let Some(c) = p {
        if c.exists() {
            let mut free = 0u64;
            unsafe { GetDiskFreeSpaceExW(&HSTRING::from(c.as_os_str()), Some(&mut free), None, None).ok()? };
            return Some(free);
        }
        p = c.parent();
    }
    None
}

/// Folder picker on its own STA thread; `hwnd` is the owner window.
pub fn pick_folder(hwnd: isize, start: String) -> Option<String> {
    std::thread::spawn(move || unsafe {
        com_init();
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dlg.SetTitle(&HSTRING::from("Папка для DPDFNet Denoiser"));
        let mut p = Some(PathBuf::from(start));
        while let Some(c) = p.clone() {
            if c.is_dir() {
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(c.as_os_str()), None) {
                    let _ = dlg.SetFolder(&item);
                }
                break;
            }
            p = c.parent().map(Path::to_path_buf);
        }
        dlg.Show(Some(HWND(hwnd as _))).ok()?;
        let item = dlg.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        s
    })
    .join()
    .ok()
    .flatten()
}

fn app_pids() -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(APP_EXE) {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Asks the tray app to quit (it releases the engine cleanly), then makes sure it is gone.
pub fn quit_app() {
    unsafe {
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, w!("Local\\DpdfDenoiser.ui.quit")) {
            let _ = SetEvent(ev);
            let _ = CloseHandle(ev);
        }
    }
    let t = Instant::now();
    while !app_pids().is_empty() && t.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(100));
    }
    for pid in app_pids() {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                let _ = TerminateProcess(h, 1);
                WaitForSingleObject(h, 3000);
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Runs `exe params` elevated (one UAC prompt) and waits; returns the exit code.
pub fn run_elevated(exe: &Path, params: &str) -> Result<u32, String> {
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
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
        Ok(code)
    }
}

/// Runs a console tool without a window; Ok(stdout) or Err(last lines of its output).
pub fn run_hidden(exe: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).output().map_err(|e| format!("{}: {e}", exe.display()))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text)
    } else {
        let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        Err(tail[tail.len().saturating_sub(3)..].join(" / "))
    }
}

pub fn schedule_delete(p: &Path) {
    unsafe {
        let _ = MoveFileExW(&HSTRING::from(p.as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
    }
}

/// Deletes a tree; files that are in use (a DLL still mapped somewhere) go at the next reboot.
pub fn remove_tree(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                remove_tree(&p);
            } else if std::fs::remove_file(&p).is_err() {
                schedule_delete(&p);
            }
        }
    }
    if std::fs::remove_dir(dir).is_err() {
        schedule_delete(dir);
    }
}

pub fn set_autostart(exe: Option<&Path>) -> Result<(), String> {
    let key = HSTRING::from(RUN_KEY);
    let name = HSTRING::from(PRODUCT);
    unsafe {
        match exe {
            Some(exe) => {
                let v: Vec<u16> = format!("\"{}\" --tray", exe.display()).encode_utf16().chain([0]).collect();
                RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, REG_SZ.0, Some(v.as_ptr() as *const _), (v.len() * 2) as u32)
                    .ok()
                    .map_err(|e| e.to_string())
            }
            None => {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name);
                Ok(())
            }
        }
    }
}

pub fn autostart_set() -> bool {
    reg::open_read(HKEY_CURRENT_USER, RUN_KEY).ok().flatten().and_then(|k| reg::get(&k, PRODUCT).ok().flatten()).is_some()
}

#[derive(Serialize, Clone, Debug)]
pub struct Existing {
    pub path: String,
    pub version: String,
}

pub fn existing_install() -> Option<Existing> {
    let k = reg::open_read(HKEY_LOCAL_MACHINE, UNINSTALL_KEY).ok()??;
    let s = |n: &str| reg::get(&k, n).ok().flatten().and_then(|v| reg::as_string(&v)).unwrap_or_default();
    let path = s("InstallLocation");
    if path.is_empty() || !Path::new(&path).join(MARKER).exists() {
        return None;
    }
    Some(Existing { path, version: s("DisplayVersion") })
}

#[derive(Serialize, Clone, Debug)]
pub struct Mic {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub composite: bool,
    pub installed: bool,
    pub default: bool,
}

const MMDEV_CAPTURE: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";

fn default_capture_id() -> Option<String> {
    unsafe {
        com_init();
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = en.GetDefaultAudioEndpoint(eCapture, eConsole).ok()?;
        let id = dev.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        s.and_then(|s| s.rsplit('.').next().map(str::to_lowercase))
    }
}

/// Active microphones, as the registry describes them (no admin rights needed to read).
pub fn mics() -> Vec<Mic> {
    let def = default_capture_id();
    let clean = |s: &str| s.replace("(R)", "").replace("(TM)", "").replace("  ", " ").trim().to_string();
    let mut out = Vec::new();
    let Some(root) = reg::open_read(HKEY_LOCAL_MACHINE, MMDEV_CAPTURE).ok().flatten() else { return out };
    for id in reg::subkeys(&root).unwrap_or_default() {
        let path = format!(r"{MMDEV_CAPTURE}\{id}");
        let Some(k) = reg::open_read(HKEY_LOCAL_MACHINE, &path).ok().flatten() else { continue };
        let state = reg::get(&k, "DeviceState").ok().flatten().and_then(|v| v.data.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))).unwrap_or(0);
        if state != 1 {
            continue;
        }
        let (mut desc, mut iface) = (String::new(), String::new());
        if let Some(p) = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{path}\Properties")).ok().flatten() {
            desc = reg::get(&p, "{a45c254e-df1c-4efd-8020-67d146a850e0},2").ok().flatten().and_then(|v| reg::as_string(&v)).unwrap_or_default();
            iface = reg::get(&p, "{b3f8fa53-0004-438e-9003-51a46e139bfc},6").ok().flatten().and_then(|v| reg::as_string(&v)).unwrap_or_default();
        }
        let composite = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{path}\FxProperties"))
            .ok()
            .flatten()
            .and_then(|f| reg::get(&f, "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},15").ok().flatten())
            .is_some();
        let installed = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Denoiser\Backup\{id}")).ok().flatten().is_some();
        out.push(Mic {
            default: def.as_deref() == Some(id.to_lowercase().as_str()),
            name: if iface.is_empty() { clean(&desc) } else { clean(&iface) },
            kind: clean(&desc),
            id,
            composite,
            installed,
        });
    }
    out.sort_by_key(|m| (!m.default, m.name.clone()));
    out
}
