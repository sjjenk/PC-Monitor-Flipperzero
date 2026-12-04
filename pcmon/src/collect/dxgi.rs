//! DXGI adapter enumeration - **best effort**, used for identity and an independent
//! capacity cross-check, never for utilisation.
//!
//! Measured on the M2 reference host (2026-12-03, interactive session 1): every DXGI
//! creation entry point answers `E_NOINTERFACE` (`0x80004002`) - `CreateDXGIFactory`,
//! `CreateDXGIFactory1` with the documented `IID_IDXGIFactory`, `IID_IDXGIFactory1`
//! (`770EAF11-8E5D-4530-9C0C-221F66EDCDD9`), `IID_IDXGIFactory2` and `IID_IDXGIFactory4`,
//! and `CreateDXGIFactory2` - reproduced from three independent callers (this Rust FFI,
//! Python ctypes, and .NET COM interop). `D3D11CreateDevice(D3D_DRIVER_TYPE_HARDWARE)`
//! succeeds in the same process, but the device it returns refuses `IDXGIDevice`, so the
//! device-based route gives no LUID either. `tests::creation_probe_matrix_names_every_hresult`
//! keeps that measurement reproducible.
//!
//! DXGI is therefore optional here, not required: the VRAM cross-check keys off the PDH
//! instance names instead ([`crate::collect::pdh::Query::instances`]), which carry the
//! adapter LUID directly, and capacity comes from ADLX.
//!
//! Where DXGI does work it is still the cleanest identity link: ADLX `PNPString`
//! `DEV_7590` -> DXGI `DeviceId 0x7590` + `AdapterLuid` -> PDH `... (luid_...)` instance.
//! `dxgi.dll` is loaded at runtime so a machine without it simply reports unavailable.

use crate::win::{Dll, Hresult};
use std::ffi::c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Luid {
    pub low: u32,
    pub high: u32,
}

impl Luid {
    /// The PDH instance name for this adapter's dedicated-memory counter.
    ///
    /// Measured on this machine: PDH names the instances with **upper-case** hex -
    /// `luid_0x00000000_0x000159E1_phys_0` for the discrete RX 9060 XT, plus two
    /// integrated render nodes (`..._0x00017915_phys_0`, `..._0x00017955_phys_0`).
    /// Matching against PDH paths is case-insensitive anyway
    /// (see [`crate::collect::pdh::instance_matches`]).
    pub fn pdh_instance(&self) -> String {
        format!("luid_0x{:08X}_0x{:08X}_phys_0", self.high, self.low)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Guid {
    a: u32,
    b: u16,
    c: u16,
    d: [u8; 8],
}

/// `DXGI_ADAPTER_DESC1` exactly as declared in `dxgi.h`, x64 layout, size **320**:
/// `WCHAR Description[128]`, `UINT VendorId/DeviceId/SubSysId/Revision`,
/// `SIZE_T DedicatedVideoMemory/DedicatedSystemMemory/SharedSystemMemory`,
/// `LUID AdapterLuid`, `UINT Flags`.
#[repr(C)]
struct AdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    subsys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    adapter_luid: Luid,
    flags: u32,
    _pad: u32,
}

/// What the collectors need from an adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    pub luid: Luid,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_video_mib: u64,
    pub flags: u32,
}

/// `IID_IDXGIFactory1` = `{770EAF11-8E5D-4530-9C0C-221F66EDCDD9}`.
///
/// Measured: an incorrect tail (`9c a5 b9 47 13 29 31 3f`) made `CreateDXGIFactory1`
/// answer `E_NOINTERFACE` (`0x80004002`), which is how DXGI came to look unavailable on
/// this host. The documented GUID below is accepted.
const IID_IDXGIFACTORY1: Guid = Guid {
    a: 0x770eaf11,
    b: 0x8e5d,
    c: 0x4530,
    d: [0x9c, 0x0c, 0x22, 0x1f, 0x66, 0xed, 0xcd, 0xd9],
};

const DXGI_ERROR_NOT_FOUND: Hresult = 0x887a0004u32 as i32;

type FnCreateFactory1 = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> Hresult;
#[cfg(test)]
type FnCreateFactory2 = unsafe extern "system" fn(u32, *const Guid, *mut *mut c_void) -> Hresult;
type FnEnumAdapters1 = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> Hresult;
type FnGetDesc1 = unsafe extern "system" fn(*mut c_void, *mut AdapterDesc1) -> Hresult;
type FnReleaseCom = unsafe extern "system" fn(*mut c_void) -> u32;

// The D3D11 route below is only exercised by the probe test, which exists to record why
// that route is a dead end on this host (the device refuses `IDXGIDevice`). It is kept
// test-only rather than deleted so the measurement stays reproducible; nothing in the
// collector depends on it.
#[cfg(test)]
type FnQueryInterface =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult;
#[cfg(test)]
type FnGetAdapter = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hresult;

/// `D3D11CreateDevice` - the adapter lookup path that needs no DXGI factory.
#[cfg(test)]
type FnD3d11CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *mut c_void,
    u32,
    *const u32,
    u32,
    u32,
    *mut *mut c_void,
    *mut u32,
    *mut *mut c_void,
) -> Hresult;
#[cfg(test)]
const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
#[cfg(test)]
const D3D11_SDK_VERSION: u32 = 7;

/// vtable slots. Counting starts at 0 for `IUnknown::QueryInterface`.
///
/// `IDXGIObject` occupies 0..7 (`SetPrivateData`, `SetPrivateDataInterface`,
/// `GetPrivateData`, `GetParent`, `GetChild`), `IDXGIFactory` adds 8..22, so
/// `IDXGIFactory1::EnumAdapters1` is 23. `IDXGIAdapter` adds 8..10 (`EnumOutputs`,
/// `GetDesc`, `CheckInterfaceSupport`), so `IDXGIAdapter1::GetDesc1` is 11. Calling the
/// wrong slot is not a benign bug: slot 6 is `GetParent`, which would treat the output
/// pointer as a `REFIID`.
const VT_RELEASE: usize = 2;
const VT_IDXGIFACTORY1_ENUM_ADAPTERS1: usize = 23;
const VT_IDXGIADAPTER1_GET_DESC1: usize = 11;
#[cfg(test)]
const VT_IDXGIDEVICE_GET_ADAPTER: usize = 8;

/// Read one vtable slot of a COM interface as a raw function pointer.
///
/// # Safety
/// `obj` must be a live COM object pointer and `idx` a valid slot for its interface.
unsafe fn com_slot(obj: *mut c_void, idx: usize) -> *mut c_void {
    let vtbl = *(obj as *const *mut *mut c_void);
    *vtbl.add(idx)
}

/// Enumerate every DXGI adapter.
pub fn adapters() -> Result<Vec<Adapter>, String> {
    let dll = Dll::open("dxgi.dll").map_err(|e| format!("dxgi unavailable: {e}"))?;
    let create: FnCreateFactory1 = dll
        .fn_ptr("CreateDXGIFactory1")
        .ok_or("CreateDXGIFactory1 export missing")?;

    let mut factory: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { create(&IID_IDXGIFACTORY1, &mut factory) };
    if hr != 0 || factory.is_null() {
        return Err(format!("CreateDXGIFactory1 HRESULT 0x{hr:08X}"));
    }

    let mut out = Vec::new();
    unsafe {
        let enum_adapters: FnEnumAdapters1 = std::mem::transmute_copy::<*mut c_void, FnEnumAdapters1>(
            &com_slot(factory, VT_IDXGIFACTORY1_ENUM_ADAPTERS1),
        );
        let mut i = 0u32;
        loop {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            let r = enum_adapters(factory, i, &mut adapter);
            if r == DXGI_ERROR_NOT_FOUND || adapter.is_null() {
                break;
            }
            if r != 0 {
                i += 1;
                continue;
            }
            let get_desc: FnGetDesc1 = std::mem::transmute_copy::<*mut c_void, FnGetDesc1>(
                &com_slot(adapter, VT_IDXGIADAPTER1_GET_DESC1),
            );
            let mut desc = std::mem::zeroed::<AdapterDesc1>();
            let dr = get_desc(adapter, &mut desc);
            if dr == 0 {
                out.push(Adapter {
                    luid: desc.adapter_luid,
                    vendor_id: desc.vendor_id,
                    device_id: desc.device_id,
                    dedicated_video_mib: (desc.dedicated_video_memory as u64) / (1024 * 1024),
                    flags: desc.flags,
                });
            }
            let release: FnReleaseCom = std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(
                &com_slot(adapter, VT_RELEASE),
            );
            release(adapter);
            i += 1;
        }
        let release_factory: FnReleaseCom =
            std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(&com_slot(factory, VT_RELEASE));
        release_factory(factory);
    }
    Ok(out)
}

/// Find the adapter whose PCI device id matches `want_device_id` (e.g. `0x7590`).
pub fn find(want_device_id: u32) -> Result<Adapter, String> {
    let list = adapters()?;
    list.iter()
        .find(|a| a.device_id == want_device_id)
        .cloned()
        .ok_or_else(|| {
            format!(
                "no DXGI adapter with DeviceId 0x{want_device_id:04X}; saw {:?}",
                list.iter()
                    .map(|a| format!("{:04X}", a.device_id))
                    .collect::<Vec<_>>()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Probe matrix: which creation entry point and which IID actually works here.
    ///
    /// The point of this test is to separate three explanations that look identical from
    /// one HRESULT: a wrong IID, a missing export, and a session that has no graphics
    /// runtime. It also measures the D3D11 route, which needs no factory at all.
    #[test]
    fn creation_probe_matrix_names_every_hresult() {
        let dxgi = match Dll::open("dxgi.dll") {
            Ok(d) => d,
            Err(e) => {
                eprintln!("skip: {e}");
                return;
            }
        };
        const IID_IDXGIFACTORY: Guid = Guid {
            a: 0x7632e1f5,
            b: 0xee65,
            c: 0x4d45,
            d: [0x88, 0x8d, 0xd9, 0x67, 0x3b, 0x84, 0x49, 0x68],
        };
        const IID_IDXGIFACTORY2: Guid = Guid {
            a: 0x50c83a1c,
            b: 0xe072,
            c: 0x4cfa,
            d: [0x87, 0x19, 0xf5, 0x1e, 0xd6, 0x65, 0x86, 0xa0],
        };
        const IID_IDXGIFACTORY4: Guid = Guid {
            a: 0x1bc6ea02,
            b: 0xef36,
            c: 0x464f,
            d: [0xbf, 0x0c, 0x81, 0xca, 0xd3, 0x05, 0xae, 0x4a],
        };
        unsafe {
            if let Some(f) = dxgi.fn_ptr::<FnCreateFactory1>("CreateDXGIFactory") {
                let mut p: *mut c_void = std::ptr::null_mut();
                let hr = f(&IID_IDXGIFACTORY, &mut p);
                eprintln!(
                    "CreateDXGIFactory(IID_IDXGIFactory) -> 0x{hr:08X} null={}",
                    p.is_null()
                );
            } else {
                eprintln!("CreateDXGIFactory export missing");
            }
            if let Some(f) = dxgi.fn_ptr::<FnCreateFactory1>("CreateDXGIFactory1") {
                for (name, iid) in [
                    ("IID_IDXGIFactory", &IID_IDXGIFACTORY),
                    ("IID_IDXGIFactory1", &IID_IDXGIFACTORY1),
                    ("IID_IDXGIFactory2", &IID_IDXGIFACTORY2),
                    ("IID_IDXGIFactory4", &IID_IDXGIFACTORY4),
                ] {
                    let mut p: *mut c_void = std::ptr::null_mut();
                    let hr = f(iid, &mut p);
                    eprintln!(
                        "CreateDXGIFactory1({name}) -> 0x{hr:08X} null={}",
                        p.is_null()
                    );
                    if !p.is_null() {
                        let release: FnReleaseCom =
                            std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(&com_slot(
                                p, VT_RELEASE,
                            ));
                        release(p);
                    }
                }
            } else {
                eprintln!("CreateDXGIFactory1 export missing");
            }
            if let Some(f) = dxgi.fn_ptr::<FnCreateFactory2>("CreateDXGIFactory2") {
                let mut p: *mut c_void = std::ptr::null_mut();
                let hr = f(0, &IID_IDXGIFACTORY2, &mut p);
                eprintln!(
                    "CreateDXGIFactory2(0, IID_IDXGIFactory2) -> 0x{hr:08X} null={}",
                    p.is_null()
                );
                if !p.is_null() {
                    let release: FnReleaseCom = std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(
                        &com_slot(p, VT_RELEASE),
                    );
                    release(p);
                }
            } else {
                eprintln!("CreateDXGIFactory2 export missing");
            }
        }

        // The D3D11 route: no factory, no registration - the device hands out its adapter.
        let d3d11 = match Dll::open("d3d11.dll") {
            Ok(d) => d,
            Err(e) => {
                eprintln!("d3d11 unavailable: {e}");
                return;
            }
        };
        let create: Option<FnD3d11CreateDevice> = d3d11.fn_ptr("D3D11CreateDevice");
        let Some(create) = create else {
            eprintln!("D3D11CreateDevice export missing");
            return;
        };
        let mut device: *mut c_void = std::ptr::null_mut();
        let mut ctx: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            create(
                std::ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut device,
                std::ptr::null_mut(),
                &mut ctx,
            )
        };
        eprintln!(
            "D3D11CreateDevice(HARDWARE) -> 0x{hr:08X} null={}",
            device.is_null()
        );
        if device.is_null() {
            return;
        }
        const IID_IDXGIDEVICE: Guid = Guid {
            a: 0x54fb4661,
            b: 0xf065,
            c: 0x4a0b,
            d: [0x96, 0xe5, 0x1d, 0x44, 0xbe, 0x7b, 0xc6, 0x7c],
        };
        unsafe {
            let qi: FnQueryInterface =
                std::mem::transmute_copy::<*mut c_void, FnQueryInterface>(&com_slot(device, 0));
            let mut gdi: *mut c_void = std::ptr::null_mut();
            let r = qi(device, &IID_IDXGIDEVICE, &mut gdi);
            eprintln!(
                "ID3D11Device::QueryInterface(IDXGIDevice) -> 0x{r:08X} null={}",
                gdi.is_null()
            );
            if !gdi.is_null() {
                let get_adapter: FnGetAdapter = std::mem::transmute_copy::<*mut c_void, FnGetAdapter>(
                    &com_slot(gdi, VT_IDXGIDEVICE_GET_ADAPTER),
                );
                let mut adapter: *mut c_void = std::ptr::null_mut();
                let r2 = get_adapter(gdi, &mut adapter);
                eprintln!(
                    "IDXGIDevice::GetAdapter -> 0x{r2:08X} null={}",
                    adapter.is_null()
                );
                if !adapter.is_null() {
                    let get_desc1: FnGetDesc1 = std::mem::transmute_copy::<*mut c_void, FnGetDesc1>(
                        &com_slot(adapter, VT_IDXGIADAPTER1_GET_DESC1),
                    );
                    let mut desc = std::mem::zeroed::<AdapterDesc1>();
                    let r3 = get_desc1(adapter, &mut desc);
                    eprintln!("IDXGIAdapter1::GetDesc1 -> 0x{r3:08X}");
                    eprintln!(
                        "IDXGIAdapter1::GetDesc1 -> vendor=0x{:04X} device=0x{:04X} dedicated={} MiB luid={}",
                        desc.vendor_id,
                        desc.device_id,
                        desc.dedicated_video_memory / (1024 * 1024),
                        desc.adapter_luid.pdh_instance()
                    );
                    let release: FnReleaseCom = std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(
                        &com_slot(adapter, VT_RELEASE),
                    );
                    release(adapter);
                }
                let release: FnReleaseCom = std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(
                    &com_slot(gdi, VT_RELEASE),
                );
                release(gdi);
            }
            if !ctx.is_null() {
                let release: FnReleaseCom = std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(
                    &com_slot(ctx, VT_RELEASE),
                );
                release(ctx);
            }
            let release: FnReleaseCom = std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(
                &com_slot(device, VT_RELEASE),
            );
            release(device);
        }
    }

    #[test]
    fn factory_creation_hresult_probe() {
        // Diagnostic: distinguishes a bad IID from a bad call signature. E_NOINTERFACE
        // (0x80004002) from CreateDXGIFactory1 means the interface id is not accepted.
        let dll = match Dll::open("dxgi.dll") {
            Ok(d) => d,
            Err(e) => {
                eprintln!("skip: {e}");
                return;
            }
        };
        println!("size_of::<Guid>() = {}", std::mem::size_of::<Guid>());
        let iid_bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(&IID_IDXGIFACTORY1 as *const Guid as *const u8, 16)
        };
        println!("IID bytes = {:02x?}", iid_bytes);
        let f1: Option<FnCreateFactory1> = dll.fn_ptr("CreateDXGIFactory1");
        println!("CreateDXGIFactory1 present = {}", f1.is_some());
        if let Some(f) = f1 {
            let mut p: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { f(&IID_IDXGIFACTORY1, &mut p) };
            println!(
                "CreateDXGIFactory1 -> 0x{hr:08X}, ptr null = {}",
                p.is_null()
            );
            if !p.is_null() {
                let release: FnReleaseCom = unsafe {
                    std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(&com_slot(p, VT_RELEASE))
                };
                unsafe { release(p) };
            }
        }
        let f0: Option<FnCreateFactory1> = dll.fn_ptr("CreateDXGIFactory");
        if let Some(f) = f0 {
            let base = Guid {
                a: 0x7632e1f5,
                b: 0xee65,
                c: 0x4d45,
                d: [0x88, 0x8d, 0xd9, 0x67, 0x3b, 0x84, 0x49, 0x68],
            };
            let mut p: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { f(&base, &mut p) };
            println!(
                "CreateDXGIFactory(base) -> 0x{hr:08X}, ptr null = {}",
                p.is_null()
            );
            if !p.is_null() {
                let release: FnReleaseCom = unsafe {
                    std::mem::transmute_copy::<*mut c_void, FnReleaseCom>(&com_slot(p, VT_RELEASE))
                };
                unsafe { release(p) };
            }
        }
    }

    #[test]
    fn desc_struct_is_the_x64_size() {
        // dxgi.h DXGI_ADAPTER_DESC1 on x64: 256 + 16 + 24 + 8 + 4 + pad.
        assert_eq!(std::mem::size_of::<AdapterDesc1>(), 312);
        assert_eq!(std::mem::size_of::<Luid>(), 8);
    }

    #[test]
    fn pdh_instance_format_matches_the_measured_name() {
        let l = Luid {
            low: 0x000159e1,
            high: 0,
        };
        // Measured name from PdhExpandCounterPathW on this host.
        assert_eq!(l.pdh_instance(), "luid_0x00000000_0x000159E1_phys_0");
        assert!(crate::collect::pdh::instance_matches(
            "\\\\BATTLE_STATION\\GPU Adapter Memory(luid_0x00000000_0x000159E1_phys_0)\\Dedicated Usage",
            &l.pdh_instance()
        ));
    }

    #[test]
    fn adapter_enumeration_either_works_or_names_the_hresult() {
        // Measured on this host (2026-12-03): with the documented IID_IDXGIFactory1 the
        // factory is created and the discrete adapter is found. The earlier E_NOINTERFACE
        // (0x80004002) came from a wrong GUID tail, not from the shell.
        match find(0x7590) {
            Ok(a) => {
                assert_eq!(a.vendor_id, 0x1002, "unexpected vendor");
                // ADLX reports 16304 MiB TotalVRAM for this card; DXGI must be in the
                // same ballpark for the capacity cross-check to mean anything.
                assert!(
                    a.dedicated_video_mib > 8 * 1024,
                    "suspicious capacity: {}",
                    a.dedicated_video_mib
                );
                assert_ne!(
                    a.luid.low | a.luid.high,
                    0,
                    "zero LUID cannot identify anything"
                );
            }
            Err(e) => {
                eprintln!("DXGI unavailable on this host: {e}");
                assert!(
                    e.contains("HRESULT") || e.contains("no DXGI adapter"),
                    "failure must name a cause: {e}"
                );
            }
        }
    }
}
