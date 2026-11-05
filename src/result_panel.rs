//! The bottom result panel: the sheet strip, its toolbar (the fetch verbs), the grid / probe
//! body and the cell / row selection model it feeds.

use crate::*;

impl JustQueryApp {
    /// The active tab's result-panel labels + leading marks (one per sheet). A SQL data sheet gets a
    /// table glyph tinted by state with `(N rows)` / `(N… rows)`; while it loads the first page of the
    /// initial run it spins and shows `(elapsed)`. The Probe (Find) sheet keeps the find glyph.
    pub(crate) fn result_strip(&self) -> (Vec<String>, Vec<widgets::TabMark>) {
        let Some(t) = self.cur() else {
            return (Vec::new(), Vec::new());
        };
        let mut labels = Vec::with_capacity(t.panel.len() + 1);
        let mut marks = Vec::with_capacity(t.panel.len() + 1);
        let mut data_count = 0usize;
        for sheet in &t.panel {
            match sheet {
                ResultTab::Data(rs) => {
                    data_count += 1;
                    let base = rs.label();
                    if rs.fetching && t.run_timing {
                        // still loading (initial first page, or a Refresh) → spinner; name only (the
                        // run timer lives in the status bar now)
                        labels.push(base.to_owned());
                        marks.push(widgets::TabMark {
                            spinning: true,
                            glyph: ic::OBJ_TABLE,
                            tint: None,
                        });
                    } else {
                        // settled sheet: name + the row count in brackets — `0` for a command/error/empty
                        // set, `…` when more rows remain on the server. Pill is neutral; only errors are red.
                        let n = if rs.is_status { 0 } else { rs.rows.len() };
                        let ell = if !rs.is_status && (rs.lazy || rs.truncated) {
                            "…"
                        } else {
                            ""
                        };
                        labels.push(format!("{base} [{n}{ell}]"));
                        marks.push(widgets::TabMark {
                            spinning: false,
                            glyph: ic::OBJ_TABLE,
                            tint: rs.status_color(),
                        });
                    }
                }
                ResultTab::Probe(_) => {
                    labels.push("Find".to_owned());
                    marks.push(widgets::TabMark {
                        spinning: false,
                        glyph: icons::FIND,
                        tint: None,
                    });
                }
            }
        }
        // a statement that has started but not yet produced its sheet (a slow query still computing
        // its first row) still gets ONE spinner tab — so each pending statement appears immediately,
        // not only after it finishes
        // once a statement has errored the batch stops there, so the remaining statements won't run —
        // suppress the pending placeholder (avoids a phantom spinner tab in the frame before Done lands)
        let aborted = matches!(t.panel.last(), Some(ResultTab::Data(rs)) if rs.err);
        if t.run_timing && !aborted && data_count < t.run_stmt_count {
            // name the pending tab from the statement's entity immediately (not a generic "Result")
            let base = t
                .run_labels
                .get(data_count)
                .map(|s| s.as_str())
                .unwrap_or("Result");
            labels.push(base.to_owned());
            marks.push(widgets::TabMark {
                spinning: true,
                glyph: ic::OBJ_TABLE,
                tint: None,
            });
        }
        (labels, marks)
    }

    pub(crate) fn result_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = &ui.ctx().clone();
        let max_h = (ctx.content_rect().height() - 180.0).max(160.0);
        // height lives with the active tab, so resizing one tab's result panel doesn't
        // bleed into the others
        let mut rh = self
            .cur()
            .map_or(300.0, |t| t.result_height)
            .clamp(120.0, max_h);
        // maximize state also lives with the tab, so one tab's full-screen result doesn't
        // carry over to another
        let mut full = self.cur().is_some_and(|t| t.result_full);
        // full mode: fill exactly the remaining work area (above the status bar + bottom border),
        // so the editor collapses and the result never overlaps the status bar.
        let panel_h = if full { ui.available_height() } else { rh };
        egui::Panel::bottom("result")
            .resizable(false)
            .exact_size(panel_h)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(p().panel2))
            .show(ui, |ui| {
                // one compact bar: tabs (left) · resize grab (fill) · maximize · close (right)
                egui::Panel::top("result_bar")
                    .exact_size(TABBAR_H)
                    .show_separator_line(false)
                    .frame(egui::Frame::new().fill(p().panel2).inner_margin(Margin {
                        // under the dock left=0, like the editor tabs and the grid body — otherwise
                        // the result header (pills) would drift 4px to the right of everything else
                        left: self.dock_left(),
                        right: CHROME_GUTTER as i8,
                        top: 0,
                        bottom: 0,
                    }))
                    .show(ui, |ui| {
                        ui.style_mut().visuals.override_text_color = None;
                        let active_rt = self.cur().map_or(0, |t| t.panel_active);
                        let mut do_close = false;
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            // maximize/restore ↔ close — 22px squares with the same `ICON_GAP` as the
                            // toolbar icons. The `‹ ›` arrow pair inside the tab lane stays tight
                            // (item_spacing.x=0 in its own block) — its `2 * row_h` reserve depends on
                            // that; this gap only pushes the action cluster away from the lane/arrows.
                            ui.spacing_mut().item_spacing.x = ICON_GAP;
                            if close_x(ui, "Close results panel") {
                                do_close = true;
                            }
                            let (icon, tip) = if full {
                                (ic::COLLAPSE, "Restore result panel")
                            } else {
                                (ic::EXPAND, "Maximize result panel")
                            };
                            if qbtn(ui, icon, tip).clicked() {
                                full = !full;
                            }
                            // remaining space (left→right): tabs, then the resize grab. The panel
                            // action icons (maximize/close) already reserved their fixed zone on
                            // the right; the tab lane scrolls inside what's left, with the same
                            // ‹ › buttons as the editor tab strip once it overflows — every
                            // result tab stays reachable (Delta v2.1 §5: never under the icons).
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let (names, marks) = self.result_strip();
                                let row_h = ui.max_rect().height();
                                // last frame's overflow decides whether ‹ › reserve their slot
                                // (one-frame lag, same as the editor tab strip's arrows)
                                let overflow_id = egui::Id::unique("result_lane_overflow");
                                let scroll_id = egui::Id::unique("result_lane_scroll");
                                let was_overflow: bool = ui
                                    .ctx()
                                    .data_mut(|d| d.get_temp(overflow_id).unwrap_or(false));
                                // a pair of square arrows flush = 2 * row_h
                                let arrows_w =
                                    if was_overflow { 2.0 * row_h } else { 0.0 };
                                let scroll_w = (ui.available_width() - arrows_w).max(0.0);
                                let mut sel = None;
                                let out = ui
                                    .allocate_ui(Vec2::new(scroll_w, row_h), |ui| {
                                        egui::ScrollArea::horizontal()
                                            .auto_shrink([false, false])
                                            .scroll_bar_visibility(
                                                egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                            )
                                            .show(ui, |ui| {
                                                let pend: f32 = ui.ctx().data_mut(|d| {
                                                    d.get_temp(scroll_id).unwrap_or(0.0)
                                                });
                                                if pend != 0.0 {
                                                    ui.scroll_with_delta(Vec2::new(pend, 0.0));
                                                    ui.ctx().data_mut(|d| {
                                                        d.insert_temp(scroll_id, 0.0f32)
                                                    });
                                                }
                                                ui.horizontal_centered(|ui| {
                                                    let (s, _, _) = tab_strip(
                                                        ui, &names, active_rt, false, Some(&marks), CHROME_GUTTER, false, false,
                                                    );
                                                    sel = s;
                                                });
                                            })
                                    })
                                    .inner;
                                let overflow =
                                    out.content_size.x > out.inner_rect.width() + 1.0;
                                ui.ctx().data_mut(|d| d.insert_temp(overflow_id, overflow));
                                // overflow is detected with a one-frame lag; on a state CHANGE we
                                // force the next frame, otherwise after a background query the arrows
                                // would only appear after the mouse moves (no input → no repaint)
                                if overflow != was_overflow {
                                    ui.ctx().request_repaint();
                                }
                                if was_overflow {
                                    // gap=0: the arrows are flush; the group = 2 * row_h, butts up
                                    // against the tab lane's right edge and no longer overlaps maximize/close
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    if qchevron(ui, true, "Scroll result tabs left").clicked() {
                                        ui.ctx()
                                            .data_mut(|d| d.insert_temp(scroll_id, 90.0f32));
                                    }
                                    if qchevron(ui, false, "Scroll result tabs right").clicked() {
                                        ui.ctx()
                                            .data_mut(|d| d.insert_temp(scroll_id, -90.0f32));
                                    }
                                }
                                if let Some(i) = sel {
                                    self.clear_grid_selection(); // selection belongs to the old sheet
                                    if let Some(t) = self.cur_mut() {
                                        // just switch — each sheet keeps its own revealed-row
                                        // count / scroll, so coming back shows where you left off
                                        t.panel_active = i;
                                    }
                                }
                                // remaining width left for the tab lane; resize lives on the
                                // full-width grab strip above the panel (see below)
                            });
                        });
                        if do_close {
                            // closing the panel abandons any parked lazy stream with it — the worker
                            // ends it via the cancel ladder and hands the connection back
                            self.close_lazy_stream(self.active_tab);
                            if let Some(t) = self.cur_mut() {
                                t.clear_panel();
                                t.search_hl.clear();
                            }
                            full = false;
                        }
                    });

                // result work-area toolbar — a chrome strip under the result tabs
                subbar(ui, "result_toolbar_bar", self.dock_left(), |ui| {
                    self.result_toolbar(ui)
                });

                // 4px sub-toolbar → grid spacer (island_margin top is now 0; the gap comes from a
                // spacer, as with the data islands in the managers)
                crate::widgets::vgap(ui, "gap_result_grid");
                ui.spacing_mut().item_spacing.y = 0.0;
                // body — the active sheet within the side gutters
                egui::Frame::new()
                    .inner_margin(self.island_margin())
                    .show(ui, |ui| {
                        island(ui, |ui| self.result_body(ui));
                    });
            });
        // resize grab + visible gap between the editor and the result panel: a thin full-width
        // chrome strip; drag it anywhere to resize (no resize while maximized)
        if !full {
            // the grab strip = the single gutter (4px), like every strip; it is the ONLY gap between
            // the editor and the result header (editor island bottom:0 → grab → result_bar top:0)
            const RESULT_GAP: f32 = CHROME_GUTTER;
            let inner = egui::Panel::bottom("result_grab")
                .resizable(false)
                .exact_size(RESULT_GAP)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(p().panel))
                .show(ui, |ui| {
                    ui.allocate_exact_size(ui.available_size(), egui::Sense::drag())
                })
                .inner
                .1;
            if inner.hovered() || inner.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if inner.dragged() {
                rh = (rh - inner.drag_delta().y).clamp(120.0, max_h);
                // the user chose a size → stop auto-sizing the panel to fit the default row count
                if let Some(t) = self.cur_mut() {
                    t.result_height_user_set = true;
                }
            }
        }
        // auto-size a fresh (never user-resized) panel to the EXACT height that fits `settings.results.default_rows`
        // whole data rows — snap straight to the target pixel height instead of nudging by whole rows
        // (a floor row-count settles anywhere within a 22px band, leaving a partial row peeking ≈10.5).
        // target = fixed chrome above the grid (tabs + sub-toolbar + spacer) + grid::panel_height_for
        // (the grid's header band + N data rows + the horizontal bar's groove below the last row —
        // the exact inverse of grid::rows_fit). Once the user drags, this stops.
        let user_set = self.cur().is_some_and(|t| t.result_height_user_set);
        if !user_set {
            let target = (TABBAR_H
                + SUBBAR_H
                + CHROME_GUTTER
                + grid::panel_height_for(self.settings.results.default_rows as usize))
            .clamp(120.0, max_h);
            if (rh - target).abs() > 0.5 {
                rh = target;
                ctx.request_repaint(); // settle on the next frame
            }
        }
        // persist the (possibly dragged / auto-sized) height + maximize state back onto the active tab
        if let Some(t) = self.cur_mut() {
            t.result_height = rh;
            t.result_full = full;
        }
    }

    /// Result work-area toolbar icons (Refresh / Fetch next / Fetch all). Sits in a chrome strip
    /// under the result tabs; enabled per the active sheet's state (only refresh-able data grids).
    pub(crate) fn result_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = ICON_GAP;
        let busy = self.tab_busy();
        let has_sheet = self.cur().is_some_and(|t| !t.panel.is_empty());
        // Refresh — re-run the action that produced the active sheet (data / Find)
        if has_sheet && !busy {
            if qbtn_sm(ui, ic::REFRESH, p().text, "Refresh").clicked() {
                self.refresh_active_output();
            }
        } else {
            qbtn_off_sm(ui, ic::REFRESH, "Refresh");
        }
        // Fetch (lazy load) — drawn ALWAYS so the toolbar is complete (dimmed by default); only a LIVE
        // lazy grid (the COPY-streamed last SELECT with rows still on the server) arms them. A fully
        // buffered grid already shows everything, so its fetch buttons stay inert.
        let armed = self.cur_data().is_some_and(|r| r.lazy && !r.fetching);
        // a stale result (an idle-dropped stream, or a non-last statement's capped initial buffer):
        // the buttons stay live PERMANENTLY as the partial-grid indicator (with the tab's `…`) — every
        // click explains there's nothing more to fetch here. Mutually exclusive with `armed` (stale
        // grids are never lazy+more), and the `else if` only reaches it when !armed. A fully-fetched
        // grid (lazy=false, more=false, !stale) falls through to the inert branch.
        let stale = self.cur_data().is_some_and(|r| r.stale);
        if armed {
            if qbtn_sm(ui, ic::FETCH_NEXT, p().text, "Fetch next page").clicked() {
                self.fetch_more();
            }
            if qbtn_sm(
                ui,
                ic::FETCH_ALL,
                p().text,
                &format!("Fetch to end (+{} MB)", self.settings.results.fetch_warn_mb),
            )
            .clicked()
            {
                self.fetch_all();
            }
        } else if stale {
            if qbtn_sm(ui, ic::FETCH_NEXT, p().text, "Fetch next page").clicked() {
                self.fetch_closed_notice();
            }
            if qbtn_sm(
                ui,
                ic::FETCH_ALL,
                p().text,
                &format!("Fetch to end (+{} MB)", self.settings.results.fetch_warn_mb),
            )
            .clicked()
            {
                self.fetch_closed_notice();
            }
        } else {
            qbtn_off_sm(ui, ic::FETCH_NEXT, "Fetch next page");
            qbtn_off_sm(ui, ic::FETCH_ALL, "Fetch to end");
        }
    }

    /// Drop both cell and whole-row selection in the result grid (the active sheet changed, or a
    /// re-sort/re-run made the old indices meaningless).
    pub(crate) fn clear_grid_selection(&mut self) {
        self.grid_sel = None;
        self.grid_rows.clear();
        self.grid_row_anchor = None;
    }

    /// Update the whole-row selection after a click on the "#" gutter (visible row index). Plain
    /// click: just this row. Ctrl: toggle this row in/out, keeping the rest. Alt: extend a range from
    /// the anchor to this row (additive when Ctrl is also held).
    pub(crate) fn update_row_sel(&mut self, r: usize, ctrl: bool, alt: bool) {
        if alt {
            let a = self.grid_row_anchor.unwrap_or(r);
            if !ctrl {
                self.grid_rows.clear();
            }
            for x in a.min(r)..=a.max(r) {
                self.grid_rows.insert(x);
            }
            // keep the anchor so the range can be re-dragged from the same origin
        } else if ctrl {
            if !self.grid_rows.remove(&r) {
                self.grid_rows.insert(r);
            }
            self.grid_row_anchor = Some(r);
        } else {
            self.grid_rows.clear();
            self.grid_rows.insert(r);
            self.grid_row_anchor = Some(r);
        }
    }

    /// Fold a grid frame's selection output into the app state — one rule shared by the data and
    /// probe sheets: a "#"-gutter click drives the whole-row selection, a column reorder just drops
    /// the cell selection, anything else adopts the grid's cell selection (clearing the row
    /// selection when a fresh cell interaction superseded it).
    pub(crate) fn apply_grid_selection(&mut self, out: &grid::GridOutput) {
        if let Some((r, ctrl, alt)) = out.row_click {
            self.update_row_sel(r, ctrl, alt);
            self.grid_sel = None; // row selection supersedes cell selection
        } else if out.reorder.is_some() {
            self.grid_sel = None;
        } else {
            if out.clear_rows {
                self.grid_rows.clear();
                self.grid_row_anchor = None;
            }
            self.grid_sel = out.sel;
        }
    }

    /// Render the active result sheet: a data grid (SQL result / status) or a probe
    /// (search matches). A click links back to the editor (status error line, search match
    /// position). During a still-empty run it shows a soft placeholder.
    pub(crate) fn result_body(&mut self, ui: &mut egui::Ui) {
        ui.set_min_size(ui.available_size());
        // rows the body can show, from the shared grid::rows_fit — so the panel can pre-size the
        // first page even before the first rows arrive (no flash)
        let cap = grid::rows_fit(ui.max_rect().height());
        let i = self.active_tab;
        let (n_sheets, active, busy) = match self.tabs.get(i) {
            Some(t) => (t.panel.len(), t.panel_active, t.running || t.proc.is_some()),
            None => return,
        };
        // "Running" flips to "Cancelling" the moment a Stop is pending — visible feedback that the
        // click registered while the cancel makes its way to the server
        let pill = if self.tabs[i].stop_requested {
            "Cancelling"
        } else {
            "Running"
        };
        // the active result tab has no backing sheet — the panel is empty, OR the user switched to a
        // pending statement's placeholder tab (its sheet isn't produced yet). While a run is in flight
        // show the centered Running pill, NOT a stale earlier sheet (the old `.min(len-1)` clamp showed
        // the previous statement's grid here).
        if active >= n_sheets {
            if busy {
                if cap > 0 {
                    self.tabs[i].last_visible_rows = cap; // pre-size during loading
                }
                let area = ui.max_rect();
                let tsec = ui.input(|inp| inp.time) as f32;
                widgets::running_overlay(ui, area, tsec, pill); // accent pill, centred, animated dots
                return;
            }
            if n_sheets == 0 {
                return; // empty + idle → nothing
            }
            // idle but the active index is stale (a pending tab that never materialized, e.g. an
            // aborted batch) → fall through and clamp to the last real sheet
        }
        let idx = active.min(n_sheets - 1);
        // take the sheet out for the duration of drawing, put it back at the end
        let mut sheet = std::mem::replace(
            &mut self.tabs[i].panel[idx],
            ResultTab::Data(ResultSet::new(Vec::new(), Vec::new())),
        );
        let sel = self.grid_sel;
        let mut goto: Option<(usize, usize)> = None;
        let mut reset_idle = false; // a lazy grid interacted with → reset its idle timeout
        let grid_rows_fit: usize; // whole rows the data area can show (for the next first page)
        match &mut sheet {
            ResultTab::Data(rs) => {
                let rows = rs.rows.len(); // show every row fetched so far (the grid is virtualized)
                let err_flag = rs.err;
                let err_col = if rs.err { Some(0usize) } else { None };
                let row = |r: usize| std::borrow::Cow::Borrowed(&rs.rows[rs.data_row(r)]);
                let err = |_r: usize| err_flag;
                let mut scroll = rs.scroll;
                let mut fade = rs.fade;
                let out = grid::result_grid(
                    ui,
                    &rs.gm,
                    rows,
                    sel,
                    &row,
                    &err,
                    err_col,
                    &rs.sort,
                    &self.grid_rows,
                    &mut scroll,
                    &mut fade,
                );
                grid_rows_fit = out.rows_fit;
                if let Some(c) = out.copy.clone() {
                    ui.ctx().copy_text(c);
                }
                // any interaction with a live lazy grid keeps its stream alive (resets idle timeout)
                reset_idle = rs.lazy
                    && (scroll != rs.scroll
                        || out.copy.is_some()
                        || out.clicked_row.is_some()
                        || out.sel.is_some()
                        || out.sort_click.is_some()
                        || out.row_click.is_some());
                rs.scroll = scroll;
                rs.fade = fade;
                rs.gm.apply(&out);
                if let Some((col, additive)) = out.sort_click {
                    rs.toggle_sort(col, additive);
                    rs.scroll.0 = 0.0; // jump to the top so the new order is visible
                    self.clear_grid_selection(); // row order changed → both selections invalid
                } else {
                    self.apply_grid_selection(&out);
                }
                if out.clicked_row.is_some()
                    && let Some(line) = rs.goto_line
                {
                    goto = Some((line.saturating_sub(1), 0));
                }
            }
            ResultTab::Probe(res) => {
                let count = res.len();
                let row = |r: usize| std::borrow::Cow::Owned(res.row_values(r));
                let err = |_r: usize| false;
                let mut scroll = res.scroll;
                let mut fade = res.fade;
                let out = grid::result_grid(
                    ui,
                    &res.grid,
                    count,
                    sel,
                    &row,
                    &err,
                    None,
                    &[],
                    &self.grid_rows,
                    &mut scroll,
                    &mut fade,
                );
                grid_rows_fit = out.rows_fit;
                if let Some(c) = out.copy.clone() {
                    ui.ctx().copy_text(c);
                }
                res.scroll = scroll;
                res.fade = fade;
                res.grid.apply(&out);
                self.apply_grid_selection(&out);
                if let Some(r) = out.clicked_row {
                    goto = res.matches.get(r).map(|m| (m.line, m.col));
                }
            }
        }
        self.tabs[i].panel[idx] = sheet; // put the sheet back
                                         // a still-loading grid (a first page / a Refresh with no rows yet) → the activity pill
        let loading =
            self.tabs[i].running && self.tabs[i].cur_data().is_some_and(|rs| rs.rows.is_empty());
        if loading {
            let area = ui.max_rect();
            let tsec = ui.input(|inp| inp.time) as f32;
            widgets::running_overlay(ui, area, tsec, pill);
        }
        if grid_rows_fit > 0 {
            // remember THIS tab's on-screen row capacity (persists while the panel is closed) so
            // the next run's first page fills the visible area exactly. We deliberately do NOT
            // auto-fetch when the panel is enlarged — the user drives incremental fetch with buttons.
            self.tabs[i].last_visible_rows = grid_rows_fit;
        }
        if reset_idle {
            self.tabs[i].last_fetch = Some(std::time::Instant::now());
        }
        if let Some(g) = goto {
            self.tabs[i].pending_goto = Some((g, g));
            self.focus_editor = true;
        }
    }
}
