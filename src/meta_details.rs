//! On-demand object-attribute fetcher: serves the metadata tab (and, later, editor hints). Runs on
//! its own thread with its OWN connection that opens lazily on the first request and **closes after
//! an idle period** (default 5 min) — so we don't keep a connection on the server when unused.
//! Separate from the collector so a periodic scan never blocks an interactive attribute fetch, and
//! separate from the control connection (the kill switch). Always fresh from the DB — no caching.
//!
//! Public contract (frozen): [`start`] → [`DetailsHandle`]; requests via [`DetailsHandle::columns`];
//! replies (matched by `req_id`) via [`DetailsReply`] on `rx`.

use crate::connections::{connect_session_with_timeout, ConnParams};
use crate::metadata::MetaCol;
use eframe::egui;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// A request to the details worker.
pub(crate) enum DetailsReq {
    Columns {
        req_id: u64,
        schema: String,
        name: String,
    },
    Shutdown,
}

/// Why a details fetch failed.
pub(crate) enum DetailsErr {
    Deleted,       // the relation no longer exists
    Timeout,       // statement timeout (DB/network slow)
    Other(String), // any other error
}

/// A reply, correlated to the request by `req_id`.
pub(crate) struct DetailsReply {
    pub req_id: u64,
    pub result: Result<Vec<MetaCol>, DetailsErr>,
}

/// App-side handle to the details worker. Dropping it shuts the worker down.
pub(crate) struct DetailsHandle {
    req: Sender<DetailsReq>,
    pub rx: Receiver<DetailsReply>,
}

impl DetailsHandle {
    /// Request a relation's columns; the reply arrives on `rx` tagged with `req_id`.
    pub fn columns(&self, req_id: u64, schema: String, name: String) {
        let _ = self.req.send(DetailsReq::Columns {
            req_id,
            schema,
            name,
        });
    }
}

impl Drop for DetailsHandle {
    fn drop(&mut self) {
        let _ = self.req.send(DetailsReq::Shutdown);
    }
}

/// The worker's reply channel plus the egui context to wake with it: a reply means a frame,
/// so the UI never polls while a tab loads. `wake` is `None` in tests.
struct Out {
    tx: Sender<DetailsReply>,
    wake: Option<egui::Context>,
}

impl Out {
    fn send(&self, m: DetailsReply) {
        if self.tx.send(m).is_ok()
            && let Some(ctx) = &self.wake
        {
            ctx.request_repaint();
        }
    }
}

/// Spawn the details worker. `stmt_timeout_ms` bounds each attribute query; the connection
/// closes after `idle` without a request.
pub(crate) fn start(
    params: ConnParams,
    stmt_timeout_ms: u64,
    idle: Duration,
    wake: Option<egui::Context>,
) -> DetailsHandle {
    let (req_tx, req_rx) = std::sync::mpsc::channel::<DetailsReq>();
    let (rep_tx, rep_rx) = std::sync::mpsc::channel::<DetailsReply>();
    let out = Out { tx: rep_tx, wake };
    std::thread::spawn(move || run(params, stmt_timeout_ms, idle, req_rx, out));
    DetailsHandle {
        req: req_tx,
        rx: rep_rx,
    }
}

/// The worker loop: serve column requests one at a time on a connection that opens lazily (with
/// the statement timeout applied once per fresh connection) and closes after `idle` without a
/// request. Any query error drops the connection — it may be broken or was cut by the timeout —
/// so the next request reconnects. The loop ends on `Shutdown` or when the handle is dropped.
/// (A duplicate request for an object already queued is served again, deliberately: dedupe only
/// starts to matter once editor hints share this worker.)
fn run(
    params: ConnParams,
    stmt_timeout_ms: u64,
    idle: Duration,
    req_rx: Receiver<DetailsReq>,
    out: Out,
) {
    let mut client: Option<postgres::Client> = None;
    loop {
        let (req_id, schema, name) = match req_rx.recv_timeout(idle) {
            Ok(DetailsReq::Columns {
                req_id,
                schema,
                name,
            }) => (req_id, schema, name),
            Err(RecvTimeoutError::Timeout) => {
                client = None; // close the idle connection
                continue;
            }
            Ok(DetailsReq::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
        };
        let result = fetch_columns(&mut client, &params, stmt_timeout_ms, &schema, &name);
        if result.is_err() {
            client = None;
        }
        out.send(DetailsReply {
            req_id,
            result: result.and_then(|cols| cols.ok_or(DetailsErr::Deleted)),
        });
    }
}

/// One request: connect if there is no live session, then read the relation's columns.
/// `Ok(None)` = the relation is gone; `Err` = the connect or the query failed.
fn fetch_columns(
    client: &mut Option<postgres::Client>,
    params: &ConnParams,
    stmt_timeout_ms: u64,
    schema: &str,
    name: &str,
) -> Result<Option<Vec<MetaCol>>, DetailsErr> {
    let session = match client {
        Some(session) => session,
        None => client.insert(
            connect_session_with_timeout(params, stmt_timeout_ms).map_err(DetailsErr::Other)?,
        ),
    };
    crate::catalog::object_columns(session, schema, name).map_err(|e| {
        let lower = e.to_lowercase();
        let timed_out = lower.contains("statement timeout")
            || lower.contains("canceling statement")
            || lower.contains("57014");
        if timed_out {
            DetailsErr::Timeout
        } else {
            DetailsErr::Other(e)
        }
    })
}
