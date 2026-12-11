//! Processes page (chunk 2.3): the default NGTM view — Apps/Background process list fed by the
//! background sampler, with search-as-you-type, row selection, and the chrome from [`crate::widgets`].
//!
//! Data flow: `Sampler` thread → frame channel → `cx.spawn` task → `apply_frame` on the entity →
//! `cx.notify()` repaint. CPU% is differenced against the previous frame (core `cpu_pct`).

use gpui::{
    div, point, prelude::*, App, FocusHandle, InteractiveElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollHandle, Window, px, rgb,
};
use ngtm_core::{cpu_pct, group_processes, ProcCounters};
use ngtm_platform::{
    set_efficiency_mode, terminate_process, efficiency_mode, SampleFrame, Sampler, TerminateOutcome,
};
use std::collections::HashMap;

use crate::tokens::{self, Theme};
use crate::widgets;

/// One rendered row: a group header or a process.
struct Row {
    kind: RowKind,
    pid: u32,
    depth: usize,
    name: String,
    cpu: f64,
    mem_mib: f64,
    count: usize, // group headers only
    is_app: bool, // true for rows inside the Apps group (tree-aware End task)
}

#[derive(PartialEq)]
enum RowKind {
    AppsHeader,
    BackgroundHeader,
    Proc,
}

pub struct ProcessesView {
    theme: Theme,
    active_page: String,
    sampler: Sampler,
    focus_handle: FocusHandle,
    query: String,
    selected: Option<u32>,
    rows: Vec<Row>,
    prev: Option<Vec<ProcCounters>>,
    counts: (usize, usize, usize), // total, apps, background
    tick_ms: u64,
    num_cpus: usize,
    /// Shared with the list's `track_scroll`: read for scrollbar geometry, written for thumb
    /// drags. gpui's wheel listener and the thumb drag mutate the same offset state.
    scroll_handle: ScrollHandle,
    /// Active thumb drag (mouse down on the thumb until mouse up anywhere).
    thumb_drag: Option<ThumbDrag>,
    /// Open context menu (right-click on a row), if any.
    menu: Option<MenuState>,
    /// Transient status-bar message (e.g. access denied on End task).
    status_msg: Option<String>,
}

/// Context-menu state: the target row + where to anchor the panel.
#[derive(Clone)]
struct MenuState {
    pid: u32,
    name: String,
    is_app: bool,
    x: f32,
    y: f32,
    /// Current EcoQoS state read on open; None when the OS can't report it.
    eco: Option<bool>,
}

/// Snapshot of the geometry at thumb-drag start, so the drag math doesn't depend on
/// mid-drag relayouts.
#[derive(Clone, Copy)]
struct ThumbDrag {
    start_mouse_y: f32,
    start_offset_y: f32,
    track_h: f32,
    content_h: f32,
    max_y: f32,
}

/// Scrollbar track width and minimum thumb length (px).
const SB_W: f32 = 12.0;
const SB_MIN_THUMB: f32 = 24.0;

impl ProcessesView {
    pub fn new(cx: &mut gpui::Context<Self>) -> Self {
        let sampler = Sampler::start_with(1000, 5000, 120);
        ProcessesView {
            theme: Theme::dark(),
            active_page: "Processes".to_string(),
            focus_handle: cx.focus_handle(),
            sampler,
            query: String::new(),
            selected: None,
            rows: Vec::new(),
            prev: None,
            counts: (0, 0, 0),
            tick_ms: 0,
            num_cpus: std::thread::available_parallelism()
                .map(|x| x.get())
                .unwrap_or(1),
            scroll_handle: ScrollHandle::new(),
            thumb_drag: None,
            menu: None,
            status_msg: None,
        }
    }

    /// Fold one sampler frame into display rows.
    fn apply_frame(&mut self, frame: SampleFrame) {
        let g = group_processes(&frame.procs);

        // CPU% against the previous frame (pid-matched; first frame shows 0).
        let prev_map: HashMap<u32, &ProcCounters> = match &self.prev {
            Some(v) => v.iter().map(|p| (p.pid, p)).collect(),
            None => HashMap::new(),
        };
        let wall = frame.wall_ns;

        let mut rows = Vec::with_capacity(frame.procs.len() + 2);
        rows.push(Row {
            kind: RowKind::AppsHeader,
            pid: 0,
            depth: 0,
            name: String::new(),
            cpu: 0.0,
            mem_mib: 0.0,
            count: g.apps.len(),
            is_app: false,
        });
        for tr in &g.apps {
            let cpu = prev_map
                .get(&tr.proc.pid)
                .map(|pp| cpu_pct(pp, tr.proc, wall, self.num_cpus))
                .unwrap_or(0.0);
            rows.push(Row {
                kind: RowKind::Proc,
                pid: tr.proc.pid,
                depth: tr.depth,
                name: tr.proc.name.clone(),
                cpu,
                mem_mib: tr.proc.mem_mib(),
                count: 0,
                is_app: true,
            });
        }
        rows.push(Row {
            kind: RowKind::BackgroundHeader,
            pid: 0,
            depth: 0,
            name: String::new(),
            cpu: 0.0,
            mem_mib: 0.0,
            count: g.background.len(),
            is_app: false,
        });
        for p in &g.background {
            let cpu = prev_map
                .get(&p.pid)
                .map(|pp| cpu_pct(pp, p, wall, self.num_cpus))
                .unwrap_or(0.0);
            rows.push(Row {
                kind: RowKind::Proc,
                pid: p.pid,
                depth: 0,
                name: p.name.clone(),
                cpu,
                mem_mib: p.mem_mib(),
                count: 0,
                is_app: false,
            });
        }

        self.rows = rows;
        self.counts = (frame.procs.len(), g.apps.len(), g.background.len());
        self.tick_ms = wall / 1_000_000;
        self.prev = Some(frame.procs);
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut gpui::Context<Self>) {
        let ks = &event.keystroke;
        // While the context menu is open it owns the keyboard: Escape closes it, everything
        // else is ignored (search typing is gated off so keys don't leak into the query).
        if self.menu.is_some() {
            if ks.key == "escape" {
                self.menu = None;
                cx.notify();
            }
            return;
        }
        // Printable characters go into the search box unless a modifier combo is held.
        if let Some(ch) = &ks.key_char {
            if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                self.query.push_str(ch);
                cx.notify();
                return;
            }
        }
        match ks.key.as_str() {
            "backspace" => {
                self.query.pop();
                cx.notify();
            }
            "escape" => {
                if !self.query.is_empty() {
                    self.query.clear();
                    cx.notify();
                }
            }
            // TM parity: Delete ends the selected task (tree-aware for apps).
            "delete" => {
                if let Some(pid) = self.selected {
                    let is_app = self
                        .rows
                        .iter()
                        .any(|r| r.kind == RowKind::Proc && r.pid == pid && r.is_app);
                    self.request_terminate(pid, is_app);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// End task: app rows end the whole tree (TM semantics), others end just the process.
    /// Synchronous on purpose for 2.4 (terminations are normally instant; the WM_CLOSE grace
    /// wait is bounded). Async dispatch + result surfacing is polish for a later chunk.
    fn request_terminate(&mut self, pid: u32, tree: bool) {
        let outcomes = terminate_process(pid, tree);
        let denied = outcomes
            .iter()
            .any(|(_, o)| matches!(o, TerminateOutcome::AccessDenied));
        self.status_msg = if denied {
            Some("Access denied for one or more processes (NGTM is not elevated)".to_string())
        } else {
            None
        };
        self.menu = None;
    }

    /// Toggle EcoQoS efficiency mode for `pid`.
    fn request_efficiency(&mut self, pid: u32, enable: bool) {
        self.status_msg = match set_efficiency_mode(pid, enable) {
            Ok(()) => None,
            Err(e) => Some(format!("Efficiency mode: {e}")),
        };
        self.menu = None;
    }

    /// Rows matching the current search (group headers always stay; procs match name or pid).
    fn visible_rows(&self) -> Vec<&Row> {
        if self.query.is_empty() {
            return self.rows.iter().collect();
        }
        let q = self.query.to_lowercase();
        self.rows
            .iter()
            .filter(|r| {
                r.kind != RowKind::Proc
                    || r.name.to_lowercase().contains(&q)
                    || r.pid.to_string().contains(&q)
            })
            .collect()
    }

    fn group_header(&self, label: &str, count: usize) -> gpui::Div {
        let t = self.theme;
        div()
            .h(px(tokens::density::COMPACT))
            .flex()
            .items_center()
            .px(px(tokens::spacing::S12))
            .bg(rgb(t.sheet))
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(t.text_secondary))
            .child(format!("{label} ({count})"))
    }

    /// Vertical scrollbar for the process list: slim track + draggable thumb, geometry read
    /// from the list's shared [`ScrollHandle`]. Nothing is drawn when the content fits (or on
    /// the very first frame, before layout has populated the handle).
    ///
    /// While a thumb drag is active, window-level mouse listeners (re-registered every frame —
    /// gpui rebuilds its listener list each paint) track the pointer anywhere on screen and
    /// write the new offset back through the handle; gpui's own wheel listener mutates the
    /// same state, so wheel and drag stay consistent.
    fn scrollbar(
        &self,
        theme: Theme,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Div {
        let mut sb = div().w(px(SB_W)).flex().flex_col().bg(rgb(theme.wash));
        let track_h = self.scroll_handle.bounds().size.height.as_f32();
        let max_y = self.scroll_handle.max_offset().y.as_f32();
        if track_h > 0.0 && max_y > 0.0 {
            let content_h = track_h + max_y;
            let thumb_h = (track_h * track_h / content_h).clamp(SB_MIN_THUMB, track_h);
            let progress = ((-self.scroll_handle.offset().y.as_f32()) / max_y).clamp(0.0, 1.0);
            let spacer_h = progress * (track_h - thumb_h);
            let thumb = div()
                .h(px(thumb_h))
                .mx(px(2.0))
                .rounded(px(tokens::radii::R4))
                .bg(rgb(theme.text_tertiary))
                .hover(|d| d.bg(rgb(theme.text_secondary)))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _w, cx| {
                    let track_h = this.scroll_handle.bounds().size.height.as_f32();
                    let max_y = this.scroll_handle.max_offset().y.as_f32();
                    this.thumb_drag = Some(ThumbDrag {
                        start_mouse_y: event.position.y.as_f32(),
                        start_offset_y: this.scroll_handle.offset().y.as_f32(),
                        track_h,
                        content_h: track_h + max_y,
                        max_y,
                    });
                    cx.notify();
                }));
            sb = sb.child(div().h(px(spacer_h))).child(thumb);
        }
        if self.thumb_drag.is_some() {
            let weak = cx.entity().downgrade();
            let weak_up = weak.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, _phase, _window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(drag) = this.thumb_drag {
                        let dy = event.position.y.as_f32() - drag.start_mouse_y;
                        let scale = if drag.track_h > 0.0 {
                            drag.content_h / drag.track_h
                        } else {
                            1.0
                        };
                        let new_y = (drag.start_offset_y - dy * scale).clamp(-drag.max_y, 0.0);
                        this.scroll_handle.set_offset(point(px(0.0), px(new_y)));
                        cx.notify();
                    }
                });
            });
            window.on_mouse_event(move |_event: &MouseUpEvent, _phase, _window, cx| {
                let _ = weak_up.update(cx, |this, cx| {
                    this.thumb_drag = None;
                    cx.notify();
                });
            });
        }
        sb
    }

    /// The cursor-anchored context menu: a full-window dismiss layer with the panel absolutely
    /// positioned at the click point, clamped into the window. The dismiss listener geometry-checks
    /// the click against the panel rect (no stop_propagation needed); item actions close the menu
    /// themselves.
    fn menu_layer(
        &self,
        menu: &MenuState,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Div {
        let theme = self.theme;
        let menu_w = 200.0;
        let item_h = tokens::heights::CTRL_MD;
        let header_h = 26.0;
        let sep_h = tokens::spacing::S4 as f32 * 2.0 + 1.0;
        let pad_h = tokens::spacing::S4 as f32 * 2.0;
        let est_h = header_h + 4.0 * item_h + sep_h + pad_h;
        let win = window.bounds().size;
        let x = menu.x.min(win.width.as_f32() - menu_w - 8.0).max(8.0);
        let y = menu.y.min(win.height.as_f32() - est_h - 8.0).max(8.0);

        // Dismiss layer: covers the window; clicks outside the panel rect close the menu.
        let (mx, my, mw, mh) = (x, y, menu_w, est_h);
        let dismiss = || {
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                let ex = event.position.x.as_f32();
                let ey = event.position.y.as_f32();
                if !(ex >= mx && ex <= mx + mw && ey >= my && ey <= my + mh) {
                    this.menu = None;
                    cx.notify();
                }
            })
        };
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());

        // Panel: floating surface (overlay role, R12, elevated shadow) with a context header.
        let (pid, is_app, eco) = (menu.pid, menu.is_app, menu.eco);
        let name = menu.name.clone();
        let mut panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(menu_w))
            .flex()
            .flex_col()
            .py(px(tokens::spacing::S4))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .shadow_lg()
            .child(
                div()
                    .h(px(header_h))
                    .flex()
                    .items_center()
                    .px(px(tokens::spacing::S12))
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_tertiary))
                    .child(div().flex_1().truncate().child(name)),
            );

        let term = cx.listener(move |this, _, _, cx| {
            this.request_terminate(pid, is_app);
            cx.notify();
        });
        panel = panel.child(self.menu_item("End task", false, term));
        let term_tree = cx.listener(move |this, _, _, cx| {
            this.request_terminate(pid, true);
            cx.notify();
        });
        panel = panel.child(self.menu_item("End process tree", false, term_tree));
        let term_one = cx.listener(move |this, _, _, cx| {
            this.request_terminate(pid, false);
            cx.notify();
        });
        panel = panel.child(self.menu_item("End process", false, term_one));
        panel = panel.child(
            div()
                .h(px(1.0))
                .mx(px(tokens::spacing::S8))
                .my(px(tokens::spacing::S4))
                .bg(rgb(theme.line)),
        );
        let enable = eco != Some(true);
        let eco_lbl = if enable {
            "Turn on Efficiency mode"
        } else {
            "Turn off Efficiency mode"
        };
        let eco_l = cx.listener(move |this, _, _, cx| {
            this.request_efficiency(pid, enable);
            cx.notify();
        });
        panel = panel.child(self.menu_item(eco_lbl, eco == Some(true), eco_l));

        layer = layer.child(panel);
        layer
    }

    /// One context-menu row: label + optional check mark, hover wash, pointer cursor.
    fn menu_item(
        &self,
        label: &str,
        check: bool,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> gpui::Div {
        let theme = self.theme;
        let mut item = div()
            .h(px(tokens::heights::CTRL_MD))
            .flex()
            .items_center()
            .px(px(tokens::spacing::S12))
            .cursor_pointer()
            .text_size(px(tokens::type_scale::BODY))
            .text_color(rgb(theme.text))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(div().flex_1().child(label.to_string()));
        if check {
            item = item.child(
                div()
                    .pl(px(tokens::spacing::S8))
                    .text_color(rgb(theme.accent))
                    .child("✓"),
            );
        }
        item.on_mouse_down(MouseButton::Left, listener)
    }
}

impl Render for ProcessesView {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = self.theme;

        // --- process list ---
        // min_h(0) is load-bearing: gpui's flex items default to `min_size: auto` (CSS
        // min-height:auto), so a flex_1 list would refuse to shrink below its ~200-row content
        // height — the container never overflows, scroll_max stays 0, and the wheel does nothing.
        // Verified headlessly in tests/scroll_probe.rs.
        let mut list = div()
            .id("proc-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .flex()
            .flex_col()
            .bg(rgb(theme.sheet));

        for row in self.visible_rows() {
            match row.kind {
                RowKind::AppsHeader => {
                    list = list.child(self.group_header("Apps", row.count));
                }
                RowKind::BackgroundHeader => {
                    list = list.child(self.group_header("Background processes", row.count));
                }
                RowKind::Proc => {
                    let pid = row.pid;
                    let selected = self.selected == Some(pid);
                    let indent = px(
                        row.depth as f32 * tokens::spacing::S16 as f32
                            + tokens::spacing::S12 as f32,
                    );
                    let mut d = div()
                        .h(px(tokens::density::BASE))
                        .flex()
                        .items_center()
                        .pl(indent)
                        .pr(px(tokens::spacing::S12))
                        .cursor_pointer()
                        .hover(|this| this.bg(rgb(theme.wash)))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(tokens::type_scale::BODY))
                                .text_color(rgb(theme.text))
                                .child(row.name.clone()),
                        )
                        .child(
                            div()
                                .w(px(64.0))
                                .text_right()
                                .text_size(px(tokens::type_scale::SECONDARY))
                                .text_color(rgb(theme.text_secondary))
                                .child(pid.to_string()),
                        )
                        .child(
                            div()
                                .w(px(64.0))
                                .text_right()
                                .text_size(px(tokens::type_scale::SECONDARY))
                                .text_color(rgb(theme.text))
                                .child(format!("{:.1}%", row.cpu)),
                        )
                        .child(
                            div()
                                .w(px(80.0))
                                .text_right()
                                .text_size(px(tokens::type_scale::SECONDARY))
                                .text_color(rgb(theme.text))
                                .child(format!("{:.0}M", row.mem_mib)),
                        );
                    if selected {
                        d = d.bg(rgb(theme.accent_wash));
                    }
                    // gpui 0.3: Div has no fluent on_click (that's Stateful-only); row clicks
                    // use the InteractiveElement mouse-down hooks, one per button.
                    d = d.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.selected = Some(pid);
                        cx.notify();
                    }));
                    // Right-click: select + open the context menu at the cursor (TM behavior).
                    let row_name = row.name.clone();
                    let is_app = row.is_app;
                    d = d.on_mouse_down(MouseButton::Right, cx.listener(
                        move |this, event: &MouseDownEvent, _, cx| {
                            this.selected = Some(pid);
                            let eco = efficiency_mode(pid).ok().flatten();
                            this.menu = Some(MenuState {
                                pid,
                                name: row_name.clone(),
                                is_app,
                                x: event.position.x.as_f32(),
                                y: event.position.y.as_f32(),
                                eco,
                            });
                            cx.notify();
                        },
                    ));
                    list = list.child(d);
                }
            }
        }

        // --- page content by nav selection ---
        // min_h(0): same flex min-size:auto trap as the list — content must be able to shrink
        // below the list's full height for the scroll container to overflow.
        let mut content = div().flex_1().min_h(px(0.)).flex().flex_col();
        if self.active_page == "Processes" {
            let scrollbar = self.scrollbar(theme, window, cx);
            content = content
                .child(widgets::column_header(theme))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(
                    // Row wrapper: list and scrollbar share the same (shrunk) height — the
                    // scrollbar's min_h(0) keeps the row from being pushed open by content.
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .child(list)
                        .child(scrollbar),
                );
        } else {
            let when = match self.active_page.as_str() {
                "Performance" => "chunk 2.5",
                "Startup" => "chunk 2.6",
                "Services" => "chunk 2.6",
                "Details" => "chunk 2.6",
                "Users" => "chunk 2.7",
                _ => "a later chunk",
            };
            content = content.child(widgets::placeholder_page(theme, &self.active_page, when));
        }

        // --- sidebar with nav clicks ---
        let mut nav = div().flex().flex_col().gap_1().flex_1();
        for (label, _ready) in widgets::NAV_ITEMS {
            let is_active = label == self.active_page;
            let mut item = div()
                .flex()
                .items_center()
                .h(px(tokens::heights::CTRL_MD))
                .px(px(tokens::spacing::S12))
                .rounded(px(tokens::radii::R8))
                .cursor_pointer()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(if is_active { theme.accent } else { theme.text_secondary }))
                .child(label.to_string());
            if is_active {
                item = item.bg(rgb(theme.accent_wash));
            }
            let target = label.to_string();
            item = item.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.active_page = target.clone();
                cx.notify();
            }));
            nav = nav.child(item);
        }
        let sidebar = div()
            .w(px(widgets::SIDEBAR_W))
            .bg(rgb(theme.window))
            .flex()
            .flex_col()
            .p(px(tokens::spacing::S12))
            .gap(px(tokens::spacing::S12))
            .child(
                div()
                    .px(px(tokens::spacing::S12))
                    .pt(px(tokens::spacing::S8))
                    .pb(px(tokens::spacing::S4))
                    .text_size(px(tokens::type_scale::WINDOW_TITLE))
                    .text_color(rgb(theme.text))
                    .child("NGTM"),
            )
            .child(nav)
            .child(
                div()
                    .px(px(tokens::spacing::S12))
                    .pb(px(tokens::spacing::S8))
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_tertiary))
                    .child("Settings — phase 3"),
            );

        // --- status bar text ---
        let (total, apps, bg) = self.counts;
        let sel_name = self
            .selected
            .and_then(|pid| {
                self.rows
                    .iter()
                    .find(|r| r.kind == RowKind::Proc && r.pid == pid)
            })
            .map(|r| format!("{} ({})", r.name, r.pid))
            .unwrap_or_else(|| "none".to_string());
        let left = format!("{total} processes · {apps} apps · {bg} background");
        let right = match &self.status_msg {
            Some(msg) => msg.clone(),
            None => format!("tick {} ms · selected: {sel_name}", self.tick_ms),
        };

        let mut root = div()
            .size_full()
            .flex()
            // Positioning context for the absolutely-positioned context menu.
            .relative()
            .bg(rgb(theme.sheet))
            .track_focus(&self.focus_handle)
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(widgets::top_bar(theme, &self.query, !self.query.is_empty()))
                    .child(content)
                    .child(widgets::status_bar(theme, &left, &right)),
            );
        if let Some(menu) = self.menu.clone() {
            root = root.child(self.menu_layer(&menu, window, cx));
        }
        root = root.on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
            this.focus_handle.focus(window, cx);
        }));
        root = root.on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            this.on_key(event, cx);
        }));
        root
    }
}

/// Keep the view in sync with the sampler: after each rendered frame, poll the sampler channel
/// on the main thread, apply any new samples, and repaint only when data changed.
///
/// gpui 0.3's `App::spawn` needs the unstable `AsyncFnOnce` closure trait, so the pump rides
/// [`Window::on_next_frame`] (stable): each callback re-schedules itself while the view is
/// alive. Idle per-frame cost is a weak-ref check + an empty-channel poll (microseconds); the
/// list itself repaints only at sampler rate (~1 Hz).
pub fn schedule_frame_pump(window: &mut gpui::Window, weak: gpui::WeakEntity<ProcessesView>) {
    window.on_next_frame(move |window, cx| {
        let mut changed = false;
        let alive = weak
            .update(cx, |v, vcx| {
                while let Some(frame) = v.sampler.try_recv() {
                    v.apply_frame(frame);
                    changed = true;
                }
                if changed {
                    vcx.notify();
                }
            })
            .is_ok();
        if alive {
            schedule_frame_pump(window, weak);
        }
    });
}

/// Headless behavior tests for the context menu (owner standard: validate at meaningful
/// checkpoints, not code presence). Real `ProcessesView`, real sampler frames, simulated input.
#[cfg(test)]
mod menu_tests {
    use super::*;
    use gpui::{Bounds, TestApp, WindowBounds, WindowOptions, size};

    const WIN_W: f32 = 900.0;
    const WIN_H: f32 = 600.0;

    fn open_view() -> (TestApp, gpui::TestAppWindow<ProcessesView>) {
        let mut app = TestApp::new();
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(WIN_W), px(WIN_H)),
        };
        let mut win = app.open_window_with_options(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| ProcessesView::new(cx),
        );
        app.run_until_parked();
        // Pump sampler frames into the view until rows exist (the sampler ticks at 1 Hz).
        win.update(|v, _, cx| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while v.rows.is_empty() && std::time::Instant::now() < deadline {
                if let Some(frame) = v.sampler.recv_timeout(std::time::Duration::from_millis(200)) {
                    v.apply_frame(frame);
                }
            }
            cx.notify();
        });
        (app, win)
    }

    /// Right-click down the list area until one lands on a process row (group headers have no
    /// menu). Returns the menu's pid.
    fn right_click_a_row(win: &mut gpui::TestAppWindow<ProcessesView>) -> Option<u32> {
        for y in [120.0, 160.0, 200.0, 240.0, 280.0, 320.0] {
            win.simulate_mouse_down(point(px(400.0), px(y)), MouseButton::Right);
            let menu = win.read(|v, _| v.menu.as_ref().map(|m| (m.pid, m.name.clone())));
            if let Some((pid, name)) = menu {
                assert!(!name.is_empty(), "menu opened with an empty name");
                return Some(pid);
            }
        }
        None
    }

    #[test]
    fn right_click_opens_menu_on_a_real_row() {
        let (_app, mut win) = open_view();
        assert!(
            win.read(|v, _| !v.rows.is_empty()),
            "sampler produced no rows within 4s"
        );
        // Left-click first so the root takes focus.
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        assert!(
            right_click_a_row(&mut win).is_some(),
            "right-click never opened the menu"
        );
    }

    #[test]
    fn escape_and_outside_click_dismiss_the_menu() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        assert!(right_click_a_row(&mut win).is_some(), "menu never opened");

        // Escape closes it.
        win.simulate_keystroke("escape");
        assert!(
            win.read(|v, _| v.menu.is_none()),
            "escape did not close the menu"
        );

        // Reopen; a click in the far corner (away from any plausible panel rect) closes it.
        assert!(right_click_a_row(&mut win).is_some(), "menu never reopened");
        win.simulate_mouse_down(point(px(20.0), px(WIN_H - 10.0)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.menu.is_none()),
            "outside click did not close the menu"
        );
    }
}
