//! DPDFNet Denoiser setup: a small wizard that installs the tray app, the APO and the models,
//! and (as uninstall.exe in the program folder) removes them again.
//!
//! The window runs as the user. Everything that needs admin rights happens in one elevated copy
//! of this program (one UAC prompt), see `work.rs`; per-user bits (autostart, desktop shortcut,
//! starting the app) stay in this process so they land in the right account.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod payload;
#[path = "../../apo-ctl/src/reg.rs"]
#[allow(dead_code)]
mod reg;
mod sys;
#[path = "../../app/src/webview2.rs"]
mod webview2;
mod work;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_ProgramFiles};

#[derive(Serialize, Clone, Default)]
struct Progress {
    pct: u32,
    text: String,
    done: bool,
    error: Option<String>,
    /// "not-loaded": installed, but Windows did not load the effect into the microphone
    warn: Option<String>,
}

struct State {
    uninstall_dir: Option<PathBuf>,
    progress: Mutex<Progress>,
    installed_to: Mutex<Option<PathBuf>>,
}

#[derive(Serialize)]
struct Info {
    mode: &'static str,
    version: &'static str,
    payload_ok: bool,
    need_bytes: u64,
    default_path: String,
    existing: Option<sys::Existing>,
    autostart: bool,
    mics: Vec<sys::Mic>,
}

#[tauri::command]
fn info(st: tauri::State<'_, State>) -> Info {
    let existing = sys::existing_install();
    let pf = sys::known_folder(&FOLDERID_ProgramFiles).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    Info {
        mode: if st.uninstall_dir.is_some() { "uninstall" } else { "install" },
        version: env!("CARGO_PKG_VERSION"),
        payload_ok: !payload::entries().is_empty(),
        need_bytes: payload::total_size() + std::fs::metadata(std::env::current_exe().unwrap_or_default()).map(|m| m.len()).unwrap_or(0),
        default_path: existing.as_ref().map(|e| e.path.clone()).unwrap_or_else(|| pf.join(sys::PRODUCT).display().to_string()),
        existing,
        autostart: sys::autostart_set(),
        mics: if st.uninstall_dir.is_some() { vec![] } else { sys::mics() },
    }
}

#[derive(Serialize)]
struct PathCheck {
    ok: bool,
    message: String,
    free: u64,
}

#[tauri::command]
fn check_path(path: String) -> PathCheck {
    let free = sys::free_space(Path::new(path.trim())).unwrap_or(0);
    match work::check_dir(&path) {
        Ok(_) => PathCheck { ok: true, message: String::new(), free },
        Err(e) => PathCheck { ok: false, message: e, free },
    }
}

/// Folder dialog; a non-empty folder that is not ours gets our own subfolder appended.
#[tauri::command]
async fn pick_folder(window: WebviewWindow, current: String) -> Option<String> {
    let hwnd = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    let picked = tauri::async_runtime::spawn_blocking(move || sys::pick_folder(hwnd, current)).await.ok().flatten()?;
    let p = PathBuf::from(&picked);
    let empty = std::fs::read_dir(&p).map(|mut d| d.next().is_none()).unwrap_or(true);
    let ours = p.join(sys::MARKER).exists();
    Some(if empty || ours { picked } else { p.join(sys::PRODUCT).display().to_string() })
}

#[derive(Deserialize)]
struct InstallOpts {
    path: String,
    autostart: bool,
    desktop: bool,
    mics: Vec<work::MicChoice>,
}

#[tauri::command]
fn progress(st: tauri::State<'_, State>) -> Progress {
    st.progress.lock().unwrap().clone()
}

fn set_progress(app: &AppHandle, f: impl FnOnce(&mut Progress)) {
    f(&mut app.state::<State>().progress.lock().unwrap());
}

/// Runs the elevated half and mirrors its progress file into our state.
fn elevate(app: &AppHandle, action: &str, job: &work::Job) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("dpdfnet-setup-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let job_file = tmp.join("job.json");
    let prog_file = tmp.join("progress.txt");
    std::fs::write(&job_file, serde_json::to_string(job).unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&prog_file, "").map_err(|e| e.to_string())?;

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (a2, pf2, s2) = (app.clone(), prog_file.clone(), stop.clone());
    let poller = std::thread::spawn(move || {
        loop {
            let last = s2.load(std::sync::atomic::Ordering::Relaxed);
            if let Ok(s) = std::fs::read_to_string(&pf2) {
                if let Some(w) = s.lines().find_map(|l| l.strip_prefix("WARN\t")) {
                    let w = w.to_string();
                    set_progress(&a2, |p| p.warn = Some(w));
                }
                if let Some(l) = s.lines().filter(|l| !l.starts_with("ERR\t") && !l.starts_with("WARN\t")).last() {
                    if let Some((pct, text)) = l.split_once('\t') {
                        let pct = pct.parse().unwrap_or(0);
                        set_progress(&a2, |p| {
                            p.pct = p.pct.max(pct.min(99));
                            p.text = text.to_string();
                        });
                    }
                }
            }
            if last {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    });

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let params = format!("--elevated {action} \"{}\" \"{}\"", job_file.display(), prog_file.display());
    let r = sys::run_elevated(&exe, &params);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = poller.join();
    if r.is_ok() {
        let warned = std::fs::read_to_string(&prog_file).unwrap_or_default().lines().find_map(|l| l.strip_prefix("WARN\t")).map(str::to_string);
        set_progress(app, |p| p.warn = warned);
    }
    let log = std::fs::read_to_string(&prog_file).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&tmp);
    match r {
        Err(e) if e == "cancelled" => Err("Нужны права администратора: запрос был отклонён.".into()),
        Err(e) => Err(e),
        Ok(0) => Ok(()),
        Ok(code) => Err(log.lines().find_map(|l| l.strip_prefix("ERR\t")).map(str::to_string).unwrap_or(format!("ошибка {code}"))),
    }
}

#[tauri::command]
fn start_install(app: AppHandle, opts: InstallOpts) {
    *app.state::<State>().progress.lock().unwrap() = Progress { pct: 1, text: "Закрываю приложение".into(), ..Default::default() };
    std::thread::spawn(move || {
        let r = (|| -> Result<PathBuf, String> {
            let dir = work::check_dir(&opts.path)?;
            sys::quit_app();
            set_progress(&app, |p| p.text = "Жду разрешения администратора".into());
            let job = work::Job { path: dir.display().to_string(), mics: opts.mics.clone(), remove_data: false };
            elevate(&app, "install", &job)?;
            // per-user part
            let exe = dir.join(sys::APP_EXE);
            sys::set_autostart(opts.autostart.then_some(exe.as_path()))?;
            if let Some(desk) = sys::known_folder(&FOLDERID_Desktop) {
                let lnk = desk.join(format!("{}.lnk", sys::PRODUCT));
                if opts.desktop {
                    sys::create_shortcut(&lnk, &exe, "", "Шумоподавление микрофона")?;
                } else {
                    let _ = std::fs::remove_file(lnk);
                }
            }
            Ok(dir)
        })();
        match r {
            Ok(dir) => {
                *app.state::<State>().installed_to.lock().unwrap() = Some(dir);
                set_progress(&app, |p| {
                    p.pct = 100;
                    p.text = "Готово".into();
                    p.done = true;
                });
            }
            Err(e) => set_progress(&app, |p| {
                p.error = Some(e);
                p.done = true;
            }),
        }
    });
}

/// After a "not-loaded" warning: the user agreed to let unsigned effects into the audio engine.
#[tauri::command]
fn start_compat(app: AppHandle, mics: Vec<work::MicChoice>) {
    *app.state::<State>().progress.lock().unwrap() = Progress { pct: 1, text: "Жду разрешения администратора".into(), ..Default::default() };
    std::thread::spawn(move || {
        let r = (|| -> Result<(), String> {
            let dir = app.state::<State>().installed_to.lock().unwrap().clone().ok_or("программа не установлена")?;
            elevate(&app, "compat", &work::Job { path: dir.display().to_string(), mics, remove_data: false })
        })();
        set_progress(&app, |p| {
            match r {
                Ok(()) => {
                    p.pct = 100;
                    p.text = "Готово".into();
                }
                Err(e) => p.error = Some(e),
            }
            p.done = true;
        });
    });
}

#[tauri::command]
fn start_uninstall(app: AppHandle, remove_data: bool) {
    *app.state::<State>().progress.lock().unwrap() = Progress { pct: 1, text: "Закрываю приложение".into(), ..Default::default() };
    std::thread::spawn(move || {
        let r = (|| -> Result<(), String> {
            let dir = app.state::<State>().uninstall_dir.clone().ok_or("нет папки программы")?;
            sys::quit_app();
            set_progress(&app, |p| p.text = "Жду разрешения администратора".into());
            elevate(&app, "uninstall", &work::Job { path: dir.display().to_string(), mics: vec![], remove_data })?;
            let _ = sys::set_autostart(None);
            if let Some(desk) = sys::known_folder(&FOLDERID_Desktop) {
                let _ = std::fs::remove_file(desk.join(format!("{}.lnk", sys::PRODUCT)));
            }
            if remove_data {
                if let Some(a) = std::env::var_os("APPDATA") {
                    let _ = std::fs::remove_dir_all(PathBuf::from(a).join("dpdfnet-denoiser"));
                }
            }
            Ok(())
        })();
        set_progress(&app, |p| {
            match r {
                Ok(()) => {
                    p.pct = 100;
                    p.text = "Готово".into();
                }
                Err(e) => p.error = Some(e),
            }
            p.done = true;
        });
    });
}

/// Closes the setup; after an install, optionally starts the app (as the user, not elevated).
#[tauri::command]
fn finish(app: AppHandle, launch: bool) {
    if launch {
        if let Some(dir) = app.state::<State>().installed_to.lock().unwrap().clone() {
            let _ = std::process::Command::new(dir.join(sys::APP_EXE)).current_dir(&dir).spawn();
        }
    }
    // the uninstaller runs from a copy in %TEMP%: remove it once we are gone
    if app.state::<State>().uninstall_dir.is_some() {
        if let Ok(me) = std::env::current_exe() {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("cmd")
                .raw_arg(format!("/c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"", me.display()))
                .creation_flags(sys::CREATE_NO_WINDOW)
                .spawn();
        }
    }
    app.exit(0);
}

fn round_corners(w: &WebviewWindow) {
    if let Ok(h) = w.hwnd() {
        let pref = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(HWND(h.0 as _), DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, size_of_val(&pref) as u32);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--elevated") {
        let a = |k: usize| args.get(i + k).cloned().unwrap_or_default();
        std::process::exit(work::elevated(&a(1), &a(2), &a(3)));
    }

    let me = std::env::current_exe().unwrap_or_default();
    let uninstall = args.iter().any(|a| a == "--uninstall");
    let mut uninstall_dir = None;
    if uninstall {
        match args.iter().position(|a| a == "--dir").and_then(|i| args.get(i + 1)) {
            Some(d) => uninstall_dir = Some(PathBuf::from(d)),
            None => {
                // run from a temporary copy so the whole program folder can be deleted
                let dir = me.parent().map(Path::to_path_buf).unwrap_or_default();
                let tmp = std::env::temp_dir().join(format!("dpdfnet-uninstall-{}.exe", std::process::id()));
                if std::fs::copy(&me, &tmp).is_ok() {
                    let _ = std::process::Command::new(&tmp).arg("--uninstall").arg("--dir").arg(&dir).spawn();
                }
                return;
            }
        }
    }

    if !webview2::ensure(if uninstall_dir.is_some() { "Для удаления" } else { "Для установки" }) {
        return;
    }
    tauri::Builder::default()
        .manage(State { uninstall_dir, progress: Mutex::new(Progress::default()), installed_to: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![info, check_path, pick_folder, start_install, start_uninstall, start_compat, progress, finish])
        .setup(|app| {
            if let Some(w) = app.get_webview_window("setup") {
                round_corners(&w);
                let _ = w.show();
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("setup window");
}
