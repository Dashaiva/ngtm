//! Ports page (phase 6.1): live TCP/UDP socket table (TCPView-style), fed by
//! [`ngtm_platform::ports::list_ports`] — a snapshot re-fetched on activation and roughly
//! every 2 s while the page is open (pump-driven; zero cost on other pages).
//!
//! Columns: **[Proto | Local address | Port | Remote address | Remote port | State |
//! Process | PID]** — process names resolve against the live process table at load; PIDs
//! the table doesn't know render "—" (short-lived sockets outlive the frame).
//!
//! Filters: the global search query matches port numbers, addresses, process name, or PID
//! (search-as-you-type reuses the top bar); the toolbar "Listening only" pill hides
//! everything except TCP LISTEN rows (UDP bound sockets always count as listeners).
//!
//! Chunk 6.1b scope: table + filters + row selection + right-click menu (reuses the
//! process menu for End-task / jump actions). No per-tick cost: the table is only read
//! while this page is the active page.

use gpui::{div, prelude::*, px, rgb, MouseButton, MouseDownEvent};

use crate::cols::{self, TabCols};
use crate::processes::ProcessesView;
use crate::tokens::{self, Theme};

use ngtm_platform::ports::{PortRow, Proto};

// Column widths (px). Local address is the flexible column (0 sentinel).
pub const PROTO_W: f32 = 56.0;
pub const LPORT_W: f32 = 64.0;
pub const REMOTE_W: f32 = 170.0;
pub const RPORT_W: f32 = 64.0;
pub const STATE_W: f32 = 100.0;
pub const PROC_W: f32 = 160.0;
pub const PID_W: f32 = 56.0;
// Minimums (px) — drag/auto-fit clamps never go below these.
pub const MIN_PROTO: f32 = 44.0;
pub const MIN_LOCAL: f32 = 90.0;
pub const MIN_LPORT: f32 = 44.0;
pub const MIN_REMOTE: f32 = 80.0;
pub const MIN_RPORT: f32 = 44.0;
pub const MIN_STATE: f32 = 70.0;
pub const MIN_PROC: f32 = 80.0;
pub const MIN_PID: f32 = 40.0;

/// One rendered socket row (precomputed at load; render stays side-effect free).
#[derive(Clone, PartialEq, Debug)]
pub struct PortRowDisplay {
    pub proto: &'static str,
    pub local: String,
    pub local_port: u16,
    pub remote: String,
    pub remote_port: u16,
    /// TCP state label (UDP rows carry "" — sockets are connectionless).
    pub state: String,
    /// Process display name, or "—" when the process table doesn't know the pid.
    pub proc_name: String,
    pub pid: u32,
}

impl PortRowDisplay {
    /// Stable row key (selection identity): proto + full local/remote endpoints.
    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.proto, self.local, self.local_port, self.remote, self.remote_port
        )
    }

    /// Whether the row counts as a "listening" socket for the toolbar filter: TCP LISTEN
    /// rows and all UDP rows (a bound UDP socket is the UDP analogue of a listener).
    pub fn is_listening(&self) -> bool {
        match self.proto {
            "TCP" => self.state == "LISTEN",
            _ => true,
        }
    }
}

/// The row text for a cell column — shared by the renderer and the auto-fit measure.
pub fn cell_text(row: &PortRowDisplay, idx: usize) -> String {
    match idx {
        0 => row.proto.to_string(),
        1 => row.local.clone(),
        2 => row.local_port.to_string(),
        3 => row.remote.clone(),
        4 => {
            if row.remote_port == 0 {
                "—".to_string()
            } else {
                row.remote_port.to_string()
            }
        }
        5 => {
            if row.state.is_empty() {
                "—".to_string()
            } else {
                row.state.clone()
            }
        }
        6 => row.proc_name.clone(),
        _ => row.pid.to_string(),
    }
}

/// Pure row filter: the search query (already lowercased) matches proto/state/addresses/
/// process name/pid as substrings, plus exact port-number hits; `only_listening` hides
/// non-LISTEN TCP rows. UDP rows always pass the listening filter.
pub fn matches(row: &PortRowDisplay, query_lower: &str, only_listening: bool) -> bool {
    if only_listening && !row.is_listening() {
        return false;
    }
    if query_lower.is_empty() {
        return true;
    }
    row.proto.to_lowercase().contains(query_lower)
        || row.local.to_lowercase().contains(query_lower)
        || row.local_port.to_string().contains(query_lower)
        || row.remote.to_lowercase().contains(query_lower)
        || row.remote_port.to_string().contains(query_lower)
        || row.state.to_lowercase().contains(query_lower)
        || row.proc_name.to_lowercase().contains(query_lower)
        || row.pid.to_string().contains(query_lower)
}

/// Derive display rows from the platform snapshot: map each socket, resolve its owner's
/// name against the pid→display map ("—" when unknown).
pub fn build_rows(
    ports: &[PortRow],
    name_map: &std::collections::HashMap<u32, String>,
) -> Vec<PortRowDisplay> {
    ports
        .iter()
        .map(|p| {
            let proto: &'static str = match p.proto {
                Proto::Tcp => "TCP",
                Proto::Udp => "UDP",
            };
            PortRowDisplay {
                proto,
                local: p.local.clone(),
                local_port: p.local_port,
                remote: p.remote.clone(),
                remote_port: p.remote_port,
                state: p.state.clone(),
                proc_name: name_map.get(&p.pid).cloned().unwrap_or_else(|| "—".to_string()),
                pid: p.pid,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Column machinery (shared rules in `crate::cols`).
// ---------------------------------------------------------------------------

/// Sortable columns of the ports table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Proto,
    Local,
    LocalPort,
    Remote,
    RemotePort,
    State,
    Process,
    Pid,
}

/// Strip chrome: side pads + one boundary strip per column (including after the last).
pub fn chrome() -> f32 {
    cols::LEFT_PAD + cols::RIGHT_PAD + cols::COL_GAP * 8.0
}

/// Initial column state: designed widths, Local address flexible.
pub fn initial_cols() -> TabCols<8> {
    TabCols::new(
        [PROTO_W, 0.0, LPORT_W, REMOTE_W, RPORT_W, STATE_W, PROC_W, PID_W],
        [
            MIN_PROTO,
            MIN_LOCAL,
            MIN_LPORT,
            MIN_REMOTE,
            MIN_RPORT,
            MIN_STATE,
            MIN_PROC,
            MIN_PID,
        ],
        1,
    )
}

/// Re-order rows in place by the spec (`None` = natural order, no change). Stable sort:
/// ties keep the platform table order, so repeated sorts are deterministic.
pub fn resort(rows: &mut [PortRowDisplay], spec: Option<(SortCol, bool)>) {
    let Some((col, desc)) = spec else { return };
    rows.sort_by(|a, b| {
        let o = match col {
            SortCol::Proto => a.proto.cmp(b.proto),
            SortCol::Local => a.local.cmp(&b.local),
            SortCol::LocalPort => a.local_port.cmp(&b.local_port),
            SortCol::Remote => a.remote.cmp(&b.remote),
            SortCol::RemotePort => a.remote_port.cmp(&b.remote_port),
            SortCol::State => a.state.cmp(&b.state),
            SortCol::Process => a.proc_name.to_lowercase().cmp(&b.proc_name.to_lowercase()),
            SortCol::Pid => a.pid.cmp(&b.pid),
        };
        if desc {
            o.reverse()
        } else {
            o
        }
    });
}

/// Smallest width at which column `idx` shows every row's content in full (measured text
/// + [`cols::AUTOFIT_BUFFER`], floored at the column minimum).
pub fn auto_fit_width<F: Fn(&str, f32) -> f32>(rows: &[PortRowDisplay], idx: usize, measure: F) -> f32 {
    let mins = [
        MIN_PROTO,
        MIN_LOCAL,
        MIN_LPORT,
        MIN_REMOTE,
        MIN_RPORT,
        MIN_STATE,
        MIN_PROC,
        MIN_PID,
    ];
    let mut widest = mins[idx.min(7)];
    for row in rows {
        let text = cell_text(row, idx);
        let w = measure(&text, tokens::type_scale::SECONDARY) + cols::AUTOFIT_BUFFER;
        if w > widest {
            widest = w;
        }
    }
    widest
}

/// The sortable header strip: cells sized from `cols`, boundary drag strips between them,
/// shifted by `scroll_x` and clipped at the viewport (same strip pattern as Services).
pub fn header(
    theme: Theme,
    cols: &TabCols<8>,
    sort: Option<(SortCol, bool)>,
    cx: &mut gpui::Context<ProcessesView>,
) -> gpui::Div {
    let act = |col: SortCol| -> Option<bool> {
        match sort {
            Some((c, desc)) if c == col => Some(desc),
            _ => None,
        }
    };
    let mut inner = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .ml(px(-cols.scroll_x));
    inner = inner.child(div().w(px(cols::LEFT_PAD)).flex_shrink_0());
    const CELLS: [(&str, &str, SortCol, bool); 8] = [
        ("ports-hdr-proto", "Proto", SortCol::Proto, false),
        ("ports-hdr-local", "Local address", SortCol::Local, false),
        ("ports-hdr-lport", "Port", SortCol::LocalPort, true),
        ("ports-hdr-remote", "Remote address", SortCol::Remote, false),
        ("ports-hdr-rport", "Remote port", SortCol::RemotePort, true),
        ("ports-hdr-state", "State", SortCol::State, false),
        ("ports-hdr-proc", "Process", SortCol::Process, false),
        ("ports-hdr-pid", "PID", SortCol::Pid, true),
    ];
    for (i, (id, label, scol, numeric)) in CELLS.into_iter().enumerate() {
        inner = inner.child(
            cols::header_cell(id, label, cols.w[i], act(scol), numeric, theme)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    this.toggle_ports_sort(scol);
                    cx.notify();
                })),
        );
        inner = inner.child(col_handle(i, cx));
    }
    inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());
    div().w_full().overflow_hidden().flex().child(inner)
}

/// Boundary drag strip for a Ports column: single-click arms the resize drag, double-click
/// auto-fits the column.
fn col_handle(idx: usize, cx: &mut gpui::Context<ProcessesView>) -> gpui::Div {
    cols::col_handle().on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            if event.click_count >= 2 {
                this.col_drag = None;
                this.auto_fit_ports(idx, window, cx);
                return;
            }
            this.col_drag = Some(cols::ColDrag {
                handle: idx,
                start_x: event.position.x.as_f32(),
                start_w: this.ports_cols.w[idx],
            });
            cx.notify();
        }),
    )
}

/// One row per socket: full-width wash background with the fixed-width column strip
/// inside. Rows select on click; right-click opens the process menu for the owner pid.
pub fn rows(
    theme: Theme,
    rows: &[PortRowDisplay],
    selected: Option<&str>,
    cols: &TabCols<8>,
    density: crate::settings::Density,
    menu_open: bool,
    cx: &mut gpui::Context<ProcessesView>,
) -> gpui::Div {
    let mut col = div().w_full().flex().flex_col();

    if rows.is_empty() {
        return col.child(
            div()
                .px(px(tokens::spacing::S16))
                .py(px(tokens::spacing::S16))
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_tertiary))
                .child("No sockets match"),
        );
    }

    for (idx, row) in rows.iter().enumerate() {
        let is_selected = selected == Some(row.key().as_str());
        let state_color = match row.state.as_str() {
            "LISTEN" | "ESTABLISHED" => theme.text,
            "" => theme.text_tertiary,
            _ => theme.text_secondary,
        };
        let mut inner = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .ml(px(-cols.scroll_x));
        inner = inner.child(div().w(px(cols::LEFT_PAD)).flex_shrink_0());
        for i in 0..8usize {
            if i > 0 {
                inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
            }
            let text = cell_text(row, i);
            let numeric = matches!(i, 2 | 4 | 7);
            let color = match i {
                5 => state_color,
                1 | 3 | 6 => theme.text,
                _ => theme.text_secondary,
            };
            let cell = div()
                .w(px(cols.w[i]))
                .flex_shrink_0()
                .truncate()
                .text_size(px(if numeric {
                    tokens::type_scale::SECONDARY
                } else {
                    tokens::type_scale::BODY
                }))
                .text_color(rgb(color))
                .child(text);
            inner = inner.child(if numeric { cell.text_right() } else { cell });
        }
        inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());

        let key = row.key();
        let pid = row.pid;
        let proc_name = row.proc_name.clone();
        let proto = row.proto;
        let local = row.local.clone();
        let local_port = row.local_port;
        let remote = row.remote.clone();
        let remote_port = row.remote_port;
        let state = row.state.clone();
        let mut row_div = div()
            .id(("port-row", idx))
            .w_full()
            .h(px(density.row_h()))
            .flex_shrink_0()
            .flex()
            .items_center()
            .cursor_pointer()
            .child(inner);
        // Round 33 (owner visual pass): no hover wash on background rows while a menu
        // is open — only the menu items highlight.
        if !menu_open {
            row_div = row_div.hover(|d| d.bg(rgb(theme.wash)));
        }
        if is_selected {
            row_div = row_div.bg(rgb(theme.accent_wash));
        }
        row_div = row_div.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.selected_port = Some(key.clone());
            cx.notify();
        }));
        row_div = row_div.on_mouse_down(MouseButton::Right, cx.listener(
            move |this, event: &MouseDownEvent, _, cx| {
                // Owner round 33: the ports tab gets a socket-scoped menu (copy endpoints /
                // pid, jump to the owner) — not the process menu.
                this.menu = Some(crate::processes::MenuState {
                    target: crate::processes::MenuTarget::Port {
                        pid,
                        proc_name: proc_name.clone(),
                        proto,
                        local: local.clone(),
                        local_port,
                        remote: remote.clone(),
                        remote_port,
                        state: state.clone(),
                    },
                    x: event.position.x.as_f32(),
                    y: event.position.y.as_f32(),
                });
                cx.notify();
            },
        ));
        col = col.child(row_div);
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(proto: &'static str, lport: u16, rport: u16, state: &str, name: &str) -> PortRowDisplay {
        PortRowDisplay {
            proto,
            local: "127.0.0.1".to_string(),
            local_port: lport,
            remote: if rport == 0 { String::new() } else { "10.0.0.2".to_string() },
            remote_port: rport,
            state: state.to_string(),
            proc_name: name.to_string(),
            pid: 4242,
        }
    }

    #[test]
    fn listening_filter_semantics() {
        let tcp_listen = row("TCP", 443, 0, "LISTEN", "x.exe");
        let tcp_est = row("TCP", 51000, 443, "ESTABLISHED", "y.exe");
        let udp = row("UDP", 5353, 0, "", "z.exe");
        assert!(tcp_listen.is_listening());
        assert!(!tcp_est.is_listening());
        assert!(udp.is_listening(), "bound UDP sockets count as listeners");
        // Filter matrix.
        assert!(matches(&tcp_listen, "", true));
        assert!(!matches(&tcp_est, "", true), "ESTABLISHED hidden by Listening only");
        assert!(matches(&udp, "", true));
        assert!(matches(&tcp_est, "", false), "no filter shows everything");
    }

    #[test]
    fn query_matches_ports_names_and_pids() {
        let r = row("TCP", 8080, 443, "ESTABLISHED", "Code.exe");
        assert!(matches(&r, "8080", false), "local port hit");
        assert!(matches(&r, "443", false), "remote port hit");
        assert!(matches(&r, "code", false), "process name, case-insensitive");
        assert!(matches(&r, "4242", false), "pid hit");
        assert!(matches(&r, "127.0.0.1", false), "address hit");
        assert!(!matches(&r, "nope", false));
    }

    #[test]
    fn build_rows_maps_proto_and_names() {
        use ngtm_platform::ports::Proto;
        let ports = vec![
            PortRow {
                proto: Proto::Tcp,
                local: "0.0.0.0".to_string(),
                local_port: 135,
                remote: String::new(),
                remote_port: 0,
                state: "LISTEN".to_string(),
                pid: 100,
            },
            PortRow {
                proto: Proto::Udp,
                local: "::".to_string(),
                local_port: 5353,
                remote: String::new(),
                remote_port: 0,
                state: String::new(),
                pid: 999,
            },
        ];
        let mut map = std::collections::HashMap::new();
        map.insert(100u32, "svchost.exe".to_string());
        let rows = build_rows(&ports, &map);
        assert_eq!(rows[0].proto, "TCP");
        assert_eq!(rows[0].proc_name, "svchost.exe");
        assert_eq!(rows[1].proto, "UDP");
        assert_eq!(rows[1].proc_name, "—", "unknown pid renders em-dash");
        assert!(rows[1].remote.is_empty() && rows[1].remote_port == 0);
    }

    #[test]
    fn resort_orders_by_each_column() {
        let mut rows = vec![
            row("UDP", 5353, 0, "", "zeta.exe"),
            row("TCP", 443, 0, "LISTEN", "alpha.exe"),
            row("TCP", 8080, 443, "ESTABLISHED", "mid.exe"),
        ];
        resort(&mut rows, Some((SortCol::LocalPort, false)));
        assert_eq!(rows[0].local_port, 443);
        assert_eq!(rows[2].local_port, 8080);
        resort(&mut rows, Some((SortCol::Process, false)));
        assert_eq!(rows[0].proc_name, "alpha.exe");
        resort(&mut rows, Some((SortCol::Proto, true)));
        assert_eq!(rows[0].proto, "UDP");
        resort(&mut rows, Some((SortCol::Pid, false)));
        assert!(rows.iter().all(|r| r.pid == 4242), "all-equal is stable");
        let before = rows.clone();
        resort(&mut rows, None);
        assert_eq!(rows, before, "None leaves order untouched");
    }

    #[test]
    fn auto_fit_tracks_widest() {
        let rows = vec![
            row("TCP", 8080, 443, "ESTABLISHED", "Code.exe"),
            row("TCP", 443, 0, "LISTEN", "a-very-long-process-name-xyz.exe"),
        ];
        let measure = |text: &str, _size: f32| -> f32 { text.chars().count() as f32 * 10.0 };
        // Process column: 32 chars = 320 > MIN_PROC (80).
        assert_eq!(auto_fit_width(&rows, 6, measure), 320.0 + cols::AUTOFIT_BUFFER);
        // PID column: "4242" = 40 → below MIN_PID (40)? equal → min stands.
        assert_eq!(auto_fit_width(&[], 7, measure), MIN_PID);
        // Proto: "TCP"/"UDP" (3 = 30) below MIN_PROTO (44).
        assert_eq!(auto_fit_width(&rows, 0, measure), MIN_PROTO);
    }

    #[test]
    fn initial_cols_and_chrome() {
        let cols = initial_cols();
        assert_eq!(cols.flex, 1, "Local address is the flexible column");
        assert_eq!(cols.w[1], 0.0, "flex sentinel until the first refit");
        // chrome = 16 + 16 + 8*7 = 88
        assert_eq!(chrome(), 88.0);
    }

    #[test]
    fn keys_are_unique_and_stable() {
        let a = row("TCP", 80, 0, "LISTEN", "x.exe");
        let b = row("TCP", 80, 443, "ESTABLISHED", "x.exe");
        assert_ne!(a.key(), b.key());
        assert_eq!(a.key(), row("TCP", 80, 0, "LISTEN", "x.exe").key());
    }
}