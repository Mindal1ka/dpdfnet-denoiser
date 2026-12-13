//! DPDFNet Denoiser tray app: hosts the engine, shows a flyout above the tray and a main window.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod devices;
mod engine_ctl;
mod settings;
mod webview2;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::Ordering::*;
use std::time::{Duration, Instant};

use engine::host::EngineState;
use engine_ctl::Engine;
use ipc::os::Shared;
use serde::Serialize;
use settings::{MicSettings, Settings};
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, RunEvent, WebviewWindow, WindowEvent, Wry};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject};
use windows_core::w;

const TRAY_PNG: &[u8] = include_bytes!("../icons/tray.png");

struct AppState {
    settings: Mutex<Settings>,
    engine: Mutex<Engine>,
    shared: Mutex<Option<Shared>>,
    flyout_hidden_at: Mutex<Instant>,
    tray: Mutex<Option<TrayIcon>>,
    tray_check: Mutex<Option<CheckMenuItem<Wry>>>,
    /// installed-state and names of the microphones, from `apo-ctl devices`
    devices: Mutex<Vec<devices::Device>>,
    /// what the engine applies per microphone: (default mix, per-endpoint settings)
    policy: Arc<RwLock<(f32, BTreeMap<String, MicSettings>)>>,
    /// flyout content height, logical px
    flyout_h: Mutex<f64>,
}

impl AppState {
    /// Runs `f` on the live shared header, opening it if an APO has created it meanwhile.
    fn header<R>(&self, f: impl FnOnce(&ipc::Header) -> R) -> Option<R> {
        let mut g = self.shared.lock().unwrap();
        if g.is_none() {
            *g = Shared::open().ok().filter(|s| s.header().is_valid());
        }
        g.as_ref().map(|s| f(s.header()))
    }
}

#[derive(Serialize)]
struct StreamInfo {
    slot: usize,
    mode: &'static str,
    channels: u32,
    active: bool,
    wet_pct: f32,
    in_db: f32,
    out_db: f32,
    /// share of real time the engine spends on this stream, % of one core
    load_pct: f32,
    /// average engine time per 10 ms of audio
    avg_ms: f32,
    peak_ms: f32,
    underruns: u64,
}

#[derive(Serialize)]
struct MicInfo {
    id: String,
    /// "fifine Microphone", "Realtek Audio"
    name: String,
    /// "Microphone", "Microphone Array"
    kind: String,
    builtin: bool,
    default: bool,
    installed: bool,
    enabled: bool,
    mix: f32,
    /// some app has the microphone open
    live: bool,
    /// audio goes through the engine right now
    active: bool,
    in_db: f32,
    out_db: f32,
    load_pct: f32,
    streams: Vec<StreamInfo>,
}

#[derive(Serialize)]
struct Status {
    engine: &'static str,
    error: Option<String>,
    enabled: bool,
    model: String,
    latency_ms: f32,
    /// engine load as Task Manager shows it: % of the whole CPU
    cpu_pct: f32,
    mics: Vec<MicInfo>,
    autostart: bool,
    version: &'static str,
}

fn db(bits: u32) -> f32 {
    let v = f32::from_bits(bits);
    if v > 1e-5 { (20.0 * v.log10()).max(-90.0) } else { -90.0 }
}

fn mode_name(m: u32) -> &'static str {
    match m {
        ipc::MODE_DEFAULT => "обычный",
        ipc::MODE_RAW => "RAW",
        ipc::MODE_COMMUNICATIONS => "связь",
        ipc::MODE_SPEECH => "речь",
        _ => "другой",
    }
}

/// "Microphone Array (Realtek(R) Audio)" -> ("Realtek Audio", "Microphone Array")
fn split_name(full: &str) -> (String, String) {
    let clean = |s: &str| s.replace("(R)", "").replace("(TM)", "").replace("  ", " ").trim().to_string();
    match (full.find(" ("), full.ends_with(')')) {
        (Some(i), true) => (clean(&full[i + 2..full.len() - 1]), clean(&full[..i])),
        _ => (clean(full), String::new()),
    }
}

#[tauri::command]
fn get_status(st: tauri::State<'_, AppState>) -> Status {
    let s = st.settings.lock().unwrap().clone();
    let (engine, error) = match st.engine.lock().unwrap().state() {
        EngineState::Starting => ("starting", None),
        EngineState::WaitingForAudio => ("waiting", None),
        EngineState::Running => ("running", None),
        EngineState::Stopped => ("stopped", None),
        EngineState::Failed(e) => ("failed", Some(e)),
    };
    let now = ipc::now_ms();
    let streams: Vec<(String, StreamInfo)> = st
        .header(|h| {
            h.slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.is_live(now))
                .map(|(i, s)| {
                    let (wet, dry) = (s.wet_samples.load(Relaxed), s.dry_samples.load(Relaxed));
                    let info = StreamInfo {
                        slot: i,
                        mode: mode_name(s.mode.load(Relaxed)),
                        channels: s.channels.load(Relaxed),
                        active: s.apo_active.load(Relaxed) != 0,
                        wet_pct: if wet + dry > 0 { 100.0 * wet as f32 / (wet + dry) as f32 } else { 0.0 },
                        in_db: db(s.in_rms_bits.load(Relaxed)),
                        out_db: db(s.out_rms_bits.load(Relaxed)),
                        load_pct: s.load_us.load(Relaxed) as f32 / 10_000.0,
                        avg_ms: s.load_us.load(Relaxed) as f32 / 100_000.0,
                        peak_ms: s.peak_us.load(Relaxed) as f32 / 1000.0,
                        underruns: s.underrun_calls.load(Relaxed),
                    };
                    (s.endpoint(), info)
                })
                .collect()
        })
        .unwrap_or_default();

    let devs = st.devices.lock().unwrap().clone();
    let mut mics: Vec<MicInfo> = devs
        .iter()
        .filter(|d| d.installed)
        .map(|d| {
            let id = d.id.to_lowercase();
            let (name, kind) = split_name(&d.name);
            let m = s.mic(&id);
            MicInfo {
                builtin: kind.to_lowercase().contains("array") || d.composite,
                id,
                name,
                kind,
                default: d.default,
                installed: true,
                enabled: m.enabled,
                mix: m.mix,
                live: false,
                active: false,
                in_db: -90.0,
                out_db: -90.0,
                load_pct: 0.0,
                streams: vec![],
            }
        })
        .collect();
    for (ep, info) in streams {
        let i = match mics.iter().position(|m| m.id == ep) {
            Some(i) => i,
            None => {
                // a stream from a microphone the device list does not know (yet)
                let m = s.mic(&ep);
                mics.push(MicInfo {
                    id: ep.clone(),
                    name: if ep.is_empty() { "Микрофон".into() } else { format!("Микрофон {}", &ep[1..9.min(ep.len())]) },
                    kind: String::new(),
                    builtin: false,
                    default: false,
                    installed: true,
                    enabled: m.enabled,
                    mix: m.mix,
                    live: false,
                    active: false,
                    in_db: -90.0,
                    out_db: -90.0,
                    load_pct: 0.0,
                    streams: vec![],
                });
                mics.len() - 1
            }
        };
        mics[i].streams.push(info);
    }
    for m in &mut mics {
        m.live = !m.streams.is_empty();
        m.active = m.streams.iter().any(|x| x.active);
        m.load_pct = m.streams.iter().map(|x| x.load_pct).sum();
        // meters follow the loudest stream of this microphone
        if let Some(x) = m.streams.iter().filter(|x| x.active || !m.active).max_by(|a, b| a.in_db.total_cmp(&b.in_db)) {
            m.in_db = x.in_db;
            m.out_db = x.out_db;
        }
    }
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
    let cpu_pct = mics.iter().map(|m| m.load_pct).sum::<f32>() / cores;
    Status {
        engine,
        error,
        enabled: s.enabled,
        model: s.model,
        latency_ms: ((480 + ipc::ENGINE_HOP_LAG + 240 + ipc::MODEL_LAG) as f32) / 48.0,
        cpu_pct,
        mics,
        autostart: settings::autostart(),
        version: env!("CARGO_PKG_VERSION"),
    }
}

fn policy(st: &AppState) -> engine::host::Policy {
    let p = st.policy.clone();
    Arc::new(move |id: &str| {
        let g = p.read().unwrap();
        match g.1.get(id) {
            Some(m) => (m.enabled, m.mix),
            None => (true, g.0),
        }
    })
}

/// Pushes the per-microphone settings to the engine policy and to the live streams right away.
fn sync_policy(st: &AppState) {
    let s = st.settings.lock().unwrap().clone();
    *st.policy.write().unwrap() = (s.mix, s.mics.clone());
    st.header(|h| {
        let now = ipc::now_ms();
        for slot in h.slots.iter().filter(|x| x.is_live(now)) {
            let m = s.mic(&slot.endpoint());
            slot.disabled.store(!m.enabled as u32, Relaxed);
            slot.mix_bits.store(m.mix.to_bits(), Relaxed);
        }
    });
}

fn apply_enabled(app: &AppHandle, enabled: bool) {
    let st = app.state::<AppState>();
    let (model, mix) = {
        let mut s = st.settings.lock().unwrap();
        s.enabled = enabled;
        s.save();
        (s.model.clone(), s.mix)
    };
    st.header(|h| h.disabled.store(!enabled as u32, Relaxed));
    let mut eng = st.engine.lock().unwrap();
    eng.stop();
    *eng = if enabled { Engine::start(&model, mix, policy(&st)) } else { Engine::stopped() };
    drop(eng);
    update_tray(app, enabled);
    let _ = app.emit("settings-changed", ());
}

#[tauri::command]
fn set_enabled(app: AppHandle, enabled: bool) {
    apply_enabled(&app, enabled);
}

#[tauri::command]
fn set_mic(app: AppHandle, id: String, enabled: Option<bool>, mix: Option<f32>) {
    let st = app.state::<AppState>();
    {
        let mut s = st.settings.lock().unwrap();
        let m = s.mic_mut(&id);
        if let Some(e) = enabled {
            m.enabled = e;
        }
        if let Some(x) = mix {
            m.mix = x.clamp(0.0, 1.0);
        }
        s.save();
    }
    sync_policy(&st);
    if enabled.is_some() {
        let _ = app.emit("settings-changed", ());
    }
}

#[tauri::command]
fn set_model(app: AppHandle, model: String) {
    let st = app.state::<AppState>();
    let enabled = {
        let mut s = st.settings.lock().unwrap();
        s.model = if model == "dpdfnet8" { "dpdfnet8".into() } else { "dpdfnet2".into() };
        s.save();
        s.enabled
    };
    if enabled {
        apply_enabled(&app, true);
    }
}

/// The flyout reports its content height (logical px); keep it anchored above the taskbar.
#[tauri::command]
fn flyout_height(app: AppHandle, height: f64) {
    let h = height.clamp(200.0, 900.0).round();
    let st = app.state::<AppState>();
    let changed = {
        let mut g = st.flyout_h.lock().unwrap();
        let c = (*g - h).abs() >= 1.0;
        *g = h;
        c
    };
    if !changed {
        return;
    }
    if let Some(w) = app.get_webview_window("flyout") {
        if w.is_visible().unwrap_or(false) {
            if let Ok(Some(mon)) = w.current_monitor() {
                let _ = w.set_size(tauri::LogicalSize::new(FLYOUT_W, h));
                let frame = window_frame(&w);
                let (x, y, _) = flyout_place(&mon, h, frame);
                let _ = w.set_position(PhysicalPosition::new(x, y));
            }
        }
    }
}

fn refresh_devices(app: &AppHandle) -> Result<Vec<devices::Device>, String> {
    let v = devices::list()?;
    *app.state::<AppState>().devices.lock().unwrap() = v.clone();
    let _ = app.emit("settings-changed", ());
    Ok(v)
}

#[tauri::command]
fn set_autostart(on: bool) -> Result<(), String> {
    settings::set_autostart(on)
}

#[tauri::command]
async fn list_devices(app: AppHandle) -> Result<Vec<devices::Device>, String> {
    tauri::async_runtime::spawn_blocking(move || refresh_devices(&app)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn install_device(app: AppHandle, id: String, composite: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let r = devices::install(&id, composite);
        let _ = refresh_devices(&app);
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn uninstall_device(app: AppHandle, id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let r = devices::uninstall(&id);
        let _ = refresh_devices(&app);
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_devices(app: AppHandle) {
    if let Some(f) = app.get_webview_window("flyout") {
        let _ = f.hide();
    }
    show_main(&app);
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.emit("goto", "devices");
    }
}

#[tauri::command]
fn open_main(app: AppHandle) {
    if let Some(f) = app.get_webview_window("flyout") {
        let _ = f.hide();
    }
    show_main(&app);
}

#[tauri::command]
fn open_log() {
    let _ = std::process::Command::new("notepad.exe").arg(r"C:\ProgramData\Denoiser\apo.log").spawn();
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

fn show_main(app: &AppHandle) {
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.unminimize();
        let _ = m.show();
        let _ = m.set_focus();
    }
}

fn round_corners(w: &WebviewWindow) {
    if let Ok(h) = w.hwnd() {
        let pref = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(HWND(h.0 as _), DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, size_of_val(&pref) as u32);
        }
    }
}

fn hide_flyout(app: &AppHandle, w: &WebviewWindow) {
    let _ = w.hide();
    *app.state::<AppState>().flyout_hidden_at.lock().unwrap() = Instant::now();
}

fn toggle_flyout(app: &AppHandle) {
    let Some(w) = app.get_webview_window("flyout") else { return };
    if w.is_visible().unwrap_or(false) {
        hide_flyout(app, &w);
        return;
    }
    // The click that took focus away from the flyout also lands here: don't reopen it.
    if app.state::<AppState>().flyout_hidden_at.lock().unwrap().elapsed() < Duration::from_millis(250) {
        return;
    }
    let cursor = app.cursor_position().unwrap_or(PhysicalPosition::new(0.0, 0.0));
    let mon = app.monitor_from_point(cursor.x, cursor.y).ok().flatten().or_else(|| w.primary_monitor().ok().flatten());
    let Some(mon) = mon else { return };
    let fh = *app.state::<AppState>().flyout_h.lock().unwrap();
    let (x, y, _) = flyout_place(&mon, fh, (0, 0));
    // Move the hidden window onto the target monitor first: Windows rescales it there when the
    // monitors have different DPI. Then pin the logical size and place it for real, compensating
    // for the invisible resize frame around the visible part.
    let _ = w.set_position(PhysicalPosition::new(x, y));
    let _ = w.set_size(tauri::LogicalSize::new(FLYOUT_W, fh));
    let frame = window_frame(&w);
    let (x, y, slide) = flyout_place(&mon, fh, frame);
    let _ = w.set_position(PhysicalPosition::new(x, y + slide));
    let _ = w.show();
    let _ = w.set_focus();
    let _ = w.emit("flyout-shown", ());
    // slide away from the taskbar into place, ease-out cubic, ~170 ms
    let w2 = w.clone();
    std::thread::spawn(move || {
        const STEPS: i32 = 14;
        for i in 1..=STEPS {
            std::thread::sleep(Duration::from_millis(12));
            let t = i as f32 / STEPS as f32;
            let e = 1.0 - (1.0 - t).powi(3);
            let _ = w2.set_position(PhysicalPosition::new(x, y + slide - (slide as f32 * e).round() as i32));
        }
    });
}

const FLYOUT_W: f64 = 368.0;

/// Size of the invisible resize border left/top of the visible window.
fn window_frame(w: &WebviewWindow) -> (i32, i32) {
    match (w.inner_position(), w.outer_position()) {
        (Ok(i), Ok(o)) => (i.x - o.x, i.y - o.y),
        _ => (0, 0),
    }
}

/// Where the flyout goes on `mon`, in physical pixels: the corner next to the taskbar's tray end,
/// inside the work area. Returns (x, y, slide) where `slide` is the signed start offset in y.
fn flyout_place(mon: &tauri::Monitor, height: f64, frame: (i32, i32)) -> (i32, i32, i32) {
    let sc = mon.scale_factor();
    let (w, h) = ((FLYOUT_W * sc).round() as i32, (height * sc).round() as i32);
    let margin = (12.0 * sc).round() as i32;
    let (mp, ms) = (mon.position(), mon.size());
    let wa = mon.work_area();
    let (l, t) = (wa.position.x, wa.position.y);
    let (r, mut b) = (l + wa.size.width as i32, t + wa.size.height as i32);
    let (ml, mt, mb) = (mp.x, mp.y, mp.y + ms.height as i32);
    if l == ml && t == mt && b == mb && r == ml + ms.width as i32 {
        b -= (48.0 * sc) as i32; // auto-hidden taskbar: keep clear of where it pops up
    }
    let taskbar_top = t > mt;
    let taskbar_left = l > ml;
    let x = if taskbar_left { l + margin } else { r - w - margin } - frame.0;
    let y = if taskbar_top { t + margin } else { b - h - margin } - frame.1;
    let slide = ((36.0 * sc) as i32) * if taskbar_top { -1 } else { 1 };
    (x, y, slide)
}

fn tray_image(enabled: bool) -> Image<'static> {
    let img = Image::from_bytes(TRAY_PNG).expect("tray icon");
    let (w, h) = (img.width(), img.height());
    let mut rgba = img.rgba().to_vec();
    if !enabled {
        for px in rgba.chunks_mut(4) {
            px[3] = (px[3] as f32 * 0.4) as u8;
        }
    }
    Image::new_owned(rgba, w, h)
}

fn update_tray(app: &AppHandle, enabled: bool) {
    let st = app.state::<AppState>();
    if let Some(t) = st.tray.lock().unwrap().as_ref() {
        let _ = t.set_icon(Some(tray_image(enabled)));
        let _ = t.set_tooltip(Some(if enabled { "DPDFNet Denoiser: шумоподавление включено" } else { "DPDFNet Denoiser: выключено" }));
    }
    if let Some(c) = st.tray_check.lock().unwrap().as_ref() {
        let _ = c.set_checked(enabled);
    }
}

/// One instance per user session; a second launch asks the first one to show its window
/// (or, with `--flyout`, to toggle the tray flyout).
fn single_instance() -> bool {
    unsafe {
        let _m = CreateMutexW(None, false, w!("Local\\DpdfDenoiser.ui"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let name = if std::env::args().any(|a| a == "--flyout") { w!("Local\\DpdfDenoiser.ui.flyout") } else { w!("Local\\DpdfDenoiser.ui.show") };
            if let Ok(e) = OpenEventW(EVENT_MODIFY_STATE, false, name) {
                let _ = SetEvent(e);
            }
            return false;
        }
        std::mem::forget(_m);
        true
    }
}

fn main() {
    if !single_instance() {
        return;
    }
    if !webview2::ensure("Для окна шумодава") {
        return;
    }
    let tray_only = std::env::args().any(|a| a == "--tray");
    let settings = Settings::load();
    let policy_data = Arc::new(RwLock::new((settings.mix, settings.mics.clone())));

    let app = tauri::Builder::default()
        .manage(AppState {
            settings: Mutex::new(settings),
            engine: Mutex::new(Engine::stopped()),
            shared: Mutex::new(None),
            flyout_hidden_at: Mutex::new(Instant::now() - Duration::from_secs(1)),
            tray: Mutex::new(None),
            tray_check: Mutex::new(None),
            devices: Mutex::new(Vec::new()),
            policy: policy_data,
            flyout_h: Mutex::new(460.0),
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            set_enabled,
            set_mic,
            set_model,
            flyout_height,
            open_devices,
            set_autostart,
            list_devices,
            install_device,
            uninstall_device,
            open_main,
            open_log,
            quit
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let enabled = app.state::<AppState>().settings.lock().unwrap().enabled;
            if enabled {
                apply_enabled(&handle, true);
            }
            {
                let h = handle.clone();
                std::thread::spawn(move || {
                    let _ = refresh_devices(&h);
                });
            }

            let open = MenuItem::with_id(app, "open", "Открыть окно", true, None::<&str>)?;
            let toggle = CheckMenuItem::with_id(app, "toggle", "Шумоподавление", true, enabled, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let exit = MenuItem::with_id(app, "quit", "Выход", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &toggle, &sep, &exit])?;
            let tray = TrayIconBuilder::with_id("main")
                .icon(tray_image(enabled))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        toggle_flyout(tray.app_handle());
                    }
                })
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => show_main(app),
                    "toggle" => {
                        let on = !app.state::<AppState>().settings.lock().unwrap().enabled;
                        apply_enabled(app, on);
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            {
                let st = app.state::<AppState>();
                *st.tray.lock().unwrap() = Some(tray);
                *st.tray_check.lock().unwrap() = Some(toggle);
            }
            update_tray(&handle, enabled);

            if let Some(f) = app.get_webview_window("flyout") {
                round_corners(&f);
                let h = handle.clone();
                let f2 = f.clone();
                f.on_window_event(move |e| {
                    if let WindowEvent::Focused(false) = e {
                        hide_flyout(&h, &f2);
                    }
                });
            }
            if let Some(m) = app.get_webview_window("main") {
                let m2 = m.clone();
                m.on_window_event(move |e| {
                    if let WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        let _ = m2.hide();
                    }
                });
                if !tray_only {
                    let _ = m.show();
                }
            }

            // a second launch signals us to show the main window or the flyout
            // ... and the setup signals ".quit" before replacing or removing our files
            for (name, what) in [(w!("Local\\DpdfDenoiser.ui.show"), 0), (w!("Local\\DpdfDenoiser.ui.flyout"), 1), (w!("Local\\DpdfDenoiser.ui.quit"), 2)] {
                let h = handle.clone();
                let name = windows_core::HSTRING::from(unsafe { name.to_string() }.unwrap_or_default());
                std::thread::spawn(move || unsafe {
                    let Ok(ev) = CreateEventW(None, false, false, &name) else { return };
                    loop {
                        WaitForSingleObject(ev, INFINITE);
                        let h2 = h.clone();
                        let _ = h.run_on_main_thread(move || match what {
                            0 => show_main(&h2),
                            1 => toggle_flyout(&h2),
                            _ => h2.exit(0),
                        });
                    }
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("tauri app");

    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            if code.is_none() {
                api.prevent_exit(); // windows hidden, keep living in the tray
            }
        }
        RunEvent::Exit => {
            let st = app.state::<AppState>();
            st.engine.lock().unwrap().stop();
        }
        _ => {}
    });
}
