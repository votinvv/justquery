//! The control connection: the app's one long-lived session to the active server, owned by its own
//! thread (never the UI's, so the frame can't block on it). It does two jobs:
//!   * **liveness** — a cheap ping every [`PING_EVERY`]; when the server is gone the thread reports
//!     [`ControlMsg::Lost`] once and exits, which turns the status-bar identity chip red;
//!   * **the kill switch** — a session that ignores its CancelRequest, or whose tab is going away
//!     mid-statement, is ended with `pg_terminate_backend` over this always-free connection
//!     ([`ControlHandle::terminate`]).
//!
//! The query tabs, the metadata scanner and the details fetcher each use their own connections.

use crate::connections::err_chain;
use eframe::egui;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// How often the control connection proves the server is still there.
const PING_EVERY: Duration = Duration::from_secs(15);

enum ControlCmd {
    Terminate(i32),
    /// Close the connection now and confirm on the enclosed channel (see
    /// [`ControlHandle::shutdown`]).
    Shutdown(Sender<()>),
}

/// What the control thread reports back (polled in the update loop).
pub(crate) enum ControlMsg {
    /// The control connection failed: the server is unreachable / restarted / killed the session.
    Lost(String),
}

/// App-side handle to the control thread. Dropping it closes the control connection — after the
/// thread has run every command already queued (the channel delivers them before it reports the
/// hang-up), so a `terminate` sent right before the drop still reaches the server.
pub(crate) struct ControlHandle {
    cmd: Sender<ControlCmd>,
    pub rx: Receiver<ControlMsg>,
}

impl ControlHandle {
    /// End backend `pid` with `pg_terminate_backend` (best effort; the caller's escalation
    /// abandons the session if even this doesn't settle it). A pid of 0 (unknown) is ignored.
    pub fn terminate(&self, pid: i32) {
        if pid > 0 {
            let _ = self.cmd.send(ControlCmd::Terminate(pid));
        }
    }

    /// Close the control connection and WAIT (at most `wait`) until the thread has run the
    /// queued commands and said goodbye to the server. For the app's exit: once `main` returns
    /// the process dies with every thread in it, so a `terminate` that is merely queued would
    /// never be sent — and the query it was meant to stop would keep running on the server.
    pub fn shutdown(self, wait: Duration) {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        if self.cmd.send(ControlCmd::Shutdown(done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(wait);
        }
    }
}

/// Hand the freshly opened control connection to its own thread. `ctx` wakes the (possibly idle)
/// UI when the connection is lost, so the red chip shows without waiting for input.
pub(crate) fn start(client: postgres::Client, ctx: egui::Context) -> ControlHandle {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let (msg_tx, msg_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || run(client, cmd_rx, msg_tx, ctx));
    ControlHandle {
        cmd: cmd_tx,
        rx: msg_rx,
    }
}

fn run(
    mut client: postgres::Client,
    cmd_rx: Receiver<ControlCmd>,
    msg_tx: Sender<ControlMsg>,
    ctx: egui::Context,
) {
    loop {
        match cmd_rx.recv_timeout(PING_EVERY) {
            Ok(ControlCmd::Terminate(pid)) => {
                let _ = client.execute("SELECT pg_terminate_backend($1)", &[&pid]);
                // more commands may be queued (an exit terminates several backends at once):
                // run them before spending a round-trip on the ping
                continue;
            }
            Ok(ControlCmd::Shutdown(done)) => {
                drop(client); // the graceful close (Terminate message) happens here
                let _ = done.send(());
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            // the handle was dropped (disconnect / reconnect): the client closes with the thread
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if let Err(e) = client.simple_query("SELECT 1") {
            let _ = msg_tx.send(ControlMsg::Lost(err_chain(&e)));
            ctx.request_repaint();
            return;
        }
    }
}
