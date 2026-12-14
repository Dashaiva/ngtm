//! Spike (discovery, NOT production): can a STANDARD-USER process run an ETW
//! real-time session against Microsoft-Windows-Kernel-Network, and what does
//! the event payload actually look like?
//!
//! Background: per-process network throughput (the Processes-tab "Net" column)
//! has exactly one real Windows data source: the Kernel-Network ETW provider
//! ({7DD42A49-5329-4832-8DFD-43D979153A88}, found via `logman query
//! providers`). The payload is undocumented, so per R3 we decode it
//! empirically here instead of hand-laying-out structs.
//!
//! Run with:
//!   cargo test -p ngtm-platform -- --ignored probe_kernel_network --nocapture
//!
//! The test prints findings and never asserts on the privilege outcome:
//! the outcome IS the answer (allowed -> in-process worker is viable;
//! ACCESS_DENIED -> the elevated-child pattern or graceful degradation).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::core::GUID;

/// Microsoft-Windows-Kernel-Network.
const KERNEL_NETWORK: GUID = GUID {
    data1: 0x7DD42A49,
    data2: 0x5329,
    data3: 0x4832,
    data4: [0x8D, 0xFD, 0x43, 0xD9, 0x79, 0x15, 0x3A, 0x88],
};

const MAX_STORED: usize = 4000;
const PAYLOAD_CAP: usize = 128;
const CHUNK: usize = 65_536;
const TOTAL: usize = 1_000_000;
const ERROR_ALREADY_EXISTS: u32 = 183;

#[derive(Clone)]
struct ProbeEvent {
    pid: u32,
    tid: u32,
    id: u16,
    level: u8,
    opcode: u8,
    task: u16,
    keyword: u64,
    ts: i64,
    payload: Vec<u8>,
}

static STORE: Mutex<Vec<ProbeEvent>> = Mutex::new(Vec::new());
static DROPPED: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn record_callback(rec: *mut EVENT_RECORD) {
    if rec.is_null() {
        return;
    }
    let r = unsafe { &*rec };
    let h = &r.EventHeader;
    let len = r.UserDataLength as usize;
    let payload = if len > 0 && !r.UserData.is_null() {
        let n = len.min(PAYLOAD_CAP);
        unsafe { std::slice::from_raw_parts(r.UserData as *const u8, n) }.to_vec()
    } else {
        Vec::new()
    };
    let ev = ProbeEvent {
        pid: h.ProcessId,
        tid: h.ThreadId,
        id: h.EventDescriptor.Id,
        level: h.EventDescriptor.Level,
        opcode: h.EventDescriptor.Opcode,
        task: h.EventDescriptor.Task,
        keyword: h.EventDescriptor.Keyword,
        ts: h.TimeStamp,
        payload,
    };
    let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if store.len() < MAX_STORED {
        store.push(ev);
    } else {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for b in bytes {
        s.push_str(&format!("{b:02X} "));
    }
    s
}

/// One buffer laid out as [EVENT_TRACE_PROPERTIES][logger name wstr][empty
/// wstr], the classic StartTraceW name-offset arrangement. Returns the buffer
/// and the props size (the logger-name offset).
fn session_buffer(name: &str) -> (Vec<u8>, usize) {
    let base = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
    let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let name_bytes = name_w.len() * 2;
    let mut buf = vec![0u8; base + name_bytes + 2];
    for (i, ch) in name_w.iter().enumerate() {
        buf[base + i * 2] = (ch & 0xFF) as u8;
        buf[base + i * 2 + 1] = (ch >> 8) as u8;
    }
    (buf, base)
}

#[test]
#[ignore]
fn probe_kernel_network() {
    let self_pid = std::process::id();
    println!("=== ETW Kernel-Network probe (pid {self_pid}) ===");

    // -- 1. Start a dedicated real-time session ------------------------------
    let mut start_err = 0u32;
    let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
    let mut buf: Vec<u8> = Vec::new();
    let mut name_ptr: *const u16 = std::ptr::null();
    for attempt in 0..5 {
        let name = format!("NGTM-NetProbe-{}-{}", self_pid, attempt);
        let (mut b, base) = session_buffer(&name);
        let name_bytes = (name.encode_utf16().count() + 1) * 2;
        let mut props: EVENT_TRACE_PROPERTIES = unsafe { std::mem::zeroed() };
        // ERROR_BAD_LENGTH fix (verified against MSDN): Wnode.BufferSize must
        // be the TOTAL allocated block (struct + names), and pure real-time
        // sessions take LogFileNameOffset = 0.
        props.Wnode.BufferSize = (base + name_bytes + 2) as u32;
        props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        props.Wnode.ClientContext = 1; // QPC timestamps
        props.BufferSize = 64; // KB per buffer
        props.MinimumBuffers = 8;
        props.MaximumBuffers = 64;
        props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        props.LoggerNameOffset = base as u32;
        props.LogFileNameOffset = 0;
        unsafe {
            std::ptr::copy_nonoverlapping(
                &props as *const EVENT_TRACE_PROPERTIES as *const u8,
                b.as_mut_ptr(),
                std::mem::size_of::<EVENT_TRACE_PROPERTIES>(),
            );
        }
        buf = b;
        name_ptr = unsafe { buf.as_ptr().add(base) } as *const u16;
        let err = unsafe {
            StartTraceW(
                &mut handle,
                name_ptr,
                buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
            )
        };
        println!("StartTraceW({name}) -> {err}");
        start_err = err;
        if err == 0 || err != ERROR_ALREADY_EXISTS {
            break;
        }
    }
    if start_err != 0 {
        println!(
            "CONCLUSION: session start denied/failed with error {start_err}; \
             standard-user in-process ETW is NOT viable."
        );
        return;
    }
    println!("CONCLUSION(part): session start OK as standard user.");

    // -- 2. Enable the provider ----------------------------------------------
    let mut enable_err =
        unsafe { EnableTraceEx2(handle, &KERNEL_NETWORK, 1, 5, 0, 0, 5000, std::ptr::null()) };
    println!("EnableTraceEx2(level=5, any=0) -> {enable_err}");
    if enable_err != 0 {
        enable_err = unsafe {
            EnableTraceEx2(handle, &KERNEL_NETWORK, 1, 5, u64::MAX, 0, 5000, std::ptr::null())
        };
        println!("EnableTraceEx2(level=5, any=MAX) -> {enable_err}");
    }
    if enable_err != 0 {
        println!("CONCLUSION: provider enable failed with {enable_err}; stopping.");
        stop_session(&mut buf, handle, name_ptr);
        return;
    }

    // -- 3. Attach the real-time consumer ------------------------------------
    let mut lf: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    lf.LoggerName = name_ptr as *mut u16;
    lf.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    lf.Anonymous2.EventRecordCallback = Some(record_callback);
    let consumer = unsafe { OpenTraceW(&mut lf) };
    // Audit C2: OpenTraceW fails with INVALID_PROCESSTRACE_HANDLE (u64::MAX), not 0.
    let open_err = if consumer.Value == u64::MAX {
        unsafe { windows_sys::Win32::Foundation::GetLastError() }
    } else {
        0
    };
    println!("OpenTraceW -> handle {} (err {open_err})", consumer.Value);
    if consumer.Value == u64::MAX {
        stop_session(&mut buf, handle, name_ptr);
        return;
    }
    let trace_thread = std::thread::spawn(move || {
        let mut h = [consumer];
        unsafe { ProcessTrace(h.as_mut_ptr(), 1, std::ptr::null(), std::ptr::null()) };
    });

    // -- 4. Generate known traffic -------------------------------------------
    // Loopback: known pid (self) + known sizes (TOTAL in CHUNK pieces).
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    println!(
        "loopback traffic on 127.0.0.1:{port}, {TOTAL} bytes each way in {CHUNK}-byte chunks"
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = vec![0u8; CHUNK];
        let mut got = 0usize;
        while got < TOTAL {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
        let chunk = vec![0x5Au8; CHUNK];
        let mut sent = 0usize;
        while sent < TOTAL {
            let n = (TOTAL - sent).min(CHUNK);
            if stream.write_all(&chunk[..n]).is_err() {
                break;
            }
            sent += n;
        }
    });
    let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let chunk = vec![0xA5u8; CHUNK];
    let mut sent = 0usize;
    while sent < TOTAL {
        let n = (TOTAL - sent).min(CHUNK);
        client.write_all(&chunk[..n]).expect("write");
        sent += n;
    }
    let mut sink = vec![0u8; CHUNK];
    let mut got = 0usize;
    while got < TOTAL {
        match client.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    server.join().expect("server thread");
    println!("loopback transfer done (sent {sent}, received {got})");

    // Best-effort external nudges, in case loopback is not logged.
    if let Ok(u) = UdpSocket::bind("0.0.0.0:0") {
        let _ = u.send_to(&[0xABu8; 8], "1.1.1.1:53");
    }
    std::thread::spawn(|| {
        let _ = TcpStream::connect("1.1.1.1:80");
    });

    // -- 5. Collect + dump -----------------------------------------------------
    std::thread::sleep(Duration::from_secs(4));
    let events = STORE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    println!(
        "events captured: {} (dropped: {})",
        events.len(),
        DROPPED.load(Ordering::Relaxed)
    );

    for ev in events.iter().take(12) {
        println!(
            "ev pid={} tid={} id={} lvl={} op={} task={} kw={:X} ts={} payload[{}]={}",
            ev.pid, ev.tid, ev.id, ev.level, ev.opcode, ev.task, ev.keyword, ev.ts,
            ev.payload.len(),
            hex(&ev.payload)
        );
    }

    let mut groups: BTreeMap<(u32, u16), usize> = BTreeMap::new();
    for ev in &events {
        *groups.entry((ev.pid, ev.id)).or_default() += 1;
    }
    println!("groups (pid,id)->count:");
    for ((pid, id), count) in &groups {
        println!("  pid={pid} id={id} count={count}");
    }

    // Empirical payload decode: hunt for the known values at fixed offsets.
    // Patterns: self pid, chunk size, total size, the ephemeral port (both
    // byte orders), and 127.0.0.1 (both interpretations).
    let mut pid_offsets: BTreeMap<usize, usize> = BTreeMap::new();
    let mut chunk_offsets: BTreeMap<usize, usize> = BTreeMap::new();
    let mut total_offsets: BTreeMap<usize, usize> = BTreeMap::new();
    let mut port_offsets: BTreeMap<(usize, bool), usize> = BTreeMap::new(); // (offset, be?)
    let mut lo_offsets: BTreeMap<usize, usize> = BTreeMap::new(); // 127.0.0.1
    let mut mine = 0usize;
    for ev in &events {
        if ev.pid != self_pid {
            continue;
        }
        mine += 1;
        let p = &ev.payload;
        for i in 0..p.len().saturating_sub(4) {
            let u32le = u32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
            if u32le == self_pid {
                *pid_offsets.entry(i).or_default() += 1;
            }
            if u32le == CHUNK as u32 {
                *chunk_offsets.entry(i).or_default() += 1;
            }
            if u32le == TOTAL as u32 {
                *total_offsets.entry(i).or_default() += 1;
            }
            if u32le == 0x0100_007F {
                *lo_offsets.entry(i).or_default() += 1;
            }
        }
        for i in 0..p.len().saturating_sub(2) {
            let u16le = u16::from_le_bytes([p[i], p[i + 1]]);
            if u16le == port {
                *port_offsets.entry((i, false)).or_default() += 1;
            }
            if u16le == port.swap_bytes() {
                *port_offsets.entry((i, true)).or_default() += 1;
            }
        }
    }
    println!("events from self pid: {mine}");
    println!("pid-value offsets: {pid_offsets:?}");
    println!("chunk-size offsets: {chunk_offsets:?}");
    println!("total-size offsets: {total_offsets:?}");
    println!("port offsets (offset, is_be): {port_offsets:?}");
    println!("127.0.0.1 offsets: {lo_offsets:?}");

    // -- 6. Cleanup ------------------------------------------------------------
    unsafe { CloseTrace(consumer) };
    stop_session(&mut buf, handle, name_ptr);
    let _ = trace_thread.join();
    println!("probe complete");
}

fn stop_session(buf: &mut [u8], handle: CONTROLTRACE_HANDLE, name_ptr: *const u16) {
    if handle.Value == 0 {
        return;
    }
    let err = unsafe {
        StopTraceW(
            handle,
            name_ptr,
            buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
        )
    };
    println!("StopTraceW -> {err}");
}