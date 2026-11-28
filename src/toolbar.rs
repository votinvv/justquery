//! The main icon toolbar in the caption row: file actions, the three manager toggles and the
//! per-tab verb group (Execute with its run menu, Stop, Refact, Inspect) — one static strip
//! whose icons only switch between live and dimmed.

use crate::*;

impl JustQueryApp {
    /// Icon toolbar (in the caption row): a STATIC strip — global quick actions (file ops, the
    /// manager toggles) PLUS the per-tab verb group, all in one band. The layout never changes
    /// from tab to tab: every icon keeps its slot, and what changes is only whether each is live
    /// or dimmed (by the active tab's kind and state). See [`Self::editor_action_group`].
    pub(crate) fn icon_toolbar(&mut self, ui: &mut egui::Ui) {
        // renders INTO the caption row's clipped strip (see `titlebar`) — no panel of its own
        ui.horizontal_centered(|ui| {
            // one uniform gap between icons (and the air around the `|` divider) — as in the sub-toolbars
            ui.spacing_mut().item_spacing.x = ICON_GAP;
            // ── 1. File actions ────────────────────────────────────────────────
            if qbtn(ui, ic::NEW, "New tab").clicked() {
                self.new_tab();
            }
            if qbtn(ui, ic::OPEN, "Open").clicked() {
                self.open_file();
            }
            // Save — file (SQL), the connection store, or the staged scan settings (Apply),
            // by tab kind. Dimmed when there's nothing pending.
            if self.can_save() {
                let tip = if self.is_connection_tab() {
                    "Save connection (Ctrl+S)"
                } else if self.is_scan_tab() {
                    "Apply scan settings (Ctrl+S)"
                } else {
                    "Save (Ctrl+S)"
                };
                if qbtn(ui, ic::SAVE, tip).clicked() {
                    self.save_active();
                }
            } else {
                qbtn_off(ui, ic::SAVE, "Nothing to save");
            }
            // Save As — the SQL document to a new file.
            if self.can_save_as() {
                if qbtn(ui, icons::SAVE_AS, "Save As… (Ctrl+Shift+S)").clicked() {
                    self.save_active_as();
                }
            } else {
                qbtn_off(ui, icons::SAVE_AS, "Save As (SQL tab)");
            }
            // ── 2. Manager toggles ─────────────────────────────────────────────
            // Left-dock toggles. Only one manager shows at a time; clicking the active one
            // closes the dock.
            toolbar_divider(ui);
            let db_on = self.left_panel == Some(LeftPanel::Connections);
            if qbtn_toggle(ui, ic::MANAGER, db_on, "Connection Manager").clicked() {
                self.left_panel = if db_on {
                    None
                } else {
                    Some(LeftPanel::Connections)
                };
            }
            let meta_on = self.left_panel == Some(LeftPanel::Metadata);
            if qbtn_toggle(ui, ic::META, meta_on, "Metadata Manager").clicked() {
                self.left_panel = if meta_on {
                    None
                } else {
                    Some(LeftPanel::Metadata)
                };
            }
            let settings_on = self.left_panel == Some(LeftPanel::Settings);
            if qbtn_toggle(ui, ic::SETTINGS, settings_on, "Settings Manager").clicked() {
                self.left_panel = if settings_on {
                    None
                } else {
                    Some(LeftPanel::Settings)
                };
            }
            // ── 3. Editor / process actions ────────────────────────────────────
            // The editor/process action group. The toolbar is STATIC: every icon keeps its
            // place in every tab — what changes from tab to tab is only whether it is live
            // or dimmed, never whether it is drawn. So the layout never jumps as you switch
            // tabs. See `editor_action_group` for the per-button logic.
            toolbar_divider(ui);
            self.editor_action_group(ui);
        });
    }

    /// The static per-tab verb group, drawn inline in the main icon toolbar (see
    /// [`Self::icon_toolbar`]). **The set never changes from tab to tab** — every icon keeps its
    /// slot; only whether it is live or dimmed changes. So the toolbar never jumps as you switch
    /// tabs.
    ///
    /// Layout: `Execute ▾ · Stop · Refact · Inspect` (one function key each: F8 / F7 / F9 / F10).
    /// - Execute (F8) — SQL: run the selection / the tab (live with text, connected and idle);
    ///   Scan: enable the stopped scanner; a connection page: connect. See [`Self::run_verb`].
    ///   The split arrow glued to it opens the run menu (the two run actions).
    /// - Stop (F7) — red while anything runs on the active tab (a SQL query, a fetch, a
    ///   background search); Scan: disable the scanner; the active connection's page:
    ///   disconnect. Dispatches via [`Self::stop_verb`]; dimmed otherwise.
    /// - Refact (F9) — a parked placeholder (future automatic SQL refactor) → dimmed.
    /// - Inspect (F10) — Connection = Test connection. Dimmed on SQL (placeholder). Tooltips stay
    ///   tab-neutral so they don't mislead when SQL Inspect is wired up later.
    pub(crate) fn editor_action_group(&mut self, ui: &mut egui::Ui) {
        // One uniform spacing step between neighbouring icons (SPACE_1 = 4px) — Stop sits on the same
        // rhythm as the rest (the earlier extra SPACE_2 gap before it read as stray empty space).
        ui.spacing_mut().item_spacing.x = SPACE_1;
        let is_sql = self.is_sql_tab();
        let is_conn = self.is_connection_tab();
        // Scan tab maps the metadata-collector controls onto the existing slots: Execute (play) =
        // Enable the scanner, Stop = Disable it (both live only while connected, so there's a live
        // collector to drive); Apply is the toolbar Save. `scan_stopped` = currently parked
        // (user-disabled or over budget).
        let is_scan = self.is_scan_tab();
        let scan_live = is_scan && self.connected;
        let scan_stopped = self.collector_status.stopped;
        let active_running = self.cur().is_some_and(|t| t.running); // a query/fetch actively churning
        let bg_proc = self.cur().is_some_and(|t| t.proc.is_some());
        // a live lazy fetch on THIS TAB (any of its grids) — not the active sub-tab only, so switching
        // result sub-tabs during "fetch to end" doesn't flip Stop from pause to a hard cancel
        let lazy_fetching = self.cur().is_some_and(|t| panel_lazy_fetching(&t.panel));
        let executing = self.cur().is_some_and(|t| t.executing); // the INITIAL query is still executing
        let has_sql = self
            .cur()
            .is_some_and(|t| matches!(&t.doc, TabDoc::Ready(d) if d.char_count() > 0));

        // Why a SQL run can't start right now (`None` = it can): the ONE guard behind both the
        // Execute button and the run menu's arrow, phrased as the tooltip's reason.
        let run_blocked: Option<&str> = if !is_sql {
            Some("SQL tab")
        } else if !self.connected {
            Some("connect first")
        } else if active_running {
            Some("a query is already running on this tab")
        } else if bg_proc {
            Some("a search is running on this tab")
        } else if !has_sql {
            Some("the editor is empty")
        } else {
            None
        };

        let exec_x = ui.cursor().min.x; // the split button (Execute + its arrow) starts here

        // Execute — THE action of the loop, the strip's leading verb (green when armed). Live for
        // SQL; on the Scan tab it Enables the (stopped) metadata collector instead; on a
        // connection page it Connects with the form's current values (the connect entry point).
        if run_blocked.is_none() {
            if qbtn_col(ui, ic::PLAY, p().ok, "Execute selection / all (F8)").clicked() {
                self.run_verb();
            }
        } else if scan_live && scan_stopped {
            if qbtn_col(ui, ic::PLAY, p().ok, "Enable scan (F8)").clicked() {
                self.run_verb();
            }
        } else if is_conn {
            // connecting to a connection page: live unless one is already in flight or this very
            // connection is the active one (switching to a DIFFERENT connection stays live — the
            // busy guard prompts about running work first)
            let connecting = self.connect_rx.is_some();
            if connecting {
                qbtn_off(ui, ic::PLAY, "Connect (already connecting)");
            } else if self.conn_page_is_active() {
                qbtn_off(ui, ic::PLAY, "Connect (this connection is already active)");
            } else if qbtn_col(ui, ic::PLAY, p().ok, "Connect (F8)").clicked() {
                self.run_verb();
            }
        } else {
            let why = if is_scan && !self.connected {
                "Enable scan (connect first)".to_owned()
            } else if is_scan {
                "Enable scan (already running)".to_owned()
            } else {
                format!("Execute ({})", run_blocked.unwrap_or_default())
            };
            qbtn_off(ui, ic::PLAY, &why);
        }

        // The run menu — a split arrow glued to Execute, with the same launch guard. Its rows are
        // the two run ACTIONS (see [`RunMode`]): each a label over a one-line description, with
        // its key on the right; a click runs it right away (nothing is remembered — F8 stays the
        // session run). Drawn on every tab (the strip is static), dimmed off SQL.
        let tip = match run_blocked {
            None => "Run actions".to_owned(),
            Some(reason) => format!("Run actions ({reason})"),
        };
        ui.add_space(-ui.spacing().item_spacing.x); // glued to Execute: one split button
        let arrow = split_arrow(ui, run_blocked.is_none(), &tip);
        let button = egui::Rect::from_min_max(egui::pos2(exec_x, arrow.rect.top()), arrow.rect.max);
        let items = [
            MenuAction {
                glyph: ic::PLAY,
                label: "Execute",
                desc: "In the tab's session — temp tables and SET persist across runs",
                shortcut: "F8",
            },
            MenuAction {
                glyph: ic::PLAY_MULTI,
                label: "Execute in separate sessions",
                desc: "Each statement on its own session; every result stays fetchable",
                shortcut: "Ctrl+F8",
            },
        ];
        let picked = action_menu(
            ui,
            "run_menu",
            egui::pos2(exec_x, arrow.rect.bottom() + 2.0),
            button,
            arrow.clicked(),
            &items,
        );
        match picked {
            Some(0) => self.execute(RunMode::Session),
            Some(1) => self.execute(RunMode::Multi),
            _ => {}
        }

        // Stop — right after Execute (the loop's two verbs sit together). Red while anything runs.
        // For a LIVE lazy fetch it PAUSES the stream (lightning — stays open, a later fetch resumes
        // it); for a churning buffered run / initial load it sends a server CancelRequest; for a
        // background search it cancels it.
        if active_running || bg_proc {
            // during the INITIAL execution Stop ABORTS the query (→ a red "Query cancelled" error); a
            // incremental fetch (executing already cleared) PAUSES instead, keeping the partial result
            let pausing = active_running && !executing && lazy_fetching;
            let stop_requested = self.cur().is_some_and(|t| t.stop_requested);
            let tip = if pausing {
                "Pause fetch (F7)"
            } else if active_running && self.stop_stalled() {
                "Force stop — the query ignores cancellation (F7)"
            } else if active_running && stop_requested {
                "Cancelling… (F7)"
            } else if active_running {
                "Stop query (F7)"
            } else {
                "Stop process (F7)"
            };
            if qbtn_col(ui, icons::STOP, p().danger, tip).clicked() {
                self.stop_verb();
            }
        } else if scan_live && !scan_stopped {
            // Scan tab: the scanner is running → Stop = Disable it (pause the collector)
            if qbtn_col(ui, icons::STOP, p().danger, "Disable scan (F7)").clicked() {
                self.stop_verb();
            }
        } else if self.conn_page_is_active() {
            // the active connection's page: its Stop verb is Disconnect — the per-tab twin of
            // Execute = Connect above (never disconnects silently). On every other tab with
            // nothing running the lightning is dimmed, like any per-tab verb.
            if qbtn_col(ui, icons::STOP, p().danger, "Disconnect (F7)").clicked() {
                self.stop_verb();
            }
        } else {
            qbtn_off(ui, icons::STOP, "Nothing to stop");
        }

        // Refact — parked placeholder (future automatic SQL refactor, F9) → always dimmed.
        // The Format glyph stays: it's the natural visual for "reformat source", and the tooltip
        // clarifies the SQL meaning (Refact).
        let why = if is_sql {
            "Refact (F9) — coming soon"
        } else {
            "Refact (SQL tab)"
        };
        qbtn_off(ui, icons::FORMAT, why);

        // Inspect — "check that the current thing is correct / works". Connection = Test connection
        // (probe the server, result in the Test modal). SQL = parked. Dimmed when the action doesn't
        // apply. Tooltip stays tab-neutral so it ages well when SQL Inspect lands.
        let conn_testing = self.test_rx.is_some();
        if is_conn && !conn_testing {
            if qbtn(ui, icons::CHECK, "Test connection (F10)").clicked() {
                self.start_conn_test();
            }
        } else {
            let why = if is_sql {
                "Inspect (F10) — coming soon"
            } else if is_conn {
                "Test connection (a test is already running)"
            } else {
                "Inspect (Connection tab)"
            };
            qbtn_off(ui, icons::CHECK, why);
        }
    }
}
