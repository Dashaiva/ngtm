//! 6.1 Live Ports & Socket Inspector — the `netstat -ano` / TCPView replacement data layer.
//!
//! `GetExtendedTcpTable(TCP_TABLE_OWNER_PID_ALL)` + `GetExtendedUdpTable(UDP_TABLE_OWNER_PID)`
//! for IPv4 and IPv6. Deliberately on-demand (the UI polls only while the Ports tab is
//! active) — never on the 1 Hz tick path. R6: a table that refuses to decode degrades to an
//! empty list, never a panic.

use std::mem;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proto {
    Tcp,
    Udp,
}

impl Proto {
    pub fn label(self) -> &'static str {
        match self {
            Proto::Tcp => "TCP",
            Proto::Udp => "UDP",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortRow {
    pub proto: Proto,
    /// Local address as a string (dotted quad for v4, full hex groups for v6).
    pub local: String,
    pub local_port: u16,
    /// Remote address; empty for UDP and listening sockets.
    pub remote: String,
    pub remote_port: u16,
    /// TCP state name (LISTEN, ESTABLISHED, ...); empty for UDP.
    pub state: String,
    pub pid: u32,
}

/// MIB TCP state codes → names (MS docs MIB_TCP_STATE).
fn tcp_state_name(state: u32) -> &'static str {
    match state {
        1 => "CLOSED",
        2 => "LISTEN",
        3 => "SYN_SENT",
        4 => "SYN_RCVD",
        5 => "ESTABLISHED",
        6 => "FIN_WAIT1",
        7 => "FIN_WAIT2",
        8 => "CLOSE_WAIT",
        9 => "CLOSING",
        10 => "LAST_ACK",
        11 => "TIME_WAIT",
        12 => "DELETE_TCB",
        _ => "UNKNOWN",
    }
}

/// IPv4 address stored in a MIB row: the field's raw memory bytes are network order —
/// re-emitting them in native order reproduces the dotted quad (0x7F000001-style fields
/// read natively already hold the wire bytes).
fn ipv4_string(addr: u32) -> String {
    let b = addr.to_ne_bytes();
    format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
}

/// IPv6 address: 16 wire-order bytes → eight hex groups (no compression — exactness beats
/// cosmetics for a dev tool).
fn ipv6_string(bytes: &[u8; 16]) -> String {
    let mut groups = Vec::with_capacity(8);
    for pair in bytes.chunks(2) {
        groups.push(format!("{:x}", u16::from_be_bytes([pair[0], pair[1]])));
    }
    groups.join(":")
}

/// MIB port fields are DWORDs whose low 16 bits hold the network-order port.
#[inline]
fn port_of(v: u32) -> u16 {
    (v as u16).swap_bytes()
}

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;
/// ERROR_INSUFFICIENT_BUFFER — the first probe call's expected return.
const ERR_INSUFFICIENT_BUFFER: u32 = 122;

/// Grow-probe one table query: first call learns the size, second fills it. `None` on any
/// unexpected failure (R6: degrade to empty).
fn query_table(af: u32, table_class: i32, udp: bool) -> Option<(u32, Vec<u8>)> {
    let mut size: u32 = 0;
    let rc = if udp {
        unsafe { GetExtendedUdpTable(std::ptr::null_mut(), &mut size, 0, af, table_class, 0) }
    } else {
        unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, af, table_class, 0) }
    };
    if rc != 0 && rc != ERR_INSUFFICIENT_BUFFER {
        return None;
    }
    if size == 0 {
        return Some((0, Vec::new()));
    }
    // SAFETY: the buffer is sized by the API's own report; the second call writes <= size.
    let mut buf = vec![0u8; size as usize];
    let rc = if udp {
        unsafe {
            GetExtendedUdpTable(
                buf.as_mut_ptr() as *mut _,
                &mut size,
                0,
                af,
                table_class,
                0,
            )
        }
    } else {
        unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr() as *mut _,
                &mut size,
                0,
                af,
                table_class,
                0,
            )
        }
    };
    if rc != 0 {
        return None;
    }
    Some((size, buf))
}

/// Decode a TCP owner-PID table buffer (v4 or v6) into rows.
fn decode_tcp(v6: bool, buf: &[u8]) -> Vec<PortRow> {
    let mut out = Vec::new();
    if buf.len() < 4 {
        return out;
    }
    // SAFETY-free: read the count, then walk rows by pointer arithmetic inside the buffer.
    let num = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
    let base = &buf[4..];
    if v6 {
        let row_size = mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
        if base.len() < num.saturating_mul(row_size) {
            return out;
        }
        for i in 0..num {
            // SAFETY: the row lies fully inside the validated buffer slice.
            let row = unsafe { &*(base.as_ptr().add(i * row_size) as *const MIB_TCP6ROW_OWNER_PID) };
            out.push(PortRow {
                proto: Proto::Tcp,
                local: ipv6_string(&row.ucLocalAddr),
                local_port: port_of(row.dwLocalPort),
                remote: ipv6_string(&row.ucRemoteAddr),
                remote_port: port_of(row.dwRemotePort),
                state: tcp_state_name(row.dwState).to_string(),
                pid: row.dwOwningPid,
            });
        }
    } else {
        let row_size = mem::size_of::<MIB_TCPROW_OWNER_PID>();
        if base.len() < num.saturating_mul(row_size) {
            return out;
        }
        for i in 0..num {
            // SAFETY: the row lies fully inside the validated buffer slice.
            let row =
                unsafe { &*(base.as_ptr().add(i * row_size) as *const MIB_TCPROW_OWNER_PID) };
            out.push(PortRow {
                proto: Proto::Tcp,
                local: ipv4_string(row.dwLocalAddr),
                local_port: port_of(row.dwLocalPort),
                remote: ipv4_string(row.dwRemoteAddr),
                remote_port: port_of(row.dwRemotePort),
                state: tcp_state_name(row.dwState).to_string(),
                pid: row.dwOwningPid,
            });
        }
    }
    out
}

/// Decode a UDP owner-PID table buffer (v4 or v6). UDP rows carry no state/remote.
fn decode_udp(v6: bool, buf: &[u8]) -> Vec<PortRow> {
    let mut out = Vec::new();
    if buf.len() < 4 {
        return out;
    }
    let num = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
    let base = &buf[4..];
    if v6 {
        let row_size = mem::size_of::<MIB_UDP6ROW_OWNER_PID>();
        if base.len() < num.saturating_mul(row_size) {
            return out;
        }
        for i in 0..num {
            // SAFETY: the row lies fully inside the validated buffer slice.
            let row = unsafe { &*(base.as_ptr().add(i * row_size) as *const MIB_UDP6ROW_OWNER_PID) };
            out.push(PortRow {
                proto: Proto::Udp,
                local: ipv6_string(&row.ucLocalAddr),
                local_port: port_of(row.dwLocalPort),
                remote: String::new(),
                remote_port: 0,
                state: String::new(),
                pid: row.dwOwningPid,
            });
        }
    } else {
        let row_size = mem::size_of::<MIB_UDPROW_OWNER_PID>();
        if base.len() < num.saturating_mul(row_size) {
            return out;
        }
        for i in 0..num {
            // SAFETY: the row lies fully inside the validated buffer slice.
            let row = unsafe { &*(base.as_ptr().add(i * row_size) as *const MIB_UDPROW_OWNER_PID) };
            out.push(PortRow {
                proto: Proto::Udp,
                local: ipv4_string(row.dwLocalAddr),
                local_port: port_of(row.dwLocalPort),
                remote: String::new(),
                remote_port: 0,
                state: String::new(),
                pid: row.dwOwningPid,
            });
        }
    }
    out
}

/// Every TCP + UDP socket with an owning pid, IPv4 + IPv6. On-demand only (Ports tab /
/// CLI); never on the tick path. Empty on failure, never a panic (R6).
pub fn list_ports() -> Vec<PortRow> {
    let mut out = Vec::new();
    for v6 in [false, true] {
        let af = if v6 { AF_INET6 } else { AF_INET };
        if let Some((_, buf)) = query_table(af, TCP_TABLE_OWNER_PID_ALL, false) {
            out.extend(decode_tcp(v6, &buf));
        }
        if let Some((_, buf)) = query_table(af, UDP_TABLE_OWNER_PID, true) {
            out.extend(decode_udp(v6, &buf));
        }
    }
    // Stable order: protocol, then local port, then pid.
    out.sort_by(|a, b| {
        (a.proto == Proto::Udp)
            .cmp(&(b.proto == Proto::Udp))
            .then(a.local_port.cmp(&b.local_port))
            .then(a.pid.cmp(&b.pid))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, UdpSocket};

    #[test]
    fn state_names_and_formatters() {
        assert_eq!(tcp_state_name(2), "LISTEN");
        assert_eq!(tcp_state_name(5), "ESTABLISHED");
        assert_eq!(tcp_state_name(99), "UNKNOWN");
        // 127.0.0.1: the wire bytes read natively already hold the dotted quad.
        assert_eq!(ipv4_string(u32::from_ne_bytes([127, 0, 0, 1])), "127.0.0.1");
        assert_eq!(
            ipv6_string(&[0, 0, 0, 0, 0, 0, 0, 0, 0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 1]),
            "0:0:0:0:2001:db8:0:1"
        );
        // 8080 = 0x1F90; stored network-order (0x901F in the low half) reads back.
        assert_eq!(port_of(0x901F), 8080);
    }

    #[test]
    fn byte_order_round_trip() {
        // A port stored network-order reads back correctly.
        let port: u16 = 3000; // 0x0BB8
        let stored = (port.swap_bytes() as u32) & 0xFFFF;
        assert_eq!(port_of(stored), port);
    }

    /// Roadmap 6.1 verification: a test TcpListener on an ephemeral localhost port is
    /// found with its exact pid and LISTEN state.
    #[test]
    fn finds_a_bound_listener_with_exact_pid() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let me = std::process::id();
        let rows = list_ports();
        let found = rows
            .iter()
            .find(|r| r.proto == Proto::Tcp && r.local_port == port && r.pid == me);
        let found = found.expect("the test listener must appear in the TCP table");
        assert_eq!(found.state, "LISTEN");
        assert!(found.local.starts_with("127."), "got {}", found.local);
    }

    /// Same for UDP (the DNS/QUIC-heavy dev case).
    #[test]
    fn finds_a_bound_udp_socket() {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let port = sock.local_addr().unwrap().port();
        let me = std::process::id();
        let rows = list_ports();
        assert!(
            rows.iter()
                .any(|r| r.proto == Proto::Udp && r.local_port == port && r.pid == me),
            "the test UDP socket must appear"
        );
    }

    /// A full list call stays well under a millisecond-scale budget for the UI (a few ms
    /// worst case on a busy machine — it is NOT on the tick path, but the tab must not
    /// block the pump). Generous bound to avoid flakiness.
    #[test]
    fn list_is_fast_enough_for_the_ui() {
        let start = std::time::Instant::now();
        let _ = list_ports();
        let elapsed = start.elapsed();
        assert!(elapsed.as_millis() < 250, "list_ports took {elapsed:?}");
    }
}