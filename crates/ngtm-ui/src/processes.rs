//! Processes page (chunk 2.3): the default NGTM view — Apps/Background process list fed by the
//! background sampler, with search-as-you-type, row selection, and the chrome from [`crate::widgets`].
//!
//! Data flow: `Sampler` thread → frame channel → `cx.spawn` task → `apply_frame` on the entity →
//! `cx.notify()` repaint. CPU% is differenced against the previous frame (core `cpu_pct`).

use gpui::{
    div, prelude::*, FocusHandle, InteractiveElement, KeyDownEvent, MouseButton, Window, px, rgb,
};
use ngtm_core::{cpu_pct, group_processes, ProcCounters};
use ngtm_platform::{SampleFrame, Sampler};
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
}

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
            });
        }

        self.rows = rows;
        self.counts = (frame.procs.len(), g.apps.len(), g.background.len());
        self.tick_ms = wall / 1_000_000;
        self.prev = Some(frame.procs);
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut gpui::Context<Self>) {
        let ks = &event.keystroke;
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
            _ => {}
        }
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
}

impl Render for ProcessesView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = self.theme;

        // --- process list ---
        // min_h(0) is load-bearing: gpui's flex items default to `min_size: auto` (CSS
        // min-height:auto), so a flex_1 list would refuse to shrink below its ~200-row content
        // height — the container never overflows, scroll_max stays 0, and the wheel does nothing.
        let mut list = div()
            .id("proc-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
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
                    // use the InteractiveElement mouse-down hook filtered to the left button.
                    d = d.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.selected = Some(pid);
                        cx.notify();
                    }));
                    list = list.child(d);
                }
            }
        }

        // --- page content by nav selection ---
        // min_h(0): same flex min-size:auto trap as the list — content must be able to shrink
        // below the list's full height for the scroll container to overflow.
        let mut content = div().flex_1().min_h(px(0.)).flex().flex_col();
        if self.active_page == "Processes" {
            content = content
                .child(widgets::column_header(theme))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(list);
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
        let right = format!("tick {} ms · selected: {sel_name}", self.tick_ms);

        let mut root = div()
            .size_full()
            .flex()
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
