//! Shared-memory protocol between the APO (inside audiodg.exe) and the engine process.
//!
//! One named section holds a header and `SLOTS` single-producer/single-consumer channels.
//! Each APO instance that is locked for processing claims one slot for its lifetime.
//!
//! Per slot, sample positions are absolute (`u64`) and count mono 48 kHz samples since the
//! slot's current session started:
//!  * the APO writes input samples `x[0..in_write)` into `in_ring`,
//!  * the engine writes enhanced samples `y[0..out_write)` into `out_ring`, where `y[j]` lines up
//!    with `x[j]` in index (the model's own lag is inside the signal, see [`MODEL_LAG`]).
//!
//! Session handshake: the APO bumps `session` after zeroing `in_write`; the engine, on seeing a new
//! session, resets its denoiser, zeroes `out_write` and publishes `engine_session = session`.
//! The APO only trusts `out_ring` while `engine_session == session` and the engine heartbeat is fresh;
//! otherwise it outputs its own delayed dry signal, so timing never jumps (fail-open).

#![allow(clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// Object names live in `Global\` so audiodg (session 0) and the engine meet. Tests can set
/// `DPDF_IPC_NAMESPACE=Local` to run unelevated inside one session.
pub fn object_name(suffix: &str) -> String {
    let ns = std::env::var("DPDF_IPC_NAMESPACE").unwrap_or_else(|_| "Global".into());
    format!(r"{ns}\DpdfDenoiser.v1{suffix}")
}
pub const MAGIC: u32 = u32::from_le_bytes(*b"DPDF");
pub const VERSION: u32 = 1;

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
/// Engine heartbeat older than this means "engine gone" for the APO.
pub const ENGINE_TIMEOUT_MS: u64 = 300;
/// APO heartbeat older than this lets the engine reclaim a slot (audiodg died).
pub const APO_TIMEOUT_MS: u64 = 5_000;

pub const SLOT_FREE: u32 = 0;
pub const SLOT_CLAIMED: u32 = 1;

#[repr(C)]
pub struct Header {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub engine_pid: AtomicU32,
    pub _pad: u32,
    pub engine_heartbeat_ms: AtomicU64,
    pub slots: [Slot; SLOTS],
}

#[repr(C, align(64))]
pub struct Slot {
    pub state: AtomicU32,
    pub owner_pid: AtomicU32,
    pub session: AtomicU32,
    pub engine_session: AtomicU32,
    /// f32 bits, 0..1, written by the engine/GUI; read by the engine.
    pub mix_bits: AtomicU32,
    /// Endpoint/stream info for display, written by the APO.
    pub channels: AtomicU32,
    pub apo_heartbeat_ms: AtomicU64,
    pub in_write: AtomicU64,
    pub out_write: AtomicU64,
    // stats (APO)
    pub wet_samples: AtomicU64,
    pub dry_samples: AtomicU64,
    pub underrun_calls: AtomicU64,
    // stats (engine)
    pub hops: AtomicU64,
    pub engine_max_us: AtomicU32,
    pub overruns: AtomicU32,
    pub in_ring: UnsafeCell<[f32; RING]>,
    pub out_ring: UnsafeCell<[f32; RING]>,
}

unsafe impl Sync for Slot {}

impl Header {
    pub fn is_valid(&self) -> bool {
        self.magic.load(Acquire) == MAGIC && self.version.load(Acquire) == VERSION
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

    pub fn mix(&self) -> f32 {
        f32::from_bits(self.mix_bits.load(Relaxed))
    }
}

pub fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

// ---- OS objects ---------------------------------------------------------------------------------

pub mod os {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, INVALID_HANDLE_VALUE};
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent};
    use windows_core::HSTRING;

    /// SYSTEM, Administrators, LOCAL SERVICE (audiodg), interactive users (GUI): full access;
    /// low mandatory label so a restricted audiodg token can still write.
    const SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(A;;GA;;;IU)S:(ML;;NW;;;LW)";

    pub struct Shared {
        mapping: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
    }
    unsafe impl Send for Shared {}
    unsafe impl Sync for Shared {}

    impl Shared {
        pub fn header(&self) -> &Header {
            unsafe { &*(self.view.Value as *const Header) }
        }

        /// Engine side: create (or open the existing) section and stamp the header.
        pub fn create() -> windows_core::Result<Self> {
            let size = size_of::<Header>();
            let sa = Sa::new()?;
            let mapping = unsafe {
                CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa.attrs), PAGE_READWRITE, (size as u64 >> 32) as u32, size as u32, &HSTRING::from(object_name("")))?
            };
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size) };
            if view.Value.is_null() {
                let e = windows_core::Error::from_thread();
                unsafe { CloseHandle(mapping).ok() };
                return Err(e);
            }
            let s = Self { mapping, view };
            let h = s.header();
            h.version.store(VERSION, Release);
            h.magic.store(MAGIC, Release);
            Ok(s)
        }

        /// APO side: open an existing section. Fails when no engine is running.
        pub fn open() -> windows_core::Result<Self> {
            let size = size_of::<Header>();
            let mapping = unsafe { OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &HSTRING::from(object_name("")))? };
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size) };
            if view.Value.is_null() {
                let e = windows_core::Error::from_thread();
                unsafe { CloseHandle(mapping).ok() };
                return Err(e);
            }
            Ok(Self { mapping, view })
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
        pub fn create() -> windows_core::Result<Self> {
            let sa = Sa::new()?;
            Ok(Self(unsafe { CreateEventW(Some(&sa.attrs), false, false, &HSTRING::from(object_name(".wake")))? }))
        }
        pub fn open() -> windows_core::Result<Self> {
            Ok(Self(unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(object_name(".wake")))? }))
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
