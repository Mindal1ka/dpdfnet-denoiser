//! M0: a passthrough capture APO.
//!
//! The COM object is written by hand (no `#[implement]`) because the Windows audio engine
//! may create APOs *aggregated*, and the object must then route the `IUnknown` methods of
//! every interface it hands out through the outer object.
//!
//! Nothing here allocates, locks or logs on the real-time path (`APOProcess`).

#![allow(non_snake_case)]

mod link;
mod log;
mod reg_props;

use core::ffi::c_void;
use core::mem::offset_of;
use core::ptr::{null_mut, copy_nonoverlapping, write_bytes};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::*};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_NOINTERFACE, E_POINTER,
    HANDLE, S_FALSE, S_OK,
};
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Vtbl};
use windows_core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

/// CLSID of the denoiser APO. Must match `apo-ctl`.
pub const CLSID_DENOISER_APO: GUID = GUID::from_u128(0x15840f45_f5a1_49b4_9770_7c907a2e3c19);

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// Live COM objects plus server locks; `DllCanUnloadNow` checks it.
static DLL_REFS: AtomicI32 = AtomicI32::new(0);

// ---------------------------------------------------------------------------------------------
// The APO object
// ---------------------------------------------------------------------------------------------

#[repr(C)]
struct Apo {
    // One vtable pointer per interface. Interface pointers handed out are `&self.<field>`.
    nd: *const IUnknown_Vtbl, // non-delegating IUnknown
    apo: *const IAudioProcessingObject_Vtbl,
    rt: *const IAudioProcessingObjectRT_Vtbl,
    cfg: *const IAudioProcessingObjectConfiguration_Vtbl,
    sfx: *const IAudioSystemEffects2_Vtbl,

    refs: AtomicU32,
    /// IUnknown that the interface `IUnknown` methods delegate to: the aggregating outer
    /// object, or our own non-delegating unknown.
    outer: *mut c_void,

    initialized: AtomicBool,
    locked: AtomicBool,
    channels: AtomicU32,
    rate: AtomicU32,
    gain_bits: AtomicU32,
    frames: AtomicU64,
    calls: AtomicU64,
    instance: u32,
    /// Capture endpoint id "{guid}" and `ipc::MODE_*`, learned in Initialize.
    endpoint: core::cell::UnsafeCell<String>,
    mode: AtomicU32,
    /// Engine link; written only in Lock/UnlockForProcess, used only by APOProcess in between.
    link: core::cell::UnsafeCell<Option<Box<link::Link>>>,
}

static NEXT_INSTANCE: AtomicU32 = AtomicU32::new(1);

macro_rules! this_from {
    ($ptr:expr, $field:ident) => {
        &*(($ptr as *const u8).sub(offset_of!(Apo, $field)) as *const Apo)
    };
}

impl Apo {
    fn new(outer: *mut c_void) -> *mut Apo {
        let b = Box::new(Apo {
            nd: &ND_VTBL,
            apo: &APO_VTBL,
            rt: &RT_VTBL,
            cfg: &CFG_VTBL,
            sfx: &SFX_VTBL,
            refs: AtomicU32::new(1),
            outer: null_mut(),
            initialized: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            channels: AtomicU32::new(0),
            rate: AtomicU32::new(0),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
            frames: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            instance: NEXT_INSTANCE.fetch_add(1, Relaxed),
            link: core::cell::UnsafeCell::new(None),
            endpoint: core::cell::UnsafeCell::new(String::new()),
            mode: AtomicU32::new(ipc::MODE_DEFAULT),
        });
        let p = Box::into_raw(b);
        unsafe {
            (*p).outer = if outer.is_null() { &raw mut (*p).nd as *mut c_void } else { outer };
        }
        DLL_REFS.fetch_add(1, SeqCst);
        p
    }

    unsafe fn outer_qi(&self, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            let vt = *(self.outer as *const *const IUnknown_Vtbl);
            ((*vt).QueryInterface)(self.outer, iid, out)
        }
    }
    unsafe fn outer_addref(&self) -> u32 {
        unsafe {
            let vt = *(self.outer as *const *const IUnknown_Vtbl);
            ((*vt).AddRef)(self.outer)
        }
    }
    unsafe fn outer_release(&self) -> u32 {
        unsafe {
            let vt = *(self.outer as *const *const IUnknown_Vtbl);
            ((*vt).Release)(self.outer)
        }
    }
}

// ---- non-delegating IUnknown -----------------------------------------------------------------

unsafe extern "system" fn nd_qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        *out = null_mut();
        if iid.is_null() {
            return E_INVALIDARG;
        }
        let s = this_from!(this, nd) as *const Apo as *mut Apo;
        let iid = &*iid;
        let p: *mut c_void = if *iid == IUnknown::IID {
            &raw mut (*s).nd as _
        } else if *iid == IAudioProcessingObject::IID {
            &raw mut (*s).apo as _
        } else if *iid == IAudioProcessingObjectRT::IID {
            &raw mut (*s).rt as _
        } else if *iid == IAudioProcessingObjectConfiguration::IID {
            &raw mut (*s).cfg as _
        } else if *iid == IAudioSystemEffects::IID || *iid == IAudioSystemEffects2::IID {
            &raw mut (*s).sfx as _
        } else {
            return E_NOINTERFACE;
        };
        // AddRef through the returned interface: delegates to the outer object when aggregated.
        let vt = *(p as *const *const IUnknown_Vtbl);
        ((*vt).AddRef)(p);
        *out = p;
        S_OK
    }
}

unsafe extern "system" fn nd_addref(this: *mut c_void) -> u32 {
    unsafe { this_from!(this, nd).refs.fetch_add(1, SeqCst) + 1 }
}

unsafe extern "system" fn nd_release(this: *mut c_void) -> u32 {
    unsafe {
        let s = this_from!(this, nd);
        let n = s.refs.fetch_sub(1, SeqCst) - 1;
        if n == 0 {
            log::line(format_args!("[#{}] destroyed", s.instance));
            drop(Box::from_raw(s as *const Apo as *mut Apo));
            DLL_REFS.fetch_sub(1, SeqCst);
        }
        n
    }
}

static ND_VTBL: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: nd_qi, AddRef: nd_addref, Release: nd_release };

// ---- delegating IUnknown for each interface --------------------------------------------------

macro_rules! delegating_unknown {
    ($field:ident, $qi:ident, $ar:ident, $rl:ident) => {
        unsafe extern "system" fn $qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
            unsafe { this_from!(this, $field).outer_qi(iid, out) }
        }
        unsafe extern "system" fn $ar(this: *mut c_void) -> u32 {
            unsafe { this_from!(this, $field).outer_addref() }
        }
        unsafe extern "system" fn $rl(this: *mut c_void) -> u32 {
            unsafe { this_from!(this, $field).outer_release() }
        }
    };
}
delegating_unknown!(apo, apo_qi, apo_addref, apo_release);
delegating_unknown!(rt, rt_qi, rt_addref, rt_release);
delegating_unknown!(cfg, cfg_qi, cfg_addref, cfg_release);
delegating_unknown!(sfx, sfx_qi, sfx_addref, sfx_release);

// ---- IAudioProcessingObject ------------------------------------------------------------------

unsafe extern "system" fn apo_reset(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn apo_get_latency(_this: *mut c_void, t: *mut i64) -> HRESULT {
    if t.is_null() {
        return E_POINTER;
    }
    unsafe { *t = 0 };
    S_OK
}

unsafe extern "system" fn apo_get_reg_props(_this: *mut c_void, out: *mut *mut APO_REG_PROPERTIES) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    match reg_props::alloc() {
        Some(p) => {
            unsafe { *out = p };
            S_OK
        }
        None => windows::Win32::Foundation::E_OUTOFMEMORY,
    }
}

unsafe extern "system" fn apo_initialize(this: *mut c_void, cb: u32, data: *const u8) -> HRESULT {
    unsafe {
        let s = this_from!(this, apo);
        if s.initialized.swap(true, SeqCst) {
            return APOERR_ALREADY_INITIALIZED;
        }
        let mut detail = String::new();
        if !data.is_null() && cb as usize >= size_of::<APOInitBaseStruct>() {
            let base = &*(data as *const APOInitBaseStruct);
            if cb as usize >= size_of::<APOInitSystemEffects2>() && base.cbSize as usize >= size_of::<APOInitSystemEffects2>() {
                let init2 = data as *const APOInitSystemEffects2;
                // Read plain fields only; never touch the interface pointers (not ours to drop).
                let mode = core::ptr::read_unaligned(&raw const (*init2).AudioProcessingMode);
                let discovery = core::ptr::read_unaligned(&raw const (*init2).InitializeForDiscoveryOnly);
                s.mode.store(mode_code(&mode), Relaxed);
                // Borrow the collection without taking ownership (ManuallyDrop, not ours to release).
                let coll = &*(&raw const (*init2).pDeviceCollection);
                let ep = coll.as_ref().map(capture_endpoint_id).unwrap_or_default();
                *s.endpoint.get() = ep.clone();
                detail = format!("APOInitSystemEffects2 mode={} {} discoveryOnly={} endpoint={ep}", guid_str(&mode), mode_name(&mode), discovery.as_bool());
            } else if cb as usize >= size_of::<APOInitSystemEffects>() {
                let init1 = data as *const APOInitSystemEffects;
                let coll = &*(&raw const (*init1).pDeviceCollection);
                let ep = coll.as_ref().map(capture_endpoint_id).unwrap_or_default();
                *s.endpoint.get() = ep.clone();
                detail = format!("APOInitSystemEffects endpoint={ep}");
            } else {
                detail = format!("APOInitBaseStruct cb={cb}");
            }
        }
        log::line(format_args!("[#{}] Initialize: {}", s.instance, detail));
        S_OK
    }
}

/// Float32 format description: (channels, rate).
unsafe fn float_format(t: *mut c_void) -> Option<(u32, u32)> {
    unsafe {
        let mt = IAudioMediaType::from_raw_borrowed(&t)?;
        let mut f = UNCOMPRESSEDAUDIOFORMAT::default();
        mt.GetUncompressedAudioFormat(&mut f).ok()?;
        if f.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && f.dwBytesPerSampleContainer == 4 && f.dwSamplesPerFrame > 0 {
            Some((f.dwSamplesPerFrame, f.fFramesPerSecond as u32))
        } else {
            None
        }
    }
}

/// Shared input/output format negotiation for a passthrough: float32, same layout on both sides.
unsafe fn negotiate(this: *mut c_void, opposite: *mut c_void, requested: *mut c_void, out: *mut *mut c_void, dir: &str) -> HRESULT {
    unsafe {
        if out.is_null() || requested.is_null() {
            return E_POINTER;
        }
        *out = null_mut();
        let s = this_from!(this, apo);
        let req = float_format(requested);
        let opp = if opposite.is_null() { None } else { float_format(opposite) };
        let hr = match (req, opp) {
            (Some(r), Some(o)) if r == o => accept(requested, out),
            (Some(_), None) if opposite.is_null() => accept(requested, out),
            // Requested differs from (or is incompatible with) the other side: suggest that side.
            (_, Some(_)) => {
                let _ = accept(opposite, out);
                S_FALSE
            }
            _ => APOERR_FORMAT_NOT_SUPPORTED,
        };
        log::line(format_args!("[#{}] Is{}FormatSupported req={:?} opp={:?} -> 0x{:08X}", s.instance, dir, req, opp, hr.0 as u32));
        hr
    }
}

unsafe fn accept(t: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let vt = *(t as *const *const IUnknown_Vtbl);
        ((*vt).AddRef)(t);
        *out = t;
    }
    S_OK
}

unsafe extern "system" fn apo_is_input_supported(this: *mut c_void, opp: *mut c_void, req: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe { negotiate(this, opp, req, out, "Input") }
}

unsafe extern "system" fn apo_is_output_supported(this: *mut c_void, opp: *mut c_void, req: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe { negotiate(this, opp, req, out, "Output") }
}

unsafe extern "system" fn apo_get_input_channels(this: *mut c_void, n: *mut u32) -> HRESULT {
    if n.is_null() {
        return E_POINTER;
    }
    unsafe { *n = this_from!(this, apo).channels.load(Relaxed) };
    S_OK
}

static APO_VTBL: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: apo_qi, AddRef: apo_addref, Release: apo_release },
    Reset: apo_reset,
    GetLatency: apo_get_latency,
    GetRegistrationProperties: apo_get_reg_props,
    Initialize: apo_initialize,
    IsInputFormatSupported: apo_is_input_supported,
    IsOutputFormatSupported: apo_is_output_supported,
    GetInputChannelCount: apo_get_input_channels,
};

// ---- IAudioProcessingObjectConfiguration -----------------------------------------------------

unsafe extern "system" fn cfg_lock(
    this: *mut c_void,
    n_in: u32,
    ins: *const *const APO_CONNECTION_DESCRIPTOR,
    n_out: u32,
    outs: *const *const APO_CONNECTION_DESCRIPTOR,
) -> HRESULT {
    unsafe {
        let s = this_from!(this, cfg);
        if n_in != 1 || n_out != 1 || ins.is_null() || outs.is_null() {
            return APOERR_NUM_CONNECTIONS_INVALID;
        }
        if s.locked.load(SeqCst) {
            return APOERR_APO_LOCKED;
        }
        let din = &**ins;
        let dout = &**outs;
        let fin = din.pFormat.as_ref().map(|f| f.as_raw()).and_then(|p| float_format(p));
        let fout = dout.pFormat.as_ref().map(|f| f.as_raw()).and_then(|p| float_format(p));
        let (Some((ch, rate)), Some(o)) = (fin, fout) else {
            log::line(format_args!("[#{}] LockForProcess: unsupported formats {:?} / {:?}", s.instance, fin, fout));
            return APOERR_INVALID_CONNECTION_FORMAT;
        };
        if (ch, rate) != o {
            log::line(format_args!("[#{}] LockForProcess: in {:?} != out {:?}", s.instance, (ch, rate), o));
            return APOERR_INVALID_CONNECTION_FORMAT;
        }
        let gain_db = log::read_test_gain_db();
        let gain = 10f32.powf(gain_db as f32 / 20.0);
        s.channels.store(ch, SeqCst);
        s.rate.store(rate, SeqCst);
        s.gain_bits.store(gain.to_bits(), SeqCst);
        s.frames.store(0, SeqCst);
        s.calls.store(0, SeqCst);
        log::line(format_args!(
            "[#{}] LockForProcess: {ch} ch @ {rate} Hz float32, maxFrames in/out {}/{}, bufType in/out {}/{}, test gain {gain_db} dB",
            s.instance, din.u32MaxFrameCount, dout.u32MaxFrameCount, din.Type.0, dout.Type.0
        ));
        let link_slot = &mut *s.link.get();
        *link_slot = None;
        if rate != ipc::SAMPLE_RATE || ch > 2 {
            log::line(format_args!("[#{}] engine link: format not supported yet ({ch} ch @ {rate} Hz), passthrough", s.instance));
        } else {
            let margin = log::read_dword("IpcMarginSamples", 240).min(4800) as usize;
            match link::Link::connect(ch, din.u32MaxFrameCount as usize, margin, &*s.endpoint.get(), s.mode.load(Relaxed)) {
                Ok(l) => {
                    log::line(format_args!(
                        "[#{}] engine link: slot {} session {} ({} section), engine-path delay {} samples, latency when denoising {:.1} ms",
                        s.instance,
                        l.slot(),
                        l.session(),
                        if l.created_section { "created" } else { "opened" },
                        l.delay,
                        (l.delay as f64 + ipc::MODEL_LAG as f64) / rate as f64 * 1e3
                    ));
                    *link_slot = Some(Box::new(l));
                }
                Err(e) => log::line(format_args!("[#{}] engine link: {e}; passthrough", s.instance)),
            }
        }
        s.locked.store(true, SeqCst);
        S_OK
    }
}

unsafe extern "system" fn cfg_unlock(this: *mut c_void) -> HRESULT {
    unsafe {
        let s = this_from!(this, cfg);
        if !s.locked.swap(false, SeqCst) {
            return APOERR_ALREADY_UNLOCKED;
        }
        log::line(format_args!(
            "[#{}] UnlockForProcess: {} APOProcess calls, {} frames",
            s.instance,
            s.calls.load(SeqCst),
            s.frames.load(SeqCst)
        ));
        if let Some(l) = (*s.link.get()).take() {
            log::line(format_args!(
                "[#{}] engine link closed: wet {} / dry {} samples, {} underrun calls",
                s.instance, l.wet, l.dry, l.underruns
            ));
        }
        S_OK
    }
}

static CFG_VTBL: IAudioProcessingObjectConfiguration_Vtbl = IAudioProcessingObjectConfiguration_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: cfg_qi, AddRef: cfg_addref, Release: cfg_release },
    LockForProcess: cfg_lock,
    UnlockForProcess: cfg_unlock,
};

// ---- IAudioProcessingObjectRT (real-time: no allocation, no locks, no logging) ---------------

unsafe extern "system" fn rt_process(
    this: *mut c_void,
    n_in: u32,
    ins: *const *const APO_CONNECTION_PROPERTY,
    n_out: u32,
    outs: *mut *mut APO_CONNECTION_PROPERTY,
) {
    unsafe {
        let s = this_from!(this, rt);
        if n_in < 1 || n_out < 1 || ins.is_null() || outs.is_null() {
            return;
        }
        let i = &**ins;
        let o = &mut **outs;
        let ch = s.channels.load(Relaxed) as usize;
        let frames = i.u32ValidFrameCount;
        let n = frames as usize * ch;
        let src = i.pBuffer as *const f32;
        let dst = o.pBuffer as *mut f32;

        if let Some(l) = (*s.link.get()).as_deref_mut() {
            if !dst.is_null() {
                let silent = i.u32BufferFlags == BUFFER_SILENT || src.is_null();
                if l.process(if silent { core::ptr::null() } else { src }, ch.max(1), frames as usize) {
                let gain = f32::from_bits(s.gain_bits.load(Relaxed));
                let m = &l.mono_out;
                for k in 0..(frames as usize).min(m.len()) {
                    let v = m[k] * gain;
                    for c in 0..ch {
                        *dst.add(k * ch + c) = v;
                    }
                }
                o.u32BufferFlags = BUFFER_VALID;
                o.u32ValidFrameCount = frames;
                s.frames.fetch_add(frames as u64, Relaxed);
                s.calls.fetch_add(1, Relaxed);
                return;
                }
            }
        }

        if i.u32BufferFlags == BUFFER_SILENT || src.is_null() {
            if !dst.is_null() {
                write_bytes(dst, 0, n);
            }
            o.u32BufferFlags = BUFFER_SILENT;
        } else {
            let gain = f32::from_bits(s.gain_bits.load(Relaxed));
            if gain == 1.0 {
                if src != dst as *const f32 {
                    copy_nonoverlapping(src, dst, n);
                }
            } else {
                for k in 0..n {
                    *dst.add(k) = *src.add(k) * gain;
                }
            }
            o.u32BufferFlags = BUFFER_VALID;
        }
        o.u32ValidFrameCount = frames;
        s.frames.fetch_add(frames as u64, Relaxed);
        s.calls.fetch_add(1, Relaxed);
    }
}

unsafe extern "system" fn rt_calc_input(_this: *mut c_void, n: u32) -> u32 {
    n
}
unsafe extern "system" fn rt_calc_output(_this: *mut c_void, n: u32) -> u32 {
    n
}

static RT_VTBL: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: rt_qi, AddRef: rt_addref, Release: rt_release },
    APOProcess: rt_process,
    CalcInputFrames: rt_calc_input,
    CalcOutputFrames: rt_calc_output,
};

// ---- IAudioSystemEffects2 --------------------------------------------------------------------

unsafe extern "system" fn sfx_get_effects_list(_this: *mut c_void, ids: *mut *mut GUID, count: *mut u32, _event: HANDLE) -> HRESULT {
    if ids.is_null() || count.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ids = null_mut();
        *count = 0;
    }
    S_OK
}

static SFX_VTBL: IAudioSystemEffects2_Vtbl = IAudioSystemEffects2_Vtbl {
    base__: IAudioSystemEffects_Vtbl { base__: IUnknown_Vtbl { QueryInterface: sfx_qi, AddRef: sfx_addref, Release: sfx_release } },
    GetEffectsList: sfx_get_effects_list,
};

// ---------------------------------------------------------------------------------------------
// Class factory and DLL exports
// ---------------------------------------------------------------------------------------------

#[repr(C)]
struct Factory {
    vtbl: *const IClassFactory_Vtbl,
}
unsafe impl Sync for Factory {}

static FACTORY: Factory = Factory { vtbl: &FACTORY_VTBL };

unsafe extern "system" fn cf_qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        if !iid.is_null() && (*iid == IUnknown::IID || *iid == IClassFactory::IID) {
            *out = this;
            cf_addref(this);
            S_OK
        } else {
            *out = null_mut();
            E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn cf_addref(_this: *mut c_void) -> u32 {
    DLL_REFS.fetch_add(1, SeqCst);
    2
}
unsafe extern "system" fn cf_release(_this: *mut c_void) -> u32 {
    DLL_REFS.fetch_sub(1, SeqCst);
    1
}

unsafe extern "system" fn cf_create(_this: *mut c_void, outer: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        *out = null_mut();
        if iid.is_null() {
            return E_INVALIDARG;
        }
        // COM rule: an aggregated object may only be asked for its (non-delegating) IUnknown.
        if !outer.is_null() && *iid != IUnknown::IID {
            return CLASS_E_NOAGGREGATION;
        }
        let p = Apo::new(outer);
        let nd = &raw mut (*p).nd as *mut c_void;
        log::line(format_args!(
            "[#{}] CreateInstance aggregated={} iid={}",
            (*p).instance,
            !outer.is_null(),
            guid_str(&*iid)
        ));
        let hr = nd_qi(nd, iid, out);
        nd_release(nd); // drop the construction reference; QI holds its own on success
        hr
    }
}

unsafe extern "system" fn cf_lock(_this: *mut c_void, lock: windows_core::BOOL) -> HRESULT {
    if lock.as_bool() {
        DLL_REFS.fetch_add(1, SeqCst);
    } else {
        DLL_REFS.fetch_sub(1, SeqCst);
    }
    S_OK
}

static FACTORY_VTBL: IClassFactory_Vtbl = IClassFactory_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: cf_qi, AddRef: cf_addref, Release: cf_release },
    CreateInstance: cf_create,
    LockServer: cf_lock,
};

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        *out = null_mut();
        if clsid.is_null() || *clsid != CLSID_DENOISER_APO {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        log::line(format_args!("DllGetClassObject ({})", log::process_desc()));
        cf_qi(&FACTORY as *const Factory as *mut c_void, iid, out)
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if DLL_REFS.load(SeqCst) == 0 { S_OK } else { S_FALSE }
}

// ---------------------------------------------------------------------------------------------

fn guid_str(g: &GUID) -> String {
    format!("{{{g:?}}}")
}

fn mode_code(g: &GUID) -> u32 {
    match g.to_u128() {
        0xc18e2f7e_933d_4965_b7d1_1eef228d2af3 => ipc::MODE_DEFAULT,
        0x9e90ea20_b493_4fd1_a1a8_7e1361a956cf => ipc::MODE_RAW,
        0x98951333_b9cd_48b1_a0a3_ff40682d73f7 => ipc::MODE_COMMUNICATIONS,
        0xfc1cfc9b_b9d6_4cfa_b5e0_4bb2166878b2 => ipc::MODE_SPEECH,
        _ => ipc::MODE_OTHER,
    }
}

/// "{guid}" of the capture endpoint in the engine's device collection. The endpoint is the item
/// whose id is "{0.0.1.00000000}.{guid}" (documented to be the last one); "" if none matches.
fn capture_endpoint_id(c: &windows::Win32::Media::Audio::IMMDeviceCollection) -> String {
    unsafe {
        let n = c.GetCount().unwrap_or(0);
        for i in (0..n).rev() {
            let Ok(d) = c.Item(i) else { continue };
            let Ok(id) = d.GetId() else { continue };
            let s = id.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(id.0 as *const _));
            if let Some(g) = s.strip_prefix("{0.0.1.00000000}.") {
                return g.to_lowercase();
            }
        }
        String::new()
    }
}

fn mode_name(g: &GUID) -> &'static str {
    match g.to_u128() {
        0xc18e2f7e_933d_4965_b7d1_1eef228d2af3 => "(DEFAULT)",
        0x9e90ea20_b493_4fd1_a1a8_7e1361a956cf => "(RAW)",
        0x98951333_b9cd_48b1_a0a3_ff40682d73f7 => "(COMMUNICATIONS)",
        0xfc1cfc9b_b9d6_4cfa_b5e0_4bb2166878b2 => "(SPEECH)",
        0x9cf2a70b_f377_403b_bd6b_360863e0355c => "(NOTIFICATION)",
        0x4780004e_7133_41d8_8c74_660dadd2c0ee => "(MEDIA)",
        0xb26feb0d_ec94_477c_9494_d1ab8e753f6e => "(MOVIE)",
        0x28941cba_3be6_4a78_9a76_30fd91559b64 => "(FAR_FIELD_SPEECH)",
        _ => "",
    }
}
