//! apo-ctl — install the APO on a capture endpoint, roll it back, test and inspect it.
//!
//!   apo-ctl list
//!   apo-ctl devices            (JSON, for the tray app)
//!   apo-ctl selftest [--dll PATH]
//!   apo-ctl linktest IN.wav OUT.wav [--frames 480] [--dll PATH] [--fast]   (APO in-process vs a running engine)
//!   apo-ctl install --endpoint ID --slot SLOT [--modes default,communications,speech,raw] [--dll PATH] [--no-restart]
//!   apo-ctl uninstall [--endpoint ID | --all] [--no-restart]
//!   apo-ctl deploy [--dll PATH] [--no-restart]   (replace the installed DLL only)
//!   apo-ctl register [--dll PATH]   (register the COM class/APO only; used by the setup)
//!   apo-ctl mix 0..1           (denoise amount on every live engine slot)
//!   apo-ctl slot N on|off      (switch one live slot's processing, as the app does per microphone)
//!   apo-ctl gain DB            (audible marker; 0 = off; applied on next stream start)
//!   apo-ctl status
//!   apo-ctl capture --endpoint ID [--secs 3] [--raw] [--comms] [--out F.wav]   (open a stream, report levels)
//!   apo-ctl log [N]
//!   apo-ctl restart-audio
//!   apo-ctl protected-dg on|off|show   (HKLM ...\Audio\DisableProtectedAudioDG)
//!
//! Slots: lfx(,1) gfx(,2) sfx(,5) mfx(,6) efx(,7) — single CLSID, the original is backed up and replaced;
//!        csfx(,13) cmfx(,14) cefx(,15) — composite (Windows 11) lists, our CLSID is prepended, vendor APOs stay.

mod capture;
mod reg;
mod linktest;
mod selftest;

use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::System::Registry::*;
use windows_core::GUID;

pub const CLSID: GUID = GUID::from_u128(0x15840f45_f5a1_49b4_9770_7c907a2e3c19);
const CLSID_STR: &str = "{15840f45-f5a1-49b4-9770-7c907a2e3c19}";

const MMDEV_CAPTURE: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";
const FX_KEY: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}";
const MODES_KEY: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b}";
const OUR_KEY: &str = r"SOFTWARE\Denoiser";
/// Where a development build deploys the DLL. An installed copy (a `.installed` marker next to
/// apo-ctl.exe, written by the setup) uses the DLL in its own folder instead.
const DEV_INSTALL_DIR: &str = r"C:\Program Files\Denoiser";
const DATA_DIR: &str = r"C:\ProgramData\Denoiser";
const LOG_PATH: &str = r"C:\ProgramData\Denoiser\apo.log";
const ABSENT: &str = "__absent";

const MODES: &[(&str, &str)] = &[
    ("default", "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}"),
    ("raw", "{9E90EA20-B493-4FD1-A1A8-7E1361A956CF}"),
    ("communications", "{98951333-B9CD-48B1-A0A3-FF40682D73F7}"),
    ("speech", "{FC1CFC9B-B9D6-4CFA-B5E0-4BB2166878B2}"),
    ("notification", "{9CF2A70B-F377-403B-BD6B-360863E0355C}"),
    ("media", "{4780004E-7133-41D8-8C74-660DADD2C0EE}"),
    ("movie", "{B26FEB0D-EC94-477C-9494-D1AB8E753F6E}"),
    ("far_field_speech", "{28941CBA-3BE6-4A78-9A76-30FD91559B64}"),
];

struct Slot {
    name: &'static str,
    fx_index: u32,
    modes_index: Option<u32>,
    composite: bool,
}

const SLOTS: &[Slot] = &[
    Slot { name: "lfx", fx_index: 1, modes_index: None, composite: false },
    Slot { name: "gfx", fx_index: 2, modes_index: None, composite: false },
    Slot { name: "sfx", fx_index: 5, modes_index: Some(5), composite: false },
    Slot { name: "mfx", fx_index: 6, modes_index: Some(6), composite: false },
    Slot { name: "efx", fx_index: 7, modes_index: Some(7), composite: false },
    Slot { name: "csfx", fx_index: 13, modes_index: Some(5), composite: true },
    Slot { name: "cmfx", fx_index: 14, modes_index: Some(6), composite: true },
    Slot { name: "cefx", fx_index: 15, modes_index: Some(7), composite: true },
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("list") => list(),
        Some("selftest") => {
            let dll = opt(&args, "--dll").map(PathBuf::from).unwrap_or_else(default_dll);
            println!("selftest {}", dll.display());
            selftest::run(&dll.to_string_lossy()).map(|_| println!("selftest PASSED"))
        }
        Some("linktest") => (|| {
            let dll = opt(&args, "--dll").map(PathBuf::from).unwrap_or_else(default_dll);
            let frames = opt(&args, "--frames").and_then(|s| s.parse().ok()).unwrap_or(480);
            let (i, o) = (args.get(1).ok_or("IN.wav")?, args.get(2).ok_or("OUT.wav")?);
            linktest::run(&dll.to_string_lossy(), i, o, frames, args.iter().any(|a| a == "--fast"))
        })(),
        Some("register") => (|| {
            // register the COM class / APO for the DLL (in place for an installed copy), no endpoints
            require_admin()?;
            let src = opt(&args, "--dll").map(PathBuf::from).unwrap_or_else(default_dll);
            let dll = deploy_dll(&src)?;
            prepare_data_dir()?;
            register_com(&dll)
        })(),
        Some("deploy") => (|| {
            require_admin()?;
            let src = opt(&args, "--dll").map(PathBuf::from).unwrap_or_else(default_dll);
            deploy_dll(&src)?;
            if args.iter().any(|a| a == "--no-restart") { Ok(()) } else { restart_audio() }
        })(),
        Some("mix") => (|| {
            let m: f32 = args.get(1).and_then(|s| s.parse().ok()).filter(|m: &f32| (0.0..=1.0).contains(m)).ok_or("usage: apo-ctl mix 0..1")?;
            let sh = ipc::os::Shared::open().map_err(|e| format!("engine not running ({e})"))?;
            sh.header().mix_bits.store(m.to_bits(), core::sync::atomic::Ordering::Relaxed);
            for s in &sh.header().slots {
                s.mix_bits.store(m.to_bits(), core::sync::atomic::Ordering::Relaxed);
            }
            println!("mix = {m}");
            Ok(())
        })(),
        Some("slot") => (|| {
            // debugging: switch one live slot's processing off/on, like the app does per microphone
            let n: usize = args.get(1).and_then(|s| s.parse().ok()).filter(|&n| n < ipc::SLOTS).ok_or("usage: apo-ctl slot N on|off")?;
            let on = match args.get(2).map(String::as_str) {
                Some("on") => true,
                Some("off") => false,
                _ => return Err("usage: apo-ctl slot N on|off".into()),
            };
            let sh = ipc::os::Shared::open().map_err(|e| format!("no shared section ({e})"))?;
            sh.header().slots[n].disabled.store(!on as u32, core::sync::atomic::Ordering::Relaxed);
            println!("slot {n} {}", if on { "on" } else { "off" });
            Ok(())
        })(),
        Some("devices") => devices_json(),
        Some("install") => install(&args),
        Some("uninstall") => uninstall(&args),
        Some("gain") => gain(&args),
        Some("status") => status(),
        Some("capture") => (|| {
            let ep = resolve_endpoint(&opt(&args, "--endpoint").ok_or("--endpoint ID required")?)?;
            let o = capture::Opts {
                secs: opt(&args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(3.0),
                raw: flag(&args, "--raw"),
                comms: flag(&args, "--comms"),
                out: opt(&args, "--out"),
            };
            capture::run(&ep.id, &o)
        })(),
        Some("log") => show_log(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(40)),
        Some("restart-audio") => restart_audio(),
        Some("protected-dg") => protected_dg(args.get(1).map(String::as_str).unwrap_or("show")),
        _ => {
            eprintln!("{}", include_str!("main.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| l.trim_start_matches("//!")).collect::<Vec<_>>().join("\n"));
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}
fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn installed_copy() -> bool {
    std::env::current_exe().map(|e| e.with_file_name(".installed").exists()).unwrap_or(false)
}

fn install_dir() -> PathBuf {
    if installed_copy() {
        std::env::current_exe().unwrap_or_default().parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        PathBuf::from(DEV_INSTALL_DIR)
    }
}

fn default_dll() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("denoiser_apo.dll")
}

fn is_admin() -> bool {
    Command::new("net").arg("session").output().map(|o| o.status.success()).unwrap_or(false)
}

fn require_admin() -> reg::Res<()> {
    if is_admin() { Ok(()) } else { Err("this command needs an elevated (Administrator) terminal".into()) }
}

// ---- endpoints --------------------------------------------------------------------------------

struct Endpoint {
    id: String,
    state: u32,
    name: String,
}

fn endpoints() -> reg::Res<Vec<Endpoint>> {
    let root = reg::open_read(HKEY_LOCAL_MACHINE, MMDEV_CAPTURE)?.ok_or("no capture endpoints")?;
    let mut out = Vec::new();
    for id in reg::subkeys(&root)? {
        let path = format!(r"{MMDEV_CAPTURE}\{id}");
        let Some(k) = reg::open_read(HKEY_LOCAL_MACHINE, &path)? else { continue };
        let state = reg::get(&k, "DeviceState")?.and_then(|v| v.data.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))).unwrap_or(0);
        let mut name = String::new();
        if let Some(p) = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{path}\Properties"))? {
            let desc = reg::get(&p, "{a45c254e-df1c-4efd-8020-67d146a850e0},2")?.and_then(|v| reg::as_string(&v)).unwrap_or_default();
            let iface = reg::get(&p, "{b3f8fa53-0004-438e-9003-51a46e139bfc},6")?.and_then(|v| reg::as_string(&v)).unwrap_or_default();
            name = if iface.is_empty() { desc } else { format!("{desc} ({iface})") };
        }
        out.push(Endpoint { id, state, name });
    }
    Ok(out)
}

/// Machine-readable endpoint list for the tray app: active capture endpoints, whether we are
/// installed on them, and whether the driver uses composite (Windows 11) effect lists.
fn devices_json() -> reg::Res<()> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut items = Vec::new();
    for e in endpoints()? {
        if e.state != 1 {
            continue;
        }
        let installed = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{OUR_KEY}\Backup\{}", e.id))?.is_some();
        let composite = match reg::open_read(HKEY_LOCAL_MACHINE, &fx_path(&e.id))? {
            Some(k) => reg::get(&k, &format!("{FX_KEY},15"))?.is_some(),
            None => false,
        };
        items.push(format!(r#"{{"id":"{}","name":"{}","installed":{installed},"composite":{composite}}}"#, esc(&e.id), esc(&e.name)));
    }
    println!("[{}]", items.join(","));
    Ok(())
}

fn fx_path(id: &str) -> String {
    format!(r"{MMDEV_CAPTURE}\{id}\FxProperties")
}

fn resolve_endpoint(sel: &str) -> reg::Res<Endpoint> {
    let all = endpoints()?;
    let sel_l = sel.to_lowercase();
    let mut m: Vec<Endpoint> = all.into_iter().filter(|e| e.id.to_lowercase().contains(&sel_l.trim_matches(|c| c == '{' || c == '}').to_string())).collect();
    match m.len() {
        1 => Ok(m.remove(0)),
        0 => Err(format!("no capture endpoint matches '{sel}' (see `apo-ctl list`)")),
        _ => Err(format!("'{sel}' matches several endpoints; give more of the id")),
    }
}

fn is_fx_value(name: &str) -> bool {
    let l = name.to_lowercase();
    l.starts_with(FX_KEY) || l.starts_with(MODES_KEY)
}

fn list() -> reg::Res<()> {
    for e in endpoints()? {
        if e.state != 1 {
            continue;
        }
        println!("{}  {}", e.id, e.name);
        match reg::open_read(HKEY_LOCAL_MACHINE, &fx_path(&e.id))? {
            None => println!("    (no FxProperties key)"),
            Some(k) => {
                let mut vals: Vec<_> = reg::values(&k)?.into_iter().filter(|v| is_fx_value(&v.name)).collect();
                vals.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                if vals.is_empty() {
                    println!("    (no effect values)");
                }
                for v in vals {
                    let slot = describe_value(&v.name);
                    let mut s = reg::decode(&v);
                    for (n, g) in MODES {
                        s = s.replace(g, &n.to_uppercase());
                    }
                    s = s.replace(&CLSID_STR.to_uppercase(), "<DENOISER>").replace(CLSID_STR, "<DENOISER>");
                    println!("    {:<48} {:<22} {}", v.name, slot, s);
                }
            }
        }
        if let Some(b) = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{OUR_KEY}\Backup\{}", e.id))? {
            let n = reg::values(&b)?.len();
            println!("    [denoiser installed here; backup has {n} entries]");
        }
    }
    Ok(())
}

fn describe_value(name: &str) -> String {
    let l = name.to_lowercase();
    let idx: u32 = l.rsplit(',').next().and_then(|s| s.parse().ok()).unwrap_or(999);
    if l.starts_with(FX_KEY) {
        match idx {
            0 => "Association".into(),
            1 => "LFX (PreMix)".into(),
            2 => "GFX (PostMix)".into(),
            3 => "UI".into(),
            5 => "SFX".into(),
            6 => "MFX".into(),
            7 => "EFX".into(),
            8..=10 => "KWD fx".into(),
            13 => "Composite SFX".into(),
            14 => "Composite MFX".into(),
            15 => "Composite EFX".into(),
            16..=18 => "Composite KWD fx".into(),
            19 | 20 => "Composite offload fx".into(),
            _ => format!("fx #{idx}"),
        }
    } else {
        match idx {
            5 => "SFX modes".into(),
            6 => "MFX modes".into(),
            7 => "EFX modes".into(),
            _ => format!("modes #{idx}"),
        }
    }
}

// ---- install / uninstall ----------------------------------------------------------------------

fn install(args: &[String]) -> reg::Res<()> {
    require_admin()?;
    let ep = resolve_endpoint(&opt(args, "--endpoint").ok_or("--endpoint ID required")?)?;
    let slot_name = opt(args, "--slot").ok_or("--slot required: lfx|gfx|sfx|mfx|efx|csfx|cmfx|cefx")?;
    let slot = SLOTS.iter().find(|s| s.name == slot_name).ok_or(format!("unknown slot {slot_name}"))?;
    let modes: Option<Vec<String>> = opt(args, "--modes").map(|m| {
        m.split(',').filter_map(|n| MODES.iter().find(|(k, _)| *k == n.trim().to_lowercase()).map(|(_, g)| g.to_string())).collect()
    });
    let src = opt(args, "--dll").map(PathBuf::from).unwrap_or_else(default_dll);
    if !src.exists() {
        return Err(format!("DLL not found: {}", src.display()));
    }
    reg::enable_privileges(&["SeRestorePrivilege", "SeBackupPrivilege"])?;

    println!("endpoint: {} {}", ep.id, ep.name);
    let dll = deploy_dll(&src)?;
    prepare_data_dir()?;
    register_com(&dll)?;
    export_backup(&ep.id)?;

    let (fx, created) = reg::open_write(HKEY_LOCAL_MACHINE, &fx_path(&ep.id), true)?;
    if created {
        println!("created FxProperties key");
    }
    let (bk, _) = reg::open_write(HKEY_LOCAL_MACHINE, &format!(r"{OUR_KEY}\Backup\{}", ep.id), false)?;

    let fx_name = format!("{FX_KEY},{}", slot.fx_index);
    backup_value(&fx, &bk, &fx_name)?;
    if slot.composite {
        let mut list = reg::get(&fx, &fx_name)?.map(|v| reg::decode_multi(&v.data)).unwrap_or_default();
        list.retain(|g| !g.eq_ignore_ascii_case(CLSID_STR));
        list.insert(0, CLSID_STR.to_uppercase());
        reg::set(&fx, &fx_name, REG_MULTI_SZ, &reg::multi_sz(&list))?;
        println!("{fx_name} = {}", list.join(" | "));
    } else {
        reg::set(&fx, &fx_name, REG_SZ, &reg::sz(&CLSID_STR.to_uppercase()))?;
        println!("{fx_name} = {CLSID_STR}");
    }

    if let Some(mi) = slot.modes_index {
        let modes_name = format!("{MODES_KEY},{mi}");
        let existing = reg::get(&fx, &modes_name)?;
        let wanted = match (&modes, &existing) {
            (Some(m), _) => Some(m.clone()),
            (None, None) => Some(vec![MODES[0].1.to_string(), MODES[2].1.to_string(), MODES[3].1.to_string()]),
            (None, Some(_)) => None, // keep the driver's list
        };
        if let Some(m) = wanted {
            backup_value(&fx, &bk, &modes_name)?;
            reg::set(&fx, &modes_name, REG_MULTI_SZ, &reg::multi_sz(&m))?;
            println!("{modes_name} = {}", m.join(" | "));
        } else {
            println!("{modes_name} kept as the driver set it");
        }
    }

    // Association (",0") must be present for the legacy LFX/GFX path; it is a KSNODETYPE_ANY guid.
    if matches!(slot.fx_index, 1 | 2) {
        let assoc = format!("{FX_KEY},0");
        if reg::get(&fx, &assoc)?.is_none() {
            backup_value(&fx, &bk, &assoc)?;
            reg::set(&fx, &assoc, REG_SZ, &reg::sz("{00000000-0000-0000-0000-000000000000}"))?;
        }
    }

    if !flag(args, "--no-restart") {
        restart_audio()?;
    }
    println!("\ninstalled. Open any app that records from this mic, then run `apo-ctl log`.");
    Ok(())
}

/// Saves the original value (or the fact that it was absent) once; later installs keep the first original.
fn backup_value(fx: &reg::Key, bk: &reg::Key, name: &str) -> reg::Res<()> {
    let mut absent = reg::get(bk, ABSENT)?.map(|v| reg::decode_multi(&v.data)).unwrap_or_default();
    if reg::get(bk, name)?.is_some() || absent.iter().any(|a| a == name) {
        return Ok(());
    }
    match reg::get(fx, name)? {
        Some(v) => reg::set(bk, name, v.ty, &v.data),
        None => {
            absent.push(name.to_string());
            reg::set(bk, ABSENT, REG_MULTI_SZ, &reg::multi_sz(&absent))
        }
    }
}

fn uninstall(args: &[String]) -> reg::Res<()> {
    require_admin()?;
    reg::enable_privileges(&["SeRestorePrivilege", "SeBackupPrivilege"])?;
    let ids: Vec<String> = if flag(args, "--all") || opt(args, "--endpoint").is_none() {
        match reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{OUR_KEY}\Backup"))? {
            Some(k) => reg::subkeys(&k)?,
            None => vec![],
        }
    } else {
        vec![resolve_endpoint(&opt(args, "--endpoint").unwrap())?.id]
    };
    for id in &ids {
        let bpath = format!(r"{OUR_KEY}\Backup\{id}");
        let Some(bk) = reg::open_read(HKEY_LOCAL_MACHINE, &bpath)? else { continue };
        let (fx, _) = reg::open_write(HKEY_LOCAL_MACHINE, &fx_path(id), true)?;
        for v in reg::values(&bk)? {
            if v.name == ABSENT {
                for n in reg::decode_multi(&v.data) {
                    reg::delete(&fx, &n)?;
                    println!("{id}: removed {n}");
                }
            } else {
                reg::set(&fx, &v.name, v.ty, &v.data)?;
                println!("{id}: restored {} = {}", v.name, reg::decode(&v));
            }
        }
        // Belt and braces: strip our CLSID from any composite list that still has it.
        for v in reg::values(&fx)? {
            if v.ty == REG_MULTI_SZ && is_fx_value(&v.name) {
                let list = reg::decode_multi(&v.data);
                if list.iter().any(|g| g.eq_ignore_ascii_case(CLSID_STR)) {
                    let kept: Vec<String> = list.into_iter().filter(|g| !g.eq_ignore_ascii_case(CLSID_STR)).collect();
                    reg::set(&fx, &v.name, REG_MULTI_SZ, &reg::multi_sz(&kept))?;
                }
            } else if (v.ty == REG_SZ) && reg::decode(&v).eq_ignore_ascii_case(CLSID_STR) {
                reg::delete(&fx, &v.name)?;
            }
        }
        drop(bk);
        reg::delete_tree(HKEY_LOCAL_MACHINE, &bpath)?;
    }
    let left = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"{OUR_KEY}\Backup"))?.map(|k| reg::subkeys(&k).unwrap_or_default().len()).unwrap_or(0);
    if left == 0 {
        unregister_com()?;
    }
    if ids.is_empty() {
        println!("nothing installed");
    } else if !flag(args, "--no-restart") {
        restart_audio()?;
    }
    Ok(())
}

fn deploy_dll(src: &Path) -> reg::Res<PathBuf> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dst = dir.join("denoiser_apo.dll");
    if src.canonicalize().ok() == dst.canonicalize().ok() {
        println!("DLL in place: {}", dst.display());
        return Ok(dst);
    }
    if std::fs::copy(src, &dst).is_err() {
        // audiodg may hold the old DLL: rename it out of the way (allowed while mapped), then copy.
        let old = dst.with_extension(format!("dll.old-{}", std::process::id()));
        std::fs::rename(&dst, &old).map_err(|e| format!("DLL is in use and could not be moved: {e}"))?;
        std::fs::copy(src, &dst).map_err(|e| format!("copy DLL: {e}"))?;
        println!("old DLL was in use; moved to {} (delete it after a reboot)", old.display());
    }
    println!("DLL deployed to {}", dst.display());
    Ok(dst)
}

fn prepare_data_dir() -> reg::Res<()> {
    std::fs::create_dir_all(DATA_DIR).map_err(|e| format!("{DATA_DIR}: {e}"))?;
    // audiodg runs as LOCAL SERVICE: let it append to the diagnostics log.
    let ok = Command::new("icacls").args([DATA_DIR, "/grant", "*S-1-5-19:(OI)(CI)M", "/grant", "*S-1-5-32-545:(OI)(CI)RX", "/Q"]).status().map(|s| s.success()).unwrap_or(false);
    if !ok {
        println!("warning: icacls failed; the APO may not be able to write its log");
    }
    Ok(())
}

fn register_com(dll: &Path) -> reg::Res<()> {
    let clsid_path = format!(r"SOFTWARE\Classes\CLSID\{CLSID_STR}");
    let (k, _) = reg::open_write(HKEY_LOCAL_MACHINE, &clsid_path, false)?;
    reg::set(&k, "", REG_SZ, &reg::sz("Denoiser APO"))?;
    let (k, _) = reg::open_write(HKEY_LOCAL_MACHINE, &format!(r"{clsid_path}\InprocServer32"), false)?;
    reg::set(&k, "", REG_SZ, &reg::sz(&dll.to_string_lossy()))?;
    reg::set(&k, "ThreadingModel", REG_SZ, &reg::sz("Both"))?;

    let (k, _) = reg::open_write(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID_STR}"), false)?;
    reg::set(&k, "FriendlyName", REG_SZ, &reg::sz("Denoiser APO (DPDFNet)"))?;
    reg::set(&k, "Copyright", REG_SZ, &reg::sz("Apache-2.0"))?;
    reg::set(&k, "MajorVersion", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "MinorVersion", REG_DWORD, &reg::dword(0))?;
    reg::set(&k, "Flags", REG_DWORD, &reg::dword(0xE))?; // APO_FLAG_DEFAULT, same as GetRegistrationProperties
    reg::set(&k, "MinInputConnections", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "MaxInputConnections", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "MinOutputConnections", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "MaxOutputConnections", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "MaxInstances", REG_DWORD, &reg::dword(u32::MAX))?;
    reg::set(&k, "NumAPOInterfaces", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "APOInterface0", REG_SZ, &reg::sz("{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}"))?; // IAudioProcessingObject
    println!("COM class and APO registered ({CLSID_STR})");
    Ok(())
}

fn unregister_com() -> reg::Res<()> {
    reg::delete_tree(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Classes\CLSID\{CLSID_STR}"))?;
    reg::delete_tree(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID_STR}"))?;
    println!("COM class and APO registration removed (DLL left in {})", install_dir().display());
    Ok(())
}

fn export_backup(id: &str) -> reg::Res<()> {
    let dir = Path::new(DATA_DIR).join("backup");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let file = dir.join(format!("{}-{stamp}.reg", id.trim_matches(|c| c == '{' || c == '}')));
    let key = format!(r"HKLM\{MMDEV_CAPTURE}\{id}");
    let ok = Command::new("reg").args(["export", &key, &file.to_string_lossy(), "/y"]).output().map(|o| o.status.success()).unwrap_or(false);
    if ok {
        println!("full endpoint backup: {}", file.display());
        Ok(())
    } else {
        Err(format!("reg export of {key} failed; not touching the endpoint"))
    }
}

// ---- misc -------------------------------------------------------------------------------------

fn restart_audio() -> reg::Res<()> {
    require_admin()?;
    println!("restarting Windows Audio service…");
    let ok = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Restart-Service -Name Audiosrv -Force -ErrorAction Stop"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok { Ok(()) } else { Err("could not restart Audiosrv".into()) }
}

fn gain(args: &[String]) -> reg::Res<()> {
    require_admin()?;
    let db: i32 = args.get(1).and_then(|s| s.parse().ok()).ok_or("usage: apo-ctl gain DB (e.g. -20, 0 to disable)")?;
    let (k, _) = reg::open_write(HKEY_LOCAL_MACHINE, OUR_KEY, false)?;
    reg::set(&k, "TestGainDb", REG_DWORD, &reg::dword(db as u32))?;
    println!("TestGainDb = {db} dB (takes effect when a stream (re)starts; `apo-ctl restart-audio` forces it)");
    Ok(())
}

pub fn read_gain_db() -> i32 {
    reg::open_read(HKEY_LOCAL_MACHINE, OUR_KEY)
        .ok()
        .flatten()
        .and_then(|k| reg::get(&k, "TestGainDb").ok().flatten())
        .and_then(|v| v.data.get(..4).map(|b| i32::from_le_bytes(b.try_into().unwrap())))
        .map(|d| d.clamp(-60, 20))
        .unwrap_or(0)
}

fn protected_dg(cmd: &str) -> reg::Res<()> {
    const P: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio";
    let show = || -> reg::Res<()> {
        let v = reg::open_read(HKEY_LOCAL_MACHINE, P)?.and_then(|k| reg::get(&k, "DisableProtectedAudioDG").ok().flatten());
        println!("DisableProtectedAudioDG = {}", v.map(|v| reg::decode(&v)).unwrap_or("<not set>".into()));
        Ok(())
    };
    match cmd {
        "show" => show(),
        "on" | "off" => {
            require_admin()?;
            let (k, _) = reg::open_write(HKEY_LOCAL_MACHINE, P, false)?;
            if cmd == "on" {
                reg::set(&k, "DisableProtectedAudioDG", REG_DWORD, &reg::dword(1))?;
            } else {
                reg::delete(&k, "DisableProtectedAudioDG")?;
            }
            show()?;
            println!("restart the audio service (or reboot) for this to apply");
            Ok(())
        }
        _ => Err("usage: apo-ctl protected-dg on|off|show".into()),
    }
}

fn status() -> reg::Res<()> {
    protected_dg("show")?;
    let com = reg::open_read(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Classes\CLSID\{CLSID_STR}\InprocServer32"))?
        .and_then(|k| reg::get(&k, "").ok().flatten())
        .map(|v| reg::decode(&v));
    println!("COM registration: {}", com.unwrap_or("<not registered>".into()));
    println!("TestGainDb: {} dB", read_gain_db());
    let sig = Command::new("powershell")
        .args(["-NoProfile", "-Command", &format!("(Get-AuthenticodeSignature '{}').Status", install_dir().join("denoiser_apo.dll").display())])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("installed DLL signature: {}", if sig.is_empty() { "<no DLL>".into() } else { sig });
    let loaded = Command::new("tasklist").args(["/m", "denoiser_apo.dll", "/fo", "csv", "/nh"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    println!("processes with the DLL loaded: {}", if loaded.starts_with('"') { loaded } else { "none visible (audiodg is usually only visible from an elevated terminal)".into() });
    println!();
    list()
}

fn show_log(n: usize) -> reg::Res<()> {
    match std::fs::read_to_string(LOG_PATH) {
        Ok(s) => {
            let lines: Vec<&str> = s.lines().collect();
            for l in &lines[lines.len().saturating_sub(n)..] {
                println!("{l}");
            }
            Ok(())
        }
        Err(_) => {
            println!("no log at {LOG_PATH} — the APO has not been loaded by audiodg (or could not write there)");
            Ok(())
        }
    }
}
