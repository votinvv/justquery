//! The query run model, UI side: launching a run (and queuing one behind a closing stream),
//! the worker message loop (`poll_exec`), the fetch verbs of a parked lazy stream, the idle
//! timeout, Stop and its escalation, and the per-tab run status (`Tab` methods). The workers
//! themselves live in `connections.rs`.

use crate::*;

/// Multisession settle check: the start phase ended (`BatchDone` seen) and no parked stream
/// remains → the run is over for the tab. Clears the exec channel and run flags — unlike the
/// session run's `Done`, no client comes back (the tab's session was never used; servants of
/// closed streams may still be draining on their own threads, their sends just fail). Returns
/// whether it settled now.
fn multisession_settled(t: &mut Tab) -> bool {
    if t.exec_mode != RunMode::Multi || !t.batch_done || !t.streams.is_empty() {
        return false;
    }
    t.end_run();
    true
}

/// A run deferred until the tab's current lazy stream closes: the split statements (each with its
/// 1-based source line), the optional result-sheet index to refresh in place, and the mode to
/// launch in once the connection returns.
pub(crate) type PendingRun = (Vec<(String, usize)>, Option<usize>, RunMode);

/// How a run executes its statements. The main Run button (F8) always runs in [`RunMode::Session`];
/// the run menu under its split arrow lists both modes as ACTIONS (the second = Ctrl+F8). Each tab
/// remembers the mode its current/last run used (`Tab::exec_mode`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunMode {
    /// The main Run button (F8): statements run in sequence on the tab's ONE session connection
    /// (session state — temp tables, SET — persists). A SINGLE-statement run keeps the
    /// defetchable COPY stream; a multi-statement run caps every statement server-side (LIMIT)
    /// so the session comes back free.
    Session,
    /// The run menu's second action (Ctrl+F8): every statement gets its OWN fresh session, each
    /// grid stays defetchable (its stream parks on its session) at the cost of all session state.
    /// Statements still start one at a time, and DML finishes before the next statement begins.
    Multi,
}

/// One live lazy stream's UI-side handle: what `LazyBegin` registered — the worker's command
/// channel (More / All / Rest / Close / Abandon) and its lightning-pause flag — keyed by the
/// stream id.
pub(crate) struct StreamCtl {
    pub(crate) stream: u32,
    pub(crate) cmd: std::sync::mpsc::Sender<connections::FetchCmd>,
    pub(crate) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl StreamCtl {
    /// Trip the lightning flag (a fetch pumping right now pauses promptly instead of finishing a
    /// 100 MB pull) and tell the worker to close: it ends the stream through its cancel ladder
    /// (`end_copy_early` owns the CancelRequest, so no stray signal outlives the stream) and the
    /// session stays usable.
    pub(crate) fn close(&self) {
        self.pause();
        let _ = self.cmd.send(connections::FetchCmd::Close);
    }

    /// The tab is going away: pause, then tell the worker to drop the stream AND its session at
    /// once — no cancel, no drain (see `FetchCmd::Abandon`).
    pub(crate) fn abandon(&self) {
        self.pause();
        let _ = self.cmd.send(connections::FetchCmd::Abandon);
    }

    /// Trip the lightning flag only: an in-flight fetch pauses, the stream stays open.
    pub(crate) fn pause(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Tab {
    /// Cumulative-load rebase for a sheet landing at `refresh_idx`: a Refresh's run clock starts
    /// at its own single statement, while the timer display subtracts the PREVIOUS sheet's
    /// cumulative time (`run_timer_text`) — add that back in, so the shown duration is this run's
    /// real one. A no-op outside a Refresh.
    pub(crate) fn rebase_refresh_elapsed(
        &self,
        e: Option<std::time::Duration>,
    ) -> Option<std::time::Duration> {
        match (self.refresh_idx, e) {
            (Some(ri), Some(e)) => {
                let prev = self
                    .panel
                    .iter()
                    .take(ri)
                    .filter_map(|s| match s {
                        ResultTab::Data(rs) => rs.load_elapsed,
                        _ => None,
                    })
                    .next_back()
                    .unwrap_or_default();
                Some(prev + e)
            }
            (_, e) => e,
        }
    }

    /// The run's EXECUTION phase is over (a session run: its single stream's first page is in or
    /// the stream ended; a multisession run: `BatchDone`): the spinner/timer stop, and the Stop
    /// escalation (the refired cancels, a pending force-stop) has nothing left to act on — a Stop
    /// from here is a fetch pause. Leaves the per-statement placeholders and `batch_done` alone.
    pub(crate) fn end_execution_phase(&mut self) {
        self.run_timing = false;
        self.stop_requested = false;
        self.stop_since = None;
        self.last_cancel_shot = None;
        self.force_stop_at = None;
    }

    /// `running` — work in flight on this tab — derived from its parts after any of them changed:
    /// the initial run executing, a queued run waiting for the connection, or a grid fetching.
    /// (A multisession batch stays `run_timing` until `BatchDone`, so a parked grid landing early
    /// can't make the tab read idle while later statements still execute.)
    pub(crate) fn recompute_running(&mut self) {
        self.running =
            self.run_timing || self.pending_exec.is_some() || panel_fetching(&self.panel);
    }

    /// Reset the per-run status model: the run-timing flag, the Stop escalation, the per-statement
    /// placeholders and the multisession start-phase flag. A fresh run starts from here, and
    /// [`Self::end_run`] ends every run through it.
    pub(crate) fn reset_run_status(&mut self) {
        self.end_execution_phase();
        self.run_stmt_count = 0;
        self.run_labels.clear();
        self.batch_done = false;
    }

    /// Return the tab to idle after a run: the exec channel and its timers go, every stream handle
    /// is dropped, the status model resets, and a grid still flagged live is disarmed (`stale`).
    /// THE one place a run ends — the session run's `Done`, a settled multisession batch and an
    /// abandoned session all come through here, so no path can leave a spinner, a placeholder tab
    /// or a ticking timer behind.
    pub(crate) fn end_run(&mut self) {
        self.exec_rx = None;
        self.exec_cancel = None;
        self.exec_start = None;
        self.last_fetch = None;
        self.streams.clear();
        self.running = false;
        self.refresh_idx = None;
        self.reset_run_status();
        disarm_lazy_grids(&mut self.panel);
    }

    /// Drop this tab's session connection and abandon any in-flight query, returning the tab to
    /// the "no session" state. Shared by connect / disconnect / kill so a (re)connect starts clean
    /// (dropping `exec_rx` makes the worker's sends fail, so it drops its client when it finishes).
    pub(crate) fn reset_session(&mut self) {
        // abort an in-flight query / lazy COPY stream server-side (the worker may be blocked reading)
        if let Some(c) = self.exec_cancel.take() {
            connections::spawn_cancel(c);
        }
        // the session is being dropped anyway, so every live stream is ABANDONED with it: the worker
        // drops stream + client at once (the socket close ends the backend wherever it is parked)
        // instead of cancelling and draining a tail nobody will read
        for ctl in self.streams.drain(..) {
            ctl.abandon();
        }
        self.client = None;
        self.pending_exec = None; // a deferred run can't fire once the session is gone — drop it
                                  // the worker's `Done` (which ends a run) can't arrive once `exec_rx` is dropped — end it
                                  // here, or a tab killed mid-run keeps a spinner / a phantom timer / a falsely armed grid
        self.end_run();
    }
}

impl JustQueryApp {
    /// The status-bar run timer for the **active result tab** of the active SQL tab: that one result's
    /// own time in seconds (microsecond precision) — its execution plus the incremental fetches accrued on
    /// it (live while loading / fetching, frozen after). It is **not** a sum across statements: each
    /// result tab carries its own time, and fetching more into one only grows that tab's value. `None` until a
    /// run has started, or on a non-SQL tab.
    pub(crate) fn run_timer_text(&self) -> Option<String> {
        use std::time::Duration;
        let t = self.cur()?;
        if !matches!(t.kind, TabKind::Sql) {
            return None;
        }
        let n = t.panel.len();
        // the active "tab" may be the pending spinner placeholder for a statement that has STARTED but
        // not yet produced its sheet — its index sits just past the real sheets (`panel_active >= n`,
        // exactly as `result_body` detects it to show the Running pill). Its timer is the live elapsed
        // of the currently-executing statement, so it must tick even while the user sits on that tab.
        let on_pending = t.run_timing && t.panel_active >= n;
        let active = t.panel_active.min(n.saturating_sub(1));
        // cumulative load time of the Data sheet BEFORE the active one (0 if none) — or the last
        // completed sheet when on the pending placeholder — subtracting it leaves the active
        // statement's OWN execution time, so the timer never sums across statements. A Refresh run
        // is a single statement whose clock started AT that statement: nothing to subtract (the
        // sheets before it belong to an older run; their times would freeze this timer at zero).
        let prev = if t.refresh_idx.is_some() {
            Duration::ZERO
        } else {
            t.panel
                .iter()
                .take(if on_pending { n } else { active })
                .filter_map(|s| match s {
                    ResultTab::Data(rs) => rs.load_elapsed,
                    _ => None,
                })
                .next_back()
                .unwrap_or_default()
        };
        let live_exec = t
            .exec_start
            .map(|s| s.elapsed().saturating_sub(prev))
            .unwrap_or_default();
        let total = if on_pending {
            live_exec // viewing the spinner placeholder of the statement still executing → ticking
        } else {
            match t.panel.get(active) {
                Some(ResultTab::Data(rs)) => {
                    if rs.fetching && rs.load_elapsed.is_none() {
                        live_exec // still loading the first page → ticking
                    } else {
                        let own = rs
                            .load_elapsed
                            .map_or(Duration::ZERO, |c| c.saturating_sub(prev));
                        let live_fetch = if rs.fetching {
                            rs.fetch_started.map(|s| s.elapsed()).unwrap_or_default()
                        // an incremental fetch of THIS tab
                        } else {
                            Duration::ZERO
                        };
                        own + rs.fetch_elapsed + live_fetch
                    }
                }
                // no Data sheet yet (a slow query still computing) → the current statement's elapsed
                _ if t.run_timing => live_exec,
                _ => return None,
            }
        };
        Some(format!("[{:.6} sec]", total.as_secs_f64()))
    }

    /// Run the active SQL tab on a background thread, in `mode`. Session mode: the tab's own
    /// session connection (opened lazily, kept open so session state persists), which also lets
    /// other tabs run concurrently. Multisession mode: a fresh session per statement. The panel
    /// fills with one sheet per statement (data grids / one-row status sheets) as they stream in;
    /// the panel opens on the first. The UI stays responsive during the query.
    pub(crate) fn execute(&mut self, mode: RunMode) {
        if !self.is_sql_tab() || self.tab_busy() {
            return; // not a SQL tab, or a process is already running on it (search/query blocks the launch)
        }
        let idx = self.active_tab;
        if self.conn_params.is_none() {
            self.error_modal = Some("Not connected. Connect to a database first.".to_owned());
            return;
        }
        // run the selection if there is one, otherwise the whole tab (carry the selection's base
        // line so per-statement source lines map back to the right editor line)
        let (sql, base_line) = match self.editor_selection_lined() {
            Some((s, l)) => (s, l),
            None => (
                self.cur_mut()
                    .and_then(|t| t.full_sql())
                    .unwrap_or_default(),
                0,
            ),
        };
        if sql.trim().is_empty() {
            return;
        }
        self.clear_grid_selection();
        // (statement, 1-based DOC line) — split line is within the executed text; offset by the base
        let statements: Vec<(String, usize)> = connections::split_statements_lines(&sql)
            .into_iter()
            .map(|(s, l)| (s, base_line + l))
            .collect();
        self.launch_run(idx, statements, None, mode);
    }

    /// Start a run (Execute, or a Refresh of sheet `refresh_idx`) on tab `idx`. A PARKED lazy
    /// stream of the previous run must go first. A session-mode stream still holds this tab's
    /// session connection — close it and defer the run until the connection returns via `Done`,
    /// so the new run reuses the same session. Multisession streams park on their OWN connections
    /// — close them all and start at once (the tab session was never touched).
    pub(crate) fn launch_run(
        &mut self,
        idx: usize,
        statements: Vec<(String, usize)>,
        refresh_idx: Option<usize>,
        mode: RunMode,
    ) {
        let t = &mut self.tabs[idx];
        // The session worker holds the tab's connection while a stream is parked AND while it is
        // closing one (the bounded drain after a panel × / idle timeout) — `exec_rx` lives until
        // its `Done`. A run launched meanwhile must wait for that connection (its session state
        // lives there), so it is queued and fired from `poll_exec` on `Done`. A multisession run
        // shares nothing with the parked streams: abandon them and start at once.
        let worker_busy = t.exec_rx.is_some() && t.exec_mode == RunMode::Session;
        if worker_busy {
            t.pending_exec = Some((statements, refresh_idx, mode));
            t.running = true; // busy NOW so a second launch can't race in before Done
            self.close_lazy_stream(idx);
        } else {
            self.close_lazy_stream(idx); // a no-op with nothing parked
            self.spawn_exec(idx, statements, refresh_idx, mode);
        }
    }

    /// Launch the background worker for `statements` on tab `idx`, in `mode`: the session worker
    /// reuses the tab's session connection; the multisession worker gives every statement its own.
    /// Either way the result stream lands on `exec_rx`, and each parked lazy stream registers its
    /// own command channel via `LazyBegin` (`Tab::streams`). `refresh_idx` replaces that sheet in
    /// place (Refresh) instead of clearing the whole panel.
    pub(crate) fn spawn_exec(
        &mut self,
        idx: usize,
        statements: Vec<(String, usize)>,
        refresh_idx: Option<usize>,
        mode: RunMode,
    ) {
        let Some(params) = self.conn_params.clone() else {
            return;
        };
        // first page = the measured on-screen capacity (the panel auto-sizes to fit
        // `settings.results.default_rows`, so this lands exactly); that default on the very first run.
        let lvr = self.tabs[idx].last_visible_rows;
        let first_page = if lvr > 0 {
            lvr
        } else {
            self.settings.results.default_rows as usize
        };
        self.tabs[idx].fetch_page = first_page; // freeze the incremental-fetch page size for this run
        let stmt_count = statements.len(); // for the per-statement spinner placeholder tabs
        let (tx, rx) = std::sync::mpsc::channel();
        let existing = {
            let t = &mut self.tabs[idx];
            if refresh_idx.is_none() {
                t.clear_panel(); // Run clears all result sheets (#9)
                t.search_hl.clear();
            }
            t.reset_run_status(); // a fresh run resets the Stop escalation + placeholders
            t.running = true;
            t.run_timing = true; // the initial run is in flight (editor spinner + live timer)
            t.run_stmt_count = stmt_count;
            // entity label per statement now, so a pending tab shows its name immediately (not "Result")
            t.run_labels = statements
                .iter()
                .map(|(s, _)| crate::sqlentity::key_entity(s))
                .collect();
            t.proc_status = None; // run state lives on the tabs now, not the status bar
            t.exec_start = Some(std::time::Instant::now());
            t.refresh_idx = refresh_idx;
            if let Some(ri) = refresh_idx
                && let Some(ResultTab::Data(rs)) = t.panel.get_mut(ri)
            {
                rs.fetching = true; // a Refresh re-runs the spinner + live timer on that result tab
            }
            t.exec_rx = Some(rx);
            t.last_fetch = Some(std::time::Instant::now());
            t.exec_mode = mode;
            t.exec_cancel = None; // the worker re-arms Stop per statement via `Ready`
            t.backend_pid = 0;
            // the multisession worker never touches the tab's session — leave it parked with the tab
            if mode == RunMode::Session {
                t.client.take()
            } else {
                None
            }
        };
        match mode {
            RunMode::Session => std::thread::spawn(move || {
                connections::run_statements_worker(existing, params, statements, tx, first_page)
            }),
            RunMode::Multi => std::thread::spawn(move || {
                connections::run_statements_multisession(params, statements, tx, first_page)
            }),
        };
    }

    /// Idle timeout for live lazy streams: a parked stream holds a server snapshot + ACCESS SHARE
    /// locks the whole time, and the backend is "active" (no server timeout reaps it) — so WE
    /// close it after `settings.results.stream_idle_secs` with no fetch (the clock restarts when a
    /// fetch settles, see `LazyMore`), keeping the connections of the still-open streams. The grid
    /// freezes on what was already fetched; the fetch buttons go `stale`. Runs every frame.
    pub(crate) fn close_idle_streams(&mut self) {
        let idle_after =
            std::time::Duration::from_secs(self.settings.results.stream_idle_secs.max(1) as u64);
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            if !t.streams.is_empty()
                && !t.running
                && t.last_fetch.is_some_and(|l| l.elapsed() >= idle_after)
            {
                self.close_lazy_stream(i);
            }
        }
    }

    /// Tell every live lazy stream of tab `idx` to close (new run / refresh / panel close /
    /// idle timeout): trip each stream's lightning flag (a fetch pumping right now pauses
    /// promptly instead of finishing a whole 100 MB pull), then — a SESSION-mode stream parks on
    /// the tab's own session, which stays in use, so it gets `Close`: the owning WORKER ends it
    /// via the cancel ladder (`end_copy_early` owns the CancelRequest, so a stray signal can never
    /// outlive the stream and hit the session's next query; the drain is bounded — past
    /// `DRAIN_MAX_MS` the worker drops the session instead, and the next run reconnects). A
    /// MULTISESSION stream's session is disposable, so it is `Abandon`ed outright: stream + session
    /// dropped at once, no cancel, no drain. The old streams are dead → their grids are no longer
    /// lazy targets (so a later stream's LazyRows can't be misrouted). A grid cut off before EOF
    /// goes `stale` (fetch buttons stay live → modal → inert); one already at EOF stays inert.
    /// See `disarm_lazy_grids`.
    pub(crate) fn close_lazy_stream(&mut self, idx: usize) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        let disposable = t.exec_mode == RunMode::Multi;
        for ctl in t.streams.drain(..) {
            if disposable {
                ctl.abandon();
            } else {
                ctl.close();
            }
        }
        t.last_fetch = None;
        disarm_lazy_grids(&mut t.panel);
    }

    /// Refresh ONLY the active result sheet: re-run the single statement that produced it on the
    /// tab's session connection, replacing that grid in place (other sheets untouched). No-op on a
    /// non-data sheet or while a query is already running on the tab.
    pub(crate) fn refresh_current_result(&mut self) {
        let idx = self.active_tab;
        let Some(t) = self.tabs.get(idx) else { return };
        if t.running {
            return; // a query / fetch is actively churning on this tab
        }
        let ri = t.panel_active.min(t.panel.len().saturating_sub(1));
        let Some(ResultTab::Data(rs)) = t.panel.get(ri) else {
            return;
        };
        let sql = rs.sql.clone();
        if sql.trim().is_empty() {
            return; // a status/table/findings sheet isn't refreshed
        }
        if self.conn_params.is_none() {
            self.error_modal = Some("Not connected. Connect to a database first.".to_owned());
            return;
        }
        self.clear_grid_selection();
        // blank the sheet into its "running" look at once: rows out → the activity pill + a ticking
        // timer show immediately, instead of the stale grid sitting frozen until the new data lands
        if let Some(ResultTab::Data(rs)) = self.tabs[idx].panel.get_mut(ri) {
            rs.rows.clear();
            rs.view.clear();
            rs.sort.clear();
            rs.truncated = false;
            rs.stale = false;
            rs.lazy = false;
            rs.fetching = true; // result-tab spinner + the "first page loading" timer mode
            rs.load_elapsed = None;
            rs.fetch_elapsed = std::time::Duration::ZERO;
            rs.err = false;
        }
        let statements = vec![(sql, 0usize)];
        // the refresh re-runs in the mode that produced the grid (`exec_mode`)
        let mode = self.tabs[idx].exec_mode;
        self.launch_run(idx, statements, Some(ri), mode);
    }

    /// "Fetch next page": ask the live lazy stream for one more screenful of rows. Uses the page
    /// size frozen at run time (`fetch_page`), NOT the live panel capacity — so every incremental fetch
    /// pulls exactly as many rows as the first page did, even after a panel resize.
    pub(crate) fn fetch_more(&mut self) {
        let page = self.cur().map_or(1, |t| t.fetch_page).max(1);
        self.send_fetch(connections::FetchCmd::More(page));
    }

    /// "Fetch to end": pull rows until the end OR the fetch-warning pause (the model's bounded "fetch all").
    pub(crate) fn fetch_all(&mut self) {
        let budget = self.settings.results.fetch_warn_mb.max(1) as usize * 1024 * 1024;
        self.send_fetch(connections::FetchCmd::All { budget });
    }

    /// Send a fetch command to the active tab's ACTIVE sheet's live lazy stream — with several
    /// parked streams (multisession) the command must reach the grid the user is looking at.
    pub(crate) fn send_fetch(&mut self, cmd: connections::FetchCmd) {
        let a = self.active_tab;
        let target = self
            .tabs
            .get(a)
            .and_then(|t| t.cur_data())
            .filter(|rs| rs.lazy);
        if let Some(stream) = target.map(|rs| rs.stream) {
            self.send_fetch_to(a, stream, cmd);
        }
    }

    /// Send a fetch command to tab `a`'s live lazy stream `stream` (each parked stream has its own
    /// worker channel) and arm the churn flags so the drain loop polls the worker and the Stop
    /// button becomes a pause. A no-op when that stream has already ended.
    pub(crate) fn send_fetch_to(&mut self, a: usize, stream: u32, cmd: connections::FetchCmd) {
        let now = std::time::Instant::now();
        let Some(t) = self.tabs.get_mut(a) else {
            return;
        };
        let sent = t
            .streams
            .iter()
            .find(|c| c.stream == stream)
            .is_some_and(|c| c.cmd.send(cmd).is_ok());
        if !sent {
            return; // no live handle for that grid (its stream already ended)
        }
        t.running = true;
        t.stop_requested = false; // an incremental fetch starts fresh — a Stop now pauses it
        t.last_fetch = Some(now);
        if let Some(rs) = lazy_grid_by_stream(&mut t.panel, stream) {
            rs.fetching = true;
            rs.fetch_started = Some(now); // time this fetch (folded into fetch_elapsed at settle)
        }
    }

    /// "Lightning": pause an in-flight "fetch to end" — the stream stays open; a later fetch resumes it.
    pub(crate) fn pause_fetch(&mut self) {
        if let Some(t) = self.tabs.get(self.active_tab) {
            for ctl in &t.streams {
                ctl.pause();
            }
        }
    }

    /// Drain each tab's in-flight query channel (tabs run concurrently on their own session
    /// connections): stream data grids / status sheets into the panel, run the Stop escalation,
    /// and on `Done` reclaim and KEEP the tab's session connection for reuse.
    /// The active sheet is never moved programmatically mid-run (no focus/scroll steal) — except
    /// by a fresh Run, which starts on its first sheet.
    pub(crate) fn poll_exec(&mut self, ctx: &egui::Context) {
        for i in 0..self.tabs.len() {
            if self.tabs[i].exec_rx.is_none() {
                continue;
            }
            let mut incoming = Vec::new();
            let mut ready: Option<(postgres::CancelToken, i32)> = None;
            let mut done: Option<Option<postgres::Client>> = None;
            // a multisession run's channel ended with every worker gone but no BatchDone seen
            // (the coordinator itself died) — force the settle below so the tab can't hang busy
            let mut multi_channel_gone = false;
            if let Some(rx) = &self.tabs[i].exec_rx {
                let multi = self.tabs[i].exec_mode == RunMode::Multi;
                loop {
                    match rx.try_recv() {
                        Ok(connections::ExecMsg::Done(c)) => {
                            done = Some(c.map(|b| *b));
                            break;
                        }
                        Ok(connections::ExecMsg::Ready { cancel, pid }) => {
                            ready = Some((cancel, pid))
                        }
                        Ok(m) => incoming.push(m),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            // A multisession run never sends `Done`: the channel ends once every
                            // worker thread has finished (all grids landed / closed) — often in
                            // the SAME drain pass as `BatchDone` (a fast-failing batch parks no
                            // stream to hold the channel open). Fabricating Done(None) here would
                            // run the session-run cleanup and DROP the tab's parked session —
                            // the BatchDone settle check below owns this mode's cleanup instead.
                            if multi {
                                multi_channel_gone = true;
                                break;
                            }
                            done = Some(None);
                            break;
                        }
                    }
                }
            }
            let mut warn_budget: Option<u32> = None; // a fetch-to-end hit its 100 MB budget → warn below (the stream)
            let mut abandoned = false; // force-stop timed out → the session was just abandoned
            let t = &mut self.tabs[i];
            if let Some((tok, pid)) = ready {
                t.exec_cancel = Some(tok);
                t.backend_pid = pid;
            }
            // Stop escalation while the cancel hasn't bitten yet: auto-refire the CancelRequest
            // once a second for the first 5 s (lost-packet insurance; nervous re-clicks add their
            // own shots) — after that the user's next Stop click offers force-terminate instead.
            if t.running && t.stop_requested && t.force_stop_at.is_none() {
                if let (Some(s0), Some(tok)) = (t.stop_since, t.exec_cancel.clone()) {
                    let due = t
                        .last_cancel_shot
                        .is_none_or(|l| l.elapsed() >= std::time::Duration::from_secs(1));
                    if s0.elapsed() < std::time::Duration::from_secs(5) && due {
                        t.last_cancel_shot = Some(std::time::Instant::now());
                        connections::spawn_cancel(tok);
                    }
                }
                request_poll(ctx); // keep ticking while the cancellation is pending
            }
            // force-stop confirmed but the worker still hasn't settled → the terminate didn't bite
            // either (a backend stuck in un-interruptible I/O): abandon the session so the tab is
            // freed. The zombie worker thread parks on its dead read and evaporates with the socket.
            if t.running
                && t.force_stop_at
                    .is_some_and(|f| f.elapsed() >= std::time::Duration::from_secs(3))
            {
                t.reset_session();
                abandoned = true;
            }
            let t = &mut self.tabs[i];
            for m in incoming {
                match m {
                    connections::ExecMsg::Result(mut rs) => {
                        let elapsed = t.exec_start.map(|s| s.elapsed());
                        rs.load_elapsed = t.rebase_refresh_elapsed(elapsed);
                        // the label is already set by the worker (Select_1, …)
                        t.land_result(rs);
                    }
                    connections::ExecMsg::Status {
                        ok,
                        label,
                        line,
                        text,
                    } => {
                        // a user Stop during execution → a clean "Query cancelled" message.
                        // `stop_requested` is set only by a Stop while executing and cleared on the
                        // execution→fetch transition, so an error with it set IS the cancel.
                        let cancelled = !ok && t.stop_requested;
                        let msg = if cancelled {
                            "Query cancelled".to_owned()
                        } else {
                            text
                        };
                        let mut rs = ResultSet::status(ok, &label, line, &msg);
                        rs.load_elapsed =
                            t.rebase_refresh_elapsed(t.exec_start.map(|s| s.elapsed()));
                        // a Refresh that ends in an error / a command note replaces the refreshed
                        // sheet in place, exactly like a data result does
                        t.land_result(rs);
                    }
                    // ---- a parked lazy stream (COPY): the session run's last SELECT, or each
                    // statement's own stream in a multisession run ----
                    connections::ExecMsg::LazyBegin {
                        stream,
                        cols,
                        sql,
                        label,
                        cmd,
                        stop,
                    } => {
                        let mut rs = ResultSet::new(cols, Vec::new());
                        rs.lazy = true;
                        rs.fetching = true; // the first screenful is loading
                        rs.sql = sql;
                        rs.title = label;
                        rs.stream = stream;
                        // register the stream's handle (a same-id leftover from a replaced run
                        // goes first — belt and braces, the launch path closes old streams)
                        t.streams.retain(|c| c.stream != stream);
                        t.streams.push(StreamCtl { stream, cmd, stop });
                        t.land_result(rs);
                    }
                    connections::ExecMsg::LazyRows { stream, rows } => {
                        if let Some(rs) = lazy_grid_by_stream(&mut t.panel, stream) {
                            let was_empty = rs.rows.is_empty();
                            rs.rows.extend(rows);
                            if was_empty && !rs.rows.is_empty() {
                                // first data arrived — size columns to content (header-only was narrow)
                                rs.gm.widths = grid_widths(&rs.gm.columns, &rs.rows);
                            }
                            // an incremental fetch stops guaranteeing the sort: drop the markers but keep the
                            // already-shown order (the kept `view` permutation), and let the new rows
                            // fall in at the end in natural order (`data_row` is identity past `view`).
                            rs.sort.clear();
                        }
                    }
                    connections::ExecMsg::LazyMore { stream, budget_hit } => {
                        let elapsed = t.rebase_refresh_elapsed(t.exec_start.map(|s| s.elapsed()));
                        let mut first_page = false;
                        if let Some(rs) = lazy_grid_by_stream(&mut t.panel, stream) {
                            rs.fetching = false;
                            if rs.load_elapsed.is_none() {
                                first_page = true;
                                rs.load_elapsed = elapsed; // first page → this sheet's cumulative load time
                            }
                            if let Some(fd) = rs.fetch_started.take().map(|s| s.elapsed()) {
                                rs.fetch_elapsed += fd; // an incremental fetch of THIS sheet settled → its time
                            }
                        }
                        // the stream (re)parked: the idle clock starts NOW — a first page or a fetch
                        // that took longer than the idle timeout must not be closed the instant it lands
                        t.last_fetch = Some(std::time::Instant::now());
                        match t.exec_mode {
                            // the single stream's first page is in → the run's execution phase is over
                            RunMode::Session => t.end_execution_phase(),
                            // this servant just parked: its cancel token / pid no longer point at an
                            // EXECUTING statement (a Stop would hit the parked backend) — the next
                            // servant re-arms both via `Ready`; the batch itself ends at `BatchDone`
                            RunMode::Multi if first_page => {
                                t.exec_cancel = None;
                                t.backend_pid = 0;
                            }
                            RunMode::Multi => {}
                        }
                        t.recompute_running();
                        if budget_hit {
                            warn_budget = Some(stream); // → the Continue/Cancel warning once `t` is released
                        }
                    }
                    connections::ExecMsg::LazyEnd { stream, error } => {
                        let elapsed = t.rebase_refresh_elapsed(t.exec_start.map(|s| s.elapsed()));
                        // a user Stop during execution → cancel. `stop_requested` is set only by a Stop
                        // while the query is executing and cleared at the execution→fetch transition, so
                        // an error arriving with it set IS the cancel (the read error's text is unreliable
                        // — it may not mention "cancel")
                        let cancelled = t.stop_requested && error.is_some();
                        if cancelled {
                            // replace the partial/empty lazy grid with a red "Query cancelled" error
                            let lazy_idx = t
                                .panel
                                .iter()
                                .position(|s| matches!(s, ResultTab::Data(rs) if rs.lazy && rs.stream == stream));
                            if let Some(idx) = lazy_idx {
                                let label = match &t.panel[idx] {
                                    ResultTab::Data(rs) => rs.title.clone(),
                                    _ => String::new(),
                                };
                                let mut err_sheet =
                                    ResultSet::status(false, &label, 0, "Query cancelled");
                                err_sheet.load_elapsed = elapsed;
                                t.panel[idx] = ResultTab::Data(err_sheet);
                            }
                        } else if let Some(rs) = lazy_grid_by_stream(&mut t.panel, stream) {
                            rs.fetching = false;
                            rs.lazy = false; // ended → no longer a lazy target / fetch buttons off
                            if rs.load_elapsed.is_none() {
                                rs.load_elapsed = elapsed;
                            }
                            if let Some(fd) = rs.fetch_started.take().map(|s| s.elapsed()) {
                                rs.fetch_elapsed += fd; // an incremental fetch of THIS sheet settled → its time
                            }
                            if error.is_some() {
                                // a genuine stream error → keep the partial rows, flag partial (`…`), and
                                // mark `stale`: more rows are on the server but this dead stream can't pull
                                // them, so the fetch buttons stay live (click → modal). A clean EOF (error
                                // None) leaves stale false → the buttons go inert (everything was fetched).
                                rs.truncated = true;
                                rs.stale = true;
                            }
                        }
                        // the stream is gone → its handle too (fetch buttons can't reach it anymore)
                        t.streams.retain(|c| c.stream != stream);
                        if t.exec_mode == RunMode::Session {
                            t.end_execution_phase(); // the single stream ended (EOF / error / cancel)
                        }
                        t.recompute_running();
                    }
                    // multisession: the sequential start phase is over — later LazyMore/LazyEnd can
                    // only come from parked streams' fetches now
                    connections::ExecMsg::BatchDone => {
                        t.batch_done = true;
                        t.end_execution_phase();
                        t.recompute_running();
                    }
                    // drained into `ready`/`done` before the loop — never seen here
                    connections::ExecMsg::Ready { .. } | connections::ExecMsg::Done(_) => {}
                }
            }
            // multisession: with the start phase over and no parked stream left, nothing more can
            // arrive — settle the tab now (the session run settles on `Done` below instead).
            // `multi_channel_gone` covers a coordinator that died before its BatchDone.
            if multi_channel_gone {
                t.batch_done = true;
            }
            let multi_settled = multisession_settled(t);
            let finished = done.is_some() || multi_settled;
            match done {
                Some(client) => {
                    if t.run_timing {
                        t.run_timing = false; // a buffered run (no lazy park) finishes here
                    }
                    // reclaim & keep the session connection (None if it failed) — unless a
                    // force-stop terminated it: the returned client is then a dead socket
                    t.client = if t.force_stop_at.is_some() {
                        None
                    } else {
                        client
                    };
                    // the worker is gone → no lazy grid can still be live (one still `lazy` here
                    // was cut off before EOF → `stale`; see disarm_lazy_grids)
                    t.end_run();
                }
                // churning → poll at ~10 Hz; a parked lazy stream → a slow tick to check the idle timeout
                None => {
                    if t.running {
                        request_poll(ctx);
                    } else {
                        ctx.request_repaint_after(std::time::Duration::from_millis(1000));
                    }
                }
            }
            // a fetch-to-end paused at its 100 MB raw-data budget — warn (PL/SQL Developer style):
            // Continue = fetch to the very end with no budget; Cancel = stay parked, buttons armed
            if let Some(stream) = warn_budget {
                // a prompt already up wins; this stream then simply stays parked, buttons armed
                if self.confirm.is_none() {
                    self.confirm = Some(ConfirmAction::FetchRest(self.tabs[i].id, stream));
                }
            }
            if abandoned {
                self.error_modal = Some(
                    "The query did not respond to cancellation or termination — the tab's session \
                     was abandoned. The next run opens a fresh connection."
                        .to_owned(),
                );
            }
            // a run deferred while a lazy stream was closing fires now, reusing the returned connection
            if finished && let Some((statements, ri, mode)) = self.tabs[i].pending_exec.take() {
                self.spawn_exec(i, statements, ri, mode);
            }
        }
    }

    /// The toolbar Run verb (Execute / F8) for the active tab: SQL → execute the selection or the
    /// whole tab (always the session run — the separate-sessions action lives on the Run plaque);
    /// Scan → enable the stopped scanner; a connection page → connect with the form's current
    /// values. `execute` guards busy/not-connected itself.
    pub(crate) fn run_verb(&mut self) {
        if self.is_sql_tab() {
            self.execute(RunMode::Session);
        } else if self.is_scan_tab() && self.connected && self.collector_status.stopped {
            self.set_collector_enabled(true);
        } else if self.is_connection_tab() {
            self.connect_from_page();
        }
    }

    /// True when the active tab's Stop escalation window is over: the query has ignored the 5 s
    /// of auto-refired cancels — the next Stop click offers force-terminate instead.
    pub(crate) fn stop_stalled(&self) -> bool {
        self.cur().is_some_and(|t| {
            t.running
                && t.stop_requested
                && t.force_stop_at.is_none()
                && t.stop_since
                    .is_some_and(|s| s.elapsed() >= std::time::Duration::from_secs(5))
        })
    }

    /// The toolbar Stop verb (F7) — a PER-TAB verb like every toolbar verb: on an editor tab it
    /// pauses a live lazy fetch, cancels that tab's running query (escalating to the force-stop
    /// offer once 5 s of cancels went unanswered) or stops its background process; on the Scan tab
    /// it disables the scanner; on the ACTIVE connection's page it disconnects (with the busy
    /// guard; never silently). With nothing to stop on the active tab it does nothing. Mirrors the
    /// dispatch of the toolbar Stop button (see `editor_action_group`).
    pub(crate) fn stop_verb(&mut self) {
        let active_running = self.cur().is_some_and(|t| t.running);
        let bg_proc = self.cur().is_some_and(|t| t.proc.is_some());
        if active_running || bg_proc {
            let run_timing = self.cur().is_some_and(|t| t.run_timing);
            let lazy_fetching = self.cur().is_some_and(|t| panel_lazy_fetching(&t.panel));
            if active_running && !run_timing && lazy_fetching {
                self.pause_fetch();
            } else if active_running {
                if self.stop_stalled() {
                    self.confirm = self.cur().map(|t| ConfirmAction::ForceStop(t.id));
                } else {
                    self.cancel_running_query();
                }
            } else {
                self.stop_active_proc();
            }
        } else if self.is_scan_tab() && self.connected && !self.collector_status.stopped {
            self.set_collector_enabled(false);
        } else if self.conn_page_is_active() {
            self.request_disconnect();
        }
    }

    /// A fetch button was clicked on a `stale` grid — one with more rows on the server but no live
    /// stream to pull them (a stream closed after idling / a reconnect / a new run, or a non-last
    /// statement whose initial buffer was capped). Explain it in a modal. The buttons deliberately
    /// STAY armed — together with the `…` on the result tab they are the standing indicator that
    /// this grid is partial, and every further click re-explains.
    pub(crate) fn fetch_closed_notice(&mut self) {
        self.error_modal = Some(
            "No more rows can be fetched for this result — it isn't a live stream (an earlier \
             statement's buffered page, or a stream closed after idling / a reconnect / a new run). \
             Re-run the statement on its own (Refresh) to load the full result."
                .to_owned(),
        );
    }

    /// Re-run the action that produced the active panel sheet: data grid → its statement;
    /// the Find sheet → the search.
    pub(crate) fn refresh_active_output(&mut self) {
        if matches!(
            self.cur().and_then(|t| t.cur_panel()),
            Some(ResultTab::Probe(_))
        ) {
            let q = self.find_query.clone();
            self.start_search(q);
        } else if self.cur_data().is_some_and(|r| !r.sql.is_empty()) {
            self.refresh_current_result();
        }
    }

    /// The active tab is busy with background work ACTIVELY churning (a query/fetch in progress or a
    /// background search): gates the launch of other processes. A PARKED lazy stream (worker alive, waiting
    /// for the user to fetch more) is deliberately NOT busy — Execute/Refresh stay live and
    /// transparently close + replace it (the run is deferred until the connection returns via Done).
    pub(crate) fn tab_busy(&self) -> bool {
        self.cur().is_some_and(|t| t.running || t.proc.is_some())
    }
}
