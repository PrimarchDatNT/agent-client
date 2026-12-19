//! The Trajectory tab of the main pane, after deepseek-harness's Trajectory view: a toolbar (real time or
//! idle cut, fold every turn, show or hide tool runs, search), a timing overview of the session (model
//! requests on one lane split into the wait for the first token and the decoding, tool runs below, turn
//! starts as rules), and the ledger: turn headers, then the session's records in log order. A record picked
//! here, on the overview or in the tree opens in the inspector on its tabs.

use gpui::{Hsla, relative};
use gpui_component::input::Input;
use gpui_component::tooltip::Tooltip;

use super::*;
use crate::trajectory::{self, At, Axis, Live, Role};

/// A row of the ledger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Row {
    Turn(usize),
    Rec(usize),
}

const LANE_LABEL_W: f32 = 52.0;
const TOOL_LANES: usize = 3;

fn role_color(role: Role) -> u32 {
    match role {
        Role::System => HEADER,
        Role::User => USER_FG,
        Role::Assistant => WORK,
        Role::Tool => TOOL_OK,
        Role::Context => WAIT,
    }
}

impl ChatView {
    /// The trace changed, or how the ledger is folded or filtered did: the records and rows again, the
    /// list told what moved (an append is spliced in, so a ledger that follows its tail keeps doing so).
    pub(super) fn refresh_ledger(&mut self) {
        self.traj = trajectory::project(&self.api);
        let q = self.traj_q.as_str();
        let mut rows = vec![];
        for head in &self.traj.turns {
            let recs: Vec<usize> = self
                .traj
                .records
                .iter()
                .enumerate()
                .filter(|(_, r)| r.turn == head.n && r.matches(q))
                .filter(|(_, r)| !q.is_empty() || (self.traj_tools || r.role != Role::Tool))
                .map(|(i, _)| i)
                .collect();
            if !q.is_empty() && recs.is_empty() {
                continue;
            }
            rows.push(Row::Turn(head.n));
            if q.is_empty() && self.traj_folded.contains(&head.n) {
                continue;
            }
            rows.extend(recs.into_iter().map(Row::Rec));
        }
        let old = std::mem::replace(&mut self.traj_rows, rows);
        let new = &self.traj_rows;
        if new.len() >= old.len() && new[..old.len()] == old[..] {
            if new.len() > old.len() {
                self.traj_list.splice(old.len()..old.len(), new.len() - old.len());
            }
            // the rows already there may have grown (a response came in, a tool ended)
            self.traj_list.remeasure_items(0..old.len());
        } else {
            self.traj_list.reset(new.len());
        }
    }

    /// Opens a record in the inspector; from the tree a second click closes it. In the ledger the record is
    /// unfolded when its turn or its kind was folded away, and scrolled to.
    pub(super) fn open_record(&mut self, at: At, toggle: bool, cx: &mut Context<Self>) {
        if toggle && self.inspect == Inspect::Rec(at) {
            self.inspect = Inspect::None;
            cx.notify();
            return;
        }
        let same_kind = matches!(
            (self.inspect, at),
            (Inspect::Rec(At::Call(_)), At::Call(_)) | (Inspect::Rec(At::Run(..)), At::Run(..)) | (Inspect::Rec(At::Context(..)), At::Context(..))
        );
        // a SYSTEM record's tabs depend on the record (the first prompt has no Update): it opens on its first
        if !same_kind || self.tab >= trajectory::tabs(&self.api, at).len() {
            self.tab = 0;
        }
        self.inspect = Inspect::Rec(at);
        self.inspect_scroll.set_offset(gpui::point(px(0.), px(0.)));
        if let Some(i) = self.traj.find(at) {
            let (turn, role) = (self.traj.records[i].turn, self.traj.records[i].role);
            let mut changed = self.traj_folded.remove(&turn);
            if role == Role::Tool && !self.traj_tools {
                self.traj_tools = true;
                changed = true;
            }
            if changed {
                self.refresh_ledger();
            }
            if let Some(row) = self.traj_rows.iter().position(|r| *r == Row::Rec(i)) {
                self.traj_list.scroll_to_reveal_item(row);
            }
        }
        cx.notify();
    }

    fn toggle_turn(&mut self, n: usize, cx: &mut Context<Self>) {
        if !self.traj_folded.remove(&n) {
            self.traj_folded.insert(n);
        }
        self.refresh_ledger();
        cx.notify();
    }

    pub(super) fn ledger_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let rows = list(self.traj_list.clone(), move |ix, _window, cx| ledger_row(&view, ix, cx)).size_full();
        let body: AnyElement = if self.traj.records.is_empty() {
            div()
                .p(px(24.))
                .text_size(px(13.))
                .text_color(c(FG_DIM))
                .whitespace_normal()
                .child(format!("Nothing traced yet. Each request {} sends to the model, and each tool it runs, shows up here as it happens (the api-trace plugin where it runs records them).", self.label))
                .into_any_element()
        } else {
            div().size_full().pb(px(8.)).child(rows).into_any_element()
        };
        v_flex()
            .size_full()
            .font_family(fonts(cx).ui)
            .child(self.ledger_toolbar(cx))
            .when(!self.traj.records.is_empty(), |d| d.child(self.overview(cx)))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn ledger_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let all_folded = !self.traj.turns.is_empty() && self.traj.turns.iter().all(|t| self.traj_folded.contains(&t.n));
        let shown = self.traj_rows.iter().filter(|r| matches!(r, Row::Rec(_))).count();
        let count = if self.traj_q.is_empty() { format!("{} records", self.traj.records.len()) } else { format!("{shown} of {} match", self.traj.records.len()) };
        h_flex()
            .flex_none()
            .flex_wrap()
            .px(px(16.))
            .py(px(8.))
            .gap(px(6.))
            .child(
                button("traj-real", "Real time", ACCENT, self.traj_real)
                    .tooltip(|window, cx| Tooltip::new("Real time on the overview: off cuts idle gaps (the user away between turns) down to a sliver").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.traj_real = !this.traj_real;
                        cx.notify();
                    })),
            )
            .child(button("traj-fold", if all_folded { "Unfold turns" } else { "Fold turns" }, ACCENT, false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if all_folded {
                    this.traj_folded.clear();
                } else {
                    this.traj_folded = this.traj.turns.iter().map(|t| t.n).collect();
                }
                this.refresh_ledger();
                cx.notify();
            })))
            .child(
                button("traj-tools", "Tool runs", ACCENT, self.traj_tools)
                    .tooltip(|window, cx| Tooltip::new("Show each tool run as its own record under the request that asked for it").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.traj_tools = !this.traj_tools;
                        this.refresh_ledger();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .w(px(200.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .px(px(4.))
                    .rounded(px(4.))
                    .bg(c(BG_INPUT))
                    .border_1()
                    .border_color(c(BORDER_INPUT))
                    .text_size(px(12.))
                    .child(Input::new(&self.traj_query).appearance(false).cleanable(true)),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(c(FG_DIM)).child(count))
            .into_any_element()
    }

    /// The timing overview: one lane for model requests, up to three for tools, the turns' starts as rules,
    /// cut idle gaps as hatched slivers. Bars open their record; hovering one tells its exact timing.
    fn overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(axis) = Axis::new(&self.traj, self.traj_real) else { return div().into_any_element() };
        let lanes = trajectory::lanes(&self.traj, TOOL_LANES);
        let tool_lanes = lanes.iter().map(|(_, l)| *l).max().unwrap_or(0).max(1);
        let lane_y = |lane: usize| if lane == 0 { 16.0 } else { 34.0 + (lane - 1) as f32 * 12.0 };
        let track_h = lane_y(tool_lanes) + 14.0;
        let selected = match self.inspect {
            Inspect::Rec(at) => self.traj.find(at),
            _ => None,
        };
        let mut track = div().relative().flex_1().h(px(track_h));
        // the turns: a rule where each starts, its number above
        for head in &self.traj.turns {
            let Some(s) = head.start else { continue };
            let x = axis.at(s);
            track = track.child(div().absolute().left(relative(x)).top_0().bottom_0().w(px(1.)).bg(ca(FG, 0.16))).child(
                div().absolute().left(relative(x)).top(px(0.)).pl(px(3.)).text_size(px(10.)).text_color(c(FG_DIM)).child(format!("T{}", head.n)),
            );
        }
        for (i, (x0, x1, idle)) in axis.cuts().into_iter().enumerate() {
            track = track.child(
                div()
                    .id(SharedString::from(format!("cut-{i}")))
                    .absolute()
                    .left(relative(x0))
                    .w(relative((x1 - x0).max(0.004)))
                    .top(px(12.))
                    .bottom_0()
                    .bg(ca(FG, 0.05))
                    .border_l_1()
                    .border_r_1()
                    .border_color(ca(FG, 0.12))
                    .tooltip(move |window, cx| Tooltip::new(format!("{} idle, cut short", trajectory::dur(idle))).build(window, cx)),
            );
        }
        for (ri, lane) in lanes {
            let r = &self.traj.records[ri];
            let Some(start) = r.start else { continue };
            let color = match (r.live, r.role) {
                (Live::Failed, _) => DANGER,
                (Live::Running, _) => WAIT,
                (_, Role::Assistant) => WORK,
                _ => TOOL_OK,
            };
            let h = if lane == 0 { 10.0 } else { 8.0 };
            let x0 = axis.at(start);
            let tip = bar_tip(r);
            let at = r.at;
            let mut bar = div()
                .id(SharedString::from(format!("bar-{ri}")))
                .absolute()
                .left(relative(x0))
                .top(px(lane_y(lane)))
                .h(px(h))
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_record(at, false, cx)));
            bar = match r.end {
                // in flight: where it started, no made-up length
                None => bar.w(px(3.)).ml(px(-1.)).rounded(px(1.)).bg(c(color)).child(div().absolute().left(px(-2.)).top(px(h / 2. - 3.5)).size(px(7.)).rounded_full().border_1().border_color(c(color))),
                Some(end) => {
                    let w = (axis.at(end) - x0).max(0.0);
                    let mut b = bar.w(relative(w)).min_w(px(2.)).rounded(px(2.)).flex();
                    // a request: the wait for the first token, then the decoding
                    match r.ttft.filter(|_| r.role == Role::Assistant && r.live != Live::Failed) {
                        Some(ttft) if end > start => {
                            let split = ((axis.at(start + ttft) - x0) / w.max(1e-6)).clamp(0.0, 1.0);
                            b = b.child(div().h_full().w(relative(split)).bg(ca(color, 0.38))).child(div().h_full().flex_1().bg(c(color)));
                        }
                        _ => b = b.bg(c(color)),
                    }
                    b
                }
            };
            if selected == Some(ri) {
                // a ring around it, so a bar a few pixels wide keeps its color
                bar = bar.child(div().absolute().left(px(-3.)).right(px(-3.)).top(px(-3.)).bottom(px(-3.)).rounded(px(3.)).border_1().border_color(c(FG_STRONG)));
            }
            track = track.child(bar);
        }
        let label = |text: &str, top: f32| div().absolute().top(px(top - 2.)).left(px(0.)).text_size(px(10.)).text_color(c(FG_DIM)).child(text.to_string());
        let labels = div().relative().w(px(LANE_LABEL_W)).flex_none().h(px(track_h)).child(label("model", lane_y(0))).child(label("tools", lane_y(1)));
        let cut: f64 = axis.cuts().iter().map(|c| c.2).sum();
        let right = if cut > 0.0 { format!("{} shown · {} idle cut", trajectory::dur(axis.shown()), trajectory::dur(cut)) } else { trajectory::dur(axis.end - axis.start) };
        v_flex()
            .flex_none()
            .mx(px(16.))
            .mb(px(6.))
            .px(px(10.))
            .pt(px(6.))
            .pb(px(4.))
            .rounded(px(6.))
            .bg(c(BG_SIDE))
            .border_1()
            .border_color(c(BORDER))
            .child(h_flex().items_start().child(labels).child(track))
            .child(
                h_flex()
                    .pl(px(LANE_LABEL_W))
                    .text_size(px(10.5))
                    .text_color(c(FG_DIM))
                    .child(trajectory::clock(axis.start).chars().take(8).collect::<String>())
                    .child(div().flex_1())
                    .child(h_flex().gap(px(10.)).child(legend(ca(WORK, 0.38), "first token")).child(legend(c(WORK), "decoding")).child(legend(c(TOOL_OK), "tool")).child(legend(c(DANGER), "failed")))
                    .child(div().flex_1())
                    .child(right),
            )
            .into_any_element()
    }
}

fn legend(color: Hsla, text: &str) -> Div {
    h_flex().gap(px(4.)).child(div().w(px(10.)).h(px(6.)).rounded(px(1.)).bg(color)).child(text.to_string())
}

/// "Request #3 · 1.65s (first token 468ms) · 14:03:21.416"
fn bar_tip(r: &trajectory::Record) -> String {
    let what = if r.label.is_empty() { r.role.label().to_string() } else { r.label.clone() };
    let mut parts = vec![what];
    match (r.duration(), r.live) {
        (_, Live::Running) => parts.push("running".into()),
        (Some(d), _) => {
            let mut s = trajectory::dur(d);
            if let Some(t) = r.ttft {
                s.push_str(&format!(" (first token {})", trajectory::dur(t)));
            }
            parts.push(s);
        }
        _ => {}
    }
    if r.live == Live::Failed {
        parts.push("failed".into());
    }
    if let Some(s) = r.start {
        parts.push(trajectory::clock(s));
    }
    parts.join(" · ")
}

fn ledger_row(view: &Entity<ChatView>, ix: usize, cx: &mut App) -> AnyElement {
    let this = view.read(cx);
    let fonts = fonts(cx);
    let Some(&row) = this.traj_rows.get(ix) else { return div().into_any_element() };
    match row {
        Row::Turn(n) => {
            let Some(head) = this.traj.turn(n) else { return div().into_any_element() };
            let folded = this.traj_folded.contains(&n) && this.traj_q.is_empty();
            let v = view.clone();
            let header = h_flex()
                .id(SharedString::from(format!("turn-{n}")))
                .w_full()
                .mt(px(if ix == 0 { 2. } else { 10. }))
                .h(px(28.))
                .gap(px(8.))
                .border_b_1()
                .border_color(c(BORDER))
                .cursor_pointer()
                .child(div().w(px(12.)).text_size(px(9.)).text_color(c(HEADER)).child(if folded { "▶" } else { "▼" }))
                .child(div().flex_none().text_size(px(11.5)).text_color(c(HEADER)).child(if n == 0 { "BEFORE THE FIRST TURN".to_string() } else { format!("TURN {n}") }))
                .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(c(FG_DIM)).child(head.summary()))
                .on_click(move |_, _, cx| v.update(cx, |this, cx| this.toggle_turn(n, cx)));
            div().w_full().px(px(16.)).child(header).into_any_element()
        }
        Row::Rec(ri) => {
            let Some(r) = this.traj.records.get(ri) else { return div().into_any_element() };
            let selected = this.inspect == Inspect::Rec(r.at);
            let tool = r.role == Role::Tool;
            let color = if r.live == Live::Failed { DANGER } else { role_color(r.role) };
            // with tool runs hidden, a request tells how many it asked for
            let hidden_tools = match (r.at, this.traj_tools) {
                (At::Call(ix), false) => match this.api.items.get(ix) {
                    Some(Item::Call(c)) if !c.runs.is_empty() => {
                        let failed = c.runs.iter().filter(|r| r.end.as_ref().is_some_and(|e| e["status"] != "ok")).count();
                        Some(format!("+{} tool run{}{}", c.runs.len(), if c.runs.len() == 1 { "" } else { "s" }, if failed > 0 { format!(" ({failed} failed)") } else { String::new() }))
                    }
                    _ => None,
                },
                _ => None,
            };
            let (right, right_color) = match (r.live, r.duration()) {
                (Live::Running, _) => ("running".to_string(), WAIT),
                (Live::Failed, Some(d)) => (format!("failed · {}", trajectory::dur(d)), DANGER),
                (Live::Failed, None) => ("failed".to_string(), DANGER),
                (_, Some(d)) => (trajectory::dur(d), FG_MUTED),
                _ => (r.start.map(|s| trajectory::clock(s).chars().take(8).collect()).unwrap_or_default(), FG_DIM),
            };
            let meta = [r.meta.clone(), hidden_tools.unwrap_or_default()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let text_el = div()
                .min_w_0()
                .whitespace_normal()
                .text_size(px(if tool { 12. } else { 13. }))
                .text_color(c(if r.role == Role::System { FG_MUTED } else { FG }))
                .when(tool, |d| d.font_family(fonts.mono.clone()))
                .line_clamp(2)
                .text_ellipsis()
                .child(r.text.chars().take(400).collect::<String>());
            let at = r.at;
            let v = view.clone();
            let row = h_flex()
                .id(SharedString::from(format!("rec-{ri}")))
                .relative()
                .w_full()
                .px(px(6.))
                .py(px(6.))
                .gap(px(10.))
                .items_start()
                .rounded(px(6.))
                .cursor_pointer()
                .when(selected, |d| d.bg(ca(ACCENT, 0.10)).child(div().absolute().left_0().top(px(6.)).bottom(px(6.)).w(px(2.)).rounded(px(1.)).bg(c(ACCENT))))
                .when(!selected, |d| d.hover(|s| s.bg(ca(0xffffff, 0.03))))
                // the role, tool runs set in under their request
                .child(
                    h_flex()
                        .w(px(84.))
                        .flex_none()
                        .pt(px(2.))
                        .when(tool, |d| d.pl(px(12.)).child(div().mr(px(4.)).text_size(px(11.)).text_color(c(GUIDE)).child("└")))
                        .child(div().text_size(px(10.5)).text_color(c(color)).child(r.role.label())),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_start()
                                .when(!r.label.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(12.5))
                                            .text_color(c(FG_STRONG))
                                            .when(tool, |d| d.font_family(fonts.mono.clone()).text_size(px(12.)))
                                            .child(r.label.clone()),
                                    )
                                })
                                .child(text_el),
                        )
                        .when(!meta.is_empty(), |d| d.child(div().truncate().text_size(px(11.5)).text_color(c(FG_DIM)).child(meta))),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .pt(px(1.))
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .text_color(c(right_color))
                        .when(r.live == Live::Running, |d| d.child(spinner_el(this.spinner(), 2.5, WAIT)))
                        .child(right),
                )
                .on_click(move |_, _, cx| v.update(cx, |this, cx| this.open_record(at, false, cx)));
            div().w_full().px(px(10.)).child(row).into_any_element()
        }
    }
}
