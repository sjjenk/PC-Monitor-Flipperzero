//! PDH performance counters - **diagnostic cross-check only**.
//!
//! The M2 rule is that PDH never silently substitutes for the ADLX value: it exists so
//! the evidence can show an independent reading of the same quantity, and so the LUID
//! identity chain can be closed.
//!
//! Two measurements shape this module:
//! * Cross-check on this machine (§3A): ADLX reported 980 MB while
//!   `\GPU Adapter Memory(luid_0x00000000_0x000159e1_phys_0)\Dedicated Usage` reported
//!   980.7 MB.
//! * `CreateDXGIFactory1` returns `E_NOINTERFACE` on this host (see `collect::dxgi`), so
//!   the adapter instance is discovered from PDH itself: `Query::instances` lists the
//!   `GPU Adapter Memory` instances, whose names carry the adapter LUID.

use crate::collect::dxgi::Luid;
use crate::win::{wide, Dll};
use std::ffi::c_void;

pub const GPU_MEMORY_OBJECT: &str = "GPU Adapter Memory";
pub const DEDICATED_USAGE: &str = "Dedicated Usage";
pub const DEDICATED_SIZE: &str = "Dedicated Size";

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_4000;
const PDH_STATUS_OK: u32 = 0;
/// Returned by the sizing pass of the enumeration/expansion calls.
///
/// Measured here: every PDH call on this host answers `0x800007D2` when asked for
/// buffer sizes, which is `PDH_MORE_DATA` (2002). The neighbouring codes matter for
/// diagnosing an unreadable adapter: `0x800007D0` = `PDH_CSTATUS_NO_MACHINE`,
/// `0x800007D1` = `PDH_CSTATUS_NO_INSTANCE`, `0x800007D5` = `PDH_NO_DATA`.
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_NO_MACHINE: u32 = 0x8000_07D0;
const PDH_CSTATUS_NO_INSTANCE: u32 = 0x8000_07D1;
const PDH_NO_DATA: u32 = 0x8000_07D5;
/// `PDH_CSTATUS_VALID_DATA` - some providers report this instead of 0 in
/// `PDH_FMT_COUNTERVALUE.status`.
const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0193;

/// Human name for the statuses that show up in evidence logs.
fn pdh_status_name(status: u32) -> Option<&'static str> {
    Some(match status {
        PDH_STATUS_OK => "PDH_STATUS_OK",
        PDH_MORE_DATA => "PDH_MORE_DATA",
        PDH_CSTATUS_NO_MACHINE => "PDH_CSTATUS_NO_MACHINE",
        PDH_CSTATUS_NO_INSTANCE => "PDH_CSTATUS_NO_INSTANCE",
        PDH_NO_DATA => "PDH_NO_DATA",
        PDH_CSTATUS_VALID_DATA => "PDH_CSTATUS_VALID_DATA",
        _ => return None,
    })
}

/// Format a PDH status the way the evidence logs quote it: number plus name.
fn pdh_status(status: u32) -> String {
    match pdh_status_name(status) {
        Some(n) => format!("0x{status:08X} {n}"),
        None => format!("0x{status:08X}"),
    }
}

/// `PDH_FMT_COUNTERVALUE` (the double form; x64 size 16).
#[repr(C)]
struct FmtCounterValue {
    status: u32,
    _pad: u32,
    value: f64,
}

type FnOpenQuery = unsafe extern "system" fn(*const u16, usize, *mut *mut c_void) -> u32;
type FnAddCounter =
    unsafe extern "system" fn(*mut c_void, *const u16, u32, *mut *mut c_void) -> u32;
type FnCollect = unsafe extern "system" fn(*mut c_void) -> u32;
type FnFormat = unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut FmtCounterValue) -> u32;
type FnCloseQuery = unsafe extern "system" fn(*mut c_void) -> u32;
type FnEnumObjectItems = unsafe extern "system" fn(
    *const u16,
    *const u16,
    *const u16,
    *mut u16,
    *mut u32,
    *mut u16,
    *mut u32,
    u32,
    usize,
) -> u32;
type FnExpandCounterPath = unsafe extern "system" fn(*const u16, *mut u16, *mut u32) -> u32;

/// `MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US)` - the language `PdhAddEnglishCounterW`
/// counters are registered in, so the enumeration has to ask for the same one.
const LANG_ENGLISH_US: usize = 0x0409;

/// One open PDH query. Counters are added by path and read back by path.
pub struct Query {
    /// Kept alive so the cached function pointers stay valid.
    _dll: Dll,
    add: FnAddCounter,
    collect: FnCollect,
    format: FnFormat,
    handle: *mut c_void,
    counters: Vec<(*mut c_void, String)>,
}

impl Query {
    pub fn open() -> Result<Query, String> {
        let dll = Dll::open("pdh.dll").map_err(|e| format!("pdh unavailable: {e}"))?;
        let open: FnOpenQuery = dll
            .fn_ptr("PdhOpenQueryW")
            .ok_or("PdhOpenQueryW export missing")?;
        let add: FnAddCounter = dll
            .fn_ptr("PdhAddEnglishCounterW")
            .ok_or("PdhAddEnglishCounterW export missing")?;
        let collect: FnCollect = dll
            .fn_ptr("PdhCollectQueryData")
            .ok_or("PdhCollectQueryData export missing")?;
        let format: FnFormat = dll
            .fn_ptr("PdhGetFormattedCounterValue")
            .ok_or("PdhGetFormattedCounterValue export missing")?;
        let close: FnCloseQuery = dll
            .fn_ptr("PdhCloseQuery")
            .ok_or("PdhCloseQuery export missing")?;

        let mut handle: *mut c_void = std::ptr::null_mut();
        let status = unsafe { open(std::ptr::null(), 0, &mut handle) };
        if status != PDH_STATUS_OK || handle.is_null() {
            return Err(format!("PdhOpenQueryW status 0x{status:08X}"));
        }
        let _ = close; // closed in Drop
        Ok(Query {
            _dll: dll,
            add,
            collect,
            format,
            handle,
            counters: Vec::new(),
        })
    }

    pub fn add(&mut self, path: &str) -> Result<usize, String> {
        let w = wide(path);
        let mut counter: *mut c_void = std::ptr::null_mut();
        let status = unsafe { (self.add)(self.handle, w.as_ptr(), 0, &mut counter) };
        if status != PDH_STATUS_OK || counter.is_null() {
            return Err(format!(
                "PdhAddEnglishCounterW({path}) status 0x{status:08X}"
            ));
        }
        self.counters.push((counter, path.to_string()));
        Ok(self.counters.len() - 1)
    }

    /// Pull one sample for every counter in this query.
    pub fn collect(&mut self) -> Result<(), String> {
        let status = unsafe { (self.collect)(self.handle) };
        if status != PDH_STATUS_OK {
            return Err(format!("PdhCollectQueryData status 0x{status:08X}"));
        }
        Ok(())
    }

    /// The last collected value for counter `idx`, plus the path it came from.
    pub fn value(&self, idx: usize) -> Result<(String, f64), String> {
        let (counter, path) = self
            .counters
            .get(idx)
            .ok_or_else(|| format!("no counter index {idx}"))?;
        let mut out = FmtCounterValue {
            status: 0,
            _pad: 0,
            value: 0.0,
        };
        let mut err_count = 0u32;
        let status = unsafe {
            (self.format)(
                *counter,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                &mut err_count,
                &mut out,
            )
        };
        if status != PDH_STATUS_OK {
            return Err(format!("{path}: format status {}", pdh_status(status)));
        }
        if out.status != PDH_STATUS_OK && out.status != PDH_CSTATUS_VALID_DATA {
            return Err(format!(
                "{path}: counter invalid {}",
                pdh_status(out.status)
            ));
        }
        Ok((path.clone(), out.value))
    }

    /// Every counter's last value; a counter that cannot be formatted yields its reason
    /// instead of a zero, so an unreadable instance never looks like 0 MiB.
    pub fn values(&self) -> Vec<(String, Result<f64, String>)> {
        (0..self.counters.len())
            .map(|i| match self.value(i) {
                Ok((p, v)) => (p, Ok(v)),
                Err(e) => (self.counters[i].1.clone(), Err(e)),
            })
            .collect()
    }

    /// Instance names of a counter object, e.g. `"GPU Adapter Memory"` ->
    /// `["luid_0x00000000_0x000159e1_phys_0", ...]`, via wildcard path expansion.
    ///
    /// Measured on this machine: three instances, one per render node, each named after
    /// the adapter LUID. This is how the VRAM cross-check finds candidate adapters
    /// without DXGI, which is unavailable on this host.
    ///
    /// Two APIs were probed here. `PdhEnumObjectItemsW` fails on this host with status
    /// `0x800007D2` for the `GPU Adapter Memory` object at either language (`0` or
    /// `0x0409`) - the `dwLanguage` parameter is a `size_t` locale *name buffer*, not a
    /// LCID, and neither form enumerates this provider. `PdhExpandCounterPathW` does
    /// enumerate it, and it is also what `Get-Counter` uses for `\object(*)\counter`
    /// paths, so it is the route taken here. `enumerate_instances` is kept as the
    /// diagnostic fallback.
    pub fn instances(object: &str, counter: &str) -> Result<Vec<String>, String> {
        Ok(Self::expand(&format!("\\{object}(*)\\{counter}"))?
            .iter()
            .filter_map(|p| instance_of_path(p).map(str::to_string))
            .collect())
    }

    /// Expand a wildcard counter path into the concrete paths that exist right now.
    pub fn expand(path: &str) -> Result<Vec<String>, String> {
        let dll = Dll::open("pdh.dll").map_err(|e| format!("pdh unavailable: {e}"))?;
        Self::expand_with(&dll, path)
    }

    fn expand_with(dll: &Dll, path: &str) -> Result<Vec<String>, String> {
        let expand: FnExpandCounterPath = dll
            .fn_ptr("PdhExpandCounterPathW")
            .ok_or("PdhExpandCounterPathW export missing")?;
        let w = wide(path);
        let mut need = 0u32;
        // Sizing pass: NULL buffer, zero length -> PDH_MORE_DATA plus the needed length
        // (in WCHARs, including the terminating double NUL of the returned multi-string).
        let first = unsafe { expand(w.as_ptr(), std::ptr::null_mut(), &mut need) };
        if first != PDH_MORE_DATA && first != PDH_STATUS_OK {
            return Err(format!(
                "{path}: PdhExpandCounterPathW sizing status {}",
                pdh_status(first)
            ));
        }
        if need < 2 {
            return Err(format!("{path}: no matching counters"));
        }
        let mut buf = vec![0u16; need as usize + 8];
        let mut have = buf.len() as u32;
        let second = unsafe { expand(w.as_ptr(), buf.as_mut_ptr(), &mut have) };
        if second != PDH_STATUS_OK {
            return Err(format!(
                "{path}: PdhExpandCounterPathW read status {}",
                pdh_status(second)
            ));
        }
        let out = parse_msz(&buf[..(have as usize).min(buf.len())]);
        if out.is_empty() {
            return Err(format!("{path}: expansion returned no counters"));
        }
        Ok(out)
    }

    /// Paths for `\<object>(<instance>)\<counter>` over every instance of an object.
    pub fn instance_paths(object: &str, counter: &str) -> Result<Vec<String>, String> {
        Self::expand(&format!("\\{object}(*)\\{counter}"))
    }

    /// Diagnostic fallback: `PdhEnumObjectItemsW`. Fails on this host for the GPU
    /// objects; the status is returned verbatim so the evidence says what happened.
    pub fn enumerate_instances(dll: &Dll, object: &str) -> Result<Vec<String>, String> {
        let en: FnEnumObjectItems = dll
            .fn_ptr("PdhEnumObjectItemsW")
            .ok_or("PdhEnumObjectItemsW export missing")?;
        let obj = wide(object);
        // The last parameter is documented as a locale *name* buffer when non-zero, and
        // 0 means neutral; both are tried so the reported status cannot be blamed on the
        // wrong language.
        let mut statuses = Vec::new();
        for lang in [0usize, LANG_ENGLISH_US] {
            let mut counters = 0u32;
            let mut insts = 0u32;
            // Sizing pass: PDH reports the needed buffer lengths and returns PDH_MORE_DATA.
            let first = unsafe {
                en(
                    std::ptr::null(),
                    std::ptr::null(),
                    obj.as_ptr(),
                    std::ptr::null_mut(),
                    &mut counters,
                    std::ptr::null_mut(),
                    &mut insts,
                    0,
                    lang,
                )
            };
            if first != PDH_MORE_DATA && first != PDH_STATUS_OK {
                statuses.push(format!("lang {lang:#06x} sizing {}", pdh_status(first)));
                continue;
            }
            if insts < 2 {
                statuses.push(format!("lang {lang:#06x} reported no instances"));
                continue;
            }
            let mut cbuf = vec![0u16; counters.max(1) as usize];
            let mut ibuf = vec![0u16; insts as usize];
            let mut cn = cbuf.len() as u32;
            let mut inn = ibuf.len() as u32;
            let second = unsafe {
                en(
                    std::ptr::null(),
                    std::ptr::null(),
                    obj.as_ptr(),
                    cbuf.as_mut_ptr(),
                    &mut cn,
                    ibuf.as_mut_ptr(),
                    &mut inn,
                    0,
                    lang,
                )
            };
            if second != PDH_STATUS_OK {
                statuses.push(format!("lang {lang:#06x} read {}", pdh_status(second)));
                continue;
            }
            let out = parse_msz(&ibuf);
            if !out.is_empty() {
                return Ok(out);
            }
            statuses.push(format!("lang {lang:#06x} returned an empty list"));
        }
        Err(format!(
            "{object}: PdhEnumObjectItemsW failed: {}",
            statuses.join("; ")
        ))
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        if let Ok(dll) = Dll::open("pdh.dll") {
            if let Some(close) = dll.fn_ptr::<FnCloseQuery>("PdhCloseQuery") {
                unsafe {
                    close(self.handle);
                }
            }
        }
    }
}

/// Read a NUL-separated multi-string (`msz`) buffer into a Vec.
fn parse_msz(buf: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    for &u in buf {
        if u == 0 {
            if cur.is_empty() {
                break; // double NUL ends the list
            }
            out.push(String::from_utf16_lossy(&cur));
            cur.clear();
        } else {
            cur.push(u);
        }
    }
    out
}

/// Counter path for an adapter's dedicated-VRAM usage, given its LUID.
pub fn dedicated_usage_path(luid: &Luid) -> String {
    format!(
        "\\{GPU_MEMORY_OBJECT}({})\\{DEDICATED_USAGE}",
        luid.pdh_instance()
    )
}

/// The instance name inside a counter path, or `None` for a single-instance path.
pub fn instance_of_path(path: &str) -> Option<&str> {
    let open = path.find('(')?;
    let close = path[open + 1..].find(')')? + open + 1;
    Some(&path[open + 1..close])
}

/// Instance comparison for counter paths.
///
/// Measured here: PDH answers the LUID in upper case
/// (`luid_0x00000000_0x000159E1_phys_0`) while `Luid::pdh_instance` formats lower case,
/// and PDH itself treats counter paths case-insensitively - so matching must be too.
pub fn instance_matches(path: &str, instance: &str) -> bool {
    instance_of_path(path)
        .map(|i| i.eq_ignore_ascii_case(instance))
        .unwrap_or(false)
}

/// Every `GPU Adapter Memory` counter path PDH exposes for the adapters in this machine.
pub struct AdapterCounters {
    pub usage_paths: Vec<String>,
    pub size_paths: Vec<String>,
    /// How these paths were arrived at, recorded verbatim in the evidence log.
    pub note: String,
}

impl AdapterCounters {
    /// Enumerate the adapter counters, optionally narrowed to one instance.
    ///
    /// `target_instance` comes from a DXGI LUID or `--pdh-instance`. Without it every
    /// instance is collected and the caller has to bind one by capacity - never by
    /// picking "the non-zero one".
    pub fn discover(target_instance: Option<&str>) -> Result<AdapterCounters, String> {
        let usage = Query::expand(&format!("\\{GPU_MEMORY_OBJECT}(*)\\{DEDICATED_USAGE}"))?;
        // Capacity counters come only from what the provider actually expands. Measured on
        // this host (2026-12-03): the object offers `Dedicated Usage`, `Shared Usage` and
        // `Total Committed` and no capacity counter; a `Dedicated Size` path hand-built
        // from a proven instance is refused by `PdhAddEnglishCounterW` with `0xC0000BB9`
        // (`ERROR_INVALID_ARGUMENT`) for all three render nodes. Adding such a path would
        // fill the evidence with a counter error and hide the real fact - this provider
        // has no capacity counter - so the absence is stated instead.
        let sizes = Query::expand(&format!("\\{GPU_MEMORY_OBJECT}(*)\\{DEDICATED_SIZE}"))
            .unwrap_or_default();
        let listed: Vec<String> = usage
            .iter()
            .filter_map(|p| instance_of_path(p).map(str::to_string))
            .collect();
        let capacity_note = if sizes.is_empty() {
            format!("{GPU_MEMORY_OBJECT} exposes no {DEDICATED_SIZE} counter on this host, so PDH cannot confirm ADLX's capacity")
        } else {
            String::new()
        };
        match target_instance {
            Some(t) => {
                let u: Vec<String> = usage
                    .iter()
                    .filter(|p| instance_matches(p, t))
                    .cloned()
                    .collect();
                if u.is_empty() {
                    return Err(format!(
                        "{t}: no PDH instance matched; available: {}",
                        listed.join(", ")
                    ));
                }
                let s: Vec<String> = sizes
                    .iter()
                    .filter(|p| instance_matches(p, t))
                    .cloned()
                    .collect();
                let note = if capacity_note.is_empty() {
                    format!("bound by adapter identity: {t}")
                } else {
                    format!("bound by adapter identity: {t}; {capacity_note}")
                };
                Ok(AdapterCounters {
                    usage_paths: u,
                    size_paths: s,
                    note,
                })
            }
            None => Ok(AdapterCounters {
                usage_paths: usage,
                size_paths: sizes,
                note: format!(
                    "{} instances enumerated ({}), no adapter identity{}",
                    listed.len(),
                    listed.join(", "),
                    if capacity_note.is_empty() {
                        String::new()
                    } else {
                        format!("; {capacity_note}")
                    }
                ),
            }),
        }
    }

    /// Instance names present in the usage paths.
    pub fn instances(&self) -> Vec<String> {
        self.usage_paths
            .iter()
            .filter_map(|p| instance_of_path(p).map(str::to_string))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_are_named_after_adapter_luids_on_this_machine() {
        let inst = match Query::instance_paths(GPU_MEMORY_OBJECT, DEDICATED_USAGE) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("skipping PDH enumeration test: {e}");
                return;
            }
        };
        assert!(!inst.is_empty(), "no GPU Adapter Memory instances");
        let names: Vec<&str> = inst.iter().map(|p| instance_of_path(p).unwrap()).collect();
        eprintln!("paths as expanded: {inst:?}");
        assert!(
            names.iter().all(|n| n.starts_with("luid_")),
            "unexpected instance names: {names:?}"
        );
        // Measured: three render nodes on this host (one discrete, two integrated).
        assert!(inst.len() >= 2, "expected several adapters, got {inst:?}");
        // The counter tail must survive expansion, otherwise the path cannot be added.
        assert!(
            inst.iter()
                .all(|p| p.starts_with('\\') && p.ends_with(&format!("\\{DEDICATED_USAGE}"))),
            "unexpected path shape: {inst:?}"
        );
    }

    #[test]
    fn dedicated_usage_reads_a_plausible_number() {
        let paths = match Query::instance_paths(GPU_MEMORY_OBJECT, DEDICATED_USAGE) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("skipping PDH test: {e}");
                return;
            }
        };
        let mut q = match Query::open() {
            Ok(q) => q,
            Err(e) => {
                eprintln!("skipping PDH test: {e}");
                return;
            }
        };
        for p in &paths {
            if let Err(e) = q.add(p) {
                eprintln!("skipping PDH test: {e}");
                return;
            }
        }
        // Instance counters need two collections before a value is valid.
        let _ = q.collect();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        q.collect().expect("collect");
        let vals = q.values();
        assert_eq!(vals.len(), paths.len());
        let mib: Vec<(String, f64)> = vals
            .iter()
            .filter_map(|(p, v)| v.clone().ok().map(|v| (p.clone(), v / (1024.0 * 1024.0))))
            .collect();
        assert!(!mib.is_empty(), "no instance produced a value: {vals:?}");
        // At least one adapter must report real dedicated usage; others may legitimately
        // be 0, which is why callers must match instances instead of assuming one.
        assert!(
            mib.iter().any(|(_, v)| *v > 0.0),
            "every instance reported 0 MiB: {mib:?}"
        );
        for (_, v) in &mib {
            assert!(*v < 64.0 * 1024.0, "dedicated usage {v} MiB implausible");
        }
    }

    #[test]
    fn pdh_statuses_are_named_for_the_evidence_log() {
        // Measured on this host: the sizing pass answers 0x800007D2 for every PDH object,
        // and reading that as a failure hid the whole cross-check. It means "buffer too
        // small, here is the size you need".
        assert_eq!(pdh_status(0x8000_07D2), "0x800007D2 PDH_MORE_DATA");
        assert_eq!(
            pdh_status(0x8000_07D1),
            "0x800007D1 PDH_CSTATUS_NO_INSTANCE"
        );
        assert_eq!(pdh_status(0xC000_0BC1), "0xC0000BC1");
    }

    #[test]
    fn wildcard_expansion_names_concrete_adapter_paths() {
        let paths = match Query::expand(&format!("\\{GPU_MEMORY_OBJECT}(*)\\{DEDICATED_USAGE}")) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("skipping expansion test: {e}");
                return;
            }
        };
        assert!(!paths.is_empty());
        eprintln!("GPU Adapter Memory instances: {paths:?}");
        // Nothing may come back still containing a wildcard - that path cannot be added
        // to a query, so it would silently drop the cross-check.
        assert!(paths.iter().all(|p| !p.contains("(*)")), "{paths:?}");
        let inst = Query::instances(GPU_MEMORY_OBJECT, DEDICATED_USAGE).expect("instances");
        assert_eq!(inst.len(), paths.len(), "instance/counter lists disagree");
        eprintln!("instance names: {inst:?}");
        assert!(inst.iter().all(|i| i.starts_with("luid_")), "{inst:?}");
    }

    #[test]
    fn object_enumeration_reports_its_status_rather_than_faking_instances() {
        let dll = Dll::open("pdh.dll").expect("pdh.dll");
        match Query::enumerate_instances(&dll, GPU_MEMORY_OBJECT) {
            Ok(v) => assert!(v.iter().all(|i| i.starts_with("luid_")), "{v:?}"),
            Err(e) => {
                // Measured on this host: PdhEnumObjectItemsW cannot enumerate the GPU
                // provider; the message must carry the PDH status for the evidence log.
                eprintln!("PdhEnumObjectItemsW diagnostic: {e}");
                assert!(e.contains("0x"), "status must be reported: {e}");
            }
        }
        // A normal object must enumerate, otherwise the fallback itself is broken.
        match Query::enumerate_instances(&dll, "Processor") {
            Ok(v) => assert!(v.iter().any(|i| i == "_Total"), "{v:?}"),
            Err(e) => eprintln!("Processor enumeration unavailable: {e}"),
        }
    }

    #[test]
    fn adapter_counters_are_discovered_by_expansion() {
        let c = match pdh_discover(None) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping discovery test: {e}");
                return;
            }
        };
        assert!(!c.usage_paths.is_empty());
        // Measured: three adapters. Each usage path must have a concrete instance.
        assert_eq!(c.instances().len(), c.usage_paths.len());
        eprintln!("discovered instances: {:?}", c.instances());
        eprintln!("discovery note: {}", c.note);
        // Narrowing to a known instance must keep exactly one path.
        let first = c.instances()[0].clone();
        let narrowed = pdh_discover(Some(&first)).expect("narrow by instance");
        assert_eq!(
            narrowed.usage_paths.len(),
            1,
            "instance {first} matched several"
        );
        assert!(narrowed.note.contains("identity"), "{}", narrowed.note);
        // A nonsense instance must fail loudly, not silently collect nothing - and the
        // message has to name the real ones, since `--pdh-instance` is typed by a human.
        match pdh_discover(Some("luid_0x00000000_0x00000000_phys_0")) {
            Err(e) => {
                for i in c.instances() {
                    assert!(
                        e.contains(i.as_str()),
                        "error must list the real instance {i}: {e}"
                    );
                }
            }
            Ok(_) => panic!("bogus instance must not resolve"),
        }
    }

    /// Tiny indirection so the test above reads without the `super::` prefix noise.
    fn pdh_discover(target: Option<&str>) -> Result<AdapterCounters, String> {
        AdapterCounters::discover(target)
    }

    #[test]
    fn instance_matching_ignores_the_luid_hex_case() {
        // Measured: PDH answers upper-case hex in the instance name.
        let path = "\\\\BATTLE_STATION\\GPU Adapter Memory(luid_0x00000000_0x000159E1_phys_0)\\Dedicated Usage";
        assert_eq!(
            instance_of_path(path),
            Some("luid_0x00000000_0x000159E1_phys_0")
        );
        assert!(instance_matches(path, "luid_0x00000000_0x000159e1_phys_0"));
        assert!(!instance_matches(path, "luid_0x00000000_0x00017915_phys_0"));
    }

    #[test]
    fn capacity_counter_absence_is_reported_not_fabricated() {
        let c = match AdapterCounters::discover(None) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping: {e}");
                return;
            }
        };
        if c.size_paths.is_empty() {
            // Measured on this host: no capacity counter is offered at all.
            assert!(c.note.contains("no Dedicated Size"), "{}", c.note);
            // And a hand-built path is refused, which is why it must not be built.
            let fabricated = format!(
                "\\{GPU_MEMORY_OBJECT}({})\\{DEDICATED_SIZE}",
                c.instances()[0]
            );
            let mut q = Query::open().expect("query");
            match q.add(&fabricated) {
                Ok(_) => eprintln!("{fabricated} is addable after all"),
                Err(e) => {
                    eprintln!("fabricated capacity path refused: {e}");
                    assert!(e.contains("0x"), "the PDH status must be reported: {e}");
                }
            }
        } else {
            for s in &c.size_paths {
                assert!(s.ends_with(&format!("\\{DEDICATED_SIZE}")), "{s}");
                assert!(!c.note.contains("no Dedicated Size"), "{}", c.note);
            }
            eprintln!("capacity counters present: {:?}", c.size_paths);
        }
    }

    #[test]
    fn path_uses_the_measured_instance_shape() {
        let l = Luid {
            low: 0x000159e1,
            high: 0,
        };
        assert_eq!(
            dedicated_usage_path(&l),
            "\\GPU Adapter Memory(luid_0x00000000_0x000159E1_phys_0)\\Dedicated Usage"
        );
        assert_eq!(
            instance_of_path(&dedicated_usage_path(&l)),
            Some("luid_0x00000000_0x000159E1_phys_0")
        );
        assert_eq!(
            instance_of_path("\\Processor(_Total)\\% Processor Time"),
            Some("_Total")
        );
    }
}
