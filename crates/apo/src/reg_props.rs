//! `APO_REG_PROPERTIES` returned by `GetRegistrationProperties`.
//! Must agree with what apo-ctl writes under `AudioEngine\AudioProcessingObjects`.

use windows::Win32::Media::Audio::Apo::{APO_FLAG_DEFAULT, APO_REG_PROPERTIES, IAudioProcessingObject};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows_core::Interface;

pub const FRIENDLY_NAME: &str = "Denoiser APO (DPDFNet)";
pub const COPYRIGHT: &str = "Apache-2.0";

/// CoTaskMemAlloc'd; the caller (audio engine) frees it.
pub fn alloc() -> Option<*mut APO_REG_PROPERTIES> {
    unsafe {
        let p = CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) as *mut APO_REG_PROPERTIES;
        if p.is_null() {
            return None;
        }
        let mut r: APO_REG_PROPERTIES = core::mem::zeroed();
        r.clsid = crate::CLSID_DENOISER_APO;
        r.Flags = APO_FLAG_DEFAULT;
        copy_w(&mut r.szFriendlyName, FRIENDLY_NAME);
        copy_w(&mut r.szCopyrightInfo, COPYRIGHT);
        r.u32MajorVersion = 1;
        r.u32MinorVersion = 0;
        r.u32MinInputConnections = 1;
        r.u32MaxInputConnections = 1;
        r.u32MinOutputConnections = 1;
        r.u32MaxOutputConnections = 1;
        r.u32MaxInstances = u32::MAX;
        r.u32NumAPOInterfaces = 1;
        r.iidAPOInterfaceList[0] = IAudioProcessingObject::IID;
        p.write(r);
        Some(p)
    }
}

fn copy_w(dst: &mut [u16; 256], s: &str) {
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(255)) {
        *d = c;
    }
}
