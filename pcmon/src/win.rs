//! Raw Win32 bindings, no crates.
//!
//! kernel32 is statically imported (std already links it). Everything else that could
//! be missing on a given machine - `amdadlx64.dll`, `pdh.dll`, `dxgi.dll` - is loaded at
//! runtime through [`Dll`] so a missing mechanism becomes "metric unavailable" instead of
//! a link-time dependency.

use std::ffi::c_void;

pub type Handle = *mut c_void;
pub type Hresult = i32;
pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const OPEN_EXISTING: u32 = 3;

/// `SETDTR` for `EscapeCommFunction`. The Flipper silently drops TX unless DTR is
/// asserted, so this is not optional.
pub const SETDTR: u32 = 5;
pub const SETRTS: u32 = 3;
pub const CLRDTR: u32 = 6;

/// `PurgeComm` flags.
pub const PURGE_TXABORT: u32 = 0x0001;
pub const PURGE_RXABORT: u32 = 0x0002;
pub const PURGE_TXCLEAR: u32 = 0x0004;
pub const PURGE_RXCLEAR: u32 = 0x0008;

/// DCB flag bits (MSVC bitfield layout, LSB first).
pub mod dcb_bits {
    pub const BINARY: u32 = 1 << 0;
    /// DTR_CONTROL_ENABLE
    pub const DTR_ENABLE: u32 = 1 << 4;
    /// RTS_CONTROL_DISABLE
    pub const RTS_DISABLE: u32 = 0 << 12;
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct FileTime {
    pub low: u32,
    pub high: u32,
}

impl FileTime {
    pub fn as_u64(&self) -> u64 {
        ((self.high as u64) << 32) | self.low as u64
    }
}

/// `MEMORYSTATUSEX` - field order and sizes must match the SDK exactly.
#[repr(C)]
pub struct MemoryStatusEx {
    pub length: u32,
    pub memory_load: u32,
    pub total_phys: u64,
    pub avail_phys: u64,
    pub total_page_file: u64,
    pub avail_page_file: u64,
    pub total_virtual: u64,
    pub avail_virtual: u64,
    pub avail_extended_virtual: u64,
}

impl MemoryStatusEx {
    pub fn new() -> Self {
        MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        }
    }
}

/// `DCB`, plain-field form. The bitfields are handled as one u32 because MSVC packs
/// them LSB-first and getting that wrong silently changes flow control.
#[repr(C)]
pub struct Dcb {
    pub length: u32,
    pub baud_rate: u32,
    pub flags: u32,
    pub reserved: u16,
    pub xon_lim: u16,
    pub xoff_lim: u16,
    pub byte_size: u8,
    pub parity: u8,
    pub stop_bits: u8,
    pub xon_char: i8,
    pub xoff_char: i8,
    pub error_char: i8,
    pub eof_char: i8,
    pub evt_char: i8,
    pub reserved1: u16,
}

/// `COMMTIMEOUTS`.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct CommTimeouts {
    pub read_interval_timeout: u32,
    pub read_total_timeout_multiplier: u32,
    pub read_total_timeout_constant: u32,
    pub write_total_timeout_multiplier: u32,
    pub write_total_timeout_constant: u32,
}

pub const MAXDWORD: u32 = 0xFFFF_FFFF;

#[link(name = "kernel32")]
extern "system" {
    pub fn GetSystemTimes(
        idle: *const FileTime,
        kernel: *const FileTime,
        user: *const FileTime,
    ) -> i32;
    pub fn GlobalMemoryStatusEx(buf: *mut MemoryStatusEx) -> i32;
    pub fn GetTickCount64() -> u64;
    pub fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    pub fn CloseHandle(h: Handle) -> i32;
    pub fn GetLastError() -> u32;
    pub fn ReadFile(
        h: Handle,
        buf: *mut u8,
        len: u32,
        read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    pub fn WriteFile(
        h: Handle,
        buf: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    pub fn GetCommState(h: Handle, dcb: *mut Dcb) -> i32;
    pub fn SetCommState(h: Handle, dcb: *const Dcb) -> i32;
    pub fn SetupComm(h: Handle, rx: u32, tx: u32) -> i32;
    pub fn SetCommTimeouts(h: Handle, timeouts: *const CommTimeouts) -> i32;
    pub fn EscapeCommFunction(h: Handle, function: u32) -> i32;
    pub fn PurgeComm(h: Handle, flags: u32) -> i32;
    pub fn ClearCommError(h: Handle, errors: *mut u32, stats: *mut c_void) -> i32;
    pub fn LoadLibraryW(path: *const u16) -> Handle;
    pub fn FreeLibrary(h: Handle) -> i32;
    pub fn GetProcAddress(module: Handle, name: *const i8) -> *mut c_void;
}

/// Monotonic milliseconds, used for sampling cadence and staleness (never seq).
pub fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Last-error string for diagnostics.
pub fn last_error() -> String {
    format!("GetLastError={}", unsafe { GetLastError() })
}

/// Encode a UTF-8 path as the UTF-16 NUL-terminated form Win32 wide APIs want.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A runtime-loaded DLL plus one symbol lookup. Kept tiny on purpose: the three
/// dynamically loaded mechanisms each cache what they need.
pub struct Dll {
    handle: Handle,
}

impl Dll {
    pub fn open(path_or_name: &str) -> Result<Dll, String> {
        let w = wide(path_or_name);
        let h = unsafe { LoadLibraryW(w.as_ptr()) };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return Err(format!(
                "LoadLibraryW({path_or_name}) failed: {}",
                last_error()
            ));
        }
        Ok(Dll { handle: h })
    }

    pub fn symbol(&self, name: &str) -> Option<*mut c_void> {
        let mut cstr = name.as_bytes().to_vec();
        cstr.push(0);
        let p = unsafe { GetProcAddress(self.handle, cstr.as_ptr() as *const i8) };
        if p.is_null() {
            None
        } else {
            Some(p)
        }
    }

    /// Read a symbol as a typed function pointer.
    pub fn fn_ptr<T>(&self, name: &str) -> Option<T> {
        self.symbol(name)
            .map(|p| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

impl Drop for Dll {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            unsafe {
                FreeLibrary(self.handle);
            }
        }
    }
}

/// Read a NUL-terminated `const char*` returned by a third-party API.
///
/// # Safety
/// `p` must point at a readable NUL-terminated C string that outlives this call.
pub unsafe fn c_str(p: *const i8) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0isize;
    loop {
        let c = *p.offset(i);
        if c == 0 {
            break;
        }
        out.push(c as u8);
        i += 1;
        if i > 4096 {
            break; // runaway guard
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_the_sdk() {
        // A wrong repr(C) size is the classic silent FFI corruption.
        assert_eq!(std::mem::size_of::<FileTime>(), 8);
        assert_eq!(std::mem::size_of::<MemoryStatusEx>(), 64);
        assert_eq!(std::mem::size_of::<Dcb>(), 28);
        assert_eq!(std::mem::size_of::<CommTimeouts>(), 20);
    }

    #[test]
    fn get_system_times_works() {
        let (mut idle, mut kernel, mut user) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        assert_ne!(ok, 0, "GetSystemTimes must succeed: {}", last_error());
        let (i, k, u) = (idle.as_u64(), kernel.as_u64(), user.as_u64());
        assert!(k > 0 && u > 0);
        // kernel time includes idle time, so idle <= kernel always.
        assert!(i <= k, "idle {i} must be <= kernel {k}");
    }

    #[test]
    fn global_memory_status_ex_works_and_is_sane() {
        let mut m = MemoryStatusEx::new();
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
        assert_ne!(ok, 0, "GlobalMemoryStatusEx: {}", last_error());
        assert!(m.total_phys > 0);
        assert!(
            m.avail_phys <= m.total_phys,
            "avail {} > total {}",
            m.avail_phys,
            m.total_phys
        );
        assert!(m.memory_load <= 100);
    }

    #[test]
    fn kernel32_dll_handle_is_loadable_by_name() {
        let d = Dll::open("kernel32.dll").expect("kernel32 must load");
        assert!(d
            .fn_ptr::<unsafe extern "system" fn() -> u64>("GetTickCount64")
            .is_some());
    }

    #[test]
    fn missing_dll_is_an_error_not_a_panic() {
        assert!(Dll::open("this_dll_does_not_exist_xyz.dll").is_err());
    }
}
