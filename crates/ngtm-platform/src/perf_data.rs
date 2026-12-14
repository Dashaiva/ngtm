//! Performance-tab data layer (shipping): PDH live counters + static device info.
//!
//! Discovery evidence (2026-12-12 probe, owner machine Win11 24H2/26100):
//! - PDH counter paths REQUIRE a leading backslash (`\Memory\Available Bytes`); without it
//!   every add returns `0xC0000BC0` (BAD_COUNTERNAME). `typeperf`/`Get-Counter` always pass
//!   backslashed paths — that asymmetry was the whole bug.
//! - `PdhGetFormattedCounterArrayW` item layout as written by pdh.dll is **stride 24**:
//!   `szName@0` (PWSTR), `u32@8`, pad@12, `f64@16` (PDH_FMT_DOUBLE). windows-sys's
//!   `PDH_FMT_COUNTERVALUE_ITEM_W` declares a 16-byte struct — too small, and PDH writes
//!   past it (heap AV). We allocate the exact `size` bytes PDH reports and parse the
//!   empirical layout ourselves.
//! - `PhysicalDisk(*)` instance names carry volume letters (`0 D:`, `3 C:`…) — no volume
//!   extents ioctl needed for the sidebar labels.
//! - CPUID leaf 4 is masked under a hypervisor; cache topology is not displayed, so it is
//!   not collected. SMBIOS (`GetSystemFirmwareTable('RSMB')`) is unavailable in VMs —
//!   memory speed/slots/form-factor are a documented deviation.
//! - Storage-device descriptor strings are ANSI at byte offsets (`VendorIdOffset@12`,
//!   `ProductIdOffset@16`, `ProductRevisionOffset@20`, `SerialNumberOffset@24`,
//!   `BusType@28`), verified against a "WDC WD40…" product string on a SATA disk.
//!
//! One bad counter degrades to zeros for that component (R6/R7 spirit): never a panic,
//! never a partial-query abort.

#![cfg(windows)]

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetIfTable2, IP_ADAPTER_ADDRESSES_LH, MIB_IF_TABLE2,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
    TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformation, GetLogicalProcessorInformationEx, GetTickCount64,
    GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, RelationCache,
};
use windows_sys::Win32::System::Threading::{
    GetActiveProcessorCount, GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use std::time::Instant;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem;
use std::sync::{Mutex, Once};

/// Counter-group keys. Each maps to one PDH counter added once at construction.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    ProcTotal,
    ProcCore,
    CpuFreq,
    MemAvail,
    MemCache,
    MemCommitted,
    MemLimit,
    MemPaged,
    MemNonpaged,
    DiskActive,
    DiskRead,
    DiskWrite,
    DiskResp,
    NetRx,
    NetTx,
    GpuDed,
    GpuShared,
    GpuUtil,
}

const COUNTERS: &[(Key, &str)] = &[
    (Key::ProcTotal, "\\Processor(_Total)\\% Processor Time"),
    (Key::ProcCore, "\\Processor(*)\\% Processor Time"),
    (Key::CpuFreq, "\\Processor Information(*)\\Processor Frequency"),
    (Key::MemAvail, "\\Memory\\Available Bytes"),
    (Key::MemCache, "\\Memory\\Cache Bytes"),
    (Key::MemCommitted, "\\Memory\\Committed Bytes"),
    (Key::MemLimit, "\\Memory\\Commit Limit"),
    (Key::MemPaged, "\\Memory\\Pool Paged Bytes"),
    (Key::MemNonpaged, "\\Memory\\Pool Nonpaged Bytes"),
    (Key::DiskActive, "\\PhysicalDisk(*)\\% Disk Time"),
    (Key::DiskRead, "\\PhysicalDisk(*)\\Disk Read Bytes/sec"),
    (Key::DiskWrite, "\\PhysicalDisk(*)\\Disk Write Bytes/sec"),
    (Key::DiskResp, "\\PhysicalDisk(*)\\Avg. Disk sec/Transfer"),
    (Key::NetRx, "\\Network Interface(*)\\Bytes Received/sec"),
    (Key::NetTx, "\\Network Interface(*)\\Bytes Sent/sec"),
    (Key::GpuDed, "\\GPU Adapter Memory(*)\\Dedicated Usage"),
    (Key::GpuShared, "\\GPU Adapter Memory(*)\\Shared Usage"),
    (Key::GpuUtil, "\\GPU Engine(*)\\Utilization Percentage"),
];

// ---------------------------------------------------------------------------
// Static device info (collected once)
// ---------------------------------------------------------------------------

/// CPU identity + topology. `base_mhz` is the registry `~MHz` (nominal); the live speed
/// comes from PDH `Processor Information` at sample time.
#[derive(Debug, Clone)]
pub struct CpuInfo {
    pub model: String,
    pub base_mhz: u32,
    pub sockets: usize,
    pub cores: usize,
    pub logical: usize,
    /// True when a hypervisor is present (CPUID leaf 1 ECX bit 31) — TM calls this
    /// "Virtualization: Enabled".
    pub virtualization: bool,
    /// Cache totals per level (L1 sums data+instruction across cores, TM-style), sorted
    /// by level. Decoded from `GetLogicalProcessorInformationEx` cache records (CPUID
    /// leaf 4 is masked under a hypervisor).
    pub caches: Vec<CacheLine>,
}

#[derive(Debug, Clone)]
pub struct CacheLine {
    pub level: u8,
    pub size_bytes: u64,
}

/// One physical disk. `model`/`bus` come from the storage-device descriptor (ANSI strings,
/// access-0 handle — no read access needed). Capacity + volume letter are filled per
/// snapshot from the PDH instance name (`"3 C:"`) and `GetDiskFreeSpaceExW`.
#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub index: usize,
    pub model: String,
    /// Bus label: "NVMe", "SATA", or "Bus <n>" for anything else (honest, not guessed).
    pub bus: String,
    /// Sum of the disk's formatted volume sizes (0 = unknown / query failed).
    pub formatted_bytes: u64,
    /// Disk hosts the system (boot) volume.
    pub is_system: bool,
    /// Disk hosts a page file.
    pub has_pagefile: bool,
    /// "HDD" / "SSD"; empty when the storage provider reports unspecified.
    pub media: String,
}

/// One network adapter: PDH instance name (= `MIB_IF_ROW2.Description`), link speed,
/// and the TM-parity identity fields (connection name, type, addresses, DNS servers).
#[derive(Debug, Clone)]
pub struct NetInfo {
    pub name: String,
    pub speed_bps: u64,
    /// Connection name (registry `Control\Network\{net-class}\{uid}\Connection\Name`).
    pub adapter_name: String,
    /// "Wi-Fi" for 802.11 media, "Ethernet" otherwise (TM treats virtual/tunnel as Ethernet).
    pub conn_type: String,
    /// First non-APIPA unicast IPv4 (GetAdaptersAddresses, joined by adapter GUID).
    pub ipv4: String,
    /// Preferred global IPv6 (2000::/3), else first non-link-local/ULA.
    pub ipv6: String,
    /// Primary configured DNS server for this adapter (DhcpNameServer, else static
    /// NameServer); empty when the adapter has no DNS configured.
    pub dns_servers: String,
}

/// One GPU (deduped display devices). EnumDisplayDevices exposes no adapter LUID, so PDH
/// GPU instances pair with names by dedicated-memory rank at sample time.
#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub name: String,
    /// Driver version string from Win32_VideoController (prewarm merge; empty until it lands).
    pub driver_version: String,
    /// Driver date as "M/d/yyyy" (prewarm merge; empty until it lands).
    pub driver_date: String,
    /// Total dedicated VRAM in bytes (nvidia-smi merge; 0 on non-NVIDIA or until it lands).
    pub dedicated_total_bytes: u64,
    /// DirectX feature level as "DirectX 12 (FL 12_2)" (prewarm D3D11 probe; empty on
    /// failure).
    pub dx_version: String,
    /// Device Manager-style physical location, e.g. "PCI bus 9, device 0, function 0"
    /// (DEVPKEY_Device_LocationInfo merge; empty until it lands).
    pub location: String,
    /// System hardware-reserved memory in bytes (installed RAM minus OS-visible; same
    /// value on every GPU row, 0 until the prewarm lands).
    pub hw_reserved_bytes: u64,
}

fn pw(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn pws(ptr: windows_sys::core::PWSTR, max_chars: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut n = 0usize;
    while n < max_chars && unsafe { *ptr.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr as *const u16, n) })
}

fn ansi_at(bytes: &[u8], off: usize) -> String {
    let mut end = off;
    while end < bytes.len() && bytes[end] != 0 {
        end += 1;
    }
    String::from_utf8_lossy(&bytes[off..end]).into_owned()
}

fn cpu_info() -> CpuInfo {
    let mut model = String::new();
    let mut base_mhz = 0u32;
    // SAFETY: registry reads against a fixed HKLM path; buffers are bounded stack arrays.
    unsafe {
        let mut hkey = mem::zeroed();
        let rc = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            pw("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0").as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        );
        if rc == 0 {
            let mut buf = [0u16; 512];
            let mut len = (buf.len() * 2) as u32;
            if RegQueryValueExW(
                hkey,
                pw("ProcessorNameString").as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            ) == 0
            {
                model = wide(&buf).trim().to_string();
            }
            let mut dword = [0u8; 4];
            let mut dlen = 4u32;
            if RegQueryValueExW(
                hkey,
                pw("~MHz").as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dword.as_mut_ptr(),
                &mut dlen,
            ) == 0
            {
                base_mhz = u32::from_ne_bytes(dword);
            }
            RegCloseKey(hkey);
        }
    }
    // Topology: packages + cores from the logical-processor records; logical = active mask.
    let mut sockets = 0usize;
    let mut cores = 0usize;
    // SAFETY: first call sizes the buffer (returns 0/false with the needed length); the
    // second fills it. Record size is the declared struct.
    unsafe {
        let mut len = 0u32;
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len);
        if len > 0 {
            let mut buf = vec![0u8; len as usize];
            if GetLogicalProcessorInformation(buf.as_mut_ptr() as *mut _, &mut len) != 0 {
                let sz = mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
                let mut off = 0;
                while off + sz <= buf.len() {
                    let rec = &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION);
                    match rec.Relationship {
                        0 => cores += 1, // RelationProcessorCore
                        3 => sockets += 1, // RelationNumaNode? no: 3 = RelationProcessorPackage
                        _ => {}
                    }
                    off += sz;
                }
            }
        }
    }
    let logical = unsafe { GetActiveProcessorCount(0xffff) } as usize;
    // Audit m5: the CPUID hypervisor bit (ecx>>31) means "a hypervisor is ACTIVE" (VBS/
    // WSL2/VM), not "firmware VT-x/AMD-V is enabled" — TM parity wants the firmware state.
    // PF_VIRT_FIRMWARE_ENABLED (21) answers it; fall back to the hypervisor bit for guests
    // where the firmware feature reads false inside a VM.
    let virt_firmware = unsafe {
        use windows_sys::Win32::System::Threading::{
            IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED,
        };
        IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED)
    };
    let virtualization = virt_firmware != 0
        || (core::arch::x86_64::__cpuid_count(1, 0).ecx >> 31) & 1 == 1;
    CpuInfo {
        model,
        base_mhz,
        sockets: sockets.max(1),
        cores: cores.max(1),
        logical: logical.max(cores),
        virtualization,
        caches: cache_topology(),
    }
}

/// Cache totals per level via `GetLogicalProcessorInformationEx(RelationCache)` — the
/// records carry the real `Level` (no size heuristics). Each record is walked with its
/// own `Size` stride (variable-length records).
fn cache_topology() -> Vec<CacheLine> {
    let mut per_level: HashMap<u8, u64> = HashMap::new();
    // SAFETY: first call sizes the buffer (false + needed length); second fills it. Records
    // are walked by their own Size field; Relationship compares against the declared enum.
    unsafe {
        let mut len = 0u32;
        GetLogicalProcessorInformationEx(RelationCache, std::ptr::null_mut(), &mut len);
        if len > 0 {
            let mut buf = vec![0u8; len as usize];
            if GetLogicalProcessorInformationEx(
                RelationCache,
                buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
                &mut len,
            ) != 0
            {
                let mut off = 0usize;
                while off + 8 <= buf.len() {
                    let rec =
                        &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
                    let sz = rec.Size as usize;
                    if sz < 8 || off + sz > buf.len() {
                        break;
                    }
                    if rec.Relationship == RelationCache {
                        let c = &rec.Anonymous.Cache;
                        *per_level.entry(c.Level).or_default() += c.CacheSize as u64;
                    }
                    off += sz;
                }
            }
        }
    }
    let mut v: Vec<CacheLine> = per_level
        .into_iter()
        .map(|(level, size_bytes)| CacheLine { level, size_bytes })
        .collect();
    v.sort_by_key(|c| c.level);
    v
}

/// Total handle count across accessible processes (ToolHelp walk + per-pid
/// `GetProcessHandleCount`). Sampled at a slow cadence (≥5 s apart) on the Performance
/// tab only — never on the 1 Hz hot path. Protected pids fail to open and are skipped.
fn sample_handles() -> u64 {
    let mut total = 0u64;
    // SAFETY: snapshot handle closed on every path; per-pid handles closed after the query.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut pe: PROCESSENTRY32W = mem::zeroed();
        pe.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let pid = pe.th32ProcessID;
                if pid != 0 {
                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                    if !h.is_null() && h != INVALID_HANDLE_VALUE {
                        let mut c = 0u32;
                        if GetProcessHandleCount(h, &mut c) != 0 {
                            total += c as u64;
                        }
                        CloseHandle(h);
                    }
                }
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    total
}

fn bus_label(bus: u32) -> String {
    match bus {
        11 => "SATA".into(),
        17 => "NVMe".into(),
        8 => "Fibre Channel".into(),
        10 => "USB".into(),
        0 | _ => format!("Bus {bus}"),
    }
}

/// Probe `\\.\PhysicalDriveN` with an access-0 handle (verified working; GENERIC_READ is
/// denied in restricted contexts) and read the storage-device descriptor.
fn disks_static() -> Vec<DiskInfo> {
    let mut out = Vec::new();
    // SAFETY: access-0 CreateFile + buffered DeviceIoControl; descriptor parsed at fixed
    // offsets with bounds checks; no write access requested.
    unsafe {
        for n in 0..16 {
            let path = format!("\\\\.\\PhysicalDrive{n}");
            let h = CreateFileW(
                pw(&path).as_ptr(),
                0,
                0x0000_0001 | 0x0000_0002, // FILE_SHARE_READ | FILE_SHARE_WRITE
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                continue; // no such disk (gaps are normal)
            }
            // IOCTL_STORAGE_QUERY_PROPERTY (0x2D1400), StorageDeviceProperty + StandardQuery.
            #[repr(C)]
            struct PropQuery {
                prop: u32,
                qtype: u32,
                _params: [u8; 1],
            }
            let q = PropQuery { prop: 0, qtype: 0, _params: [0] };
            let mut desc = [0u8; 512];
            let mut ret = 0u32;
            let ok = DeviceIoControl(
                h,
                0x002D_1400,
                &q as *const PropQuery as *const c_void,
                mem::size_of::<PropQuery>() as u32,
                desc.as_mut_ptr() as *mut c_void,
                512,
                &mut ret,
                std::ptr::null_mut(),
            );
            if ok != 0 && (ret as usize) >= 36 {
                let w = |i: usize| u32::from_ne_bytes(desc[i * 4..i * 4 + 4].try_into().unwrap());
                let bus = bus_label(w(7)); // BusType @ byte 28
                let prod_off = w(4) as usize; // ProductIdOffset @ byte 16
                let rev_off = w(5) as usize; // ProductRevisionOffset @ byte 20
                let mut model = ansi_at(&desc, prod_off);
                let rev = ansi_at(&desc, rev_off);
                if !rev.is_empty() {
                    if !model.is_empty() {
                        model.push(' ');
                    }
                    model.push_str(&rev);
                }
                out.push(DiskInfo {
                    index: n,
                    model: if model.is_empty() { format!("Disk {n}") } else { model },
                    bus,
                    formatted_bytes: 0,
                    is_system: false,
                    has_pagefile: false,
                    media: String::new(),
                });
            } else {
                out.push(DiskInfo {
                index: n,
                model: format!("Disk {n}"),
                bus: "unknown".into(),
                formatted_bytes: 0,
                is_system: false,
                has_pagefile: false,
                media: String::new(),
            });
            }
            CloseHandle(h);
        }
    }
    out
}

fn wmi_str(row: &HashMap<String, wmi::Variant>, key: &str) -> String {
    match row.get(key) {
        Some(wmi::Variant::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Drive letter from "F:\pagefile.sys" / "\\??\F:\pagefile.sys" / "C:\Windows".
fn drive_letter_of(path: &str) -> Option<char> {
    let head = path.split(':').next()?;
    let c = head.chars().last()?;
    if c.is_alphabetic() {
        Some(c.to_ascii_lowercase())
    } else {
        None
    }
}

/// Disk index from an association path like `...Win32_DiskDrive.DeviceID="\\\\.\\PHYSICALDRIVE0"`.
fn parse_physicaldrive_idx(path: &str) -> Option<usize> {
    let i = path.find("PHYSICALDRIVE")? + "PHYSICALDRIVE".len();
    let nums: String = path[i..].chars().take_while(|c| c.is_ascii_digit()).collect();
    if nums.is_empty() {
        None
    } else {
        nums.parse().ok()
    }
}

/// Volume letter from "E:" or `...Win32_LogicalDisk.DeviceID="E:"`.
fn parse_logicaldisk_letter(s: &str) -> Option<char> {
    let tail = match s.rfind("DeviceID=\"") {
        Some(i) => &s[i + "DeviceID=\"".len()..],
        None => s,
    };
    let mut it = tail.chars();
    let c = it.next()?;
    if !c.is_alphabetic() || it.next() != Some(':') {
        return None;
    }
    Some(c.to_ascii_lowercase())
}

/// WMI one-shot enrichment for [`DiskInfo`]: formatted size (sum of the disk's
/// volume sizes), system-disk / page-file flags (drive -> partition -> volume
/// association chain), and media type (HDD/SSD) from the Storage namespace.
/// Any failed query degrades to defaults — never a panic (R6/R7).
fn disk_extras(mut disks: Vec<DiskInfo>) -> Vec<DiskInfo> {
    let mut sys_letter: Option<char> = None;
    let mut pf_letters: Vec<char> = Vec::new();
    let mut disk_parts: HashMap<usize, Vec<String>> = HashMap::new();
    let mut part_vols: HashMap<String, Vec<char>> = HashMap::new();
    let mut vol_sizes: HashMap<char, u64> = HashMap::new();

    if let Ok(con) = wmi::WMIConnection::new() {
        if let Ok(rows) =
            con.raw_query::<HashMap<String, wmi::Variant>>("SELECT SystemDirectory FROM Win32_OperatingSystem")
        {
            sys_letter = rows
                .first()
                .and_then(|r| drive_letter_of(&wmi_str(r, "SystemDirectory")));
        }
        let mut pf =
            con.raw_query("SELECT Name FROM Win32_PageFileUsage");
        if pf.as_ref().map(|v| v.is_empty()).unwrap_or(true) {
            pf = con.raw_query("SELECT Name FROM Win32_PageFileSetting");
        }
        if let Ok(rows) = pf {
            for r in &rows {
                if let Some(c) = drive_letter_of(&wmi_str(r, "Name")) {
                    pf_letters.push(c);
                }
            }
        }
        if let Ok(rows) =
            con.raw_query::<HashMap<String, wmi::Variant>>("SELECT Antecedent, Dependent FROM Win32_DiskDriveToDiskPartition")
        {
            for r in &rows {
                if let Some(idx) = parse_physicaldrive_idx(&wmi_str(r, "Antecedent")) {
                    disk_parts.entry(idx).or_default().push(wmi_str(r, "Dependent"));
                }
            }
        }
        if let Ok(rows) =
            con.raw_query::<HashMap<String, wmi::Variant>>("SELECT Antecedent, Dependent FROM Win32_LogicalDiskToPartition")
        {
            for r in &rows {
                if let Some(letter) = parse_logicaldisk_letter(&wmi_str(r, "Dependent")) {
                    part_vols.entry(wmi_str(r, "Antecedent")).or_default().push(letter);
                }
            }
        }
        if let Ok(rows) =
            con.raw_query::<HashMap<String, wmi::Variant>>("SELECT DeviceID, Size FROM Win32_LogicalDisk")
        {
            for r in &rows {
                if let Some(letter) = parse_logicaldisk_letter(&wmi_str(r, "DeviceID")) {
                    vol_sizes.insert(letter, wmi_num(r, "Size"));
                }
            }
        }
    }

    for d in &mut disks {
        let mut letters: Vec<char> = Vec::new();
        let mut formatted = 0u64;
        if let Some(parts) = disk_parts.get(&d.index) {
            for part in parts {
                if let Some(vs) = part_vols.get(part.as_str()) {
                    for &l in vs {
                        if !letters.contains(&l) {
                            letters.push(l);
                        }
                        formatted =
                            formatted.saturating_add(vol_sizes.get(&l).copied().unwrap_or(0));
                    }
                }
            }
        }
        d.formatted_bytes = formatted;
        d.is_system = sys_letter.map(|s| letters.contains(&s)).unwrap_or(false);
        d.has_pagefile = pf_letters.iter().any(|l| letters.contains(l));
    }

    if let Ok(st) =
        wmi::WMIConnection::with_namespace_path("ROOT\\Microsoft\\Windows\\Storage")
    {
        if let Ok(rows) =
            st.raw_query::<HashMap<String, wmi::Variant>>("SELECT DeviceId, MediaType FROM MSFT_PhysicalDisk")
        {
            for r in &rows {
                if let Ok(idx) = wmi_str(r, "DeviceId").parse::<usize>() {
                    if let Some(d) = disks.iter_mut().find(|x| x.index == idx) {
                        d.media = match wmi_num(r, "MediaType") {
                            3 => "HDD".into(),
                            4 => "SSD".into(),
                            _ => String::new(),
                        };
                    }
                }
            }
        }
    }
    disks
}

fn nets_static() -> Vec<NetInfo> {
    // TM-parity identity per adapter: connection name (registry), type (MIB),
    // unicast IPv4/IPv6 (GetAdaptersAddresses, joined by adapter GUID).
    let mut v4s: HashMap<String, String> = HashMap::new();
    let mut v6_global: HashMap<String, String> = HashMap::new();
    let mut v6_other: HashMap<String, String> = HashMap::new();
    // SAFETY: GetAdaptersAddresses fills a caller buffer (size probed via
    // ERROR_INSUFFICIENT_BUFFER = 122); the returned linked lists live inside that
    // buffer. Same bounded-FFI pattern as the registry helpers above.
    unsafe {
        let mut size = 15_000u32;
        let mut buf = vec![0u8; size as usize];
        let mut rc;
        // Audit C5: cap the buffer-growth retry loop (pathological 122 responses must not
        // spin forever — R6) and never deref a zero-size buffer.
        let mut tries = 0u32;
        loop {
            rc = GetAdaptersAddresses(
                0,
                0,
                std::ptr::null_mut(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            );
            if rc != 122 {
                break;
            }
            tries += 1;
            if tries >= 4 || size == 0 {
                break;
            }
            buf = vec![0u8; size as usize];
        }
        if rc == 0 && size > 0 {
            let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            loop {
                let a = &*cur;
                let key = narrow_str(a.AdapterName).to_uppercase();
                let mut v4: Option<String> = None;
                let mut g6: Option<String> = None;
                let mut o6: Option<String> = None;
                let mut u = a.FirstUnicastAddress;
                while !u.is_null() {
                    let ua = &*u;
                    // Audit C5: read through the raw pointer guarded by the ACTUAL
                    // sockaddr length (iSockaddrLength) — the old code built a 28-byte
                    // &SAProbe reference even for 16-byte sockaddr_in (UB on page edges).
                    let lp = ua.Address.lpSockaddr;
                    let sock_len = ua.Address.iSockaddrLength;
                    if !lp.is_null() && sock_len >= 2 {
                        let fam = *(lp as *const u16);
                        if fam == 2 && sock_len >= 16 {
                            // AF_INET - skip APIPA (169.254/16)
                            let o = std::slice::from_raw_parts((lp as *const u8).add(4), 4);
                            if !(o[0] == 169 && o[1] == 254) && v4.is_none() {
                                v4 = Some(format!("{}.{}.{}.{}", o[0], o[1], o[2], o[3]));
                            }
                        } else if fam == 23 && sock_len >= 24 {
                            // AF_INET6 - prefer the global 2000::/3 address (TM shows
                            // the public one, not ULA/link-local); fallback skips those.
                            let b = std::slice::from_raw_parts((lp as *const u8).add(8), 16);
                            let s = ipv6_str(b);
                            if b[0] & 0xE0 == 0x20 {
                                if g6.is_none() {
                                    g6 = Some(s);
                                }
                            } else if !(b[0] == 0xFE && b[1] == 0x80)
                                && b[0] & 0xFE != 0xFC
                                && o6.is_none()
                            {
                                o6 = Some(s);
                            }
                        }
                    }
                    u = ua.Next;
                }
                if !key.is_empty() {
                    if let Some(s) = v4 {
                        v4s.insert(key.clone(), s);
                    }
                    if let Some(s) = g6 {
                        v6_global.insert(key.clone(), s);
                    }
                    if let Some(s) = o6 {
                        v6_other.insert(key.clone(), s);
                    }
                }
                if a.Next.is_null() {
                    break;
                }
                cur = a.Next;
            }
        }
    }
    let mut out = Vec::new();
    // SAFETY: GetIfTable2 fills the table pointer on success; FreeMibTable releases it
    // (same pattern as windows.rs sample_net_split).
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table) == 0 && !table.is_null() {
            let t = &*table;
            let rows = t.Table.as_ptr();
            for i in 0..t.NumEntries as usize {
                let r = &*rows.add(i);
                let name = wide(&r.Description);
                if name.is_empty() {
                    continue;
                }
                let speed = r.ReceiveLinkSpeed.max(r.TransmitLinkSpeed);
                let key = guid_str(&r.InterfaceGuid);
                let mut adapter_name = net_conn_name(&key);
                if adapter_name.is_empty() {
                    adapter_name = name.clone();
                }
                let conn_type = if r.Type == 71 { "Wi-Fi" } else { "Ethernet" };
                let up = key.to_uppercase();
                out.push(NetInfo {
                    name,
                    speed_bps: speed,
                    adapter_name,
                    conn_type: conn_type.to_string(),
                    ipv4: v4s.get(&up).cloned().unwrap_or_default(),
                    ipv6: v6_global
                        .get(&up)
                        .or_else(|| v6_other.get(&up))
                        .cloned()
                        .unwrap_or_default(),
                    dns_servers: net_dns_servers(&key),
                });
            }
            FreeMibTable(table as *const c_void);
        }
    }
    out
}

fn ipv6_str(b: &[u8]) -> String {
    b.chunks(2)
        .map(|c| format!("{:x}", u16::from_be_bytes([c[0], c[1]])))
        .collect::<Vec<_>>()
        .join(":")
}

/// "{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}" from a windows-sys GUID.
fn guid_str(g: &windows_sys::core::GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

/// Primary configured DNS server for an adapter (registry Tcpip\Parameters\Interfaces\
/// {guid}): DhcpNameServer (DHCP-assigned, space-separated) else NameServer (static).
fn net_dns_servers(guid: &str) -> String {
    let path = format!(
        "SYSTEM\\CurrentControlSet\\Services\\Tcpip\\Parameters\\Interfaces\\{}",
        guid
    );
    let mut out = String::new();
    // SAFETY: fixed HKLM path, bounded stack buffer; RegCloseKey on every open.
    unsafe {
        let mut hkey = mem::zeroed();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            pw(&path).as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        ) == 0
        {
            let mut buf = [0u16; 256];
            let mut len = (buf.len() * 2) as u32;
            let mut ty = 0u32;
            if RegQueryValueExW(
                hkey,
                pw("DhcpNameServer").as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            ) == 0
                && ty == 1
            {
                out = wide(&buf);
            }
            if out.is_empty() {
                let mut len = (buf.len() * 2) as u32;
                if RegQueryValueExW(
                    hkey,
                    pw("NameServer").as_ptr(),
                    std::ptr::null_mut(),
                    &mut ty,
                    buf.as_mut_ptr() as *mut u8,
                    &mut len,
                ) == 0
                    && ty == 1
                {
                    out = wide(&buf);
                }
            }
            RegCloseKey(hkey);
        }
    }
    // Space-separated list; the first entry is the primary resolver.
    out.split_whitespace().next().unwrap_or("").to_string()
}

/// Connection name (what the Network Connections folder / TM call it, e.g. "Ethernet")
/// from the Net-class registry key; empty when absent.
fn net_conn_name(guid: &str) -> String {
    let path = format!(
        "SYSTEM\\CurrentControlSet\\Control\\Network\\{{4d36e972-e325-11ce-bfc1-08002be10318}}\\{}\\Connection",
        guid
    );
    let mut out = String::new();
    // SAFETY: fixed HKLM path, bounded stack buffer; RegCloseKey on every open.
    unsafe {
        let mut hkey = mem::zeroed();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            pw(&path).as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        ) == 0
        {
            let mut buf = [0u16; 256];
            let mut len = (buf.len() * 2) as u32;
            let mut ty = 0u32;
            if RegQueryValueExW(
                hkey,
                pw("Name").as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            ) == 0
                && ty == 1
            {
                out = wide(&buf);
            }
            RegCloseKey(hkey);
        }
    }
    out
}

fn narrow_str(p: windows_sys::core::PSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: AdapterName is a NUL-terminated ANSI string owned by the adapter buffer.
    // windows-sys PSTR is *mut u8; CStr wants *const i8.
    unsafe { std::ffi::CStr::from_ptr(p as *const i8) }.to_string_lossy().into_owned()
}

fn gpus_static() -> Vec<GpuInfo> {
    let mut out: Vec<GpuInfo> = Vec::new();
    // SAFETY: EnumDisplayDevicesW fills the caller struct; cb is set before the call.
    unsafe {
        for i in 0..8 {
            let mut dd: DISPLAY_DEVICEW = mem::zeroed();
            dd.cb = mem::size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) == 0 {
                continue;
            }
            let name = wide(&dd.DeviceString);
            if name.is_empty() || name.starts_with("Microsoft") {
                continue; // basic display driver / remote desktop
            }
            if !out.iter().any(|g: &GpuInfo| g.name == name) {
                out.push(GpuInfo {
                    name,
                    driver_version: String::new(),
                    driver_date: String::new(),
                    dedicated_total_bytes: 0,
                    dx_version: String::new(),
                    location: String::new(),
                    hw_reserved_bytes: 0,
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Live snapshot
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct MemStats {
    pub total: u64,
    pub avail: u64,
    pub committed: u64,
    pub commit_limit: u64,
    pub cache: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub load_pct: u32,
    pub pagefile_total: u64,
    pub pagefile_avail: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DiskLive {
    pub active_pct: f64,
    pub read_bps: f64,
    pub write_bps: f64,
    /// Avg. Disk sec/Transfer x 1000 (TM "Average response time").
    pub resp_ms: f64,
    pub volume: Option<char>,
    pub capacity_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct NetLive {
    /// PDH instance name (= adapter Description), for sidebar labels.
    pub name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    /// Link speed from GetIfTable2 (0 when the adapter reports none / is disconnected).
    pub speed_bps: u64,
}

#[derive(Debug, Clone, Default)]
pub struct GpuLive {
    pub util_pct: f64,
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
    /// Per-engine utilization labels (canonical order, see [`ENGINE_LABELS`]).
    pub engines: Vec<(&'static str, f64)>,
    /// Die temperature in °C (-1 = unknown / non-NVIDIA).
    pub temp_c: i32,
}

/// One tick of everything the Performance tab displays.
#[derive(Debug, Clone, Default)]
pub struct PerfSnapshot {
    pub cpu_total_pct: f64,
    pub cpu_per_core: Vec<f64>,
    /// Effective CPU frequency in MHz (max over logical processors), `None` when the
    /// `Processor Information` counter is unavailable (some VMs report nothing).
    pub cpu_cur_mhz: Option<f64>,
    pub mem: MemStats,
    /// Indexed by physical-disk index (matches [`DiskInfo::index`]).
    pub disk: Vec<DiskLive>,
    /// Parallel to [`PerfSnapshot::net`] (PDH-reported real NICs only).
    pub net: Vec<NetLive>,
    /// Parallel to [`PerfData::gpus`].
    pub gpu: Vec<GpuLive>,
    pub uptime_ms: u64,
    /// Process/thread totals from the live frame (no extra syscalls — the sampler's table).
    pub procs: usize,
    pub threads: u32,
    /// Total handles across accessible processes (slow-cadence ToolHelp walk, ≥5 s apart).
    pub handles: u64,
    /// False on the first sample after construction: PDH rates need two collects, and the
    /// first read can report a bogus spike. The UI skips pushing warmup frames to history.
    pub valid: bool,
}

/// Round 52: the Performance tab's statics, cloned from the worker-owned [`PerfData`] and
/// sent to the UI with every snapshot (the UI never touches PDH/WMI state).
#[derive(Debug, Clone)]
pub struct PerfStatics {
    pub cpu: CpuInfo,
    pub mem_hw: MemHardware,
    pub disks: Vec<DiskInfo>,
    pub nets: Vec<NetInfo>,
    pub gpus: Vec<GpuInfo>,
}

/// One Performance-tab sampling request: the frame's totals only (no extra enumeration).
#[derive(Clone, Copy)]
pub struct PerfReq {
    pub procs: usize,
    pub threads: u32,
}

/// Worker → UI reply: one snapshot + the current statics. Latest-wins handoff: the worker
/// overwrites the UI mailbox; the UI drains once per frame.
pub struct PerfReply {
    pub snap: PerfSnapshot,
    pub statics: PerfStatics,
}

/// PDH item parse: stride 24 — szName PWSTR @0, u32 @8, pad, f64 @16 (empirical, see module
/// docs). Returns `(name, value)` pairs; an unparseable buffer yields whatever parsed.
unsafe fn read_pdh_array(h: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let mut size = 0u32;
    let mut count = 0u32;
    let rc1 = PdhGetFormattedCounterArrayW(h, 512, &mut size, &mut count, std::ptr::null_mut());
    if rc1 != PDH_MORE_DATA || count == 0 || size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let rc2 = PdhGetFormattedCounterArrayW(
        h,
        512,
        &mut size,
        &mut count,
        buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
    );
    if rc2 != 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let base = i * 24;
        if base + 24 > buf.len() {
            break;
        }
        let name_ptr = u64::from_ne_bytes(buf[base..base + 8].try_into().unwrap())
            as windows_sys::core::PWSTR;
        let dbl = f64::from_ne_bytes(buf[base + 16..base + 24].try_into().unwrap());
        out.push((pws(name_ptr, 1024), dbl));
    }
    out
}

/// Read one counter into `(instance-name, value)` pairs; empty when the counter never
/// registered (machine lacks it) or PDH has no data yet. Free function (not a closure) so
/// the `&self.ctrs` borrow ends before the disk loop mutates `self.cap_cache`.
fn read_ctr(ctrs: &HashMap<Key, PDH_HCOUNTER>, k: Key) -> Vec<(String, f64)> {
    match ctrs.get(&k) {
        Some(h) => unsafe { read_pdh_array(*h) },
        None => Vec::new(),
    }
}

fn single_ctr(ctrs: &HashMap<Key, PDH_HCOUNTER>, k: Key) -> f64 {
    let Some(h) = ctrs.get(&k) else {
        return 0.0;
    };
    // Scalar counters take the formatted-value call: no instance array, no heap
    // buffer, no per-instance String (round 28 pass 1).
    // SAFETY: cv is zero-initialized; PDH writes the union per the returned type.
    unsafe {
        let mut cv: PDH_FMT_COUNTERVALUE = mem::zeroed();
        if PdhGetFormattedCounterValue(*h, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut cv) == 0 {
            return cv.Anonymous.doubleValue;
        }
    }
    0.0
}

/// Parse `"luid_0x00000000_0x00013A0E_phys_0"` → `(high, low)`. PDH GPU instance names embed
/// the adapter LUID as two hex groups.
fn parse_pdh_luid(s: &str) -> Option<(u32, u32)> {
    let i = s.find("luid_0x")? + "luid_0x".len();
    let rest = &s[i..];
    let hi = u32::from_str_radix(&rest.get(..8)?, 16).ok()?;
    let j = rest.find("_0x")? + 3;
    let lo_part = &rest[j..];
    let lo = u32::from_str_radix(&lo_part.get(..8)?, 16).ok()?;
    Some((hi, lo))
}

/// Engine-type suffix order in GPU Engine instance names (`..._engtype_3d`). Display
/// labels follow the Task Manager GPU engine menu; unknown suffixes pass through.
const ENGINE_LABELS: &[(&str, &str)] = &[
    ("3d", "3D"),
    ("copy", "Copy"),
    ("videoencode", "Video Encode"),
    ("videodecode", "Video Decode"),
    ("security", "Security"),
    ("security_1", "Security_1"),
    ("ofa", "OFA"),
    ("jpeg_decode", "JPEG Decode"),
    ("vr", "VR"),
];

/// Number of engine slots in the fixed per-GPU accumulation array.
const ENG_N: usize = ENGINE_LABELS.len();

/// Per-adapter aggregation slot (linear scan; a machine has a handful of GPUs).
#[derive(Clone)]
struct GpuAgg {
    luid: (u32, u32),
    ded: u64,
    shared: u64,
    util: f64,
    engs: [f64; ENG_N],
    seen: [bool; ENG_N],
}

fn gpu_agg(agg: &mut Vec<GpuAgg>, l: (u32, u32)) -> &mut GpuAgg {
    if let Some(i) = agg.iter().position(|g| g.luid == l) {
        return &mut agg[i];
    }
    agg.push(GpuAgg {
        luid: l,
        ded: 0,
        shared: 0,
        util: 0.0,
        engs: [0.0; ENG_N],
        seen: [false; ENG_N],
    });
    agg.last_mut().unwrap()
}

/// engtype suffix (UTF-16, no NUL) -> ENGINE_LABELS index (None = unknown suffix,
/// skipped; never observed on real GPUs, and skipping keeps the tick
/// allocation-free). Single source of truth for the raw buffer scanner and tests.
fn eng_key_idx(t: &[u16]) -> Option<usize> {
    if t.is_empty() {
        return None;
    }
    ENGINE_LABELS.iter().position(|(k, _)| {
        let kb = k.as_bytes();
        kb.len() == t.len() && kb.iter().enumerate().all(|(i, b)| t[i] as u8 == *b)
    })
}

const LUID_KEY: [u16; 7] = [0x6C, 0x75, 0x69, 0x64, 0x5F, 0x30, 0x78]; // "luid_0x"
const UNDER_0X: [u16; 3] = [0x5F, 0x30, 0x78]; // "_0x"
const ENGTYPE_KEY: [u16; 8] = [0x65, 0x6E, 0x67, 0x74, 0x79, 0x70, 0x65, 0x5F]; // "engtype_"

fn find_w(s: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.len() > s.len() {
        return None;
    }
    (0..=s.len() - needle.len()).find(|&i| s[i..i + needle.len()] == *needle)
}

fn hex8_w(s: &[u16]) -> Option<u32> {
    if s.len() < 8 {
        return None;
    }
    let mut v = 0u32;
    for &c in &s[..8] {
        if c > 0xFF {
            return None; // non-ASCII can never be a hex digit.
        }
        let c = c as u8;
        let d = match c {
            b'0'..=b'9' => (c - b'0') as u32,
            b'a'..=b'f' => (c - b'a' + 10) as u32,
            b'A'..=b'F' => (c - b'A' + 10) as u32,
            _ => return None,
        };
        v = v * 16 + d;
    }
    Some(v)
}

/// Parse `"pid_123_luid_0xHI_0xLO_phys_0_eng_1_engtype_xxx"` in place (UTF-16LE,
/// NUL-terminated; PDH guarantees termination). Returns (luid, engtype slot) with
/// no heap allocation - the hot path never materializes instance names.
unsafe fn parse_engine_name_raw(
    name: windows_sys::core::PWSTR,
) -> Option<((u32, u32), Option<usize>)> {
    let mut w = [0u16; 192];
    let mut n = 0;
    while n < w.len() {
        let c = *name.add(n);
        if c == 0 {
            break;
        }
        w[n] = c;
        n += 1;
    }
    let s = &w[..n];
    let i = find_w(s, &LUID_KEY)? + LUID_KEY.len();
    let hi = hex8_w(&s[i..])?;
    let rest = &s[i + 8..];
    let j = find_w(rest, &UNDER_0X)? + UNDER_0X.len();
    let lo = hex8_w(&rest[j..])?;
    let eng = find_w(s, &ENGTYPE_KEY)
        .map(|k| eng_key_idx(&s[k + ENGTYPE_KEY.len()..]))
        .flatten();
    Some(((hi, lo), eng))
}

/// Raw scan of the `\GPU Engine(*)` buffer: per instance the adapter LUID and
/// engine-type slot are extracted straight from the UTF-16 name - no instance-name
/// String is ever materialized (the ~437-instance counter was the last String
/// factory on the hot path; round 28 sweep, second half).
unsafe fn read_gpu_engine_raw(h: PDH_HCOUNTER) -> Vec<((u32, u32), Option<usize>, f64)> {
    let mut size = 0u32;
    let mut count = 0u32;
    let rc1 = PdhGetFormattedCounterArrayW(h, 512, &mut size, &mut count, std::ptr::null_mut());
    if rc1 != PDH_MORE_DATA || count == 0 || size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let rc2 = PdhGetFormattedCounterArrayW(
        h,
        512,
        &mut size,
        &mut count,
        buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
    );
    if rc2 != 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let base = i * 24;
        if base + 24 > buf.len() {
            break;
        }
        let name =
            u64::from_ne_bytes(buf[base..base + 8].try_into().unwrap()) as windows_sys::core::PWSTR;
        let v = f64::from_ne_bytes(buf[base + 16..base + 24].try_into().unwrap());
        if let Some((l, eng)) = parse_engine_name_raw(name) {
            out.push((l, eng, v));
        }
    }
    out
}

/// Canonical engine display labels (the GPU page slot menu falls back to this when
/// the live snapshot reports no engines yet).
pub fn gpu_engine_labels() -> Vec<String> {
    ENGINE_LABELS.iter().map(|(_, v)| (*v).to_string()).collect()
}

/// CIM datetime `"20261026000000.000000+000"` → `"10/26/2026"` (TM display format).
fn fmt_cim_date(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 8 && b[..4].iter().all(|c| c.is_ascii_digit()) {
        if let (Ok(m), Ok(d)) = (s[4..6].parse::<u32>(), s[6..8].parse::<u32>()) {
            return format!("{m}/{d}/{}", &s[..4]);
        }
    }
    String::new()
}

fn capacity_of(letter: char) -> u64 {
    let root = pw(&format!("{letter}:\\"));
    let mut total = 0u64;
    // SAFETY: null pointers are legal; only the total-bytes out-param (3rd arg) is read.
    // Audit C4: the old code passed &mut free as the 4th param (TOTAL FREE bytes) and
    // reported it as capacity — that is free space, not capacity (R7 violation).
    unsafe {
        if GetDiskFreeSpaceExW(root.as_ptr(), std::ptr::null_mut(), &mut total, std::ptr::null_mut()) != 0 {
            total
        } else {
            0
        }
    }
}

/// The Performance-tab data source: static device info + a long-lived PDH query.
/// Round 52: owned by the `ngtm-perf` worker thread (spawned on first tab visit) — the UI
/// never touches PDH/WMI state; each [`PerfData::sample`] reply carries a [`PerfStatics`]
/// clone for rendering.
pub struct PerfData {
    pub cpu: CpuInfo,
    pub disks: Vec<DiskInfo>,
    pub nets: Vec<NetInfo>,
    pub gpus: Vec<GpuInfo>,
    pub mem_hw: MemHardware,
    q: PDH_HQUERY,
    ctrs: HashMap<Key, PDH_HCOUNTER>,
    cap_cache: HashMap<char, u64>,
    handles_total: u64,
    last_handles: Option<Instant>,
    first_sample: bool,
    disk_merged: bool,
    gpu_statics_merged: bool,
}

/// Static memory-hardware facts (installed size, speed, slots, form factor),
/// sourced from WMI once at startup. Any failed query degrades to zeros /
/// "Unknown" — never a panic (R6/R7 rule).
#[derive(Debug, Clone)]
pub struct MemHardware {
    pub installed_bytes: u64,
    pub speed_mts: u32,
    pub slots_used: u32,
    pub slots_total: u32,
    pub form_factor: String,
}

fn wmi_num(row: &HashMap<String, wmi::Variant>, key: &str) -> u64 {
    match row.get(key) {
        Some(wmi::Variant::UI8(v)) => *v,
        Some(wmi::Variant::UI4(v)) => *v as u64,
        Some(wmi::Variant::UI2(v)) => *v as u64,
        Some(wmi::Variant::UI1(v)) => *v as u64,
        _ => 0,
    }
}

/// Win32_PhysicalMemory (per-stick) + Win32_PhysicalMemoryArray (total slots).
fn mem_hw_static() -> MemHardware {
    let mut hw = MemHardware {
        installed_bytes: 0,
        speed_mts: 0,
        slots_used: 0,
        slots_total: 0,
        form_factor: "Unknown".into(),
    };
    let Ok(con) = wmi::WMIConnection::new() else {
        return hw;
    };
    let Ok(sticks): Result<Vec<HashMap<String, wmi::Variant>>, _> =
        con.raw_query("SELECT Speed, FormFactor, Capacity FROM Win32_PhysicalMemory")
    else {
        return hw;
    };
    for s in &sticks {
        hw.slots_used += 1;
        hw.installed_bytes += wmi_num(s, "Capacity");
        let spd = wmi_num(s, "Speed") as u32;
        if spd > hw.speed_mts {
            hw.speed_mts = spd;
        }
    }
    if let Some(first) = sticks.first() {
        hw.form_factor = match wmi_num(first, "FormFactor") {
            6 => "SODIMM",
            8 => "DIMM",
            _ => "Unknown",
        }
        .into();
    }
    let Ok(arr): Result<Vec<HashMap<String, wmi::Variant>>, _> =
        con.raw_query("SELECT MemoryDevices FROM Win32_PhysicalMemoryArray")
    else {
        return hw;
    };
    for a in &arr {
        let n = wmi_num(a, "MemoryDevices") as u32;
        if n > hw.slots_total {
            hw.slots_total = n;
        }
    }
    if hw.slots_total == 0 {
        hw.slots_total = hw.slots_used;
    }
    hw
}

/// Disk statics pre-warm: the WMI association chain takes ~60 s, so it must never run
/// on the UI thread (owner 20:21: AppHang — Windows closed the hung app). Spawned once
/// at app start (or first [`PerfData::new`]); the cached result is merged into the
/// static disk list by [`PerfData::sample`] when it arrives. UI shows the degraded
/// defaults ("—" / bus-only type) until then.
static DISK_EXTRAS: Mutex<Option<Vec<DiskInfo>>> = Mutex::new(None);
static DISK_EXTRAS_SPAWNED: Once = Once::new();

/// Idempotent: spawns the collector thread at most once per process. Round 51: the
/// d3d11 probe (dx_version) and the nvidia-smi poller are NOT part of startup prewarm
/// anymore — they spawn on first Performance-tab open via [`ensure_perf_probes`], so
/// idle/Processes launches never load d3d11.dll or spawn nvidia-smi.
pub fn prewarm_disk_extras() {
    DISK_EXTRAS_SPAWNED.call_once(|| {
        std::thread::spawn(|| {
            let r = disk_extras(disks_static());
            if let Ok(mut g) = DISK_EXTRAS.lock() {
                *g = Some(r);
            }
        });
    });
    GPU_EXTRAS_SPAWNED.call_once(|| {
        std::thread::spawn(|| {
            let r = GpuExtras {
                driver: gpu_driver_rows(),
                hw_reserved: hw_reserved_bytes(),
            };
            if let Ok(mut g) = GPU_EXTRAS.lock() {
                *g = Some(r);
            }
        });
    });
}

/// Round 51: Performance-tab-only probes. Call on first tab activation: the one-shot
/// d3d11 feature-level probe (off-thread; idle launches never load d3d11.dll) and the
/// nvidia-smi poller (exits permanently on NotFound).
pub fn ensure_perf_probes() {
    DX_SPAWNED.call_once(|| {
        std::thread::spawn(|| {
            let v = dx_version();
            if let Ok(mut g) = DX_VERSION.lock() {
                *g = Some(v);
            }
        });
    });
    spawn_nvidia_poller();
}

/// Deferred d3d11 feature-level string (empty until the probe lands — the display
/// guards on is_empty, R6 graceful).
static DX_VERSION: Mutex<Option<String>> = Mutex::new(None);
static DX_SPAWNED: Once = Once::new();

/// Move any finished extras into `disks` (by index); no-op until the thread lands.
/// Returns true once the WMI result has landed (caller may stop retrying).
fn merge_disk_extras(disks: &mut [DiskInfo]) -> bool {
    // Non-destructive: every PerfData (and every test process) merges the same
    // result; take() would let one consumer starve the rest.
    let Ok(g) = DISK_EXTRAS.lock() else {
        return false;
    };
    let Some(extra) = g.as_ref() else { return false };
    for e in extra {
        if let Some(d) = disks.iter_mut().find(|x| x.index == e.index) {
            d.formatted_bytes = e.formatted_bytes;
            d.is_system = e.is_system;
            d.has_pagefile = e.has_pagefile;
            d.media = e.media.clone();
        }
    }
    true
}

/// GPU statics pre-warm: Win32_VideoController driver rows land here (off the UI
/// thread, same pattern as disk extras); merged into `gpus` by [`PerfData::sample`].
#[derive(Default)]
struct GpuExtras {
    /// (name, driver version, driver date, PNPDeviceID, physical location) per GPU.
    driver: Vec<(String, String, String, String, String)>,
    /// System-wide hardware-reserved bytes.
    hw_reserved: u64,
}
static GPU_EXTRAS: Mutex<Option<GpuExtras>> = Mutex::new(None);
static GPU_EXTRAS_SPAWNED: Once = Once::new();

fn gpu_driver_rows() -> Vec<(String, String, String, String, String)> {
    let Ok(con) = wmi::WMIConnection::new() else {
        return Vec::new();
    };
    let Ok(rows): Result<Vec<HashMap<String, wmi::Variant>>, _> = con.raw_query(
        "SELECT Name, DriverVersion, DriverDate, PNPDeviceID FROM Win32_VideoController",
    ) else {
        return Vec::new();
    };
    rows.iter()
        .map(|r| {
            let name = wmi_str(r, "Name");
            let pnp = wmi_str(r, "PNPDeviceID");
            let loc = gpu_location(&pnp);
            (
                name,
                wmi_str(r, "DriverVersion"),
                fmt_cim_date(&wmi_str(r, "DriverDate")),
                pnp,
                loc,
            )
        })
        .filter(|(n, _, _, _, _)| !n.is_empty())
        .collect()
}

/// Device Manager physical location ("PCI bus 9, device 0, function 0") for one PnP
/// instance id, via cfgmgr32. Empty on any failure — the row degrades, never panics.
fn gpu_location(pnp: &str) -> String {
    if pnp.is_empty() {
        return String::new();
    }
    // SAFETY: CM_Locate_DevNodeW resolves the instance to a devnode; the property call
    // honors the size-in/out contract (retry while the reported size grows).
    unsafe {
        use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
            CM_Get_DevNode_PropertyW, CM_Locate_DevNodeW,
        };
        use windows_sys::Win32::Devices::Properties::DEVPKEY_Device_LocationInfo;
        let mut devinst: u32 = 0;
        if CM_Locate_DevNodeW(&mut devinst, pw(pnp).as_ptr(), 0) != 0 {
            return String::new();
        }
        let mut ptype: u32 = 0;
        let mut size: u32 = 256;
        for _ in 0..3 {
            let mut buf: Vec<u8> = vec![0; size as usize];
            let hr = CM_Get_DevNode_PropertyW(
                devinst,
                &DEVPKEY_Device_LocationInfo,
                &mut ptype,
                buf.as_mut_ptr(),
                &mut size,
                0,
            );
            if hr == 0 {
                // Audit M9: DEVPROP_TYPE_STRING is 0x12 in devpropdef.h (1 is
                // DEVPROP_TYPE_NULL) — the old check made this field always empty.
                if ptype == 0x12 && !buf.is_empty() {
                    let mut words: Vec<u16> = buf
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    while words.last() == Some(&0) {
                        words.pop();
                    }
                    return String::from_utf16_lossy(&words);
                }
                return String::new();
            }
            if size as usize <= buf.len() {
                break; // no progress reported
            }
        }
        String::new()
    }
}

/// System hardware-reserved memory: installed RAM (firmware view) minus the OS-visible
/// total — the same quantity Task Manager reports on the memory page.
fn hw_reserved_bytes() -> u64 {
    // SAFETY: GlobalMemoryStatusEx fills the caller struct (dwLength set first);
    // GetPhysicallyInstalledSystemMemory writes one u64.
    unsafe {
        let mut ms: MEMORYSTATUSEX = mem::zeroed();
        ms.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut ms) == 0 {
            return 0;
        }
        let mut installed_kb: u64 = 0;
        if GetPhysicallyInstalledSystemMemory(&mut installed_kb) == 0 {
            return 0;
        }
        installed_kb
            .saturating_mul(1024)
            .saturating_sub(ms.ullTotalPhys)
    }
}

/// One nvidia-smi CSV row (`index, temperature, total-MiB`). Temperature can carry a
/// decimal on newer drivers ("48.91") — round it; a failed field drops the row.
fn parse_nv_row(line: &str) -> Option<(i32, u64)> {
    let parts: Vec<&str> = line.split(',').map(|p| p.trim()).collect();
    if parts.len() < 3 {
        return None;
    }
    let t = parts[1].parse::<f64>().ok()?.round() as i32;
    let mb = parts[2].parse::<u64>().ok()?;
    Some((t, mb.saturating_mul(1024 * 1024)))
}

/// DirectX feature level from a one-shot D3D11CreateDevice probe. windows-sys 0.61 ships
/// no Dxgi/Direct3D bindings, so the export is resolved by name; zero new dependencies.
/// Degrades to "" when d3d11 is missing or device creation fails.
fn dx_version() -> String {
    // SAFETY: LoadLibrary/GetProcAddress on a system DLL; the device and context are
    // released through their IUnknown vtables (slot 2 = Release) before returning.
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        // windows-sys 0.61 ships no plain FreeLibrary binding (only the *AndExit /
        // *WhenCallbackReturns variants), so declare the kernel32 export directly.
        extern "system" {
            fn FreeLibrary(hlibmodule: *mut c_void) -> i32;
        }
        let dll = LoadLibraryW(pw("d3d11.dll").as_ptr());
        if dll.is_null() {
            return String::new();
        }
        let Some(sym) = GetProcAddress(dll, b"D3D11CreateDevice\0".as_ptr() as *const u8) else {
            FreeLibrary(dll);
            return String::new();
        };
        type CreateDeviceFn = unsafe extern "system" fn(
            *const c_void,
            i32,
            *const c_void,
            u32,
            *const u32,
            u32,
            u32,
            *mut *const c_void,
            *mut u32,
            *mut *const c_void,
        ) -> i32;
        let create: CreateDeviceFn = mem::transmute(sym);
        // D3D_DRIVER_TYPE_HARDWARE = 1, D3D11_SDK_VERSION = 7; offer 12_2..11_0.
        let levels = [0xC400u32, 0xC300, 0xC200, 0xC100, 0xC000];
        let mut dev: *const c_void = std::ptr::null();
        let mut fl: u32 = 0;
        let mut ctx: *const c_void = std::ptr::null();
        let hr = create(
            std::ptr::null(),
            1,
            std::ptr::null(),
            0,
            levels.as_ptr(),
            levels.len() as u32,
            7,
            &mut dev,
            &mut fl,
            &mut ctx,
        );
        let out = if hr == 0 && !dev.is_null() {
            fmt_dx_level(fl)
        } else {
            String::new()
        };
        for p in [dev, ctx] {
            if !p.is_null() {
                // SAFETY: p points at a COM object whose first word is its vtable;
                // slot 2 is IUnknown::Release.
                let vt: *const *const c_void = *(p as *const *const *const c_void);
                let release: unsafe extern "system" fn(*const c_void) -> u32 =
                    mem::transmute(*vt.add(2));
                release(p);
            }
        }
        FreeLibrary(dll);
        out
    }
}

/// D3D_FEATURE_LEVEL → display string ("DirectX 12 (FL 12_2)").
fn fmt_dx_level(fl: u32) -> String {
    let (maj, minor) = match fl {
        0xC000 => (11u32, 0u32),
        0xC100 => (11, 1),
        0xC200 => (12, 0),
        0xC300 => (12, 1),
        0xC400 => (12, 2),
        _ => return String::new(),
    };
    let ver = match (maj, minor) {
        (11, 1) => "11.1".to_string(),
        _ => format!("{maj}"), // 12_0/12_1/12_2 all report as runtime "DirectX 12"
    };
    format!("DirectX {ver} (FL {maj}_{minor})")
}

/// nvidia-smi poller state: die temperature (°C) + total VRAM (bytes), per NVIDIA
/// GPU in nvidia-smi index order. The poller thread runs every 15 s (round 28:
/// temps/VRAM totals change slowly; 5 s was churn), off the UI thread; empty
/// vectors = no data yet / non-NVIDIA machine.
static NV_TEMPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
static NV_TOTALS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static NV_SMI_SPAWNED: Once = Once::new();

fn spawn_nvidia_poller() {
    NV_SMI_SPAWNED.call_once(|| {
        std::thread::spawn(|| loop {
            // CREATE_NO_WINDOW: nvidia-smi is a console exe; spawning it from this
            // GUI app without the flag flashes a DOS box every poll.
            use std::os::windows::process::CommandExt as _;
            let got = std::process::Command::new("nvidia-smi")
                .creation_flags(0x08000000)
                .args([
                    "--query-gpu=index,temperature.gpu,memory.total",
                    "--format=csv,noheader,nounits",
                ])
                .output()
                .map(|o| {
                    let text = String::from_utf8_lossy(&o.stdout).into_owned();
                    let mut temps: Vec<i32> = Vec::new();
                    let mut totals: Vec<u64> = Vec::new();
                    for line in text.lines() {
                        if let Some((t, bytes)) = parse_nv_row(line) {
                            temps.push(t);
                            totals.push(bytes);
                        }
                    }
                    (temps, totals)
                });
            match got {
                // Round 51: no nvidia-smi on this box = exit permanently (the old loop
                // re-spawned a failing command every 15 s forever).
                Err(ref e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Ok((temps, totals)) => {
                    if !temps.is_empty() {
                        if let Ok(mut g) = NV_TEMPS.lock() {
                            *g = temps;
                        }
                        if let Ok(mut g) = NV_TOTALS.lock() {
                            *g = totals;
                        }
                    }
                }
                Err(_) => {} // transient spawn failure: retry next cycle
            }
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
    });
}

/// Static GPU rows (driver/date/location/DX/hw-reserved): merged once per PerfData
/// (round 28 pass 1 - re-cloning them every tick bought nothing). Returns true once
/// the WMI/DX probe result has landed (caller may stop retrying).
fn merge_gpu_statics(gpus: &mut [GpuInfo]) -> bool {
    let Ok(g) = GPU_EXTRAS.lock() else {
        return false;
    };
    let Some(ex) = g.as_ref() else { return false };
    for gu in gpus.iter_mut() {
        if let Some((_, v, d, _, loc)) = ex.driver.iter().find(|(n, _, _, _, _)| *n == gu.name) {
            gu.driver_version = v.clone();
            gu.driver_date = d.clone();
            gu.location = loc.clone();
        }
        gu.dx_version = DX_VERSION.lock().map(|g| g.clone().unwrap_or_default()).unwrap_or_default();
        gu.hw_reserved_bytes = ex.hw_reserved;
    }
    true
}

/// Volatile nvidia-smi totals: merged every tick (the poller refreshes them).
fn merge_gpu_extras(gpus: &mut [GpuInfo]) {
    if let Ok(t) = NV_TOTALS.lock() {
        let mut ni = 0;
        for gu in gpus.iter_mut() {
            if gu.name.to_uppercase().contains("NVIDIA") {
                if let Some(bytes) = t.get(ni) {
                    gu.dedicated_total_bytes = *bytes;
                }
                ni += 1;
            }
        }
    }
}

impl PerfData {
    /// Round 52: clone the statics for the worker → UI handoff (sent with every snapshot).
    pub fn statics(&self) -> PerfStatics {
        PerfStatics {
            cpu: self.cpu.clone(),
            mem_hw: self.mem_hw.clone(),
            disks: self.disks.clone(),
            nets: self.nets.clone(),
            gpus: self.gpus.clone(),
        }
    }

    pub fn new() -> PerfData {
        prewarm_disk_extras();
        let cpu = cpu_info();
        let disks = disks_static();
        let nets = nets_static();
        let gpus = gpus_static();
        let mem_hw = mem_hw_static();
        let mut q: PDH_HQUERY = unsafe { mem::zeroed() };
        let mut ctrs = HashMap::new();
        // SAFETY: query handle from PdhOpenQueryW; counter handles stored alongside it.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut q) == 0 {
                for (key, path) in COUNTERS {
                    let mut h: PDH_HCOUNTER = mem::zeroed();
                    if PdhAddEnglishCounterW(q, pw(path).as_ptr(), 0, &mut h) == 0 {
                        ctrs.insert(*key, h);
                    }
                    // A counter this machine lacks (e.g. GPU Engine on WDM 2.3) simply does
                    // not register; the matching snapshot field degrades to zeros.
                }
            }
        }
        PerfData { cpu, disks, nets, gpus, mem_hw, q, ctrs, cap_cache: HashMap::new(), handles_total: 0, last_handles: None, first_sample: true, disk_merged: false, gpu_statics_merged: false }
    }

    /// One live tick. `procs`/`threads` are the frame's totals (no extra enumeration).
    pub fn sample(&mut self, procs: usize, threads: u32) -> PerfSnapshot {
        // Merge-once flags flip only after the async WMI/DX results actually land;
        // until then every tick retries (the lock on a None is trivial).
        if !self.disk_merged && merge_disk_extras(&mut self.disks) {
            self.disk_merged = true;
        }
        if !self.gpu_statics_merged && merge_gpu_statics(&mut self.gpus) {
            self.gpu_statics_merged = true;
        }
        merge_gpu_extras(&mut self.gpus);
        // SAFETY: collect advances every counter in the query once; reads parse the exact
        // buffers PDH reports. First call after construction yields zeros (no delta yet).
        unsafe {
            PdhCollectQueryData(self.q);
        }
        // Slow-cadence handle walk (≥5 s apart) — Performance tab only, never the hot path.
        let now = Instant::now();
        if self
            .last_handles
            .map(|t| now.duration_since(t).as_secs() >= 5)
            .unwrap_or(true)
        {
            self.handles_total = sample_handles();
            self.last_handles = Some(now);
        }
        let valid = !self.first_sample;
        self.first_sample = false;
        // Read every counter up front into owned vectors: the borrow of `self.ctrs` ends
        // here, before the disk loop below mutates `self.cap_cache`.
        let proc_total = read_ctr(&self.ctrs, Key::ProcTotal);
        let proc_core = read_ctr(&self.ctrs, Key::ProcCore);
        let proc_freq = read_ctr(&self.ctrs, Key::CpuFreq);
        let active = read_ctr(&self.ctrs, Key::DiskActive);
        let read = read_ctr(&self.ctrs, Key::DiskRead);
        let write = read_ctr(&self.ctrs, Key::DiskWrite);
        let resp = read_ctr(&self.ctrs, Key::DiskResp);
        let rx = read_ctr(&self.ctrs, Key::NetRx);
        let tx = read_ctr(&self.ctrs, Key::NetTx);
        let ded = read_ctr(&self.ctrs, Key::GpuDed);
        let shared = read_ctr(&self.ctrs, Key::GpuShared);
        // GPU Engine: raw buffer scan - LUID + engtype slot per instance, zero Strings
        // (the old path materialized ~437 instance names per tick).
        let util: Vec<((u32, u32), Option<usize>, f64)> = match self.ctrs.get(&Key::GpuUtil) {
            Some(h) => unsafe { read_gpu_engine_raw(*h) },
            None => Vec::new(),
        };
        let mem_committed = single_ctr(&self.ctrs, Key::MemCommitted);
        let mem_limit = single_ctr(&self.ctrs, Key::MemLimit);
        let mem_cache = single_ctr(&self.ctrs, Key::MemCache);
        let mem_paged = single_ctr(&self.ctrs, Key::MemPaged);
        let mem_nonpaged = single_ctr(&self.ctrs, Key::MemNonpaged);

        // Memory (from the OS API — always available) + PDH extras.
        let mut mem = MemStats::default();
        // SAFETY: dwLength is set before the call; the struct is zero-initialized.
        unsafe {
            let mut ms: MEMORYSTATUSEX = mem::zeroed();
            ms.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut ms) != 0 {
                mem.total = ms.ullTotalPhys;
                mem.avail = ms.ullAvailPhys;
                mem.pagefile_total = ms.ullTotalPageFile;
                mem.pagefile_avail = ms.ullAvailPageFile;
                mem.load_pct = ms.dwMemoryLoad;
            }
        }
        mem.committed = mem_committed as u64;
        mem.commit_limit = mem_limit as u64;
        mem.cache = mem_cache as u64;
        mem.paged_pool = mem_paged as u64;
        mem.nonpaged_pool = mem_nonpaged as u64;

        // CPU.
        let cpu_total_pct = proc_total
            .into_iter()
            .find(|(n, _)| n == "_Total")
            .map(|(_, v)| v)
            .unwrap_or(0.0);
        // Per-core, ordered by core number (PDH returns lexicographic instance order).
        let mut cpu_per_core: Vec<(usize, f64)> = proc_core
            .into_iter()
            .filter(|(n, _)| n != "_Total")
            .filter_map(|(n, v)| n.parse::<usize>().ok().map(|i| (i, v)))
            .collect();
        cpu_per_core.sort_by_key(|(i, _)| *i);
        let cpu_per_core: Vec<f64> = cpu_per_core.into_iter().map(|(_, v)| v).collect();
        let cpu_cur_mhz = {
            let m = proc_freq.iter().fold(0.0f64, |a, (_, v)| a.max(*v));
            if m > 0.0 { Some(m) } else { None }
        };

        // Disks: index by PhysicalDisk number; letter + capacity from the instance name.
        let mut disk: Vec<DiskLive> = Vec::new();
        for (name, act) in &active {
            if let Some((idx, letter)) = parse_disk_instance_clean(name) {
                while disk.len() <= idx {
                    disk.push(DiskLive::default());
                }
                disk[idx].active_pct = *act;
                disk[idx].volume = letter;
                if let Some(c) = letter {
                    let cap = *self
                        .cap_cache
                        .entry(c)
                        .or_insert_with(|| capacity_of(c));
                    disk[idx].capacity_bytes = cap;
                }
            }
        }
        for (name, v) in &read {
            if let Some((idx, _)) = parse_disk_instance_clean(name) {
                while disk.len() <= idx {
                    disk.push(DiskLive::default());
                }
                disk[idx].read_bps = *v;
            }
        }
        for (name, v) in &write {
            if let Some((idx, _)) = parse_disk_instance_clean(name) {
                while disk.len() <= idx {
                    disk.push(DiskLive::default());
                }
                disk[idx].write_bps = *v;
            }
        }
        for (name, v) in &resp {
            if let Some((idx, _)) = parse_disk_instance_clean(name) {
                while disk.len() <= idx {
                    disk.push(DiskLive::default());
                }
                disk[idx].resp_ms = *v * 1000.0;
            }
        }

        // Networks: PDH reports exactly the real NICs (virtual/filter adapters never appear
        // as instances), so the sidebar is the PDH instance set, ordered by name; link
        // speeds come from GetIfTable2 by Description match.
        let mut names: Vec<String> = rx.iter().map(|(n, _)| n.clone()).collect();
        names.sort();
        let mut net: Vec<NetLive> = Vec::with_capacity(names.len());
        for n in &names {
            let speed = self.nets.iter().find(|i| i.name == *n).map(|i| i.speed_bps).unwrap_or(0);
            net.push(NetLive {
                name: n.clone(),
                rx_bps: rx.iter().find(|(m, _)| m == n).map(|(_, v)| *v).unwrap_or(0.0),
                tx_bps: tx.iter().find(|(m, _)| m == n).map(|(_, v)| *v).unwrap_or(0.0),
                speed_bps: speed,
            });
        }

        // GPUs: aggregate per adapter LUID into a small linear-scan vec, then pair the
        // busiest adapter with each named display adapter (EnumDisplayDevices exposes
        // no LUID; the dGPU is always the top dedicated-memory consumer, so rank-pairing
        // is the honest match). Engine utilization lands in a fixed-index array keyed by
        // ENGINE_LABELS position; the old per-tick HashMap<String, f64> over ~437
        // instances allocated hundreds of strings per tick (round 28 pass 1).
        let mut agg: Vec<GpuAgg> = Vec::new();
        for (n, v) in &ded {
            if let Some(l) = parse_pdh_luid(n) {
                gpu_agg(&mut agg, l).ded += *v as u64;
            }
        }
        for (n, v) in &shared {
            if let Some(l) = parse_pdh_luid(n) {
                gpu_agg(&mut agg, l).shared += *v as u64;
            }
        }
        // Per-engine utilization: max across processes per engine type.
        for (l, eng, v) in &util {
            let e = gpu_agg(&mut agg, *l);
            e.util = e.util.max(*v);
            if let Some(idx) = eng {
                e.seen[*idx] = true;
                e.engs[*idx] = e.engs[*idx].max(*v);
            }
        }
        let mut ranked = agg;
        ranked.sort_by(|a, b| b.ded.cmp(&a.ded));
        let temps = NV_TEMPS.lock().ok();
        let mut gpu = vec![GpuLive::default(); self.gpus.len()];
        for (i, g) in gpu.iter_mut().enumerate() {
            if let Some(a) = ranked.get(i) {
                g.dedicated_bytes = a.ded;
                g.shared_bytes = a.shared;
                g.util_pct = a.util;
                // ENGINE_LABELS order is the display order - no sort needed.
                // &'static str labels: zero allocation per tick (round 28 sweep).
                let mut ev: Vec<(&'static str, f64)> = Vec::with_capacity(ENG_N);
                for (idx, seen) in a.seen.iter().enumerate() {
                    if *seen {
                        ev.push((ENGINE_LABELS[idx].1, a.engs[idx]));
                    }
                }
                g.engines = ev;
            }
            g.temp_c = temps.as_ref().and_then(|t| t.get(i)).copied().unwrap_or(-1);
        }

        PerfSnapshot {
            cpu_total_pct,
            cpu_per_core,
            cpu_cur_mhz,
            mem,
            disk,
            net,
            gpu,
            uptime_ms: unsafe { GetTickCount64() },
            procs,
            threads,
            handles: self.handles_total,
            valid,
        }
    }
}

impl Drop for PerfData {
    fn drop(&mut self) {
        // SAFETY: the query handle came from PdhOpenQueryW; closing it releases counters.
        unsafe {
            PdhCloseQuery(self.q);
        }
    }
}

/// Disk instance parse, tolerant of the `"3 C:"` tokenization: index first, then a
/// `L:` volume token (colon stripped). `"_Total"` maps to None.
fn parse_disk_instance_clean(s: &str) -> Option<(usize, Option<char>)> {
    if s == "_Total" || s.is_empty() {
        return None;
    }
    let mut it = s.split_whitespace();
    let idx: usize = it.next()?.parse().ok()?;
    let letter = it
        .next()
        .and_then(|w| w.chars().next())
        .filter(|c| c.is_ascii_alphabetic());
    Some((idx, letter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luid_parse() {
        assert_eq!(
            parse_pdh_luid("luid_0x00000000_0x00013A0E_phys_0"),
            Some((0x0000_0000, 0x0001_3A0E))
        );
        assert_eq!(
            parse_pdh_luid("pid_11888_luid_0x00000000_0x00013A0E_phys_0_engtype_0000000000000000"),
            Some((0x0000_0000, 0x0001_3A0E))
        );
        assert_eq!(parse_pdh_luid("no luid here"), None);
    }

    /// owner round 27: RTX 5080 reports a decimal temperature ("48.91"); the old
    /// i32 parse dropped the whole row, so the temp never showed.
    #[test]
    fn nv_row_parses_decimal_temp() {
        assert_eq!(parse_nv_row("0, 48.91, 16303"), Some((49, 16303 * 1024 * 1024)));
        assert_eq!(parse_nv_row("0, 49, 16303"), Some((49, 16303 * 1024 * 1024)));
        assert_eq!(parse_nv_row("garbage"), None);
        assert_eq!(parse_nv_row("0, abc, 16303"), None);
    }

    #[test]
    fn dx_level_formats() {
        assert_eq!(fmt_dx_level(0xC400), "DirectX 12 (FL 12_2)");
        assert_eq!(fmt_dx_level(0xC100), "DirectX 11.1 (FL 11_1)");
        assert_eq!(fmt_dx_level(0xC000), "DirectX 11 (FL 11_0)");
        assert_eq!(fmt_dx_level(0x9999), "");
    }

    /// owner 20:38: opening the Performance tab blocked the UI thread ~63 s because
    /// `PerfData::new` still ran the WMI association chain synchronously. Construction
    /// must stay fast; enrichment arrives via the prewarm thread + `sample` merge.
    #[test]
    fn perf_data_new_is_fast() {
        let t0 = Instant::now();
        let _d = PerfData::new();
        let el = t0.elapsed();
        assert!(el.as_secs() < 5, "PerfData::new blocked the UI thread: {el:?}");
    }

    #[test]
    fn disk_extras_parsing() {
        assert_eq!(
            parse_physicaldrive_idx(r#"Win32_DiskDrive.DeviceID=PHYSICALDRIVE12 x"#),
            Some(12)
        );
        assert_eq!(parse_physicaldrive_idx("nope"), None);
        assert_eq!(parse_logicaldisk_letter(r#"x DeviceID="c: trailing"#), Some('c'));
        assert_eq!(parse_logicaldisk_letter("E:"), Some('e'));
        assert_eq!(parse_logicaldisk_letter("garbage"), None);
        assert_eq!(drive_letter_of("F:\\pagefile.sys"), Some('f'));
        assert_eq!(drive_letter_of("\\??\\F:\\pagefile.sys"), Some('f'));
        assert_eq!(drive_letter_of("C:\\Windows"), Some('c'));
        assert_eq!(drive_letter_of("123"), None);
    }

    #[test]
    fn disk_instance_parse() {
        assert_eq!(parse_disk_instance_clean("3 C:"), Some((3, Some('C'))));
        assert_eq!(parse_disk_instance_clean("0 D:"), Some((0, Some('D'))));
        assert_eq!(parse_disk_instance_clean("_Total"), None);
        assert_eq!(parse_disk_instance_clean("garbage"), None);
    }

    #[test]
    fn gpu_engine_type_parse_and_labels() {
        let utf16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let pos = |label: &str| ENGINE_LABELS.iter().position(|(_, v)| *v == label).unwrap();
        assert_eq!(eng_key_idx(&utf16("videodecode")), Some(pos("Video Decode")));
        assert_eq!(eng_key_idx(&utf16("3d")), Some(pos("3D")));
        assert_eq!(eng_key_idx(&utf16("")), None);
        assert_eq!(eng_key_idx(&utf16("weird_type")), None);
        // Canonical display order matches ENGINE_LABELS.
        assert!(pos("3D") < pos("Copy"));
        assert!(pos("Copy") < pos("Video Encode"));
    }

    #[test]
    fn engine_name_raw_parse() {
        let pos = |label: &str| ENGINE_LABELS.iter().position(|(_, v)| *v == label).unwrap();
        let name = "pid_10252_luid_0x00000000_0x00013a0e_phys_0_eng_1_engtype_videodecode\0";
        let w: Vec<u16> = name.encode_utf16().collect();
        let r = unsafe { parse_engine_name_raw(w.as_ptr() as windows_sys::core::PWSTR) }.unwrap();
        assert_eq!(r.0, (0, 0x00013a0e));
        assert_eq!(r.1, Some(pos("Video Decode")));
        // No engtype segment -> None slot (utilization still aggregates by LUID).
        let name2 = "pid_1_luid_0x00000000_0x00000001_phys_0_eng_0\0";
        let w2: Vec<u16> = name2.encode_utf16().collect();
        let r2 = unsafe { parse_engine_name_raw(w2.as_ptr() as windows_sys::core::PWSTR) }.unwrap();
        assert_eq!(r2.0, (0, 1));
        assert_eq!(r2.1, None);
    }

    #[test]
    fn cim_date_formats_like_tm() {
        assert_eq!(fmt_cim_date("20261026000000.000000+000"), "10/26/2026");
        assert_eq!(fmt_cim_date(""), "");
        assert_eq!(fmt_cim_date("garbage"), "");
    }

    #[test]
    fn net_statics_are_sane_on_this_machine() {
        let nets = nets_static();
        assert!(!nets.is_empty(), "at least one adapter");
        for n in &nets {
            assert!(!n.name.is_empty());
            assert!(
                n.conn_type == "Ethernet" || n.conn_type == "Wi-Fi",
                "conn_type {} for {}",
                n.conn_type,
                n.name
            );
        }
        assert!(
            nets.iter().any(|n| !n.ipv4.is_empty()),
            "at least one adapter has an IPv4"
        );
        assert!(
            nets.iter().any(|n| !n.dns_servers.is_empty()),
            "at least one adapter has a configured DNS server"
        );
    }

    #[test]
    fn statics_are_sane_on_this_machine() {
        let cpu = cpu_info();
        assert!(!cpu.model.is_empty(), "no CPU model from registry");
        assert!(cpu.base_mhz > 0, "no ~MHz");
        assert!(cpu.cores >= 1 && cpu.logical >= cpu.cores, "topology {}C/{}L", cpu.cores, cpu.logical);
        // 7800X3D: L1 512 KB (8×32+8×32), L2 8 MB (8×1 MB), L3 96 MB — decoded from the
        // GLPIEx cache records; only sanity-check the shape here.
        assert!(!cpu.caches.is_empty(), "no cache records decoded");
        assert!(cpu.caches.windows(2).all(|w| w[0].level < w[1].level), "cache levels unordered");
        let disks = disk_extras(disks_static());
        assert!(!disks.is_empty(), "no physical disks probed");
        assert!(disks.iter().all(|d| !d.model.is_empty()), "empty disk model");
        assert!(disks.iter().any(|d| d.formatted_bytes > 0), "no formatted sizes resolved");
        assert!(disks.iter().any(|d| d.is_system), "system disk not resolved");
        assert!(disks.iter().any(|d| d.has_pagefile), "page-file disk not resolved");
        assert!(disks.iter().any(|d| d.media == "HDD" || d.media == "SSD"), "no media types resolved");
        let nets = nets_static();
        assert!(!nets.is_empty(), "no interfaces from GetIfTable2");
        assert!(nets.iter().all(|n| !n.name.is_empty()), "empty interface name");
    }

}