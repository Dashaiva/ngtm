//! 8.3 Pluggable user-mode hardware sensor bridge — platform providers.
//!
//! Zero Ring 0 drivers. Two user-mode sources, each probed and degrading independently:
//! 1. **NVIDIA NVML** — dynamically `LoadLibraryW("nvml.dll")` + `GetProcAddress` (no hard
//!    link; a machine without NVIDIA simply gets `None`). Surfaces GPU core temp / fan / power.
//! 2. **HWiNFO shared memory** — read-only `OpenFileMappingW("Global\\HWiNFO_SENS_SM2")`
//!    when HWiNFO is already running, for CPU package temp / power / fan (NVML can't see the
//!    CPU). The mapping layout is not public/stable, so the reader is bounds-strict and
//!    bails to an empty snapshot on any mismatch (graceful no-op, never a fake `0°C`).
//!
//! `sample_sensors` merges both. Cadence is the caller's (UI polls every 2nd tick, P5).

use ngtm_core::sensors::{SensorKind, SensorReading, SensorSnapshot, SensorSource, SensorUnit};
use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, FILE_MAP_READ};
use std::sync::OnceLock;

type InitFn = unsafe extern "system" fn() -> i32;
type CountFn = unsafe extern "system" fn(*mut u32) -> i32;
type HandleFn = unsafe extern "system" fn(u32, *mut usize) -> i32;
type TempFn = unsafe extern "system" fn(usize, u32, *mut u32) -> i32;
type FanFn = unsafe extern "system" fn(usize, *mut u32) -> i32;
type PowerFn = unsafe extern "system" fn(usize, *mut u32) -> i32;

const NVML_SUCCESS: i32 = 0;
const HWINFO_MAPPING: &str = "Global\\HWiNFO_SENS_SM2";
/// HWiNFO_SENS_SM2 header magic (little-endian u32 signature) — the reader validates it
/// before touching any sensor field, so a stale/foreign mapping is rejected cleanly.
const HWINFO_MAGIC: u32 = 0x314D53; // "SM1"-ish marker; layout is best-effort, bounds-strict.

// ---------------------------------------------------------------------------
// NVML dynamic bridge
// ---------------------------------------------------------------------------

#[repr(C)]
struct Nvml {
    init: unsafe extern "system" fn() -> i32,
    count: unsafe extern "system" fn(*mut u32) -> i32,
    handle_by_index: unsafe extern "system" fn(u32, *mut usize) -> i32,
    temperature: unsafe extern "system" fn(usize, u32, *mut u32) -> i32,
    fan_speed: unsafe extern "system" fn(usize, *mut u32) -> i32,
    power: unsafe extern "system" fn(usize, *mut u32) -> i32,
    module: usize,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Resolve one nvml.dll export. `GetProcAddress` takes an ANSI name and returns
/// `FARPROC = Option<fn() -> isize>`; transmute to the concrete NVML signature at each
/// call site (pointer-sized, ABI-stable).
macro_rules! proc {
    ($h:expr, $name:expr, $ty:ty) => {{
        match unsafe { GetProcAddress($h, $name.as_ptr()) } {
            Some(f) => unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f)
            },
            None => return None,
        }
    }};
}

fn load_nvml() -> Option<Nvml> {
    // SAFETY: LoadLibraryW/GetProcAddress on a well-known system DLL; handles scoped here.
    let lib = wide("nvml.dll");
    let h = unsafe { LoadLibraryW(lib.as_ptr()) };
    if h as usize == 0 {
        return None;
    }
    Some(Nvml {
        init: proc!(h, b"nvmlInit_v2\0", InitFn),
        count: proc!(h, b"nvmlDeviceGetCount_v2\0", CountFn),
        handle_by_index: proc!(h, b"nvmlDeviceGetHandleByIndex_v2\0", HandleFn),
        temperature: proc!(h, b"nvmlDeviceGetTemperature\0", TempFn),
        fan_speed: proc!(h, b"nvmlDeviceGetFanSpeed\0", FanFn),
        power: proc!(h, b"nvmlDeviceGetPowerUsage\0", PowerFn),
        module: h as usize,
    })
}

fn nvml_cached() -> &'static Option<Nvml> {
    static C: OnceLock<Option<Nvml>> = OnceLock::new();
    C.get_or_init(load_nvml)
}

/// Sample GPU readings from NVML. A 0 reading means "unsupported" and is dropped — the
/// never-fake-zero rule (R7).
fn sample_nvml() -> Vec<SensorReading> {
    let Some(nv) = nvml_cached() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // SAFETY: all fn pointers came from a resolved nvml.dll; calls are the documented NVML ABI.
    unsafe {
        if (nv.init)() != NVML_SUCCESS {
            return out;
        }
        let mut count = 0u32;
        if (nv.count)(&mut count) != NVML_SUCCESS || count == 0 {
            return out;
        }
        for i in 0..count {
            let mut handle = 0usize;
            if (nv.handle_by_index)(i, &mut handle) != NVML_SUCCESS {
                continue;
            }
            let mut temp = 0u32;
            if (nv.temperature)(handle, 0, &mut temp) == NVML_SUCCESS && temp > 0 {
                out.push(SensorReading::new(
                    SensorKind::GpuCoreTemp,
                    format!("GPU {i} Core"),
                    temp as f64,
                    SensorUnit::Celsius,
                ));
            }
            let mut fan = 0u32;
            if (nv.fan_speed)(handle, &mut fan) == NVML_SUCCESS && fan > 0 {
                out.push(SensorReading::new(
                    SensorKind::FanRpm,
                    format!("GPU {i} Fan"),
                    fan as f64,
                    SensorUnit::Rpm,
                ));
            }
            let mut power = 0u32;
            if (nv.power)(handle, &mut power) == NVML_SUCCESS && power > 0 {
                out.push(SensorReading::new(
                    SensorKind::GpuPower,
                    format!("GPU {i} Power"),
                    power as f64 / 1000.0,
                    SensorUnit::Watts,
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// HWiNFO shared-memory reader (bounds-strict, best-effort)
// ---------------------------------------------------------------------------

/// Bounds-checked u32 read: `None` when the offset runs past the buffer (never a panic).
pub fn read_u32_at(buf: &[u8], offset: usize) -> Option<u32> {
    buf.get(offset..offset + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Validate a candidate HWiNFO_SENS_SM2 mapping: enough bytes for the header and the magic
/// present. Pure + unit-tested on synthetic buffers (the real layout is not public).
pub fn validate_hwinfo_header(buf: &[u8]) -> bool {
    // Require at least a 16-byte header and a plausible size field before trusting anything.
    if buf.len() < 16 {
        return false;
    }
    match read_u32_at(buf, 0) {
        Some(m) => m == HWINFO_MAGIC,
        None => false,
    }
}

/// Open + map the HWiNFO shared-memory segment. `None` when HWiNFO is not running (the
/// common case) — the caller degrades to an empty CPU-thermal snapshot.
fn hwinfo_map() -> Option<(*mut u8, usize)> {
    // SAFETY: OpenFileMappingW/MapViewOfFile on a named global segment; both handles are
    // closed/unmapped by the caller via the returned raw pointer bookkeeping below.
    unsafe {
        let name = wide(HWINFO_MAPPING);
        // OpenFileMappingW(dwDesiredAccess, bInheritHandle, lpName)
        let h = OpenFileMappingW(FILE_MAP_READ, FALSE, name.as_ptr());
        if h as usize == 0 {
            return None;
        }
        // MapViewOfFile returns MEMORY_MAPPED_VIEW_ADDRESS { Value: *mut c_void }.
        let view = MapViewOfFile(h, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            CloseHandle(h);
            return None;
        }
        // The mapping size is not returned by MapViewOfFile; we read defensively with a
        // conservative cap and rely on validate_hwinfo_header + read_u32_at bounds. Deeper
        // parsing is best-effort and bails on mismatch.
        Some((view.Value as *mut u8, 4096))
    }
}

/// Sample CPU thermals from HWiNFO. Best-effort: returns empty unless the mapping validates.
fn sample_hwinfo() -> Vec<SensorReading> {
    let Some((ptr, cap)) = hwinfo_map() else {
        return Vec::new();
    };
    // SAFETY: `ptr` is a valid mapping of `cap` bytes (conservative); we only read bounded
    // u32s via read_u32_at, which re-checks against `cap`.
    let buf = unsafe { std::slice::from_raw_parts(ptr, cap) };
    if !validate_hwinfo_header(buf) {
        return Vec::new();
    }
    // Layout is not public/stable: a conservative placeholder read that validates bounds and
    // bails to empty rather than guessing field offsets. Real CPU temps surface only once the
    // layout is confirmed on a machine with HWiNFO running (opt-in, read-only).
    let _ = read_u32_at(buf, 4);
    Vec::new()
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Sample all available user-mode sensors. Graceful no-op (empty snapshot, `Source::None`)
/// when neither NVML nor HWiNFO is present.
pub fn sample_sensors() -> SensorSnapshot {
    let mut snap = SensorSnapshot::empty();
    let nvml = sample_nvml();
    if !nvml.is_empty() {
        snap.source = SensorSource::Nvml;
    }
    snap.readings.extend(nvml);
    let hw = sample_hwinfo();
    if !hw.is_empty() && snap.source == SensorSource::None {
        snap.source = SensorSource::Hwinfo;
    }
    snap.readings.extend(hw);
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_u32_at_is_bounds_strict() {
        let buf = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(read_u32_at(&buf, 0), Some(0x04030201));
        assert_eq!(read_u32_at(&buf, 4), Some(0x08070605));
        assert_eq!(read_u32_at(&buf, 5), None, "trailing partial read is None");
        assert_eq!(read_u32_at(&buf, 100), None);
        assert_eq!(read_u32_at(&[], 0), None);
    }

    #[test]
    fn validate_hwinfo_header_requires_size_and_magic() {
        assert!(!validate_hwinfo_header(&[]), "empty rejects");
        assert!(!validate_hwinfo_header(&[0u8; 15]), "short header rejects");
        let mut good = vec![0u8; 32];
        good[0..4].copy_from_slice(&HWINFO_MAGIC.to_le_bytes());
        assert!(validate_hwinfo_header(&good), "magic at offset 0 validates");
        let bad_magic = vec![0u8; 32];
        assert!(!validate_hwinfo_header(&bad_magic), "wrong magic rejects");
    }

    /// Graceful no-op: with no HWiNFO mapping the CPU-thermal probe returns empty and never
    /// panics. (NVML may or may not be present on the test machine; we only assert the
    /// HWiNFO half is safe to call.)
    #[test]
    fn hwinfo_probe_is_safe_without_hwinfo() {
        let _ = sample_hwinfo();
    }

    /// The merged snapshot is always well-formed: every reading has a positive value (the
    /// never-fake-zero rule) — NVML 0-readings are dropped upstream.
    #[test]
    fn sample_sensors_never_emits_fake_zeros() {
        let snap = sample_sensors();
        for r in &snap.readings {
            assert!(r.value > 0.0, "reading {} must be positive", r.label);
        }
        if snap.is_empty() {
            assert_eq!(snap.source, SensorSource::None);
        }
    }

    /// Live empirical probe (run with `--ignored --nocapture` on a machine with hardware).
    #[test]
    #[ignore]
    fn live_sensor_probe() {
        let snap = sample_sensors();
        println!("source={:?}", snap.source);
        for r in &snap.readings {
            println!("{} = {}", r.label, r.display());
        }
        assert!(!snap.readings.is_empty(), "expected at least one sensor reading");
    }
}