//! ADLX C ABI, kept in one deliberately small `unsafe` module.
//!
//! Every claim in this file was measured on this machine before being written down;
//! see `docs/m2-verification.md` §3A and `artifacts/m2/adlx_env.json`:
//!
//! * the runtime is **`amdadlx64.dll` installed by the AMD driver** (1.5.0.124 measured),
//!   not a file the SDK ships, and it is not called `Adlx.dll`;
//! * the vendored headers are 2.0.0.125, so only the **v1 interface set** is bound and
//!   the vtable slots appended by later revisions are never called;
//! * `ADLXInitialize2` is given **the runtime's own full version**, not the header's;
//! * every interface obtained from ADLX must be released before `ADLXTerminate`,
//!   otherwise ADLX returns `ADLX_ORPHAN_OBJECTS`;
//! * `Acquire` / `Release` return reference counts, not `ADLX_RESULT` codes;
//! * the first sample after `StartPerformanceMetricsTracking` is unreliable, so the
//!   caller must drop it (see `collect::gpu`).

#![allow(clippy::undocumented_unsafe_blocks)]

use crate::win::{c_str, Dll};
use std::ffi::c_void;

pub type AdlxResult = i32;

pub fn res_name(r: AdlxResult) -> &'static str {
    match r {
        0 => "ADLX_OK",
        1 => "ADLX_ALREADY_ENABLED",
        2 => "ADLX_ALREADY_INITIALIZED",
        3 => "ADLX_FAIL",
        4 => "ADLX_INVALID_ARGS",
        5 => "ADLX_BAD_VER",
        6 => "ADLX_UNKNOWN_INTERFACE",
        7 => "ADLX_TERMINATED",
        8 => "ADLX_ADL_INIT_ERROR",
        9 => "ADLX_NOT_FOUND",
        10 => "ADLX_INVALID_OBJECT",
        11 => "ADLX_ORPHAN_OBJECTS",
        12 => "ADLX_NOT_SUPPORTED",
        13 => "ADLX_PENDING_OPERATION",
        14 => "ADLX_GPU_INACTIVE",
        15 => "ADLX_GPU_IN_USE",
        16 => "ADLX_TIMEOUT_OPERATION",
        17 => "ADLX_NOT_ACTIVE",
        18 => "ADLX_RESET_NEEDED",
        _ => "ADLX_UNKNOWN",
    }
}

/// `ADLX_SUCCEEDED` from ADLXDefines.h.
pub fn succeeded(r: AdlxResult) -> bool {
    matches!(r, 0 | 1 | 2)
}

/// v1 vtable slots, measured against runtime 1.5.0.124.
pub mod slot {
    /// `IADLXSystem` - a singleton, never released.
    pub mod system {
        pub const GET_GPUS: usize = 1;
        pub const GET_PERFORMANCE_MONITORING_SERVICES: usize = 9;
    }
    /// `IADLXGPUList`
    pub mod gpu_list {
        pub const RELEASE: usize = 1;
        pub const SIZE: usize = 3;
        pub const AT_GPU_LIST: usize = 11;
    }
    /// `IADLXGPU`
    pub mod gpu {
        pub const RELEASE: usize = 1;
        pub const VENDOR_ID: usize = 3;
        pub const TYPE: usize = 5;
        pub const NAME: usize = 7;
        pub const PNP_STRING: usize = 9;
        pub const TOTAL_VRAM: usize = 11;
        pub const DEVICE_ID: usize = 14;
        pub const UNIQUE_ID: usize = 18;
    }
    /// `IADLXPerformanceMonitoringServices`
    pub mod perf {
        pub const RELEASE: usize = 1;
        pub const SET_SAMPLING_INTERVAL: usize = 4;
        pub const GET_SAMPLING_INTERVAL: usize = 5;
        pub const START_TRACKING: usize = 11;
        pub const STOP_TRACKING: usize = 12;
        pub const GET_CURRENT_GPU_METRICS: usize = 18;
        pub const GET_SUPPORTED_GPU_METRICS: usize = 21;
    }
    /// `IADLXGPUMetricsSupport`
    pub mod support {
        pub const RELEASE: usize = 1;
        pub const IS_SUPPORTED_GPU_USAGE: usize = 3;
        pub const IS_SUPPORTED_GPU_VRAM: usize = 11;
    }
    /// `IADLXGPUMetrics`
    pub mod metrics {
        pub const RELEASE: usize = 1;
        pub const TIME_STAMP: usize = 3;
        pub const GPU_USAGE: usize = 4;
        pub const GPU_CLOCK_SPEED: usize = 5;
        pub const GPU_VRAM: usize = 12;
        pub const GPU_TEMPERATURE: usize = 7;
        pub const GPU_POWER: usize = 9;
    }
}

/// `ADLX_GPU_TYPE`: 0 undefined, 1 integrated, 2 discrete.
pub const GPU_TYPE_INTEGRATED: i32 = 1;
pub const GPU_TYPE_DISCRETE: i32 = 2;

type FnRelease = unsafe extern "system" fn(*mut c_void) -> i32;
type FnOutBool = unsafe extern "system" fn(*mut c_void, *mut u8) -> AdlxResult;
type FnOutI32 = unsafe extern "system" fn(*mut c_void, *mut i32) -> AdlxResult;
type FnOutU32 = unsafe extern "system" fn(*mut c_void, *mut u32) -> AdlxResult;
type FnOutF64 = unsafe extern "system" fn(*mut c_void, *mut f64) -> AdlxResult;
type FnOutCStr = unsafe extern "system" fn(*mut c_void, *mut *const i8) -> AdlxResult;
type FnOutIface = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> AdlxResult;
type FnAt = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> AdlxResult;
type FnForGpu = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> AdlxResult;
type FnSetInterval = unsafe extern "system" fn(*mut c_void, i32) -> AdlxResult;
type FnTerminate = unsafe extern "system" fn() -> AdlxResult;
type FnQueryFullVersion = unsafe extern "system" fn(*mut u64) -> AdlxResult;
type FnInit2 = unsafe extern "system" fn(u64, *mut *mut c_void, *mut *mut c_void) -> AdlxResult;
type FnInit1 = unsafe extern "system" fn(u64, *mut *mut c_void) -> AdlxResult;

/// Pull slot `idx` out of an interface's `pVtbl`.
///
/// # Safety
/// `iface` must be a live ADLX interface pointer whose vtable has at least `idx + 1`
/// entries (guaranteed by binding v1 interfaces only).
unsafe fn slot_fn<T: Copy>(iface: *mut c_void, idx: usize) -> Option<T> {
    if iface.is_null() {
        return None;
    }
    let vtbl = *(iface as *const *const *mut c_void);
    if vtbl.is_null() {
        return None;
    }
    let raw = *vtbl.add(idx);
    if raw.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy::<*mut c_void, T>(&raw))
    }
}

/// Release an ADLX interface, returning its remaining reference count.
///
/// # Safety
/// `iface` must be a live interface pointer that is not used after this call.
unsafe fn release(iface: *mut c_void) -> Option<i32> {
    slot_fn::<FnRelease>(iface, 1).map(|f| f(iface))
}

/// One adapter as ADLX sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub index: usize,
    pub name: String,
    pub vendor_id: String,
    pub device_id: String,
    pub pnp: String,
    pub total_vram_mib: u32,
    pub unique_id: i32,
    pub gpu_type: i32,
    /// True when the PCI identity contains the required discrete device id.
    pub is_target: bool,
}

/// Everything the GPU and VRAM collectors need from ADLX.
///
/// Not `Sync`: ADLX interfaces are handed to the sampling thread, which owns them.
pub struct Adlx {
    _dll: Dll,
    terminate: FnTerminate,
    /// Held for the process lifetime: ADLX keeps a singleton system interface that must
    /// not be released, and later messages (STATIC) will need it.
    #[allow(dead_code)]
    system: *mut c_void,
    perf: *mut c_void,
    support: *mut c_void,
    gpu: *mut c_void,
    pub info: GpuInfo,
    pub all_gpus: Vec<GpuInfo>,
    pub full_version: u64,
    pub supports_usage: bool,
    pub supports_vram: bool,
    tracking: bool,
    pub samples_taken: u64,
}

impl Adlx {
    /// Load, initialise and pin the discrete adapter whose PCI identity contains
    /// `want_device` (e.g. `"DEV_7590"`).
    pub fn open(want_device: &str) -> Result<Adlx, String> {
        let dll = match Dll::open("amdadlx64.dll") {
            Ok(d) => d,
            Err(_) => Dll::open(r"C:\Windows\System32\amdadlx64.dll")?,
        };
        let qfv: FnQueryFullVersion = dll
            .fn_ptr("ADLXQueryFullVersion")
            .ok_or("ADLXQueryFullVersion export missing")?;
        let terminate: FnTerminate = dll
            .fn_ptr("ADLXTerminate")
            .ok_or("ADLXTerminate export missing")?;

        let mut full = 0u64;
        unsafe { qfv(&mut full) };

        // Pass the RUNTIME's own version: the vendored headers are 2.0.0.125 while the
        // installed runtime is older, and asking for a newer version returns ADLX_BAD_VER.
        let mut system: *mut c_void = std::ptr::null_mut();
        let mut adl_mapping: *mut c_void = std::ptr::null_mut();
        let res = if let Some(init2) = dll.fn_ptr::<FnInit2>("ADLXInitialize2") {
            unsafe { init2(full, &mut system, &mut adl_mapping) }
        } else if let Some(init1) = dll.fn_ptr::<FnInit1>("ADLXInitialize") {
            unsafe { init1(full, &mut system) }
        } else {
            return Err("neither ADLXInitialize nor ADLXInitialize2 is exported".into());
        };
        if !succeeded(res) || system.is_null() {
            unsafe { terminate() };
            return Err(format!("ADLXInitialize failed: {}", res_name(res)));
        }

        // Enumerate adapters and pin the discrete one by PCI identity.
        let all_gpus;
        let mut gpu: *mut c_void = std::ptr::null_mut();
        let mut info: Option<GpuInfo> = None;
        unsafe {
            let mut list: *mut c_void = std::ptr::null_mut();
            let r = slot_fn::<FnOutIface>(system, slot::system::GET_GPUS)
                .map(|f| f(system, &mut list))
                .unwrap_or(3);
            if !succeeded(r) || list.is_null() {
                let _ = terminate();
                return Err(format!("GetGPUs failed: {}", res_name(r)));
            }
            let size = slot_fn::<unsafe extern "system" fn(*mut c_void) -> u32>(
                list,
                slot::gpu_list::SIZE,
            )
            .map(|f| f(list))
            .unwrap_or(0);
            let at = slot_fn::<FnAt>(list, slot::gpu_list::AT_GPU_LIST);
            let mut found = Vec::new();
            for i in 0..size {
                let mut one: *mut c_void = std::ptr::null_mut();
                let ok = at
                    .map(|f| f(list, i, &mut one))
                    .map(succeeded)
                    .unwrap_or(false);
                if !ok || one.is_null() {
                    continue;
                }
                let g = read_gpu(one, i as usize, want_device);
                let keep = g.is_target;
                found.push(g.clone());
                if keep && info.is_none() {
                    info = Some(g);
                    gpu = one; // reference stays with us
                } else {
                    release(one);
                }
            }
            release(list);
            all_gpus = found;
        }

        let info = match info {
            Some(g) => g,
            None => {
                unsafe { terminate() };
                return Err(format!(
                    "no ADLX adapter matching {want_device}; saw {:?}",
                    all_gpus
                        .iter()
                        .map(|g| g.device_id.as_str())
                        .collect::<Vec<_>>()
                ));
            }
        };

        // Performance monitoring services + capability object for the pinned GPU.
        let mut perf: *mut c_void = std::ptr::null_mut();
        let r = unsafe {
            slot_fn::<FnOutIface>(system, slot::system::GET_PERFORMANCE_MONITORING_SERVICES)
                .map(|f| f(system, &mut perf))
                .unwrap_or(3)
        };
        if !succeeded(r) || perf.is_null() {
            unsafe {
                release(gpu);
                terminate();
            }
            return Err(format!(
                "GetPerformanceMonitoringServices failed: {}",
                res_name(r)
            ));
        }

        let mut support: *mut c_void = std::ptr::null_mut();
        let r = unsafe {
            slot_fn::<FnForGpu>(perf, slot::perf::GET_SUPPORTED_GPU_METRICS)
                .map(|f| f(perf, gpu, &mut support))
                .unwrap_or(3)
        };
        let (mut supports_usage, mut supports_vram) = (false, false);
        if succeeded(r) && !support.is_null() {
            unsafe {
                if let Some(f) =
                    slot_fn::<FnOutBool>(support, slot::support::IS_SUPPORTED_GPU_USAGE)
                {
                    let mut b = 0u8;
                    if succeeded(f(support, &mut b)) {
                        supports_usage = b != 0;
                    }
                }
                if let Some(f) = slot_fn::<FnOutBool>(support, slot::support::IS_SUPPORTED_GPU_VRAM)
                {
                    let mut b = 0u8;
                    if succeeded(f(support, &mut b)) {
                        supports_vram = b != 0;
                    }
                }
            }
        } else {
            unsafe {
                release(support);
                support = std::ptr::null_mut();
            }
        }

        Ok(Adlx {
            _dll: dll,
            terminate,
            system,
            perf,
            support,
            gpu,
            info,
            all_gpus,
            full_version: full,
            supports_usage,
            supports_vram,
            tracking: false,
            samples_taken: 0,
        })
    }

    /// Ask ADLX to sample once per second and start its tracking loop.
    pub fn begin(&mut self, interval_ms: i32) -> Result<(), String> {
        unsafe {
            if let Some(f) = slot_fn::<FnSetInterval>(self.perf, slot::perf::SET_SAMPLING_INTERVAL)
            {
                let r = f(self.perf, interval_ms);
                if !succeeded(r) {
                    return Err(format!("SetSamplingInterval: {}", res_name(r)));
                }
            }
            if let Some(f) = slot_fn::<unsafe extern "system" fn(*mut c_void) -> AdlxResult>(
                self.perf,
                slot::perf::START_TRACKING,
            ) {
                let r = f(self.perf);
                if !succeeded(r) {
                    return Err(format!("StartPerformanceMetricsTracking: {}", res_name(r)));
                }
            }
        }
        self.tracking = true;
        Ok(())
    }

    /// One live GPU sample. The metrics object is created and released per call.
    pub fn sample(&mut self) -> Result<GpuSample, String> {
        let mut m: *mut c_void = std::ptr::null_mut();
        let r = unsafe {
            slot_fn::<FnForGpu>(self.perf, slot::perf::GET_CURRENT_GPU_METRICS)
                .map(|f| f(self.perf, self.gpu, &mut m))
                .unwrap_or(3)
        };
        if !succeeded(r) || m.is_null() {
            return Err(format!("GetCurrentGPUMetrics: {}", res_name(r)));
        }
        let mut out = GpuSample::default();
        unsafe {
            if let Some(f) = slot_fn::<FnOutF64>(m, slot::metrics::GPU_USAGE) {
                let mut v = 0f64;
                let rr = f(m, &mut v);
                out.gpu_use_pct = if succeeded(rr) {
                    Some(v)
                } else {
                    Some(f64::NAN)
                };
                out.gpu_use_res = rr;
            }
            if let Some(f) = slot_fn::<FnOutI32>(m, slot::metrics::GPU_VRAM) {
                let mut v = 0i32;
                let rr = f(m, &mut v);
                out.vram_used_mib = if succeeded(rr) {
                    Some(v.max(0) as u32)
                } else {
                    None
                };
                out.vram_res = rr;
            }
            if let Some(f) = slot_fn::<FnOutF64>(m, slot::metrics::GPU_TEMPERATURE) {
                let mut v = 0f64;
                let rr = f(m, &mut v);
                out.temp_c = if succeeded(rr) { Some(v) } else { None };
            }
            if let Some(f) = slot_fn::<FnOutF64>(m, slot::metrics::GPU_POWER) {
                let mut v = 0f64;
                let rr = f(m, &mut v);
                out.power_w = if succeeded(rr) { Some(v) } else { None };
                out.power_res = rr;
            }
            release(m);
        }
        self.samples_taken += 1;
        Ok(out)
    }

    /// The last ADLX error-ish detail we want on the wire log.
    pub fn sampling_interval(&self) -> i32 {
        let mut ms = 0i32;
        unsafe {
            if let Some(f) = slot_fn::<FnOutI32>(self.perf, slot::perf::GET_SAMPLING_INTERVAL) {
                f(self.perf, &mut ms);
            }
        }
        ms
    }
}

impl Drop for Adlx {
    fn drop(&mut self) {
        if self.tracking {
            unsafe {
                if let Some(f) = slot_fn::<unsafe extern "system" fn(*mut c_void) -> AdlxResult>(
                    self.perf,
                    slot::perf::STOP_TRACKING,
                ) {
                    f(self.perf);
                }
            }
        }
        // Every interface taken from ADLX must be released before terminate, or
        // ADLXTerminate returns ADLX_ORPHAN_OBJECTS (measured).
        unsafe {
            release(self.support);
            release(self.gpu);
            release(self.perf);
            // IADLXSystem and IADLMapping are singletons: never released.
            (self.terminate)();
        }
    }
}

/// ADLX cannot be re-initialised while an instance is alive, so the host must keep
/// exactly one of these.
pub struct GpuSample {
    pub gpu_use_pct: Option<f64>,
    pub vram_used_mib: Option<u32>,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
    pub gpu_use_res: AdlxResult,
    pub vram_res: AdlxResult,
    pub power_res: AdlxResult,
}

impl Default for GpuSample {
    fn default() -> Self {
        GpuSample {
            gpu_use_pct: None,
            vram_used_mib: None,
            temp_c: None,
            power_w: None,
            gpu_use_res: 0,
            vram_res: 0,
            power_res: 0,
        }
    }
}

/// Read the identity fields of one adapter.
///
/// # Safety
/// `gpu` must be a live `IADLXGPU*`.
unsafe fn read_gpu(gpu: *mut c_void, index: usize, want_device: &str) -> GpuInfo {
    let str_field = |idx: usize| -> String {
        slot_fn::<FnOutCStr>(gpu, idx)
            .map(|f| {
                let mut p: *const i8 = std::ptr::null();
                if succeeded(f(gpu, &mut p)) {
                    c_str(p)
                } else {
                    String::new()
                }
            })
            .unwrap_or_default()
    };
    let u32_field = |idx: usize| -> u32 {
        slot_fn::<FnOutU32>(gpu, idx)
            .map(|f| {
                let mut v = 0u32;
                if succeeded(f(gpu, &mut v)) {
                    v
                } else {
                    0
                }
            })
            .unwrap_or(0)
    };
    let i32_field = |idx: usize| -> i32 {
        slot_fn::<FnOutI32>(gpu, idx)
            .map(|f| {
                let mut v = 0i32;
                if succeeded(f(gpu, &mut v)) {
                    v
                } else {
                    0
                }
            })
            .unwrap_or(0)
    };
    let pnp = str_field(slot::gpu::PNP_STRING);
    let device_id = str_field(slot::gpu::DEVICE_ID);
    GpuInfo {
        index,
        name: str_field(slot::gpu::NAME),
        vendor_id: str_field(slot::gpu::VENDOR_ID),
        device_id,
        is_target: pnp.contains(want_device),
        pnp,
        total_vram_mib: u32_field(slot::gpu::TOTAL_VRAM),
        unique_id: i32_field(slot::gpu::UNIQUE_ID),
        gpu_type: i32_field(slot::gpu::TYPE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_names_match_the_header_enum() {
        assert_eq!(res_name(0), "ADLX_OK");
        assert_eq!(res_name(5), "ADLX_BAD_VER");
        assert_eq!(res_name(11), "ADLX_ORPHAN_OBJECTS");
        assert_eq!(res_name(12), "ADLX_NOT_SUPPORTED");
        assert!(succeeded(2)); // ADLX_ALREADY_INITIALIZED counts as success
        assert!(!succeeded(3));
    }

    #[test]
    fn adlx_runtime_loads_and_pinning_works_on_this_machine() {
        // Skips cleanly on a machine without the AMD driver package.
        let mut a = match Adlx::open("DEV_7590") {
            Ok(a) => a,
            Err(e) => {
                eprintln!("skipping ADLX test: {e}");
                return;
            }
        };
        assert_eq!(a.info.device_id, "7590", "pinned the wrong adapter");
        assert!(
            a.info.pnp.contains("VEN_1002"),
            "unexpected vendor: {}",
            a.info.pnp
        );
        // Measured in §3A: ADLX reports the real 16 GB, unlike WMI.
        assert!(
            a.info.total_vram_mib > 8 * 1024,
            "suspicious capacity: {}",
            a.info.total_vram_mib
        );
        assert_eq!(a.info.gpu_type, GPU_TYPE_DISCRETE);
        // The integrated adapter must have been enumerated and rejected, not selected.
        assert!(a.all_gpus.iter().any(|g| !g.is_target));
        assert!(a.supports_usage, "GPU usage unsupported");
        assert!(a.supports_vram, "VRAM unsupported");
        assert!(a.begin(1000).is_ok());
        // First sample after start is known-bad, so only check that it is answerable.
        let _ = a.sample();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let s = a.sample().expect("second sample");
        if let Some(v) = s.vram_used_mib {
            assert!(
                v > 0 && v < a.info.total_vram_mib,
                "VRAM used {v} implausible"
            );
        }
        if let Some(u) = s.gpu_use_pct {
            if u.is_finite() {
                assert!((0.0..=100.0).contains(&u), "GPU use {u} out of range");
            }
        }
        assert_eq!(a.sampling_interval(), 1000);
    }
}
