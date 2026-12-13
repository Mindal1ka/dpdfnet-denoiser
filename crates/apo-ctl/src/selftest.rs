//! Loads the APO DLL into this process and drives it the way the audio engine does:
//! class factory → (aggregated) instance → registration props → Initialize → format
//! negotiation → LockForProcess → APOProcess → UnlockForProcess.

use core::ffi::c_void;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

use windows::Win32::Foundation::{S_OK, HMODULE};
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, Ref, implement, s};

use crate::CLSID;

const IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
pub const MODE_DEFAULT: GUID = GUID::from_u128(0xc18e2f7e_933d_4965_b7d1_1eef228d2af3);

#[implement(IAudioMediaType)]
pub struct MockFormat {
    pub ch: u32,
    pub rate: f32,
}

impl IAudioMediaType_Impl for MockFormat_Impl {
    fn IsCompressedFormat(&self) -> windows_core::Result<BOOL> {
        Ok(false.into())
    }
    fn IsEqual(&self, _other: Ref<IAudioMediaType>) -> windows_core::Result<u32> {
        Ok(0)
    }
    fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
        null_mut()
    }
    fn GetUncompressedAudioFormat(&self, p: *mut UNCOMPRESSEDAUDIOFORMAT) -> windows_core::Result<()> {
        unsafe {
            *p = UNCOMPRESSEDAUDIOFORMAT {
                guidFormatType: IEEE_FLOAT,
                dwSamplesPerFrame: self.ch,
                dwBytesPerSampleContainer: 4,
                dwValidBitsPerSample: 32,
                fFramesPerSecond: self.rate,
                dwChannelMask: 3,
            };
        }
        Ok(())
    }
}

// ---- a minimal aggregating outer object ------------------------------------------------------

#[repr(C)]
struct Outer {
    vtbl: *const IUnknown_Vtbl,
    refs: AtomicU32,
    inner: *mut c_void, // inner's non-delegating IUnknown
}

unsafe extern "system" fn outer_qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let o = &*(this as *const Outer);
        if *iid == IUnknown::IID {
            outer_addref(this);
            *out = this;
            return S_OK;
        }
        let vt = *(o.inner as *const *const IUnknown_Vtbl);
        ((*vt).QueryInterface)(o.inner, iid, out)
    }
}
unsafe extern "system" fn outer_addref(this: *mut c_void) -> u32 {
    unsafe { (*(this as *const Outer)).refs.fetch_add(1, SeqCst) + 1 }
}
unsafe extern "system" fn outer_release(this: *mut c_void) -> u32 {
    unsafe { (*(this as *const Outer)).refs.fetch_sub(1, SeqCst) - 1 }
}
static OUTER_VTBL: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: outer_qi, AddRef: outer_addref, Release: outer_release };

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
type CanUnloadNow = unsafe extern "system" fn() -> HRESULT;

macro_rules! check {
    ($cond:expr, $($msg:tt)*) => {
        if !$cond { return Err(format!($($msg)*)); }
        println!("  ok  {}", format!($($msg)*));
    };
}

pub fn run(dll: &str) -> Result<(), String> {
    // Keep a running system engine out of the passthrough checks.
    if std::env::var_os("DPDF_IPC_NAMESPACE").is_none() {
        unsafe { std::env::set_var("DPDF_IPC_NAMESPACE", "Local") };
    }
    unsafe {
        let module: HMODULE = LoadLibraryW(&HSTRING::from(dll)).map_err(|e| format!("LoadLibrary {dll}: {e}"))?;
        let gco: GetClassObject = core::mem::transmute(GetProcAddress(module, s!("DllGetClassObject")).ok_or("no DllGetClassObject export")?);
        let cun: CanUnloadNow = core::mem::transmute(GetProcAddress(module, s!("DllCanUnloadNow")).ok_or("no DllCanUnloadNow export")?);
        println!("  ok  exports present");

        let mut p = null_mut();
        let hr = gco(&CLSID, &IClassFactory::IID, &mut p);
        check!(hr == S_OK && !p.is_null(), "DllGetClassObject -> IClassFactory (0x{:08X})", hr.0 as u32);
        let cf = IClassFactory::from_raw(p);

        // --- plain instance ------------------------------------------------------------------
        let apo: IAudioProcessingObject = cf.CreateInstance(None).map_err(|e| format!("CreateInstance: {e}"))?;
        let rt: IAudioProcessingObjectRT = apo.cast().map_err(|e| e.to_string())?;
        let cfg: IAudioProcessingObjectConfiguration = apo.cast().map_err(|e| e.to_string())?;
        let fx2: IAudioSystemEffects2 = apo.cast().map_err(|e| e.to_string())?;
        let _fx: IAudioSystemEffects = fx2.cast().map_err(|e| e.to_string())?;
        println!("  ok  QueryInterface for APO, RT, Configuration, SystemEffects(2)");

        let props = apo.GetRegistrationProperties().map_err(|e| e.to_string())?;
        let name = String::from_utf16_lossy(&(*props).szFriendlyName).trim_end_matches('\0').to_string();
        check!((*props).clsid == CLSID && (*props).u32NumAPOInterfaces == 1, "GetRegistrationProperties: '{name}'");
        CoTaskMemFree(Some(props as *const c_void));

        let mut init: APOInitSystemEffects2 = core::mem::zeroed();
        init.APOInit.cbSize = size_of::<APOInitSystemEffects2>() as u32;
        init.APOInit.clsid = CLSID;
        init.AudioProcessingMode = MODE_DEFAULT;
        apo.Initialize(core::slice::from_raw_parts(&init as *const _ as *const u8, size_of::<APOInitSystemEffects2>())).map_err(|e| format!("Initialize: {e}"))?;
        println!("  ok  Initialize(APOInitSystemEffects2, DEFAULT mode)");

        let stereo: IAudioMediaType = MockFormat { ch: 2, rate: 48000.0 }.into();
        let mono: IAudioMediaType = MockFormat { ch: 1, rate: 48000.0 }.into();
        let got = apo.IsInputFormatSupported(None, &stereo).map_err(|e| format!("IsInputFormatSupported: {e}"))?;
        check!(got.as_raw() == stereo.as_raw(), "IsInputFormatSupported(float32 stereo) accepts requested format");
        let got = apo.IsOutputFormatSupported(&stereo, &stereo).map_err(|e| e.to_string())?;
        check!(got.as_raw() == stereo.as_raw(), "IsOutputFormatSupported(same as input) accepts");
        // mismatched request -> S_FALSE + suggestion; windows-rs maps S_FALSE to Ok, so check the pointer
        let got = apo.IsOutputFormatSupported(&stereo, &mono).map_err(|e| e.to_string())?;
        check!(got.as_raw() == stereo.as_raw(), "IsOutputFormatSupported(mono vs stereo input) suggests the stereo format");

        const FRAMES: u32 = 480;
        let mut input: Vec<f32> = (0..FRAMES * 2).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();
        let mut output = vec![0f32; (FRAMES * 2) as usize];
        let din = APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
            pBuffer: input.as_mut_ptr() as usize,
            u32MaxFrameCount: FRAMES,
            pFormat: core::mem::ManuallyDrop::new(Some(stereo.clone())),
            u32Signature: 0,
        };
        let dout = APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
            pBuffer: output.as_mut_ptr() as usize,
            u32MaxFrameCount: FRAMES,
            pFormat: core::mem::ManuallyDrop::new(Some(stereo.clone())),
            u32Signature: 0,
        };
        let pin = [&din as *const _];
        let pout = [&dout as *const _];
        cfg.LockForProcess(&pin, &pout).map_err(|e| format!("LockForProcess: {e}"))?;
        println!("  ok  LockForProcess");
        let ch = apo.GetInputChannelCount().map_err(|e| e.to_string())?;
        check!(ch == 2, "GetInputChannelCount == 2");

        let cin = APO_CONNECTION_PROPERTY { pBuffer: input.as_ptr() as usize, u32ValidFrameCount: FRAMES, u32BufferFlags: BUFFER_VALID, u32Signature: 0 };
        let mut cout = APO_CONNECTION_PROPERTY { pBuffer: output.as_mut_ptr() as usize, u32ValidFrameCount: 0, u32BufferFlags: BUFFER_INVALID, u32Signature: 0 };
        let pcin = [&cin as *const _];
        let mut pcout = [&mut cout as *mut _];
        for _ in 0..100 {
            rt.APOProcess(1, pcin.as_ptr(), 1, pcout.as_mut_ptr());
        }
        let gain = crate::read_gain_db();
        let g = 10f32.powf(gain as f32 / 20.0);
        let max_err = input.iter().zip(&output).map(|(a, b)| (a * g - b).abs()).fold(0f32, f32::max);
        check!(cout.u32ValidFrameCount == FRAMES && cout.u32BufferFlags == BUFFER_VALID, "APOProcess output frames/flags");
        check!(max_err < 1e-6, "APOProcess output == input x {gain} dB (max err {max_err:e})");

        let silent = APO_CONNECTION_PROPERTY { u32BufferFlags: BUFFER_SILENT, ..cin };
        let pcs = [&silent as *const _];
        rt.APOProcess(1, pcs.as_ptr(), 1, pcout.as_mut_ptr());
        check!(cout.u32BufferFlags == BUFFER_SILENT && output.iter().all(|&x| x == 0.0), "APOProcess propagates BUFFER_SILENT");

        cfg.UnlockForProcess().map_err(|e| format!("UnlockForProcess: {e}"))?;
        println!("  ok  UnlockForProcess");
        let _ = core::mem::ManuallyDrop::into_inner(din.pFormat);
        let _ = core::mem::ManuallyDrop::into_inner(dout.pFormat);
        drop((apo, rt, cfg, fx2, _fx));

        // --- aggregated instance -------------------------------------------------------------
        let outer = Box::into_raw(Box::new(Outer { vtbl: &OUTER_VTBL, refs: AtomicU32::new(1), inner: null_mut() }));
        let outer_raw = outer as *mut c_void;
        let outer_unk = IUnknown::from_raw_borrowed(&outer_raw).unwrap();
        let r = cf.CreateInstance::<_, IAudioProcessingObject>(outer_unk);
        check!(r.is_err(), "CreateInstance(aggregated, IAudioProcessingObject) is refused (COM rule)");
        let mut inner = null_mut();
        let vt = *(cf.as_raw() as *const *const windows::Win32::System::Com::IClassFactory_Vtbl);
        let hr = ((*vt).CreateInstance)(cf.as_raw(), outer as *mut c_void, &IUnknown::IID, &mut inner);
        check!(hr == S_OK && !inner.is_null(), "CreateInstance(aggregated, IUnknown)");
        (*outer).inner = inner;
        let before = (*outer).refs.load(SeqCst);
        let mut pa = null_mut();
        let _ = outer_qi(outer as *mut c_void, &IAudioProcessingObject::IID, &mut pa);
        let after = (*outer).refs.load(SeqCst);
        check!(!pa.is_null() && after == before + 1, "QI through outer: interface AddRef goes to the outer object");
        let apo2 = IAudioProcessingObject::from_raw(pa);
        let back: IUnknown = apo2.cast().map_err(|e| e.to_string())?;
        check!(back.as_raw() == outer as *mut c_void, "QI(IUnknown) on inner interface returns the outer IUnknown");
        drop(back);
        drop(apo2);
        check!((*outer).refs.load(SeqCst) == before, "Release through inner interface goes to the outer object");
        let ivt = *(inner as *const *const IUnknown_Vtbl);
        let left = ((*ivt).Release)(inner);
        check!(left == 0, "inner non-delegating Release destroys the object");
        drop(Box::from_raw(outer));

        drop(cf);
        check!(cun() == S_OK, "DllCanUnloadNow == S_OK after everything is released");
    }
    Ok(())
}
