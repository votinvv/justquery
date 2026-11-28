//! Background metadata collector: periodically probes the catalog and keeps a full in-memory copy of
//! the monitored schemas — object LIST **and all column attributes** — in a shared [`SharedStore`],
//! enforcing a max `objects + attributes` budget. Runs on its own thread with its OWN short-lived
//! connection — it connects, scans, then **disconnects and sleeps** between scans (no long-lived idle
//! session on the server). Never touches the control connection.
//!
//! The scan is incremental: one cheap query returns a per-schema change fingerprint (folding in
//! `xmin` of relations / attributes / defaults / functions), and only schemas whose fingerprint
//! diverged are re-pulled in full and swapped into the store. If a scan fails (connect/catalog
//! error) or the whole catalog exceeds the budget, the scanner stops with the error and waits for
//! a manual Resume (toolbar Enable scan).
//!
//! Public contract (frozen — the app talks to the worker only through this):
//!   * [`start`] → [`CollectorHandle`] (command sender + [`CollectorMsg`] receiver + shared store),
//!   * commands via [`CollectorCmd`], updates via [`CollectorMsg`].

use crate::catalog::{count_meta_rows, list_schemas, scan_schema, schema_fingerprints};
use crate::connections::{connect_session_with_timeout, spawn_cancel, ConnParams};
use crate::dialog::now_hms;
use crate::metadata::{CollectorSettings, CollectorStatus, LogLine, MetaObjRow, SharedStore};
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Commands the app sends to the collector.
pub(crate) enum CollectorCmd {
    Pause,                           // stop the periodic scan (keeps the last store)
    Resume,                          // resume periodic scanning (+ scan now)
    SetSchemas(Option<Vec<String>>), // None = all user schemas
    SetBudget(usize),
    SetInterval(u64),
    SetIdle(u64), // seconds of inactivity before the scanner sleeps
    Activity,     // a user-activity ping — keeps the scanner awake
    Shutdown,
}

/// Updates the collector sends back to the app (polled in the update loop). The store itself is
/// shared memory ([`SharedStore`]) — only status and log lines travel over the channel.
pub(crate) enum CollectorMsg {
    Status(CollectorStatus),
    Log(LogLine),
}

/// The cancel token of the scan session currently open, if any. The handle fires it on drop so a
/// disconnect interrupts a long catalog query instead of leaving that session working on the
/// server until the query ends by itself (the scan runs with no statement timeout).
type ScanCancel = Arc<Mutex<Option<postgres::CancelToken>>>;

/// App-side handle to the collector worker. Dropping it shuts the worker down.
pub(crate) struct CollectorHandle {
    cmd: Sender<CollectorCmd>,
    pub rx: Receiver<CollectorMsg>,
    stop: Arc<AtomicBool>, // raised on drop: a scan in progress stops at its next step
    scan_cancel: ScanCancel,
}

impl CollectorHandle {
    fn send(&self, c: CollectorCmd) {
        let _ = self.cmd.send(c);
    }
    pub fn pause(&self) {
        self.send(CollectorCmd::Pause);
    }
    pub fn resume(&self) {
        self.send(CollectorCmd::Resume);
    }
    pub fn set_schemas(&self, s: Option<Vec<String>>) {
        self.send(CollectorCmd::SetSchemas(s));
    }
    pub fn set_budget(&self, b: usize) {
        self.send(CollectorCmd::SetBudget(b));
    }
    pub fn set_interval(&self, i: u64) {
        self.send(CollectorCmd::SetInterval(i));
    }
    pub fn set_idle(&self, i: u64) {
        self.send(CollectorCmd::SetIdle(i));
    }
    /// Ping the scanner that the user is active (throttled by the caller).
    pub fn activity(&self) {
        self.send(CollectorCmd::Activity);
    }
}

impl Drop for CollectorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd.send(CollectorCmd::Shutdown);
        // a scan in flight: interrupt its current catalog query, so the session closes now
        let in_flight = self
            .scan_cancel
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(token) = in_flight {
            spawn_cancel(token);
        }
    }
}

/// The worker's channel to the UI plus the egui context to wake it with: a message means a
/// frame, so the UI never has to poll while a scan runs. `wake` is `None` in tests.
struct Out {
    tx: Sender<CollectorMsg>,
    wake: Option<egui::Context>,
    stop: Arc<AtomicBool>, // the handle was dropped — abandon the scan at its next step
    scan_cancel: ScanCancel,
}

impl Out {
    fn send(&self, m: CollectorMsg) {
        if self.tx.send(m).is_ok()
            && let Some(ctx) = &self.wake
        {
            ctx.request_repaint();
        }
    }

    /// Report a new status together with its activity-log line (the log carries the reason the
    /// status text points at).
    fn report(&self, status: CollectorStatus, text: String) {
        self.send(CollectorMsg::Status(status));
        self.send(CollectorMsg::Log(LogLine {
            time: now_hms(),
            text,
        }));
    }

    /// The handle was dropped (disconnect / reconnect): nobody reads this scan anymore.
    fn abandoned(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Publish `client`'s cancel token for the lifetime of the returned guard (= the scan
    /// session), so the handle's drop can interrupt the query in flight.
    fn arm_cancel(&self, client: &postgres::Client) -> ScanCancelGuard<'_> {
        if let Ok(mut slot) = self.scan_cancel.lock() {
            *slot = Some(client.cancel_token());
        }
        ScanCancelGuard(&self.scan_cancel)
    }
}

/// Withdraws the published cancel token when the scan session ends — a token outliving its
/// session could only ever cancel nothing.
struct ScanCancelGuard<'a>(&'a ScanCancel);

impl Drop for ScanCancelGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = None;
        }
    }
}

/// Spawn the collector worker for `params` with initial `settings`, writing into `shared`;
/// `wake` is the UI context its messages wake (`None` in tests).
pub(crate) fn start(
    params: ConnParams,
    settings: CollectorSettings,
    shared: Arc<SharedStore>,
    wake: Option<egui::Context>,
) -> CollectorHandle {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<CollectorCmd>();
    let (msg_tx, msg_rx) = std::sync::mpsc::channel::<CollectorMsg>();
    let stop = Arc::new(AtomicBool::new(false));
    let scan_cancel = ScanCancel::default();
    let worker = Worker {
        params,
        settings,
        shared,
        out: Out {
            tx: msg_tx,
            wake,
            stop: Arc::clone(&stop),
            scan_cancel: Arc::clone(&scan_cancel),
        },
        fingerprints: HashMap::new(),
        last_objects: 0,
        last_bytes: 0,
    };
    std::thread::spawn(move || worker.run(cmd_rx));
    CollectorHandle {
        cmd: cmd_tx,
        rx: msg_rx,
        stop,
        scan_cancel,
    }
}

/// Outcome of one scan, telling the run loop whether to keep cycling or stop.
enum Outcome {
    Done,    // scanned (or nothing changed) — keep cycling
    Stopped, // scan failed or the catalog is over budget — park until the user resumes
}

/// What one scan session pulled off the server.
enum Pull {
    /// The catalog read went through (possibly with nothing changed).
    Fresh(Pulled),
    /// The monitored catalog holds this many objects + attributes — more than the budget.
    OverBudget(usize),
    /// The handle was dropped mid-scan: nobody is listening, nothing to store.
    Abandoned,
}

struct Pulled {
    /// Every schema on the server (the Scan tab's picker lists them all).
    all_schemas: Vec<String>,
    /// The schemas this scan covers: the configured set intersected with reality, or all.
    monitored: Vec<String>,
    /// The server's current fingerprint per monitored schema.
    fingerprints: HashMap<String, String>,
    /// The schemas whose fingerprint moved AND whose re-pull succeeded, with their objects.
    fresh: Vec<(String, Vec<MetaObjRow>)>,
    /// The schemas whose fingerprint moved but whose re-pull failed — they keep their stored
    /// rows and their old fingerprint, so the next scan tries them again.
    failed: Vec<String>,
}

/// The collector thread's state: the connection parameters and live `settings`, the store it
/// fills, and what the previous scan left behind (per-schema `fingerprints`, the figures for the
/// log line).
struct Worker {
    params: ConnParams,
    settings: CollectorSettings,
    shared: Arc<SharedStore>,
    out: Out,
    fingerprints: HashMap<String, String>,
    last_objects: usize,
    last_bytes: usize,
}

impl Worker {
    /// The thread body. While stopped (`!enabled` at start, a failed scan, a manual Pause) it
    /// blocks on the command channel. While active it scans at most once per `interval` (the
    /// cooldown between scans) and only sleeps after `idle` seconds with no activity; activity
    /// pings keep it awake but never shortcut the cooldown. The thread exits on `Shutdown` or
    /// when the app dropped the handle.
    fn run(mut self, cmd_rx: Receiver<CollectorCmd>) {
        let mut stopped = !self.settings.enabled;
        let mut asleep = false; // idle sleep (reported separately from `stopped`)
        let mut last_activity = Instant::now(); // a connect counts as activity → first scan runs
        let mut last_scan: Option<Instant> = None; // None = a scan is due now (first run)
        if stopped {
            // the status text points at the log for the stop reason — so the log must carry one
            self.out.report(
                CollectorStatus {
                    stopped: true,
                    ..Default::default()
                },
                "stopped: scanning is disabled for this connection".to_owned(),
            );
        }
        loop {
            if stopped {
                // stopped: block until the app tells us what to do next
                match cmd_rx.recv() {
                    Ok(CollectorCmd::Shutdown) | Err(_) => return,
                    Ok(CollectorCmd::Resume) => {
                        last_activity = Instant::now();
                        last_scan = Some(Instant::now());
                        // stay stopped if the resumed scan fails or is still over budget
                        stopped = matches!(self.scan(), Outcome::Stopped);
                    }
                    // a setting applies at once; Pause (already stopped) / Activity do nothing
                    Ok(cmd) => self.apply_setting(cmd),
                }
                continue;
            }
            // active window = the user has been active within the last `idle` seconds. Inside it
            // we scan at most once per `interval` (the "cooldown" between scans); activity pings
            // only keep the window open, they do NOT trigger an early scan. Past the window we
            // sleep (no DB churn).
            let interval = Duration::from_secs(self.settings.interval.max(5));
            let active_window =
                last_activity.elapsed() < Duration::from_secs(self.settings.idle.max(30));
            if active_window {
                asleep = false;
                if last_scan.is_none_or(|t| t.elapsed() >= interval) {
                    if let Outcome::Stopped = self.scan() {
                        // scan failed / catalog too big → stop and wait for a manual Resume (no
                        // DB churn meanwhile); the reason is already the last activity-log line
                        stopped = true;
                        continue;
                    }
                    // the break starts from the scan's end → the next one is `interval` later
                    last_scan = Some(Instant::now());
                }
            } else if !asleep {
                // just went idle → report the sleep once (drives the chip), then wait for a ping
                asleep = true;
                self.out.report(
                    CollectorStatus {
                        asleep: true,
                        ..Default::default()
                    },
                    "asleep: no user activity; scans resume on activity".to_owned(),
                );
            }
            match cmd_rx.recv_timeout(interval) {
                Ok(CollectorCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(cmd) => {
                    last_activity = Instant::now(); // any command means the user is interacting
                    if let CollectorCmd::Pause = cmd {
                        stopped = true;
                        self.out.report(
                            CollectorStatus {
                                stopped: true,
                                ..Default::default()
                            },
                            "stopped: disabled manually".to_owned(),
                        );
                    } else {
                        // Resume / Activity just keep the window open (activity reset above)
                        self.apply_setting(cmd);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Fold a settings command into the live settings; every other command is a no-op here.
    fn apply_setting(&mut self, cmd: CollectorCmd) {
        match cmd {
            CollectorCmd::SetSchemas(schemas) => self.settings.schemas = schemas,
            CollectorCmd::SetBudget(budget) => self.settings.budget = budget,
            CollectorCmd::SetInterval(secs) => self.settings.interval = secs,
            CollectorCmd::SetIdle(secs) => self.settings.idle = secs,
            CollectorCmd::Pause
            | CollectorCmd::Resume
            | CollectorCmd::Activity
            | CollectorCmd::Shutdown => {}
        }
    }

    /// Run one incremental scan: read the catalog on a fresh session ([`Self::pull_catalog`]),
    /// then swap the re-pulled schemas into the shared store and report. Never panics: a
    /// connect/query error parks the scanner ([`Outcome::Stopped`]) with the error on the status
    /// and the reason as the last activity-log line; the user resumes via the toolbar Enable
    /// scan, which rescans immediately.
    fn scan(&mut self) -> Outcome {
        let started = Instant::now();
        let pulled = match self.pull_catalog() {
            Ok(Pull::Fresh(pulled)) => pulled,
            // the app dropped the handle (disconnect): no orphan scan, nothing to report to
            Ok(Pull::Abandoned) => return Outcome::Done,
            // a cancel landing on a dropped handle's scan surfaces as a query error — same thing
            Err(_) if self.out.abandoned() => return Outcome::Done,
            Ok(Pull::OverBudget(total)) => {
                let budget = self.settings.budget;
                self.out.report(
                    CollectorStatus {
                        stopped: true,
                        last_error: Some(format!(
                            "catalog too large: {total} objects+attributes > budget {budget}"
                        )),
                        ..Default::default()
                    },
                    format!(
                        "stopped: {total} objects+attributes exceeds budget {budget} — adjust \
                         the budget or the monitored schemas, then Enable scan"
                    ),
                );
                return Outcome::Stopped;
            }
            Err(e) => {
                self.out.report(
                    CollectorStatus {
                        stopped: true,
                        last_error: Some(e.clone()),
                        ..Default::default()
                    },
                    format!("stopped: scan failed: {e}"),
                );
                return Outcome::Stopped;
            }
        };
        let Pulled {
            all_schemas,
            monitored,
            fingerprints,
            fresh,
            failed,
        } = pulled;
        let rescanned: Vec<String> = fresh.iter().map(|(schema, _)| schema.clone()).collect();

        // --- swap the re-pulled schemas into the shared store under the write lock ---
        // `None` = the lock is poisoned (a reader panicked): skip the write, don't crash
        let written = self.shared.store.write().ok().map(|mut store| {
            let monitored_set: HashSet<&String> = monitored.iter().collect();
            let replaced: HashSet<&String> = rescanned.iter().collect();
            let schemas_changed = store.schemas != all_schemas;
            store.schemas = all_schemas;
            // drop rows of unmonitored / dropped schemas and of the schemas being replaced
            let before = store.objects.len();
            store
                .objects
                .retain(|o| monitored_set.contains(&o.schema) && !replaced.contains(&o.schema));
            let removed = before - store.objects.len();
            let mut added = 0usize;
            for (_, rows) in fresh {
                added += rows.len();
                store.objects.extend(rows);
            }
            // bump the generation (drives the "new data" marker) ONLY on a real change — not
            // every cooldown — so an unchanged catalog doesn't flag the tree as stale
            let changed = schemas_changed || removed > 0 || added > 0;
            if changed {
                // under the lock → readers stay consistent
                self.shared.generation.fetch_add(1, Ordering::SeqCst);
            }
            (store.objects.len(), changed)
        });
        if let Some((count, changed)) = written {
            self.last_objects = count;
            if changed {
                // sized under the READ lock: the UI reads the store every frame, and walking a
                // million rows must not hold it out
                if let Ok(store) = self.shared.store.read() {
                    self.last_bytes = estimated_bytes(&store.objects);
                }
            }
            // remember the new fingerprints (rebuilt → also forgets unmonitored schemas) — only
            // now that the store really holds the data. A schema whose re-pull failed keeps its
            // old fingerprint (or none), so the next scan still sees it as changed.
            let previous = std::mem::take(&mut self.fingerprints);
            self.fingerprints = monitored
                .iter()
                .filter_map(|schema| {
                    let fingerprint = if failed.contains(schema) {
                        previous.get(schema).cloned()?
                    } else {
                        fingerprints.get(schema).cloned().unwrap_or_default()
                    };
                    Some((schema.clone(), fingerprint))
                })
                .collect();
        }

        // back to the plain active status (clears a previous asleep / stopped), with one
        // heartbeat line per scan (≈ once per cooldown): a changed-schema summary, or a terse
        // "no changes" so the log visibly confirms the scanner is alive on its interval
        let (count, size) = (self.last_objects, fmt_size(self.last_bytes));
        let ms = started.elapsed().as_millis();
        let mut text = if rescanned.is_empty() {
            format!("scan: no changes ({count} objects, ~{size}) in {ms} ms")
        } else {
            format!(
                "scan: rescanned {} schema(s) [{}]; {count} objects, ~{size} in {ms} ms",
                rescanned.len(),
                rescanned.join(", ")
            )
        };
        if !failed.is_empty() {
            text.push_str(&format!(
                "; {} schema(s) failed, will retry [{}]",
                failed.len(),
                failed.join(", ")
            ));
        }
        self.out.report(CollectorStatus::default(), text);
        Outcome::Done
    }

    /// The catalog half of a scan, on its own short-lived session (closed when this returns —
    /// we never hold an idle connection between scans): the cheap budget guard, the per-schema
    /// fingerprint diff, then the full object + column pull of each schema that moved. `Err` is
    /// a connect / catalog failure of the scan as a whole.
    fn pull_catalog(&self) -> Result<Pull, String> {
        // a full catalog scan must not be cut off mid-read: no statement timeout (0)
        let mut client = connect_session_with_timeout(&self.params, 0)?;
        let _cancel_on_drop = self.out.arm_cancel(&client);

        let all_schemas = list_schemas(&mut client)?;
        let monitored: Vec<String> = match &self.settings.schemas {
            Some(selected) => selected
                .iter()
                .filter(|s| all_schemas.contains(s))
                .cloned()
                .collect(),
            None => all_schemas.clone(),
        };
        if self.out.abandoned() {
            return Ok(Pull::Abandoned);
        }

        // budget guard: refuse cheaply before pulling anything
        let total = count_meta_rows(&mut client, &monitored)?;
        if total > self.settings.budget {
            return Ok(Pull::OverBudget(total));
        }

        // fingerprint diff: only re-pull schemas whose digest moved (a schema with no objects
        // has no fingerprint row → the empty one)
        let fingerprints = schema_fingerprints(&mut client, &monitored)?;
        let changed: Vec<&String> = monitored
            .iter()
            .filter(|schema| {
                let now = fingerprints.get(*schema).map_or("", String::as_str);
                let before = self.fingerprints.get(*schema).map_or("", String::as_str);
                now != before
            })
            .collect();

        let mut fresh = Vec::with_capacity(changed.len());
        let mut failed = Vec::new();
        for schema in changed {
            if self.out.abandoned() {
                return Ok(Pull::Abandoned);
            }
            match scan_schema(&mut client, schema) {
                Ok(objects) => {
                    let rows = objects
                        .into_iter()
                        .map(|(kind, name, cols)| MetaObjRow {
                            schema: schema.clone(),
                            kind,
                            name,
                            cols,
                        })
                        .collect();
                    fresh.push((schema.clone(), rows));
                }
                // one bad schema query: keep what the store has for it and try again next scan
                Err(_) => failed.push(schema.clone()),
            }
        }
        Ok(Pull::Fresh(Pulled {
            all_schemas,
            monitored,
            fingerprints,
            fresh,
            failed,
        }))
    }
}

/// A rough in-memory size of the stored objects, for the activity log.
fn estimated_bytes(objects: &[MetaObjRow]) -> usize {
    objects
        .iter()
        .map(|o| {
            o.schema.len()
                + o.kind.len()
                + o.name.len()
                + 48
                + o.cols
                    .iter()
                    .map(|c| c.name.len() + c.ty.len() + c.default.len() + 48)
                    .sum::<usize>()
        })
        .sum()
}

/// Human-readable byte estimate for the activity log: KB up to ~1 MB, then MB.
fn fmt_size(bytes: usize) -> String {
    if bytes < 1024 * 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
