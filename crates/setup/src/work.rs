//! The admin part of installing and uninstalling, run in an elevated copy of the setup:
//! `dpdfnet-setup --elevated install|uninstall JOB.json PROGRESS.txt`.
//! Progress goes to PROGRESS.txt as "percent<TAB>text" lines; a failure ends with "ERR<TAB>text".

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ};
use windows::Win32::UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_Windows};

use crate::sys::{self, MARKER, PRODUCT, UNINSTALL_KEY};
use crate::{payload, reg};

pub const DEV_DLL_DIR: &str = r"C:\Program Files\Denoiser";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MicChoice {
    pub id: String,
    pub composite: bool,
    pub want: bool,
    pub installed: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub path: String,
    #[serde(default)]
    pub mics: Vec<MicChoice>,
    #[serde(default)]
    pub remove_data: bool,
}

struct Progress(std::fs::File);

impl Progress {
    fn warn(&mut self, what: &str) {
        let _ = writeln!(self.0, "WARN\t{what}");
        let _ = self.0.flush();
    }

    fn say(&mut self, pct: u32, text: &str) {
        let _ = writeln!(self.0, "{pct}\t{text}");
        let _ = self.0.flush();
    }
}

pub fn elevated(action: &str, job: &str, progress: &str) -> i32 {
    let Ok(f) = std::fs::OpenOptions::new().append(true).create(true).open(progress) else { return 3 };
    let mut p = Progress(f);
    let r = std::fs::read_to_string(job)
        .map_err(|e| e.to_string())
        .and_then(|s| serde_json::from_str::<Job>(&s).map_err(|e| e.to_string()))
        .and_then(|job| match action {
            "install" => install(&job, &mut p),
            "uninstall" => uninstall(&job, &mut p),
            "compat" => compat(&job, &mut p),
            _ => Err(format!("unknown action {action}")),
        });
    match r {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(p.0, "ERR\t{e}");
            1
        }
    }
}

/// Where the program may go: an absolute path below a drive root, outside Windows, that is new,
/// empty, or an earlier install of ours (we lock its permissions down, so never a random folder).
pub fn check_dir(path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path.trim());
    if !p.is_absolute() || p.to_string_lossy().starts_with(r"\\") {
        return Err("Укажите полный путь на диске, например C:\\Program Files\\DPDFNet Denoiser".into());
    }
    if p.components().count() < 3 {
        return Err("Нельзя ставить прямо в корень диска: выберите папку".into());
    }
    if let Some(win) = sys::known_folder(&FOLDERID_Windows) {
        let (pl, wl) = (p.to_string_lossy().to_lowercase(), win.to_string_lossy().to_lowercase());
        if pl == wl || pl.starts_with(&(wl.trim_end_matches('\\').to_string() + "\\")) {
            return Err("Нельзя ставить в папку Windows".into());
        }
    }
    if p.is_file() {
        return Err("По этому пути лежит файл".into());
    }
    if p.is_dir() && !p.join(MARKER).exists() && std::fs::read_dir(&p).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err("Папка не пустая. Выберите пустую или новую".into());
    }
    Ok(p)
}

fn apo_ctl(dir: &Path, args: &[&str]) -> Result<String, String> {
    sys::run_hidden(&dir.join("apo-ctl.exe"), args)
}

fn install(job: &Job, p: &mut Progress) -> Result<(), String> {
    p.say(2, "Подготовка папки");
    let dir = check_dir(&job.path)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // audiodg (LOCAL SERVICE, app-container aware) loads our DLL from here: only admins may write.
    let d = dir.to_string_lossy().to_string();
    let acl = sys::run_hidden(
        Path::new("icacls"),
        &[
            &d,
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            "*S-1-5-32-545:(OI)(CI)RX",
            "*S-1-5-19:(OI)(CI)RX",
            "*S-1-15-2-1:(OI)(CI)RX",
            "*S-1-15-2-2:(OI)(CI)RX",
            "/Q",
        ],
    );
    acl.map_err(|e| format!("права на папку: {e}"))?;

    let files = payload::entries();
    if files.is_empty() {
        return Err("в установщике нет файлов программы".into());
    }
    let total: u64 = files.iter().map(|e| e.size).sum::<u64>().max(1);
    let mut done = 0u64;
    for e in &files {
        p.say(5 + (done * 60 / total) as u32, &format!("Копирую {}", e.name));
        let dst = dir.join(e.name);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|x| x.to_string())?;
        }
        let data = e.unpack()?;
        if std::fs::write(&dst, &data).is_err() {
            // still mapped (the APO DLL inside audiodg): move it aside, it goes at the next reboot
            let old = dst.with_extension(format!("old-{}", std::process::id()));
            std::fs::rename(&dst, &old).map_err(|x| format!("{} занят: {x}", e.name))?;
            sys::schedule_delete(&old);
            std::fs::write(&dst, &data).map_err(|x| format!("{}: {x}", e.name))?;
        }
        done += e.size;
    }
    // the uninstaller is this very program
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    std::fs::copy(&me, dir.join("uninstall.exe")).map_err(|e| format!("uninstall.exe: {e}"))?;
    std::fs::write(dir.join(MARKER), format!("{{\"version\":\"{}\"}}", env!("CARGO_PKG_VERSION"))).map_err(|e| e.to_string())?;

    p.say(68, "Регистрирую шумодав в Windows");
    apo_ctl(&dir, &["register"]).map_err(|e| format!("регистрация: {e}"))?;

    let changes: Vec<&MicChoice> = job.mics.iter().filter(|m| m.want != m.installed).collect();
    for (i, m) in changes.iter().enumerate() {
        p.say(72 + (i * 14 / changes.len().max(1)) as u32, if m.want { "Встраиваю в микрофон" } else { "Убираю из микрофона" });
        let r = if m.want {
            let slot = if m.composite { "cefx" } else { "efx" };
            apo_ctl(&dir, &["install", "--endpoint", &m.id, "--slot", slot, "--modes", "default,communications,speech,raw", "--no-restart"])
        } else {
            apo_ctl(&dir, &["uninstall", "--endpoint", &m.id, "--no-restart"])
        };
        r.map_err(|e| format!("микрофон {}: {e}", m.id))?;
    }

    p.say(88, "Ярлык в меню «Пуск»");
    if let Some(progs) = sys::known_folder(&FOLDERID_CommonPrograms) {
        sys::create_shortcut(&progs.join(format!("{PRODUCT}.lnk")), &dir.join(sys::APP_EXE), "", "Шумоподавление микрофона")?;
    }

    p.say(90, "Запись в «Приложения»");
    let (k, _) = reg::open_write(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, false)?;
    let size_kb = (total / 1024) as u32;
    let uninst = dir.join("uninstall.exe");
    for (n, v) in [
        ("DisplayName", PRODUCT.to_string()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").to_string()),
        ("Publisher", "Mindal1ka".to_string()),
        ("InstallLocation", d.clone()),
        ("DisplayIcon", dir.join(sys::APP_EXE).display().to_string()),
        ("UninstallString", format!("\"{}\" --uninstall", uninst.display())),
        ("QuietUninstallString", format!("\"{}\" --uninstall", uninst.display())),
        ("URLInfoAbout", "https://github.com/Mindal1ka/dpdfnet-denoiser".to_string()),
    ] {
        reg::set(&k, n, REG_SZ, &reg::sz(&v))?;
    }
    reg::set(&k, "EstimatedSize", REG_DWORD, &reg::dword(size_kb))?;
    reg::set(&k, "NoModify", REG_DWORD, &reg::dword(1))?;
    reg::set(&k, "NoRepair", REG_DWORD, &reg::dword(1))?;

    // a development build deployed the DLL to a fixed folder before; it is unused now
    let dev = Path::new(DEV_DLL_DIR);
    if dev != dir && dev.is_dir() {
        let only_dll = std::fs::read_dir(dev)
            .map(|rd| rd.flatten().all(|e| e.file_name().to_string_lossy().to_lowercase().starts_with("denoiser_apo.dll")))
            .unwrap_or(false);
        if only_dll {
            sys::remove_tree(dev);
        }
    }

    p.say(94, "Перезапускаю звук Windows");
    apo_ctl(&dir, &["restart-audio"]).map_err(|e| format!("перезапуск звука: {e}"))?;
    if let Some(m) = job.mics.iter().find(|m| m.want) {
        p.say(97, "Проверяю, что Windows подхватила шумодав");
        if verify_loaded(&dir, &m.id) == Some(false) {
            p.warn("not-loaded");
        }
    }
    p.say(100, "Готово");
    Ok(())
}

const APO_LOG: &str = r"C:\ProgramData\Denoiser\apo.log";

/// Opens the microphone for a second and looks for the APO in its log. None when that test
/// itself could not run (mic busy, privacy settings), so nothing can be said.
fn verify_loaded(dir: &Path, endpoint: &str) -> Option<bool> {
    let before = std::fs::metadata(APO_LOG).map(|m| m.len()).unwrap_or(0);
    apo_ctl(dir, &["capture", "--endpoint", endpoint, "--secs", "1"]).ok()?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    let log = std::fs::read(APO_LOG).unwrap_or_default();
    let new = String::from_utf8_lossy(log.get(before as usize..).unwrap_or(&[])).to_string();
    Some(new.contains("Initialize") || new.contains("DllGetClassObject"))
}

/// Some systems only let signed effects into the audio engine. With the user's consent, lift
/// that (HKLM\...\Audio\DisableProtectedAudioDG = 1) and test again.
fn compat(job: &Job, p: &mut Progress) -> Result<(), String> {
    let dir = PathBuf::from(&job.path);
    if !dir.join(MARKER).exists() {
        return Err(format!("{} не похожа на папку программы", dir.display()));
    }
    p.say(20, "Разрешаю неподписанные эффекты");
    apo_ctl(&dir, &["protected-dg", "on"]).map_err(|e| format!("параметр аудиослужбы: {e}"))?;
    p.say(50, "Перезапускаю звук Windows");
    apo_ctl(&dir, &["restart-audio"]).map_err(|e| format!("перезапуск звука: {e}"))?;
    if let Some(m) = job.mics.iter().find(|m| m.want) {
        p.say(80, "Проверяю ещё раз");
        if verify_loaded(&dir, &m.id) == Some(false) {
            p.warn("not-loaded");
        }
    }
    p.say(100, "Готово");
    Ok(())
}

fn uninstall(job: &Job, p: &mut Progress) -> Result<(), String> {
    let dir = PathBuf::from(&job.path);
    // never delete a folder that is not ours
    if !dir.is_absolute() || !dir.join(MARKER).exists() || dir.components().count() < 3 {
        return Err(format!("{} не похожа на папку программы", dir.display()));
    }
    p.say(10, "Убираю шумодав из микрофонов");
    if dir.join("apo-ctl.exe").exists() {
        apo_ctl(&dir, &["uninstall", "--all"]).map_err(|e| format!("микрофоны: {e}"))?;
    }
    p.say(60, "Удаляю файлы");
    if let Some(progs) = sys::known_folder(&FOLDERID_CommonPrograms) {
        let _ = std::fs::remove_file(progs.join(format!("{PRODUCT}.lnk")));
    }
    let _ = reg::delete_tree(HKEY_LOCAL_MACHINE, UNINSTALL_KEY);
    sys::remove_tree(&dir);
    if job.remove_data {
        p.say(85, "Удаляю журнал и резервные копии");
        let _ = reg::delete_tree(HKEY_LOCAL_MACHINE, r"SOFTWARE\Denoiser");
        sys::remove_tree(Path::new(r"C:\ProgramData\Denoiser"));
    }
    // this copy of the uninstaller runs from %TEMP%
    if let Ok(me) = std::env::current_exe() {
        sys::schedule_delete(&me);
    }
    p.say(100, "Готово");
    Ok(())
}
