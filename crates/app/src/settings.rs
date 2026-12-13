//! User settings (%APPDATA%\dpdfnet-denoiser\settings.json) and the autostart entry.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegGetValueW, RRF_RT_REG_SZ, RegSetKeyValueW};
use windows_core::w;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct MicSettings {
    pub enabled: bool,
    pub mix: f32,
}

impl Default for MicSettings {
    fn default() -> Self {
        Self { enabled: true, mix: 1.0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Master switch: off stops the engine, every microphone passes through untouched.
    pub enabled: bool,
    /// Strength for microphones without their own entry yet.
    pub mix: f32,
    /// "dpdfnet2" (light) or "dpdfnet8" (quality)
    pub model: String,
    /// Per microphone, keyed by endpoint id "{guid}" in lower case.
    pub mics: std::collections::BTreeMap<String, MicSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: true, mix: 1.0, model: "dpdfnet2".into(), mics: Default::default() }
    }
}

impl Settings {
    pub fn mic(&self, id: &str) -> MicSettings {
        self.mics.get(id).cloned().unwrap_or(MicSettings { enabled: true, mix: self.mix })
    }
    pub fn mic_mut(&mut self, id: &str) -> &mut MicSettings {
        let d = MicSettings { enabled: true, mix: self.mix };
        self.mics.entry(id.to_lowercase()).or_insert(d)
    }
}

fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("dpdfnet-denoiser").join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, serde_json::to_string_pretty(self).unwrap_or_default());
    }
}

const RUN_KEY: &windows_core::PCWSTR = &w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: &windows_core::PCWSTR = &w!("DPDFNet Denoiser");

pub fn autostart() -> bool {
    let mut cb = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, *RUN_KEY, *RUN_VALUE, RRF_RT_REG_SZ, None, None, Some(&mut cb)).is_ok() }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    unsafe {
        if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\" --tray", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, *RUN_KEY, *RUN_VALUE, REG_SZ.0, Some(wide.as_ptr() as *const _), (wide.len() * 2) as u32)
                .ok()
                .map_err(|e| e.to_string())
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, *RUN_KEY, *RUN_VALUE);
            if r.is_ok() || r == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(format!("{r:?}")) }
        }
    }
}
