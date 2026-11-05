//! Window chrome around the work area: the editor tab bar, the status bar with its connection
//! and scan chips, and the dock / island margins the content islands are laid out with.

use crate::*;

impl JustQueryApp {
    pub(crate) fn tabbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("tabs")
            // bottom margin 0: the active-tab underline sits flush against the editor sheet
            .frame(
                egui::Frame::new()
                    .fill(p().panel2)
                    .inner_margin(egui::Margin {
                        // under the dock the left edge = 0 (its right gutter is the seam); with no dock — the full gutter
                        left: self.dock_left(),
                        right: CHROME_GUTTER as i8,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .exact_size(TABBAR_H)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.style_mut().visuals.override_text_color = None;
                let marks: Vec<widgets::TabMark> =
                    self.tabs.iter().map(|t| t.editor_mark()).collect();
                let labels: Vec<String> = (0..self.tabs.len())
                    .map(|i| self.tabs[i].editor_tab_label(self.tab_unsaved(i)))
                    .collect();
                ui.horizontal_centered(|ui| {
                    // reserve room for the ‹ › buttons on the right only when tabs overflow.
                    // Reserve = the two arrows flush + the editor scrollbar gutter (`vscroll::BAR`):
                    // this way the right arrow lands on the editor's TEXT boundary (the scrollbar takes
                    // the outermost BAR px of the sheet) instead of the sheet's outer edge — otherwise
                    // it "drifts" toward the window edge, BAR px to the right of the visible editor border.
                    let row_h = ui.max_rect().height();
                    // a pair of square arrows flush = 2 * row_h; + `vscroll::BAR` so the right arrow
                    // lands exactly on the editor's TEXT boundary, not the sheet's outer edge
                    let arrows_w = if self.tab_overflow {
                        2.0 * row_h + crate::vscroll::BAR
                    } else {
                        0.0
                    };
                    // FULL strip width, before reserving the arrow slot — overflow is judged against
                    // this (see below), not the narrowed viewport.
                    let full_avail = ui.available_width();
                    let scroll_w = (full_avail - arrows_w).max(0.0);
                    // the strip viewport width changed (dock opened / closed / resized, or the window
                    // resized): the active pill may have been pushed off the right edge, so re-assert
                    // its visibility this frame (the dock "pushes" the tabs only until the active one
                    // no longer fits, then the leading tabs scroll out of view under the dock).
                    let view_changed = (scroll_w - self.tab_last_view_w).abs() > 0.5;
                    let out = ui
                        .allocate_ui(Vec2::new(scroll_w, row_h), |ui| {
                            egui::ScrollArea::horizontal()
                                .auto_shrink([false, false])
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    if self.tab_scroll != 0.0 {
                                        ui.scroll_with_delta(Vec2::new(self.tab_scroll, 0.0));
                                        self.tab_scroll = 0.0;
                                    }
                                    ui.horizontal_centered(|ui| {
                                        // scroll the active pill into view when it changed for a
                                        // non-click reason (open / new / from a manager / Ctrl-Tab) OR
                                        // when the strip narrowed (dock opened/resized) and pushed it
                                        // off-screen. A click is handled below and keeps `tab_last_active`
                                        // in sync, so it never counts as a change here.
                                        let scroll_active =
                                            self.active_tab != self.tab_last_active || view_changed;
                                        // spacing between tabs + drag-to-reorder
                                        let (select, close, reorder) = tab_strip(
                                            ui,
                                            &labels,
                                            self.active_tab,
                                            true,
                                            Some(&marks),
                                            CHROME_GUTTER,
                                            true,
                                            scroll_active,
                                        );
                                        if let Some(i) = select
                                            && i != self.active_tab
                                        {
                                            self.active_tab = i;
                                            self.focus_editor = true;
                                        }
                                        if let Some((from, to)) = reorder
                                            && from < self.tabs.len()
                                        {
                                            let active_id = self.cur().map(|t| t.id);
                                            let tab = self.tabs.remove(from);
                                            let ins = (if to > from { to - 1 } else { to })
                                                .min(self.tabs.len());
                                            self.tabs.insert(ins, tab);
                                            // the active tab follows its id
                                            if let Some(aid) = active_id
                                                && let Some(pos) =
                                                    self.tabs.iter().position(|t| t.id == aid)
                                            {
                                                self.active_tab = pos;
                                            }
                                            self.focus_editor = true;
                                        }
                                        if let Some(i) = close {
                                            self.request_close_tab(i);
                                        }
                                        // empty space: double-click to open a new tab
                                        let empty = ui.allocate_response(
                                            ui.available_size(),
                                            egui::Sense::click(),
                                        );
                                        if empty.double_clicked() {
                                            self.new_tab();
                                        }
                                        empty.on_hover_text("Double-click to add a tab");
                                    });
                                })
                        })
                        .inner;
                    // Overflow = the tabs don't fit the FULL strip width. Judging against the
                    // arrow-reserved (narrower) viewport would be self-sustaining: the arrows reserve
                    // width → content "overflows" → arrows stay. So after a dock closes (full width
                    // restored) the arrows would never disappear even when the tabs now fit. Measuring
                    // against `full_avail` breaks that loop.
                    self.tab_overflow = out.content_size.x > full_avail + 1.0;
                    // ‹ › scroll buttons on the right (only shown while overflowing). Gap = 0:
                    // the arrows are flush, and the right one lands exactly on the editor's right
                    // border (reserve arrows_w = 2 * row_h = exactly two square arrows, no overhang).
                    if self.tab_overflow {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        if qchevron(ui, true, "Scroll tabs left").clicked() {
                            self.tab_scroll = 90.0;
                        }
                        if qchevron(ui, false, "Scroll tabs right").clicked() {
                            self.tab_scroll = -90.0;
                        }
                    }
                    // remember where the strip is now pointed: next frame, any active-tab change that
                    // ISN'T a click on a visible pill (the click above already moved us here) — or a
                    // viewport-width change — will differ from this and trigger the scroll-into-view.
                    self.tab_last_active = self.active_tab;
                    self.tab_last_view_w = scroll_w;
                });
            });
    }

    /// The chrome left inset IN THE WORK AREA (the split zone right of the dock): under an open dock
    /// = 0 — the 4px seam comes from the dock's own right gutter (otherwise two would stack = 8px);
    /// with no dock — the full gutter. One source for the invariant shared by the tabs, the result
    /// header / sub-toolbar and the islands. Full-width title/toolbar/status bar are NOT covered here
    /// — they always use the full gutter.
    pub(crate) fn dock_left(&self) -> i8 {
        if self.left_panel.is_some() {
            0
        } else {
            CHROME_GUTTER as i8
        }
    }

    /// The inner inset of the content islands (editor / result panel / tab pages). Horizontal: left
    /// edge = `dock_left()` (0 under the dock — its right gutter is the seam), right = gutter. Top =
    /// 0: the gap below the tabs/header comes from a spacer row (vgap / subbar top); without it the
    /// island would sit 1px below the schema combo in the dock (a misalignment).
    pub(crate) fn island_margin(&self) -> Margin {
        Margin {
            left: self.dock_left(),
            right: CHROME_GUTTER as i8,
            top: 0,
            bottom: 0,
        }
    }

    pub(crate) fn statusbar(&mut self, ui: &mut egui::Ui) {
        // Plain bottom strip — no frame, no island, no top divider line: just the status texts on
        // the chrome fill, vertically centred. scan / version carry no chip background.
        // Right margin = the editor island's right margin (8) so the chips line up exactly with
        // the editor's right border; in a restored window the corner resize grip (~14px of
        // diagonals) lives there too, so pad past it instead of drawing the version under it.
        let maximized = ui.input(|i| i.viewport().maximized).unwrap_or(false);
        egui::Panel::bottom("status")
            // The one chrome row deliberately off the 22px control grid: STATUSBAR_H (20) packs the
            // bottom info line down to the minimum air around an 11px mono caps line.
            .exact_size(STATUSBAR_H)
            .frame(egui::Frame::new().fill(p().panel2).inner_margin(Margin {
                left: CHROME_GUTTER as i8,
                right: if maximized {
                    CHROME_GUTTER as i8
                } else {
                    RESIZE_GRIP_W as i8
                },
                top: 0,
                bottom: 0,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                let sz = STATUSBAR_SIZE;
                // One font override for the whole bar (swap Proportional↔Monospace to toggle the look:
                // Monospace matches the editor and holds a fixed digit width; Proportional reads softer).
                // Chips set their own family to match — keep the two in sync.
                ui.style_mut().override_font_id =
                    Some(egui::FontId::new(sz, egui::FontFamily::Proportional));
                // A bare status reading: a 4px side inset so it clears a divider by the same 5px
                // as a chip (1px item-spacing + the chip's own 4px accent padding).
                let reading = |ui: &mut egui::Ui, text: String, color: egui::Color32| {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(4, 0))
                        .show(ui, |ui| {
                            ui.label(RichText::new(text).size(sz).color(color));
                        });
                };
                ui.horizontal_centered(|ui| {
                    // The right group is the OUTER, full-width right_to_left so it hugs the far-right
                    // edge; the left status fills the remaining space in a nested left_to_right.
                    // version · Encoding · EOL · Ln Col — reading right to left: the active SQL
                    // tab's document state sits left of the version chip. In right_to_left, code
                    // order is right-to-left.
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Everything in this 1px-spacing zone clears a divider by the same 5px:
                        // chips bring their own 4px accent padding, bare readings a 4px inset.
                        ui.spacing_mut().item_spacing.x = 1.0;
                        self.version_chip(ui, sz); // rightmost — links to the About/version page
                                                   // editor status (SQL tabs) — right-to-left order: Encoding, EOL, Ln Col;
                                                   // guarded by the editor check so a non-editor tab paints no orphan dividers
                        if let Some(t) = self.cur().filter(|t| t.is_editor()) {
                            let (enc, eol) = match &t.doc {
                                TabDoc::Ready(d) => (d.encoding_label.clone(), d.eol.label()),
                                _ => ("UTF-8".to_owned(), "—"),
                            };
                            toolbar_divider(ui);
                            reading(ui, enc, p().text);
                            toolbar_divider(ui);
                            reading(ui, eol.to_owned(), p().text);
                            toolbar_divider(ui);
                            reading(
                                ui,
                                format!("Ln {} Col {}", self.cursor_ln, self.cursor_col),
                                p().text,
                            );
                        }
                        // LEFT — connection · scan in the corner, then the active tab's process
                        // status (SQL run / Find). Crash text goes to a modal, not here.
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            // hard-clip the left block to the space the right group left over, so
                            // a long message never overdraws the editor/version texts when narrow
                            ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                            // connection → scan, reading left to right. The connection chip
                            // (→ active connection tab) shows while connected / broken; the scan
                            // chip (→ Scan tab) only while connected (a live collector to report).
                            // Dividers sit only BETWEEN painted items (`painted`) — one at the
                            // row's left edge would dangle.
                            let mut painted = false;
                            if (self.connected || self.conn_lost.is_some())
                                && !self.active_label.is_empty()
                            {
                                self.conn_chip(ui, sz);
                                painted = true;
                            }
                            if self.connected {
                                if painted {
                                    toolbar_divider(ui);
                                }
                                self.scan_chip(ui, sz);
                                painted = true;
                            }
                            // the active SQL tab's run timer (total, seconds)
                            if let Some(timer) = self.run_timer_text() {
                                if painted {
                                    toolbar_divider(ui);
                                }
                                reading(ui, timer, p().text);
                                if self.cur().is_some_and(|t| t.running) {
                                    ui.ctx().request_repaint_after(
                                        std::time::Duration::from_millis(33),
                                    );
                                }
                            }
                            // the active tab's process execution status (SQL run / Find):
                            // success/error/progress — bound to the editor tab
                            if let Some((msg, is_err)) =
                                self.cur().and_then(|t| t.proc_status.clone())
                            {
                                if painted {
                                    toolbar_divider(ui);
                                }
                                reading(ui, msg, if is_err { p().danger } else { p().text });
                            }
                            // (the panic-recovery message no longer lives here — it goes to the error
                            // modal now, see `ui()`. The status bar carries no crash text.)
                        });
                    });
                });
            });
    }

    /// Status-bar connection chip: "login@connection" as a clickable pill. `ok` while connected,
    /// `danger` if the connection dropped. Click → open the active connection's settings tab (which
    /// carries the live Session block). Renders nothing when never connected or deliberately
    /// disconnected (the caller owns the separator and decides whether to call this at all).
    pub(crate) fn conn_chip(&mut self, ui: &mut egui::Ui, sz: f32) {
        let color = if self.connected {
            p().ok // identity reads green while the session is live (Design Delta v2.1 §5)
        } else if self.conn_lost.is_some() {
            p().danger
        } else {
            return;
        };
        if self.active_label.is_empty() {
            return;
        }
        let tip = format!("{} — open connection", self.active_label);
        let resp = crate::widgets::chip_button(ui, &self.active_label, color, sz);
        if resp.on_hover_text(&tip).clicked() {
            self.open_active_conn_tab();
        }
    }

    /// Status-bar `scan` chip: a clickable "scan" label coloured by the collector's lifecycle
    /// (green active/asleep, red stopped). Click → open the Scan tab. Shown only while
    /// connected (no live collector to report otherwise); the caller owns the leading separator.
    pub(crate) fn scan_chip(&mut self, ui: &mut egui::Ui, sz: f32) {
        if !self.connected {
            return;
        }
        let (_, _, color, tip) = crate::meta_manager_modal::scan_state(&self.collector_status);
        let resp = crate::widgets::chip_button(ui, "scan", color, sz);
        if resp.on_hover_text(tip).clicked() {
            self.open_scan();
        }
    }
}
