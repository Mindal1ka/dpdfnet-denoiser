//! Shared-memory protocol between the APO (inside audiodg.exe) and the engine process.
//!
//! One named section holds a header and `SLOTS` single-producer/single-consumer channels.
//! Each APO instance that is locked for processing claims one slot for its lifetime.
//!
//! Either side may create the section. audiodg runs as LOCAL SERVICE, which may create objects in
//! `Global\`, so in practice the APO creates it and an unelevated engine (the tray app) opens it.
//! Whoever maps a zeroed section stamps `magic`/`version`.
//!
//! Per slot, sample positions are absolute (`u64`) and count mono 48 kHz samples since the
//! slot's current session started:
//!  * the APO writes input samples `x[0..in_write)` into `in_ring`,
//!  * the engine writes enhanced samples `y[0..out_write)` into `out_ring`, where `y[j]` lines up
//!    with `x[j]` in index (the model's own lag is inside the signal, see [`MODEL_LAG`]).
//!
//! Session handshake: the APO bumps `session` after zeroing `in_write`; the engine, on seeing a new
//! session, resets its denoiser and publishes `engine_session = session`. The APO only trusts
//! `out_ring` while `engine_session == session` and the engine heartbeat is fresh; otherwise it
//! outputs its own delayed dry signal, so timing never jumps (fail-open). When the engine is gone
//! for good or `disabled` is set, the APO crossfades to undelayed passthrough.

#![allow(clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// Object names live in `Global\` so audiodg (session 0) and the engine meet. Tests can set
/// `DPDF_IPC_NAMESPACE=Local` to run both ends inside one session.
pub fn object_name(suffix: &str) -> String {
    let ns = std::env::var("DPDF_IPC_NAMESPACE").unwrap_or_else(|_| "Global".into());
    format!(r"{ns}\DpdfDenoiser.v{VERSION}{suffix}")
}
pub const MAGIC: u32 = u32::from_le_bytes(*b"DPDF");
pub const VERSION: u32 = 3;

pub const SAMPLE_RATE: u32 = 48_000;
pub const HOP: usize = 480;
/// Enhanced output lags its input by this many samples inside the signal (DPDFNet 48 kHz: 4 hops).
pub const MODEL_LAG: usize = 1920;
/// The engine's `out_write` trails the APO's `in_write` by one hop even when fully caught up: the
/// first hop of a session fills the analysis window and produces no output.
pub const ENGINE_HOP_LAG: usize = HOP;
pub const SLOTS: usize = 8;
pub const RING: usize = 1 << 14; // 16384 samples, 341 ms
pub const RING_MASK: u64 = RING as u64 - 1;
/// Engine heartbeat older than this means "engine late": the APO bridges with delayed dry audio.
pub const ENGINE_TIMEOUT_MS: u64 = 300;
/// Engine late for this long means "engine gone": the APO crossfades to undelayed passthrough.
pub const ENGINE_GONE_MS: u64 = 1_500;
/// APO heartbeat older than this lets the engine or another APO reclaim a slot (audiodg died).
pub const APO_TIMEOUT_MS: u64 = 10_000;

pub const SLOT_FREE: u32 = 0;
/// Fields are published; the engine may serve the slot.
pub const SLOT_CLAIMED: u32 = 1;
/// An APO is filling in the slot's fields; the engine must not look yet.
pub const SLOT_CLAIMING: u32 = 2;

/// Stream processing mode, as the APO was initialized for it.
pub const MODE_DEFAULT: u32 = 0;
pub const MODE_RAW: u32 = 1;
pub const MODE_COMMUNICATIONS: u32 = 2;
pub const MODE_SPEECH: u32 = 3;
pub const MODE_OTHER: u32 = 9;
pub const ENDPOINT_LEN: usize = 64;

#[repr(C)]
pub struct Header {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub engine_pid: AtomicU32,
    /// 1 = the user turned denoising off: APOs pass audio through without delay.
    pub disabled: AtomicU32,
    pub engine_heartbeat_ms: AtomicU64,
    /// f32 bits, 0..1: how much of the enhanced signal the engine outputs.
    pub mix_bits: AtomicU32,
    pub _pad: u32,
    pub slots: [Slot; SLOTS],
}

#[repr(C, align(64))]
pub struct Slot {
    pub state: AtomicU32,
    pub owner_pid: AtomicU32,
    /// Identifies the claiming APO instance; a reclaimed slot gets a new token.
    pub owner_token: AtomicU64,
    pub session: AtomicU32,
    pub engine_session: AtomicU32,
    pub channels: AtomicU32,
    /// `MODE_*` of the stream.
    pub mode: AtomicU32,
    /// 1 while the APO outputs (or fades towards) the engine path.
    pub apo_active: AtomicU32,
    /// 1 = this microphone is switched off in the app: the APO passes it through.
    pub disabled: AtomicU32,
    /// f32 bits, 0..1: enhanced share for this stream (engine reads).
    pub mix_bits: AtomicU32,
    pub apo_heartbeat_ms: AtomicU64,
    pub in_write: AtomicU64,
    pub out_write: AtomicU64,
    /// First valid index in `out_ring` since the engine last (re)started this stream; older
    /// indices may hold stale audio. Stored before `out_write`.
    pub out_valid_from: AtomicU64,
    // stats (APO)
    pub wet_samples: AtomicU64,
    pub dry_samples: AtomicU64,
    pub underrun_calls: AtomicU64,
    // stats (engine)
    pub hops: AtomicU64,
    /// Engine time spent on this stream during the last full second, and its slowest hop then.
    pub load_us: AtomicU32,
    pub peak_us: AtomicU32,
    pub overruns: AtomicU32,
    pub _pad2: u32,
    /// f32 bits: RMS of the last hop before / after the model (engine).
    pub in_rms_bits: AtomicU32,
    pub out_rms_bits: AtomicU32,
    /// Capture endpoint id, "{guid}" ASCII, NUL-padded. Written by the APO before publishing.
    pub endpoint: UnsafeCell<[u8; ENDPOINT_LEN]>,
    pub in_ring: UnsafeCell<[f32; RING]>,
    pub out_ring: UnsafeCell<[f32; RING]>,
}

unsafe impl Sync for Slot {}

impl Header {
    pub fn is_valid(&self) -> bool {
        self.magic.load(Acquire) == MAGIC && self.version.load(Acquire) == VERSION
    }
    pub fn mix(&self) -> f32 {
        f32::from_bits(self.mix_bits.load(Relaxed))
    }
    pub fn engine_alive(&self, now: u64) -> bool {
        now.saturating_sub(self.engine_heartbeat_ms.load(Acquire)) <= ENGINE_TIMEOUT_MS
    }
}

impl Slot {
    /// Copies `src` into a ring starting at absolute position `pos` (wrap-around aware).
    pub unsafe fn ring_write(ring: &UnsafeCell<[f32; RING]>, pos: u64, src: &[f32]) {
        let base = ring.get() as *mut f32;
        let start = (pos & RING_MASK) as usize;
        let first = src.len().min(RING - start);
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), base.add(start), first);
            core::ptr::copy_nonoverlapping(src.as_ptr().add(first), base, src.len() - first);
        }
    }

    pub unsafe fn ring_read(ring: &UnsafeCell<[f32; RING]>, pos: u64, dst: &mut [f32]) {
        let base = ring.get() as *const f32;
        let start = (pos & RING_MASK) as usize;
        let first = dst.len().min(RING - start);
        unsafe {
            core::ptr::copy_nonoverlapping(base.add(start), dst.as_mut_ptr(), first);
            core::ptr::copy_nonoverlapping(base, dst.as_mut_ptr().add(first), dst.len() - first);
        }
    }

    pub unsafe fn ring_get(ring: &UnsafeCell<[f32; RING]>, pos: u64) -> f32 {
        unsafe { *(ring.get() as *const f32).add((pos & RING_MASK) as usize) }
    }

    /// Endpoint id ("{guid}", lower case) of a published slot; empty if the APO did not know it.
    pub fn endpoint(&self) -> String {
        let b = unsafe { *self.endpoint.get() };
        let n = b.iter().position(|&c| c == 0).unwrap_or(ENDPOINT_LEN);
        String::from_utf8_lossy(&b[..n]).to_lowercase()
    }

    pub fn mix(&self) -> f32 {
        f32::from_bits(self.mix_bits.load(Relaxed))
    }

    pub fn is_live(&self, now: u64) -> bool {
        self.state.load(Acquire) == SLOT_CLAIMED && now.saturating_sub(self.apo_heartbeat_ms.load(Acquire)) <= APO_TIMEOUT_MS
    }
}

pub fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

// ---- OS objects ---------------------------------------------------------------------------------

pub mod os {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::Threading::{CreateEventW, EVENT_ALL_ACCESS, OpenEventW, SetEvent};
    use windows_core::HSTRING;

    /// SYSTEM, Administrators, LOCAL SERVICE (audiodg), interactive users (tray app): full access;
    /// low mandatory label so a restricted audiodg token can still write.
    const SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(A;;GA;;;IU)S:(ML;;NW;;;LW)";

    pub struct Shared {
        mapping: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        pub created: bool,
    }
    unsafe impl Send for Shared {}
    unsafe impl Sync for Shared {}

    impl Shared {
        pub fn header(&self) -> &Header {
            unsafe { &*(self.view.Value as *const Header) }
        }

        /// Opens the section, creating it if nobody has yet. Creating in `Global\` needs
        /// SeCreateGlobalPrivilege (services, admins); opening an existing one does not.
        pub fn open_or_create() -> windows_core::Result<Self> {
            match Self::open() {
                Ok(s) => Ok(s),
                Err(_) => Self::create(),
            }
        }

        pub fn create() -> windows_core::Result<Self> {
            let size = size_of::<Header>();
            let sa = Sa::new()?;
            let mapping = unsafe {
                CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa.attrs), PAGE_READWRITE, (size as u64 >> 32) as u32, size as u32, &HSTRING::from(object_name("")))?
            };
            Self::map(mapping, true)
        }

        pub fn open() -> windows_core::Result<Self> {
            let mapping = unsafe { OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &HSTRING::from(object_name("")))? };
            Self::map(mapping, false)
        }

        fn map(mapping: HANDLE, created: bool) -> windows_core::Result<Self> {
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<Header>()) };
            if view.Value.is_null() {
                let e = windows_core::Error::from_thread();
                unsafe { CloseHandle(mapping).ok() };
                return Err(e);
            }
            let s = Self { mapping, view, created };
            let h = s.header();
            if h.magic.load(Acquire) == 0 {
                // fresh section: defaults, then publish
                h.mix_bits.store(1.0f32.to_bits(), Relaxed);
                h.version.store(VERSION, Release);
                h.magic.store(MAGIC, Release);
            }
            Ok(s)
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.mapping);
            }
        }
    }

    pub struct Event(pub HANDLE);
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}
    impl Event {
        pub fn open_or_create() -> windows_core::Result<Self> {
            let name = HSTRING::from(object_name(".wake"));
            if let Ok(h) = unsafe { OpenEventW(EVENT_ALL_ACCESS, false, &name) } {
                return Ok(Self(h));
            }
            let sa = Sa::new()?;
            Ok(Self(unsafe { CreateEventW(Some(&sa.attrs), false, false, &name)? }))
        }
        pub fn set(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }
    }
    impl Drop for Event {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct Sa {
        attrs: SECURITY_ATTRIBUTES,
        sd: PSECURITY_DESCRIPTOR,
    }
    impl Sa {
        fn new() -> windows_core::Result<Self> {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(SDDL), SDDL_REVISION_1, &mut sd, None)? };
            Ok(Self { attrs: SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() }, sd })
        }
    }
    impl Drop for Sa {
        fn drop(&mut self) {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.sd.0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_reasonable() {
        assert!(size_of::<Header>() < 2 * 1024 * 1024);
        assert_eq!(align_of::<Slot>(), 64);
    }
}
