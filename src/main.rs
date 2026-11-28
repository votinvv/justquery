#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! JustQuery — a native PostgreSQL IDE (silvery light theme). Live connections run over TLS on
//! background threads; each tab executes on its own session connection. The grid shows real
//! query results.
//!
//! `main.rs` holds the application state (`JustQueryApp`, `Tab`), the frame loop and the editor
//! host; the self-contained pieces live in sibling modules:
//!   - [`widgets`] — painted UI helpers; [`winchrome`] — the custom window chrome (the OS
//!     decorations are off)
//!   - [`codeeditor`] — the virtualized SQL editor (renders only visible lines; caret, selection,
//!     undo, kinetic scrolling); [`complete`] — F6 autocomplete + Smart Enter/Tab;
//!     [`highlight`] — the SQL syntax highlighter (per visible line)
//!   - [`connections`] — saved connections, the live connect, and per-tab query execution
//!   - [`metadata`] / [`meta_collector`] / [`meta_details`] / [`scan_tab`] — the
//!     Metadata Manager: shared object store, background scanner, on-demand columns, the scan label

use eframe::egui;
use egui::{Align, CornerRadius, Layout, Margin, RichText, Vec2};
use std::path::PathBuf;
use std::sync::Mutex;

mod about;
mod brand;
mod catalog;
mod chrome; // tab bar, status bar, island margins
mod codeeditor;
mod complete;
mod connections;
mod connections_ui;
mod control; // the control connection: liveness ping + kill switch
mod crypt;
mod dialog;
mod doc;
mod fileops;
mod find;
mod grid;
mod highlight;
mod icons;
mod kinetic;
mod meta_collector;
mod meta_details;
mod metadata;
mod proc; // background-process scaffold for a tab (search)
mod result; // the result-panel data model: rows, grids, sort
mod result_panel; // the bottom result panel
mod run; // the query run model, UI side
mod scan_tab; // the Scan tab: the metadata scanner's settings + activity log
pub(crate) use run::{PendingRun, RunMode, StreamCtl}; // the run model's types, at the root like `Tab`
#[cfg(test)]
mod sample; // demo data for the result-grid tests only (not shipped in the product)
mod search; // background document search → grid
mod settings;
mod settings_ui;
mod sqlentity; // SQL → result-tab label (the query's key entity; heuristic, first cut)
mod startup;
#[cfg(test)]
mod tests;
mod theme;
mod titlebar;
mod toolbar; // the main icon toolbar
mod vscroll;
mod widgets;
mod winchrome;

use connections::Connection;
use grid::GridSel;
use result::{
    disarm_lazy_grids, grid_widths, lazy_grid_by_stream, load_elapsed_before, panel_fetching,
    panel_lazy_fetching,
};
pub(crate) use result::{ResultSet, ResultTab, Row};
// All semantic colours + style metrics live in `theme`; re-export so the whole crate (and the
// custom-painted widgets via `crate::PANEL2`, …) can use them by name.
pub use theme::*;
use widgets::*;
use winchrome::*;

/// Last captured panic message (surfaced once in the error modal instead of crashing).
static LAST_PANIC: Mutex<Option<String>> = Mutex::new(None);

/// Semantic aliases over the JustQuery glyph font (`src/icons.rs`). Call sites keep their
/// action-named constants; the drawing language is the single authored set.
mod ic {
    use crate::icons;
    pub const NEW: &str = icons::NEW_QUERY;
    pub const OPEN: &str = icons::OPEN;
    pub const SAVE: &str = icons::SAVE;
    pub const CONNECT: &str = icons::PLUG; // the connection glyph (manager rows, connection tabs)
    pub const PLAY: &str = icons::RUN;
    pub const PLAY_MULTI: &str = icons::RUN_MULTI; // Execute in separate sessions
    pub const STOP: &str = icons::STOP;
    pub const FETCH_NEXT: &str = icons::CHEVRON_DOWN;
    pub const FETCH_ALL: &str = icons::CHEVRONS_DOWN;
    pub const REFRESH: &str = icons::REFRESH;
    pub const EXPAND: &str = icons::CHEVRONS_UP;
    pub const COLLAPSE: &str = icons::CHEVRONS_DOWN;
    pub const MANAGER: &str = icons::PANEL_LEFT;
    pub const META: &str = icons::PANEL_TREE;
    pub const SETTINGS: &str = icons::SETTINGS; // Settings Manager toggle + settings tabs
    pub const PLUS: &str = icons::PLUS;
    pub const SEARCH: &str = icons::FIND;
    // SCAN chip: ONE refresh glyph in every state — the COLOUR carries the state, not the glyph
    // (icons/README: "refresh — metadata dock: rescan; status scan"). Used by the About tab and the
    // collector indicator in the meta-manager modal.
    pub const SCAN: &str = icons::REFRESH;
    // Metadata tree disclosure markers
    pub const TREE_COLLAPSED: &str = icons::CHEVRON_RIGHT;
    pub const TREE_EXPANDED: &str = icons::CHEVRON_DOWN;
    // Metadata object-type icons
    pub const OBJ_TABLE: &str = icons::TABLE;
    pub const OBJ_VIEW: &str = icons::VIEW;
    pub const OBJ_MATVIEW: &str = icons::VIEW;
    pub const OBJ_SEQUENCE: &str = icons::SEQUENCE;
    pub const OBJ_FUNCTION: &str = icons::FUNCTION;
    pub const OBJ_OTHER: &str = icons::DATABASE;
    pub const DELETE: &str = icons::TRASH;
}

fn main() -> eframe::Result<()> {
    // Capture panics into LAST_PANIC so the UI can show them instead of dying.
    std::panic::set_hook(Box::new(|info| {
        let msg = info.to_string();
        if let Ok(mut g) = LAST_PANIC.lock() {
            *g = Some(msg);
        }
    }));

    // The window appears already full-size with no visible "unfolding" (see startup): created
    // hidden and pre-sized to the monitor work area; maximize/reveal happen after a short warmup.
    let viewport = startup::full_size_hidden_viewport(
        egui::ViewportBuilder::default()
            .with_title("JustQuery")
            .with_icon(std::sync::Arc::new(app_icon()))
            .with_min_inner_size(egui::vec2(1024.0, 600.0)),
    );
    #[allow(unused_mut)] // mutated on Windows only
    let mut options = eframe::NativeOptions {
        viewport,
        // wgpu, not glow: OpenGL 3.x is missing on bare VMs / RDP / driverless machines (a real
        // customer launch failure), while wgpu's DX12 path + WARP software fallback is part of
        // every Windows 10+ install. egui produces identical output on either backend.
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    // DX12 only on Windows. wgpu's default also initializes Vulkan, and merely enumerating Vulkan
    // adapters loads the vendor's Vulkan driver — an old Intel one (igvk64.dll 27.20.100.9416)
    // crashed with an access violation there, killing the app silently before any window existed.
    // DX12 + WARP covers every Windows 10+ machine (bare VMs included, which have no Vulkan driver
    // anyway). `WGPU_BACKEND=vulkan` still opts back in for diagnostics.
    #[cfg(windows)]
    {
        use eframe::{egui_wgpu, wgpu};
        let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
        setup.instance_descriptor.backends =
            wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12);
        options.wgpu_options.wgpu_setup = setup.into();
    }
    let run = move || {
        eframe::run_native(
            "JustQuery",
            options,
            Box::new(|cc| {
                theme::setup_fonts(&cc.egui_ctx);
                let settings = settings::Settings::load();
                // restore the persisted theme BEFORE the first frame so there's no light flash
                theme::set_theme(&cc.egui_ctx, settings.app_theme());
                let app = JustQueryApp {
                    connections: connections::load(), // restore saved connections
                    settings,
                    ..Default::default()
                };
                doc::cleanup_temp_dir(24 * 3600); // sweep orphaned doc temp files (older than a day)
                Ok(Box::new(app))
            }),
        )
    };

    // `run_native` can fail two ways before any window appears — both invisible in a release build
    // (no console; window subsystem). One is an Err from the wgpu backend when no usable graphics
    // adapter exists (should be rare now: DX12+WARP ship with Windows 10+); a panic during app
    // setup is the other. Catch both and surface a message box + log so a launch failure stops
    // being a silent "nothing happens" and tells us (and the user) the actual cause.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            report_startup_failure(&e.to_string());
            Err(e)
        }
        Err(_) => {
            let panic = LAST_PANIC.lock().ok().and_then(|g| g.clone());
            report_startup_failure(&format!(
                "Panicked during startup: {}",
                panic.as_deref().unwrap_or("(no message captured)")
            ));
            std::process::exit(1);
        }
    }
}

/// Surface a fatal startup failure (no window yet, no console in release): append the details to
/// `%APPDATA%\JustQuery\startup-error.log` and show a native message box. Best-effort throughout —
/// we are already on the failure path, so any further error is swallowed.
fn report_startup_failure(detail: &str) {
    let mut body = String::from("JustQuery couldn't start.\n\n");
    body.push_str(&format!("Error: {detail}\n"));
    if let Some(panic) = LAST_PANIC.lock().ok().and_then(|g| g.clone()) {
        // include the captured panic too, unless `detail` already is that panic
        if !detail.contains(&panic) {
            body.push_str(&format!("Panic: {panic}\n"));
        }
    }
    body.push_str(
        "\nThis is most often a graphics problem: JustQuery renders through DirectX 12 \
         (with a software fallback that ships with Windows 10 and later), so a failure here \
         usually means a very old or damaged Windows installation. Installing Windows updates \
         and the GPU vendor's driver usually fixes it.\n",
    );

    if let Some(path) = appdata_dir().map(|d| d.join("startup-error.log")) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "===== [{}] =====\n{body}", dialog::now_datetime());
        }
        body.push_str(&format!(
            "\nDetails were also written to:\n{}",
            path.display()
        ));
    }

    dialog::message_box("JustQuery — startup error", &body);
}

// ============================================================
// App settings (settings.json next to the connections store)
// ============================================================

/// `%APPDATA%\JustQuery` — the app's data root (settings, saved connections, the startup log).
pub(crate) fn appdata_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("JustQuery"))
}

/// Write `bytes` to `path` atomically: a sibling temp file, synced to disk, then renamed over the
/// target (creating the parent directory first). A crash mid-write leaves the previous file
/// intact instead of a truncated one.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })()
    .and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

// The preferences themselves (`settings.json`, one object per section) live in `settings.rs`;
// the Settings Manager dock and the section tabs in `settings_ui.rs`.

// ============================================================
// App icon (coral rounded square — matches the in-app logo)
// ============================================================
fn app_icon() -> egui::IconData {
    let size: usize = 64;
    let ss: u32 = 3;
    let s = size as f32;
    let margin = s * 0.06;
    let (x0, y0, x1, y1) = (margin, margin, s - margin, s - margin);
    let r = (x1 - x0) * 0.22;

    // The "JQ" monogram, matching brand::paint_logo: clay rounded square + a white "J" polyline + a
    // "Q" (ring + diagonal tail). Coordinates are normalised over the full square (×s).
    let n = |v: f32| v * s;
    let j_pts: [(f32, f32); 10] = [
        (0.27, 0.30),
        (0.46, 0.30),
        (0.43, 0.30),
        (0.43, 0.60),
        (0.43, 0.635),
        (0.415, 0.685),
        (0.375, 0.715),
        (0.325, 0.722),
        (0.275, 0.700),
        (0.255, 0.655),
    ];
    let j_hw = 0.092 * s * 0.5; // J stroke half-width
    let (qcx, qcy) = (n(0.66), n(0.50));
    let q_rad = 0.12 * s;
    let q_hw = 0.09 * s * 0.5; // ring stroke half-width
    let (tx0, ty0, tx1, ty1) = (n(0.685), n(0.585), n(0.795), n(0.715));
    let tail_hw = 0.092 * s * 0.5;

    let seg_d = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let (vx, vy) = (bx - ax, by - ay);
        let len2 = vx * vx + vy * vy;
        let t = if len2 > 0.0 {
            (((px - ax) * vx + (py - ay) * vy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (cx, cy) = (ax + t * vx, ay + t * vy);
        ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    };
    let on_glyph = |fx: f32, fy: f32| -> bool {
        for w in j_pts.windows(2) {
            if seg_d(fx, fy, n(w[0].0), n(w[0].1), n(w[1].0), n(w[1].1)) <= j_hw {
                return true;
            }
        }
        let dr = ((fx - qcx).powi(2) + (fy - qcy).powi(2)).sqrt();
        if (dr - q_rad).abs() <= q_hw {
            return true;
        }
        seg_d(fx, fy, tx0, ty0, tx1, ty1) <= tail_hw
    };

    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let mut sq_acc = 0u32; // subsamples inside the rounded square
            let mut wh_acc = 0u32; // subsamples on a white glyph stroke (within the square)
            for sy in 0..ss {
                let fy = y as f32 + (sy as f32 + 0.5) / ss as f32;
                for sx in 0..ss {
                    let fx = x as f32 + (sx as f32 + 0.5) / ss as f32;
                    let cx = fx.clamp(x0 + r, x1 - r);
                    let cy = fy.clamp(y0 + r, y1 - r);
                    let (dx, dy) = (fx - cx, fy - cy);
                    if dx * dx + dy * dy <= r * r {
                        sq_acc += 1;
                        if on_glyph(fx, fy) {
                            wh_acc += 1;
                        }
                    }
                }
            }
            let tot = (ss * ss) as f32;
            let a = (255.0 * sq_acc as f32 / tot) as u8;
            let wf = if sq_acc > 0 {
                wh_acc as f32 / sq_acc as f32
            } else {
                0.0
            };
            let blend = |clay: f32| (clay * (1.0 - wf) + 255.0 * wf) as u8;
            let i = (y * size + x) * 4;
            rgba[i] = blend(0xC9 as f32);
            rgba[i + 1] = blend(0x64 as f32);
            rgba[i + 2] = blend(0x42 as f32);
            rgba[i + 3] = a;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

/// Polling cadence for the background channels in the update loop: while a worker hasn't answered
/// yet we repaint at this delay (~10 Hz) instead of pinning max FPS. One constant for every poll
/// site (exec / test / connect / proc / file-load).
pub(crate) const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// How long the exit waits for the control connection to end the working backends and close
/// (see `on_exit`). The work is a few round-trips; the cap only matters for a dead server.
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Ask egui to repaint after [`POLL_INTERVAL`] — the standard "still waiting on a background reply"
/// tail of a poll loop. Takes `&Context` (not `&Ui`) so it can be called from methods that only have ctx.
pub(crate) fn request_poll(ctx: &egui::Context) {
    ctx.request_repaint_after(POLL_INTERVAL);
}

/// An integer with digit-group separators (narrow no-break space) — for finding / match counters.
fn fmt_thousands(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(*ch as char);
    }
    out
}

// ============================================================
// App state
// ============================================================
/// A pending confirmation. Tabs are named by their stable `Tab::id`, never by index — the tab
/// strip can change (a tab closes, tabs reorder) while the prompt is up.
#[derive(Clone, PartialEq)]
enum ConfirmAction {
    ExitApp,
    CloseTab(u64),
    DeleteConnections(Vec<u64>),
    /// A fetch-to-end paused at its 100 MB raw-data budget on tab `id`'s stream `s` — Continue
    /// fetches that stream to the very end with no budget ([`connections::FetchCmd::Rest`]);
    /// Cancel keeps the stream parked with the fetch buttons armed.
    FetchRest(u64, u32),
    /// Tab `id`'s query ignored 5 s of CancelRequests — offer `pg_terminate_backend` (kills the
    /// session; its state is lost and the next run reconnects). Cancel keeps waiting.
    ForceStop(u64),
}

/// What to do once the "running queries / uncommitted work" prompt is resolved by killing it.
#[derive(Clone, Copy, PartialEq)]
enum PendingConn {
    Connect,
    Disconnect,
}

/// Which manager occupies the left dock. Only one shows at a time (one active toolbar button);
/// `left_panel == None` means the dock is closed.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum LeftPanel {
    Connections,
    Metadata,
    Settings,
}

/// Placeholder incremental-fetch page size for a tab that has never run; the live value (the panel
/// auto-size and the first page) is `settings.results.default_rows`.
const DEFAULT_RESULT_ROWS: usize = 10;

/// A tab's document: loading in the background or ready. `Detached` — temporarily taken by the editor.
pub(crate) enum TabDoc {
    Loading {
        rx: std::sync::mpsc::Receiver<doc::LoadMsg>,
        progress: u8,
    },
    Ready(Box<doc::Document>),
    Detached,
}

/// What kind of tab this is — the single source of truth, a flat list. The SQL editor, a
/// connection-settings form, an object-metadata view, and the two singleton pages (About,
/// Scan). The Connection / Meta variants carry their own payload (no separate option fields).
enum TabKind {
    Sql,
    Connection(Connection),
    Meta(metadata::MetaObject),
    About,
    /// The metadata-scan controls (enable/disable/apply, interval/budget, monitored schemas, log).
    /// Opened from the status-bar `scan` chip; a singleton. (The live control-connection view lives
    /// on the active connection's settings tab, not a separate page.)
    Scan,
    /// One section of the app preferences, opened from the Settings Manager; a singleton per
    /// section. Its edits live in `Tab::settings_draft` (see `settings_ui`).
    Settings(settings::Section),
}

/// One tab. Most are SQL text editors; the `kind` discriminates the connection-settings form,
/// the metadata view and the About/Scan pages. The editor state fields (`doc`, `editor`, `lex_cache`,
/// `panel`, …) are kept flat and are simply unused by the non-editor kinds.
struct Tab {
    id: u64, // stable id → egui remembers caret + scroll per tab
    title: String,
    doc: TabDoc,           // the text lives in the document model (piece table + mmap)
    kind: TabKind,         // SQL / Connection / Meta / About / Scan — the tab's type
    path: Option<PathBuf>, // backing file (.sql), if opened from / saved to disk
    // a settings tab's draft (the section is in `kind`): `*` = its section differs from App::settings
    settings_draft: Option<settings::Settings>,
    // ---- the single bottom result panel: SQL grids, status/errors, search results ----
    // Run (SQL Execute) clears the list; Search adds a sheet.
    panel: Vec<ResultTab>,
    panel_active: usize,          // index of the active sheet in `panel`
    result_height: f32,           // result-panel height lives with the tab, not globally
    result_height_user_set: bool, // the user dragged the panel size → stop auto-sizing it to fit 10 rows
    result_maximized: bool,       // result panel maximized — also per-tab, not shared
    // whole rows that fit in THIS tab's result grid, captured on each render. Drives the preview
    // size of every statement + the incremental-fetch page; per-tab so each tab remembers its own panel
    // capacity. 0 until its grid has rendered once (then DEFAULT_RESULT_ROWS is assumed).
    last_visible_rows: usize,
    // The first-page row count captured when the current run was launched. `Fetch next` pulls
    // exactly this many EVERY time — a stable page size that does NOT drift when the panel is
    // resized after the run (unlike last_visible_rows, which recomputes per-frame).
    fetch_page: usize,
    running: bool, // a query is executing on this tab's session connection
    // this tab's own session connection (None until the first query is run on it; kept open
    // afterwards so SET / temp tables / prepared statements persist between queries). It is
    // checked out into the worker thread while a query runs.
    client: Option<postgres::Client>,
    exec_rx: Option<std::sync::mpsc::Receiver<connections::ExecMsg>>, // in-flight query stream for this tab
    exec_cancel: Option<postgres::CancelToken>, // out-of-band Stop for this tab's query
    exec_start: Option<std::time::Instant>,     // query timer for this tab
    // ---- status model (tab glyphs / live timer) ----
    executing: bool, // the INITIAL run is in flight: gates the editor spinner + live timer. An incremental fetch
    // re-sets `running` but NOT this, so the editor timer doesn't re-tick on fetch.
    stop_requested: bool, // a Stop while executing → render the cancel as a RED "Query cancelled" result
    // (a fetch-phase Stop is a pause instead; this flag is cleared at the execution→fetch transition)
    // ---- Stop escalation (the query ignores the cancel) ----
    backend_pid: i32, // session backend PID (from `Ready`) — the force-stop terminate target; 0 = unknown
    stop_since: Option<std::time::Instant>, // first Stop click of this run — drives the 5 s auto-refire window
    last_cancel_shot: Option<std::time::Instant>, // last (re-)fired CancelRequest of that window
    force_stop_at: Option<std::time::Instant>, // force-stop confirmed → terminate fired; abandon after 3 s
    run_stmt_count: usize, // statements in the current run → a spinner tab for each not-yet-produced one
    run_labels: Vec<String>, // per-statement entity labels of the current run → named placeholder tabs
    // ---- lazy stream control: parked COPY streams, fetched on demand ----
    // Every live lazy stream of the current run: its command channel + lightning-pause flag,
    // registered as each `LazyBegin` lands (the session run parks exactly one — stream 0; a
    // multisession run one per parked statement). Fetch commands route by the ACTIVE sheet's
    // stream id; a new run / idle timeout / disconnect closes them all at once.
    streams: Vec<StreamCtl>,
    last_fetch: Option<std::time::Instant>, // last fetch / grid interaction (drives the idle timeout)
    // A run (Execute/Refresh) issued while a lazy stream is still open is deferred here; it fires once
    // the worker returns the session connection via `Done` (so the new run reuses the same session).
    pending_exec: Option<PendingRun>,
    // Some(i) while a single-result Refresh is in flight → the streamed Result replaces
    // panel[i] in place instead of being appended
    refresh_idx: Option<usize>,
    // ---- run mode (how this tab's current/last run executed) ----
    exec_mode: RunMode, // the mode the current run was launched in (see [`JustQueryApp::run_mode`])
    batch_done: bool, // multisession: the coordinator's start phase ended (only streams may remain)
    // ---- connection-page undo (Ctrl+Z / Ctrl+Shift+Z over the WHOLE form, not per field) ----
    conn_undo: Vec<Connection>, // form snapshots; only the six form fields are ever restored
    conn_redo: Vec<Connection>,
    conn_session: Option<(usize, Connection)>, // field in focus + its value at focus (one undo step per session)
    editor: codeeditor::EditorState,           // caret / selection / scroll for the SQL editor
    lex_cache: codeeditor::LexCache,           // highlight states at line boundaries
    /// Search-match highlight: line → [(column, length in characters)].
    search_hl: std::collections::HashMap<usize, Vec<(usize, usize)>>,
    /// Editor jump/selection (anchor, caret) on the next frame (0-based).
    pending_goto: Option<(doc::Pos, doc::Pos)>,
    // ---- background processes ----
    /// The tab's current background process (search); at most one.
    proc: Option<proc::RunningProc>,
    /// The `panel` sheet the current process appends search matches into.
    proc_target: Option<usize>,
    /// This tab's process execution status for the status bar: (text, error?). Bound to the editor
    /// tab, not to a result sheet (SQL run / Find).
    proc_status: Option<(String, bool)>,
}

impl Tab {
    fn new(id: u64, title: String) -> Self {
        Self {
            id,
            title,
            doc: TabDoc::Ready(Box::new(doc::Document::new_empty())),
            kind: TabKind::Sql,
            path: None,
            settings_draft: None,
            panel: Vec::new(),
            panel_active: 0,
            result_height: 300.0,
            result_height_user_set: false,
            result_maximized: false,
            last_visible_rows: 0,
            fetch_page: DEFAULT_RESULT_ROWS,
            running: false,
            client: None,
            exec_rx: None,
            exec_cancel: None,
            exec_start: None,
            executing: false,
            stop_requested: false,
            backend_pid: 0,
            stop_since: None,
            last_cancel_shot: None,
            force_stop_at: None,
            run_stmt_count: 0,
            run_labels: Vec::new(),
            streams: Vec::new(),
            last_fetch: None,
            pending_exec: None,
            refresh_idx: None,
            exec_mode: RunMode::Session,
            batch_done: false,
            conn_undo: Vec::new(),
            conn_redo: Vec::new(),
            conn_session: None,
            editor: codeeditor::EditorState::default(),
            lex_cache: codeeditor::LexCache::default(),
            search_hl: std::collections::HashMap::new(),
            pending_goto: None,
            proc: None,
            proc_target: None,
            proc_status: None,
        }
    }

    /// The active result panel sheet, if any.
    fn cur_panel(&self) -> Option<&ResultTab> {
        self.panel
            .get(self.panel_active.min(self.panel.len().saturating_sub(1)))
    }
    /// The active result panel sheet as a data grid (None for a Find sheet or empty panel).
    fn cur_data(&self) -> Option<&ResultSet> {
        match self.cur_panel()? {
            ResultTab::Data(rs) => Some(rs),
            ResultTab::Find(_) => None,
        }
    }
    /// The panel is shown while a query runs, while a process runs, or whenever it holds a sheet.
    fn panel_visible(&self) -> bool {
        self.running || self.proc.is_some() || !self.panel.is_empty()
    }

    /// This tab's leading mark in the editor tab strip: a neutral tab-kind glyph (+ a spinner while a
    /// SQL run is in flight). The run outcome is shown on the **result** tabs (whole-pill colour), not
    /// on the editor glyph.
    fn editor_mark(&self) -> widgets::TabMark {
        let glyph = match &self.kind {
            TabKind::Sql => ic::NEW,
            TabKind::Connection(_) => ic::CONNECT,
            TabKind::Meta(_) => ic::META,
            TabKind::About => ic::SCAN,
            TabKind::Scan => ic::SCAN,
            TabKind::Settings(_) => ic::SETTINGS,
        };
        let spinning = matches!(self.kind, TabKind::Sql) && self.executing;
        widgets::TabMark {
            spinning,
            glyph,
            tint: None,
        }
    }

    /// This tab's editor-strip label: `title *` (the unsaved marker). `unsaved` is supplied by the
    /// caller (`App::tab_unsaved`) rather than read from `dirty()` here, so the Scan tab — whose
    /// "unsaved" state lives in `App`, not the `Tab` — gets a `*` too. The run timer now lives in
    /// the status bar, not the tab title; the spinner still marks a running tab.
    fn editor_tab_label(&self, unsaved: bool) -> String {
        if unsaved {
            format!("{} *", self.title)
        } else {
            self.title.clone()
        }
    }
    /// Drop every result sheet (Run starts fresh; closing the panel clears it).
    fn clear_panel(&mut self) {
        self.panel.clear();
        self.panel_active = 0;
    }

    /// Land a streamed result sheet: a single-result Refresh (`refresh_idx` targets an existing
    /// data sheet) replaces that grid in place, keeping its title and scroll; otherwise the sheet
    /// is appended. Shared by `ExecMsg::Result` and `ExecMsg::LazyBegin`.
    fn land_result(&mut self, mut rs: ResultSet) {
        let refreshed = self.refresh_idx.and_then(|i| self.panel.get_mut(i));
        if let Some(ResultTab::Data(old)) = refreshed {
            rs.title = std::mem::take(&mut old.title);
            rs.scroll = old.scroll;
            *old = rs;
        } else {
            self.panel.push(ResultTab::Data(rs));
        }
    }
    /// Append a result sheet and make it active; returns its index.
    fn push_panel(&mut self, sheet: ResultTab) -> usize {
        self.panel.push(sheet);
        self.panel_active = self.panel.len() - 1;
        self.panel_active
    }

    /// Insert or replace the single Find sheet (a re-run replaces it, never piles up).
    /// Makes it active; returns its index.
    fn upsert_find_sheet(&mut self, res: proc::Results) -> usize {
        let at = self
            .panel
            .iter()
            .position(|s| matches!(s, ResultTab::Find(_)));
        match at {
            Some(i) => {
                self.panel[i] = ResultTab::Find(res);
                self.panel_active = i;
                i
            }
            None => self.push_panel(ResultTab::Find(res)),
        }
    }

    /// True for an ordinary text-editor tab (SQL) — i.e. not a connection-settings,
    /// metadata, About or Scan tab. Used to gate Ln/Col, Save, find, the editor toolbar.
    fn is_editor(&self) -> bool {
        matches!(self.kind, TabKind::Sql)
    }

    /// The connection this tab edits, if it is a connection-settings tab (else `None`).
    fn conn(&self) -> Option<&Connection> {
        if let TabKind::Connection(c) = &self.kind {
            Some(c)
        } else {
            None
        }
    }
    fn conn_mut(&mut self) -> Option<&mut Connection> {
        if let TabKind::Connection(c) = &mut self.kind {
            Some(c)
        } else {
            None
        }
    }
    /// The object this tab views, if it is a metadata tab (else `None`).
    fn meta(&self) -> Option<&metadata::MetaObject> {
        if let TabKind::Meta(m) = &self.kind {
            Some(m)
        } else {
            None
        }
    }
    fn meta_mut(&mut self) -> Option<&mut metadata::MetaObject> {
        if let TabKind::Meta(m) = &mut self.kind {
            Some(m)
        } else {
            None
        }
    }

    pub fn doc_mut(&mut self) -> Option<&mut doc::Document> {
        match &mut self.doc {
            TabDoc::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// Temporarily take the document (for code_editor, to avoid conflicting with &mut self).
    pub fn take_doc(&mut self) -> Option<Box<doc::Document>> {
        match std::mem::replace(&mut self.doc, TabDoc::Detached) {
            TabDoc::Ready(d) => Some(d),
            other => {
                self.doc = other;
                None
            }
        }
    }

    pub fn put_doc(&mut self, d: Box<doc::Document>) {
        self.doc = TabDoc::Ready(d);
    }

    /// Unsaved changes in the tab's DOCUMENT. A connection form, the Scan page and a settings
    /// section keep their pending state elsewhere — see `App::tab_unsaved`.
    fn dirty(&self) -> bool {
        matches!(&self.doc, TabDoc::Ready(d) if d.modified())
    }

    // ---- SQL editor edit ops (Edit menu) — operate on this tab's document + editor state ----
    fn ed_undo(&mut self) -> bool {
        let Tab {
            doc, editor: ed, ..
        } = self;
        match doc {
            TabDoc::Ready(d) => ed.undo_op(d),
            _ => false,
        }
    }
    fn ed_redo(&mut self) -> bool {
        let Tab {
            doc, editor: ed, ..
        } = self;
        match doc {
            TabDoc::Ready(d) => ed.redo_op(d),
            _ => false,
        }
    }
    /// The full text of the SQL buffer (for execution). None — the document is busy/huge.
    fn full_sql(&mut self) -> Option<String> {
        let Tab { doc, .. } = self;
        let TabDoc::Ready(d) = doc else { return None };
        let last = d.line_count() - 1;
        let e = d.line_length(last);
        d.get_text_range((0, 0), (last, e)).ok()
    }
}

/// Result of the background control-session connect: `(client, backend_pid, ssl)` or an error string.
type ConnectResult = Result<(postgres::Client, Option<i32>, Option<bool>), String>;

/// The control connection as the Session block of the active connection's settings tab shows
/// it: captured once at connect time. It outlives a LOST connection — the page then still says
/// which session it was, next to the reason — and goes on disconnect; a reconnect replaces it
/// (a new session has a new pid).
pub(crate) struct SessionInfo {
    /// `host:port` the session is connected to.
    pub(crate) server: String,
    pub(crate) database: String,
    pub(crate) user: String,
    /// Backend pid of the control connection — the always-free kill switch (`None`: the probe failed).
    pub(crate) pid: Option<i32>,
    /// Whether the control connection runs over TLS (`None`: the probe failed).
    pub(crate) ssl: Option<bool>,
    /// Wall-clock start as "HH:MM:SS" (absolute, via `dialog::now_hms()` — no chrono dependency).
    pub(crate) since: String,
}

struct JustQueryApp {
    // saved connections + dialogs
    connections: Vec<Connection>,
    active_label: String, // the active connection's name — shown in the status-bar chip while connected
    conn_lost: Option<String>, // the active connection dropped: why (the chip turns red); None = fine
    window_title: String,      // last OS window title we pushed (avoid re-sending every frame)
    left_panel: Option<LeftPanel>, // which manager occupies the left dock (None = closed)
    settings: settings::Settings, // app-wide preferences (settings.json) — the LIVE values
    settings_sel: Option<settings::Section>, // the Settings Manager's selected row
    conn_sel: Vec<u64>,        // selected connection ids (left-click; Ctrl/Shift multi-select)
    conn_anchor: Option<usize>, // Shift-range anchor into the connection list
    // ---- Metadata Manager ----
    collector: Option<meta_collector::CollectorHandle>, // background object-list scanner
    details: Option<meta_details::DetailsHandle>,       // on-demand attribute fetcher
    meta_store: std::sync::Arc<metadata::SharedStore>, // live store shared with the collector thread
    meta_view: metadata::MetaStore,                    // displayed snapshot (refreshed on demand)
    meta_view_gen: u64,                                // store generation captured in meta_view
    collector_status: metadata::CollectorStatus,
    collector_log: std::collections::VecDeque<metadata::LogLine>,
    meta_schema_sel: Option<String>, // schema picked in the panel dropdown
    meta_folders_open: std::collections::HashSet<String>, // expanded type folders (per schema/label)
    meta_obj_sel: Vec<String>, // selected object keys "schema/kind/name" (Ctrl/Shift multi-select)
    meta_obj_anchor: Option<usize>, // Shift-range anchor into the visible object list
    meta_req_seq: u64,         // correlates details requests ↔ replies
    last_activity_ping: Option<std::time::Instant>, // throttle for the scanner activity ping
    pending_meta_settings: Option<metadata::CollectorSettings>, // captured at Connect, used on success
    active_conn_id: Option<u64>, // connected connection's id (for settings persist)
    scan_draft: metadata::ScanDraft, // the Scan tab's staged settings (pushed on Apply)
    // the Scan tab's schema picker selection: the highlighted rows + a Shift-range anchor, per pane
    meta_sel_avail: Vec<String>,
    meta_sel_mon: Vec<String>,
    meta_anchor_avail: Option<usize>,
    meta_anchor_mon: Option<usize>,
    // tabs — each carries its own editor text and result state
    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: u64,
    caret_line: usize,
    caret_col: usize,
    focus_editor: bool,
    // result / connection
    connected: bool,
    control: Option<control::ControlHandle>, // the control connection's thread (liveness + kill switch)
    session_info: Option<SessionInfo>, // the control connection's live attributes (the Session block)
    // in-flight main connect (background thread) → Ok((client, pid, ssl)) / Err(message)
    connect_rx: Option<std::sync::mpsc::Receiver<ConnectResult>>,
    connect_started: Option<std::time::Instant>, // when the attempt began (its deadline)
    pending_label: String, // "user@db" to show once the in-flight connect succeeds
    pending_conn_id: Option<u64>, // the in-flight connect's target connection id
    pending_params: Option<connections::ConnParams>, // the in-flight connect's resolved credentials
    // the connection page's form values staged while a "kill running work?" prompt is up — the
    // "Kill & connect" branch of the busy modal connects to THIS (not the saved store's copy)
    pending_connect: Option<Connection>,
    busy_prompt: Option<PendingConn>, // connect/disconnect waiting on a "kill running work?" prompt
    // resolved credentials of the active connection, applied when its connect succeeds. The control connection
    // is the control connection; each tab opens its OWN session connection (lazily, on first run)
    // from these params so tabs execute independently and keep session state between queries.
    conn_params: Option<connections::ConnParams>,
    grid_sel: Option<GridSel>, // cell selection in the active result grid (for copy)
    grid_rows: std::collections::BTreeSet<usize>, // whole-row selection (visible indices) via the # gutter
    grid_row_anchor: Option<usize>, // anchor row for Alt range-extend of the row selection
    grid_sel_tab: Option<u64>,      // the tab (stable id) the grid selection above was made on
    // window
    startup_frame: u8, // 0..: maximize first, then reveal the window (hidden until full-size)
    confirm: Option<ConfirmAction>,
    disconnect_confirm: bool, // the plug toggle asked to disconnect — confirm modal is up
    allow_close: bool,
    last_panic: Option<String>, // last caught panic message — a latch to surface it once in the error modal
    error_modal: Option<String>, // operation errors go to a modal, not the status bar
    test_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>, // in-flight Test Connection
    test_result: Option<Result<String, String>>, // Test Connection outcome → modal
    editor_rect: egui::Rect,    // sheet rect of the editor (to anchor the find bar)
    // search bar (Ctrl+F): Enter launches a background search → results grid (proc/start_search)
    find_open: bool,
    find_query: String,
    find_focus: bool,   // request focus into the find field next frame
    tab_scroll: f32,    // pending horizontal scroll for the editor tab strip
    tab_overflow: bool, // editor tabs don't fit → show the ‹ › scroll buttons
    // last active-tab index the strip scrolled to view. When `active_tab` changes for any reason
    // OTHER than a click on a visible pill (open / new / from a manager / Ctrl-Tab), it won't match
    // → the strip scrolls the now-active pill into view so its header is visible even when the row
    // overflows. A pill click keeps them in sync (the clicked pill is already visible), so clicks
    // never tug the row.
    tab_last_active: usize,
    // last tab-strip viewport width. When it shrinks (the dock opens/resizes, or the window
    // resizes) the active pill can be pushed off the right edge, so a change here also scrolls it
    // back into view — the leading tabs slide out of sight ("under" the dock) instead.
    tab_last_view_w: f32,
    autocomplete: complete::Autocomplete, // F6 completion popup state
    // virtualized editor: per-line highlight galley cache (keyed by line content)
    line_cache: codeeditor::LineCache,
    // theme the previous frame was painted with — detects a live theme switch so the galley
    // cache can be dropped on the FIRST frame of the new theme (see update_inner)
    painted_theme: theme::AppTheme,
    // custom kinetic scrolling for the trackpad (Windows delivers flick inertia as one delayed
    // lump — we ignore it and run our own momentum from the finger-lift velocity instead)
    kinetic: kinetic::KineticScroll,
    focus_grace: u8, // frames to keep re-grabbing editor focus after new/open (survive click-clear)
    prev_focused: bool, // viewport focus last frame (edge-detect alt-tab return in raw_input_hook)
    last_pointer: Option<egui::Pos2>, // last valid cursor pos, re-seeded on focus regain
    egui_ctx: Option<egui::Context>, // the UI context (set on the first frame) — handed to
                     // background workers so a message of theirs wakes the UI instead of the UI polling them
}

impl Default for JustQueryApp {
    fn default() -> Self {
        Self {
            connections: Vec::new(), // loaded from disk in main()
            active_label: String::new(),
            conn_lost: None,
            window_title: String::new(),
            left_panel: None,
            settings: settings::Settings::default(), // loaded from disk in main()
            settings_sel: None,
            conn_sel: Vec::new(),
            conn_anchor: None,
            collector: None,
            details: None,
            meta_store: std::sync::Arc::new(metadata::SharedStore::default()),
            meta_view: metadata::MetaStore::default(),
            meta_view_gen: 0,
            collector_status: metadata::CollectorStatus::default(),
            collector_log: std::collections::VecDeque::new(),
            meta_schema_sel: None,
            meta_folders_open: std::collections::HashSet::new(),
            meta_obj_sel: Vec::new(),
            meta_obj_anchor: None,
            meta_req_seq: 0,
            last_activity_ping: None,
            pending_meta_settings: None,
            active_conn_id: None,
            scan_draft: metadata::ScanDraft::default(),
            meta_sel_avail: Vec::new(),
            meta_sel_mon: Vec::new(),
            meta_anchor_avail: None,
            meta_anchor_mon: None,
            tabs: vec![],
            active_tab: 0,
            next_tab_id: 0,
            caret_line: 1,
            caret_col: 1,
            focus_editor: false,
            connected: false,
            control: None,
            session_info: None,
            connect_rx: None,
            connect_started: None,
            pending_label: String::new(),
            pending_conn_id: None,
            pending_params: None,
            pending_connect: None,
            busy_prompt: None,
            conn_params: None,
            grid_sel: None,
            grid_rows: std::collections::BTreeSet::new(),
            grid_row_anchor: None,
            grid_sel_tab: None,
            startup_frame: 0,
            confirm: None,
            disconnect_confirm: false,
            allow_close: false,
            last_panic: None,
            error_modal: None,
            test_rx: None,
            test_result: None,
            editor_rect: egui::Rect::ZERO,
            find_open: false,
            find_query: String::new(),
            find_focus: false,
            tab_scroll: 0.0,
            tab_overflow: false,
            tab_last_active: 0,
            tab_last_view_w: 0.0,
            autocomplete: complete::Autocomplete::default(),
            line_cache: codeeditor::LineCache::default(),
            painted_theme: theme::current_theme(),
            kinetic: kinetic::KineticScroll::default(),
            focus_grace: 0,
            prev_focused: true,
            last_pointer: None,
            egui_ctx: None,
        }
    }
}

impl JustQueryApp {
    fn cur(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab)
    }
    fn cur_mut(&mut self) -> Option<&mut Tab> {
        let a = self.active_tab;
        self.tabs.get_mut(a)
    }
    /// The selected text in the active SQL editor plus its 0-based start line (to offset
    /// per-statement source lines when only a selection is executed/validated).
    fn editor_selection_lined(&mut self) -> Option<(String, usize)> {
        let i = self.active_tab;
        let t = self.tabs.get_mut(i)?;
        if !t.is_editor() {
            return None;
        }
        let Tab {
            doc, editor: ed, ..
        } = t;
        let TabDoc::Ready(d) = doc else { return None };
        if !ed.has_sel() {
            return None;
        }
        let text = ed.selection_text(d).ok()?;
        Some((text, ed.sel_start_line()))
    }
    /// The active result sheet as a data grid (None on a Find sheet / empty panel).
    fn cur_data(&self) -> Option<&ResultSet> {
        self.cur().and_then(|t| t.cur_data())
    }
    /// True when the active tab is a text editor (SQL; not a connection / metadata tab).
    fn is_editor_tab(&self) -> bool {
        self.cur().is_some_and(|t| t.is_editor())
    }
    /// True when the active tab is a SQL editor specifically (gates Execute / autocomplete).
    fn is_sql_tab(&self) -> bool {
        self.cur().is_some_and(|t| matches!(t.kind, TabKind::Sql))
    }
    /// True when the active tab is a connection-settings form.
    fn is_connection_tab(&self) -> bool {
        self.cur()
            .is_some_and(|t| matches!(t.kind, TabKind::Connection(_)))
    }
    /// True when the active tab is an object-metadata view.
    fn is_meta_tab(&self) -> bool {
        self.cur()
            .is_some_and(|t| matches!(t.kind, TabKind::Meta(_)))
    }
    /// True when the active tab is the About page.
    fn is_about_tab(&self) -> bool {
        self.cur().is_some_and(|t| matches!(t.kind, TabKind::About))
    }
    /// True when the active tab is the Scan page (the metadata-collector controls).
    fn is_scan_tab(&self) -> bool {
        self.cur().is_some_and(|t| matches!(t.kind, TabKind::Scan))
    }
    /// True when the active tab is a settings section page.
    pub(crate) fn is_settings_tab(&self) -> bool {
        self.cur()
            .is_some_and(|t| matches!(t.kind, TabKind::Settings(_)))
    }
    /// True when the active tab is the settings page of the connection that is LIVE right now —
    /// the page whose two verbs are Execute = (re)connect and Stop = Disconnect. Other connection
    /// pages (a different, non-active connection) offer neither.
    fn conn_page_is_active(&self) -> bool {
        self.connected
            && self.is_connection_tab()
            && self.active_conn_id == self.cur().and_then(|t| t.conn().map(|c| c.id))
    }

    /// True when the active tab has UNSAVED work to save — Save (toolbar / menu / Ctrl+S) is dimmed
    /// otherwise, so it never offers to save a tab with no pending changes. By kind: SQL → the
    /// document is modified, OR the tab has no backing file yet (Save routes to Save As, so even an
    /// empty new tab can be saved as an empty file); Connection → the form differs from the saved list;
    /// Scan → there are staged settings to Apply; Settings → the draft differs from the live
    /// section. Meta / About have nothing to save.
    fn can_save(&self) -> bool {
        let Some(t) = self.cur() else { return false };
        match &t.kind {
            TabKind::Sql => t.dirty() || t.path.is_none(),
            TabKind::Connection(_) => self.conn_unsaved(t),
            TabKind::Scan => self.can_apply_scan(),
            TabKind::Settings(_) => self.settings_unsaved(t),
            TabKind::Meta(_) | TabKind::About => false,
        }
    }

    /// True when tab `i` has unsaved work: the document / form dirty flag (`Tab::dirty`), OR — for
    /// the Scan tab, whose pending state lives in `App` not the `Tab` — staged scan settings not yet
    /// applied, OR a settings draft that differs from the live values. Drives the `*` strip marker,
    /// the close-confirm and the quit-confirm, so a tab with a lit Save isn't closed silently.
    fn tab_unsaved(&self, i: usize) -> bool {
        self.tabs.get(i).is_some_and(|t| {
            t.dirty()
                || (matches!(t.kind, TabKind::Scan) && self.can_apply_scan())
                || self.settings_unsaved(t)
                || self.conn_unsaved(t)
        })
    }

    /// True when the active tab has a "Save As" target: a text editor whose document is loaded
    /// (SQL → save to a new file). Every other page has none → the toolbar slot is dimmed.
    fn can_save_as(&self) -> bool {
        self.cur()
            .is_some_and(|t| t.is_editor() && matches!(t.doc, TabDoc::Ready(_)))
    }

    /// The current index of the tab with stable id `id` (it moves as tabs close / reorder).
    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Append a tab of `kind` titled `title`, make it active and hand it back for the caller to
    /// finish (a backing file, a loading document, a settings draft). THE one place a tab is
    /// created and its stable id handed out.
    fn push_tab(&mut self, title: String, kind: TabKind) -> &mut Tab {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id, title);
        tab.kind = kind;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        &mut self.tabs[self.active_tab]
    }

    /// Make the first tab matching `is_wanted` the active one; `false` when there is none — the
    /// "already open? just switch to it" half of every singleton-tab opener.
    fn select_tab(&mut self, is_wanted: impl Fn(&Tab) -> bool) -> bool {
        match self.tabs.iter().position(is_wanted) {
            Some(i) => {
                self.active_tab = i;
                true
            }
            None => false,
        }
    }

    fn new_tab(&mut self) {
        self.push_tab("Untitled".to_owned(), TabKind::Sql);
        self.focus_editor = true; // focus the editor with the caret at the start
        self.caret_line = 1;
        self.caret_col = 1;
    }

    /// Open (or re-select) the ACTIVE connection's settings tab — the status-bar identity chip links
    /// here. That page shows the live Session block and locks the connection's fields (it is the
    /// connection whose `id` == [`Self::active_conn_id`]). Does nothing if there is no active
    /// connection or it's no longer in the saved list.
    pub(crate) fn open_active_conn_tab(&mut self) {
        if let Some(id) = self.active_conn_id
            && let Some(conn) = self.connections.iter().find(|c| c.id == id).cloned()
        {
            self.open_conn_tab(conn);
        }
    }

    /// Open the Scan (metadata collector) tab. At most one exists: if it's already open this just
    /// re-selects it — **keeping any staged, unapplied edits** (re-selecting must not discard work,
    /// like a normal editor tab keeps its buffer). Only a freshly-created tab syncs the staged
    /// settings from the active connection (so the body opens showing what's actually persisted).
    pub(crate) fn open_scan(&mut self) {
        if self.select_tab(|t| matches!(t.kind, TabKind::Scan)) {
            return;
        }
        self.reload_scan_draft(); // fresh tab → show what's persisted on the active connection
        self.push_tab("Scan".to_owned(), TabKind::Scan);
    }

    fn request_close_tab(&mut self, i: usize) {
        if self.tab_unsaved(i) {
            self.confirm = Some(ConfirmAction::CloseTab(self.tabs[i].id));
        } else {
            self.close_tab(i);
        }
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        // cancel the tab's background search: otherwise the worker stays a "zombie" — it keeps
        // burning a core and holding the mmap snapshot of the original until the run ends
        if let Some(rp) = self.tabs[i].proc.as_ref() {
            rp.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // A statement still EXECUTING on the tab: end its backend over the control connection.
        // The session is discarded with the tab, and the CancelRequest below is one
        // unacknowledged packet — lost (a pooler, a dropped packet) or ignored by a backend that
        // isn't checking for interrupts, it would leave the statement running on the server with
        // no tab left to stop it from.
        if self.tabs[i].executing
            && let Some(control) = &self.control
        {
            control.terminate(self.tabs[i].backend_pid);
        }
        // …and the gentle way too: a server-side CancelRequest (all there is while the backend
        // pid is still unknown). The worker returns the client via ExecMsg::Done to a channel
        // nobody reads anymore, which drops — closes — it.
        if let Some(cancel) = self.tabs[i].exec_cancel.take() {
            connections::spawn_cancel(cancel);
        }
        // ABANDON every parked stream BEFORE the tab (and its command senders) is dropped: the
        // worker drops stream + session at once — no cancel, no drain. A plain Close would cancel
        // and read the tail to its end first, and a backend parked in ClientWrite (or a cancel
        // lost on the way, e.g. through a pooler) could keep that session alive for minutes
        // after the tab was gone; dropping the socket ends it at once.
        for ctl in &self.tabs[i].streams {
            ctl.abandon();
        }
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            // all tabs closed → the empty-state hint (Ctrl+N / Ctrl+O) shows in the work area
            self.active_tab = 0;
        } else if i == self.active_tab {
            // closing the active tab: the previous tab becomes active (its caret/scroll restore
            // by tab id)
            self.active_tab = i.saturating_sub(1).min(self.tabs.len() - 1);
            self.focus_editor = true;
        } else if i < self.active_tab {
            // a tab left of the active one went away: keep the SAME tab active (its index shifts)
            self.active_tab -= 1;
        }
    }

    /// End, over the control connection, the backend of every tab with a statement still
    /// executing — for the moments the sessions are discarded wholesale (disconnect, switching
    /// connections, exit). A CancelRequest alone is one unacknowledged packet: lost, or ignored
    /// by a backend that isn't checking for interrupts, and the statement outlives the session
    /// that ran it. With `parked_too` the backends of parked result streams go as well — on exit
    /// their worker threads die with the process before they could end them. A no-op without a
    /// control connection (then the server is unreachable anyway).
    pub(crate) fn terminate_tab_backends(&self, parked_too: bool) {
        let Some(control) = &self.control else { return };
        for t in &self.tabs {
            if t.executing {
                control.terminate(t.backend_pid);
            }
            if parked_too {
                for stream in &t.streams {
                    control.terminate(stream.pid);
                }
            }
        }
    }
}

// ============================================================
// Update loop
// ============================================================
impl eframe::App for JustQueryApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        p().panel2.to_normalized_gamma_f32()
    }

    /// Work around a winit quirk: after alt-tab back, the window regains focus but no `CursorMoved`
    /// is sent, so egui's pointer stays `None` and clicks/scroll do nothing until the mouse moves
    /// (keyboard already works, since it doesn't need the pointer). On the focus-regain edge, inject
    /// a synthetic `PointerMoved` at the last known position to re-seed the pointer immediately.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let focused = raw_input.focused;
        if focused
            && !self.prev_focused
            && let Some(p) = self.last_pointer
        {
            raw_input.events.push(egui::Event::PointerMoved(p));
        }
        self.prev_focused = focused;

        // custom kinetic (momentum) scrolling for the trackpad — see `kinetic`
        self.kinetic.filter_input(ctx, raw_input);
        // mouse-wheel notches over the editor / grid: whole rows per click, no egui smoothing
        vscroll::intercept_notches(
            ctx,
            raw_input,
            self.last_pointer,
            self.settings.editor.wheel_lines as f32,
        );
    }

    /// The window is closing for good. Nothing of ours may outlive it on the server: a
    /// PostgreSQL backend only notices a vanished client when it next talks to it, so a long
    /// statement would run on — and commit — after the app is gone, and a session whose thread
    /// dies with the process never gets to close. So: end every working backend over the control
    /// connection, close the idle sessions, and give the control thread a moment to deliver all
    /// of it before `main` returns.
    fn on_exit(&mut self) {
        self.terminate_tab_backends(true);
        self.reset_all_sessions();
        self.stop_meta_actors();
        if let Some(control) = self.control.take() {
            control.shutdown(EXIT_GRACE);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // Catch a panic in the frame and surface it in the error modal instead of crashing.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.update_inner(ui, frame);
        }));
        if res.is_err() {
            if let Ok(g) = LAST_PANIC.lock() {
                // A frame panicked and was caught. Surface it ONCE in the error modal — it's rare and
                // alarming, not routine status-bar noise. Dedupe on the message (`last_panic` doubles as
                // the "already surfaced" latch) so a panic recurring every frame can't re-trap the modal
                // the instant it's dismissed.
                if self.last_panic != *g {
                    self.last_panic = g.clone();
                    if let Some(msg) = g.as_ref() {
                        let line = msg.lines().next().unwrap_or("Internal error");
                        self.error_modal = Some(format!(
                            "Something went wrong and the last action was skipped.\n\n{line}"
                        ));
                    }
                }
            }
            ui.ctx().request_repaint();
        }
        // After the whole frame is built, `cursor_icon` is final: if the pointer is over text
        // (our editor or any TextEdit) swap in the themed bitmap I-beam, otherwise the normal
        // cursor stands. Outside the panic guard so a failed frame never leaves a stale cursor.
        #[cfg(windows)]
        startup::apply_themed_ibeam(ui.ctx());
    }
}

impl JustQueryApp {
    fn update_inner(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        // Theme switched since the last painted frame? The switch happens mid-frame (menu code
        // runs before the editor), so the editor re-fills its galley cache against the OLD font
        // atlas during the rest of that frame. egui then notices the changed Visuals
        // `text_options` (light/dark text rendering differs since 0.32) at the START of the next
        // frame and rebuilds Fonts — atlas AND all glyph UVs — wholesale (epaint
        // `Fonts::begin_pass`). Any galley we cached before this point now points into the
        // discarded atlas and renders as garbage, so this is the one correct moment to drop them.
        if self.egui_ctx.is_none() {
            self.egui_ctx = Some(ctx.clone());
        }
        let cur_theme = theme::current_theme();
        if cur_theme != self.painted_theme {
            self.painted_theme = cur_theme;
            self.line_cache.clear();
        }
        // The window is created hidden and already work-area-sized (see main()/startup): warm up
        // a few frames, then maximize + reveal it as one — no visible unfold from a small window.
        startup::reveal_after_warmup(ctx, &mut self.startup_frame);

        // keep the OS window title (taskbar / alt-tab) on the active tab's name
        let title = self.cur().map_or("", |t| t.title.as_str());
        if title != self.window_title {
            let shown = if title.is_empty() { "JustQuery" } else { title }.to_owned();
            self.window_title = title.to_owned();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(shown));
        }

        // remember the last known pointer position while it's valid — used by `raw_input_hook` to
        // re-seed egui's pointer after alt-tab (winit doesn't re-send the cursor pos on focus gain,
        // so clicks/scroll stay dead until the mouse moves, even though keyboard already works).
        if let Some(p) = ctx.input(|i| i.pointer.latest_pos()) {
            self.last_pointer = Some(p);
        }

        // keep frames flowing through trackpad-flick gaps so the momentum animates smoothly
        self.kinetic.grace_repaint(ctx);

        // keep the Scan worker awake while the user is active: ping it on input, throttled to ~2s.
        // When the app is idle there are no input events (and no frames), so no pings arrive and the
        // scanner idles itself after IDLE_SECS — no DB churn while the user is away.
        if self.connected {
            let active = ctx.input(|i| !i.events.is_empty());
            if active {
                let due = self
                    .last_activity_ping
                    .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(2));
                if due {
                    if let Some(h) = &self.collector {
                        h.activity();
                    }
                    self.last_activity_ping = Some(std::time::Instant::now());
                }
            }
        }

        // intercept window close while there are unsaved tabs
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && (0..self.tabs.len()).any(|i| self.tab_unsaved(i))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(ConfirmAction::ExitApp);
        }

        // background loading of large files into the tabs being opened
        self.poll_loading(ctx);
        self.poll_procs(ctx);

        self.close_idle_streams();
        self.poll_exec(ctx);

        // poll in-flight metadata loads (the object tree + each metadata tab's columns)
        self.poll_metadata();

        // the control connection's liveness: a lost server turns the identity chip red
        if let Some(Ok(crate::control::ControlMsg::Lost(reason))) =
            self.control.as_ref().map(|c| c.rx.try_recv())
        {
            self.connection_lost(reason);
        }

        // poll an in-flight Test Connection (runs on a background thread)
        if let Some(rx) = &self.test_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.test_result = Some(res);
                    self.test_rx = None;
                }
                // ~10 Hz poll while waiting (a bare request_repaint would pin max FPS)
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    request_poll(ctx);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.test_result = Some(Err("Test thread stopped unexpectedly.".to_owned()));
                    self.test_rx = None;
                }
            }
        }

        self.poll_connect(ctx);

        self.main_screen(ui);

        if self.confirm.is_some() {
            self.confirm_modal(ctx);
        }
        self.disconnect_modal(ctx);
        self.conn_test_modal(ctx);
        self.busy_modal(ctx);
        self.connecting_modal(ctx);
        self.error_modal_box(ctx);

        // window edge-resize handles + our own 1px border (OS chrome is off)
        resize_handles(ctx);
        window_border(ctx);
    }
}

// ============================================================
// Main screen
// ============================================================
impl JustQueryApp {
    fn main_screen(&mut self, ui: &mut egui::Ui) {
        let ctx = &ui.ctx().clone();
        self.sync_theme(ctx); // a saved Appearance section lands in egui here
        self.handle_shortcuts(ctx);
        // full-width chrome first (the caption row hosts the toolbar; status on the bottom)…
        self.titlebar(ui, ctx);
        // 4px caption↔tab-strip spacer: components are flat (no inset), all the air comes
        // from spacer rows
        crate::widgets::vgap(ui, "gap_below_toolbar");
        self.statusbar(ui);
        // The work area now sits flush against the status bar — the editor / managers run right
        // down to the bar with no chrome gutter between them.
        // …then the left dock claims the work area's left edge, pushing the tabs/editor right.
        // Only one of these renders per frame (each early-returns unless it owns the dock).
        self.connection_manager_panel(ui);
        self.metadata_manager_panel(ui);
        self.settings_manager_panel(ui);
        self.tabbar(ui);
        // 4px spacer below the editor tabs (air under the flat pill)
        crate::widgets::vgap(ui, "gap_below_tabs");
        // The per-tab work-area toolbar is gone: the active tab's actions now live in the main
        // icon-toolbar (see icon_toolbar / editor_action_group), so the editor sheet sits flush
        // under the tabs with no chrome band between them.
        // The grid selection is app-level state (one grid on screen at a time) but belongs to the
        // tab it was made on: drop it when another tab has become active — otherwise the same
        // row numbers light up in THAT tab's grid and Ctrl+C copies rows nobody selected.
        let active_id = self.cur().map(|t| t.id);
        if active_id != self.grid_sel_tab {
            self.grid_sel_tab = active_id;
            self.clear_grid_selection();
        }
        // the single bottom result panel: SQL grids, status/errors, search results —
        // all in one tab strip (Run clears, Search adds)
        if self.cur().is_some_and(|t| t.panel_visible()) {
            self.result_panel(ui);
        }
        self.editor(ui);
        self.find_bar(ctx);
    }

    /// App-level shortcuts: file ops, find, tab cycling, the four toolbar verbs (F7–F10), F6
    /// completion, the theme toggle and undo / redo. Consumes the keys so widgets don't also act.
    /// (Caret movement and editing keys belong to the editor itself — see `codeeditor`.)
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let cmd = Modifiers::COMMAND;
        let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        if ctx.input_mut(|i| i.consume_key(cmd, Key::N)) {
            self.new_tab();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::O)) {
            self.open_file();
        }
        // consume the key regardless so it never leaks to the editor, but only act when there's
        // something to save (mirrors the disabled toolbar / menu Save)
        if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::S)) && self.can_save_as() {
            self.save_active_as();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::S)) && self.can_save() {
            self.save_active();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::F)) {
            self.open_find();
        }
        // Ctrl+Shift+Tab / Ctrl+Tab — cycle through the tabs (check shift first)
        if !self.tabs.is_empty() {
            if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::Tab)) {
                self.active_tab = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
                self.focus_editor = true;
            } else if ctx.input_mut(|i| i.consume_key(cmd, Key::Tab)) {
                self.active_tab = (self.active_tab + 1) % self.tabs.len();
                self.focus_editor = true;
            }
        }
        // The four toolbar verbs, one function key each: F7 Stop, F8 Run, F9 Refact, F10 Inspect.
        // F8 → Run: SQL = Execute, Scan = Enable the scanner.
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F8)) {
            self.run_verb();
        }
        // Ctrl+F8 → the second run verb: SQL = Execute in separate sessions (see RunMode::Multi;
        // `execute` guards busy/not-connected/empty itself). Scan/connection tabs: nothing.
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F8)) && self.is_sql_tab() {
            self.execute(RunMode::Multi);
        }
        // F7 → Stop: pause/cancel whatever runs on the active tab; Scan = Disable the scanner.
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F7)) {
            self.stop_verb();
        }
        // F9 → Refact: the verb is a stub, but the key is consumed so it stays reserved for it.
        let _ = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F9));
        // F10 → Inspect: Connection = Test connection (SQL Inspect is a stub).
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F10))
            && self.is_connection_tab()
            && self.test_rx.is_none()
        {
            self.start_conn_test();
        }
        // F6 → open the completion popup (built in `editor` where the live caret is known)
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F6)) {
            self.autocomplete.request = true;
            self.focus_editor = true;
        }
        if self.find_open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close_find();
        }
        // Ctrl+Shift+D — toggle Light/Dark (the same switch as Settings → Appearance). The
        // galley-cache drop is handled by update_inner next frame.
        if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::D)) {
            let next = if theme::current_theme() == theme::AppTheme::Dark {
                theme::AppTheme::Light
            } else {
                theme::AppTheme::Dark
            };
            theme::set_theme(ctx, next);
            let before = self.settings.appearance.clone();
            self.settings.set_app_theme(next);
            let _ = self.settings.save(); // best effort: the shortcut shrugs a write error off

            // an open Appearance tab whose draft was untouched follows the shortcut — otherwise
            // it would light `*` with the OLD theme and its Save would flip the switch back
            let after = self.settings.appearance.clone();
            for t in &mut self.tabs {
                if let (TabKind::Settings(settings::Section::Appearance), Some(d)) =
                    (&t.kind, &mut t.settings_draft)
                    && d.appearance == before
                {
                    d.appearance = after.clone();
                }
            }
        }
        // Ctrl+Z / Ctrl+Shift+Z (and Ctrl+Y) — undo/redo of the active tab. SQL → the document
        // editor. A connection page → the WHOLE form (one step per field edit session, not
        // egui's per-field buffer — consuming the key here keeps TextEdit from seeing it).
        // Redo is checked FIRST: `consume_key` ignores an extra Shift, so Ctrl+Z would also
        // swallow Ctrl+Shift+Z.
        if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::Z))
            || ctx.input_mut(|i| i.consume_key(cmd, Key::Y))
        {
            if self.is_connection_tab() {
                self.conn_tab_redo();
            } else if let Some(t) = self.cur_mut() {
                t.ed_redo();
            }
        } else if ctx.input_mut(|i| i.consume_key(cmd, Key::Z)) {
            if self.is_connection_tab() {
                self.conn_tab_undo();
            } else if let Some(t) = self.cur_mut() {
                t.ed_undo();
            }
        }
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        // each non-editor kind renders its own body instead of the SQL editor
        if self.is_connection_tab() {
            self.connection_tab(ui);
            return;
        }
        if self.is_meta_tab() {
            self.metadata_tab(ui);
            return;
        }
        if self.is_about_tab() {
            self.about_tab(ui);
            return;
        }
        if self.is_scan_tab() {
            self.scan_tab(ui);
            return;
        }
        if self.is_settings_tab() {
            self.settings_tab(ui);
            return;
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p().panel2)
                    .inner_margin(self.island_margin()),
            )
            .show(ui, |ui| {
                if self.tabs.is_empty() {
                    // empty state: a centred hint with the two ways to get a tab; gone as soon as
                    // one opens (Design Delta v2.1 §5)
                    ui.painter().text(
                        ui.max_rect().center(),
                        egui::Align2::CENTER_CENTER,
                        "Ctrl+N — new query     Ctrl+O — open file",
                        egui::FontId::proportional(BODY_SIZE),
                        p().text_dim,
                    );
                    return;
                }
                // the white sheet = the central content rect, snapped to whole pixels
                let sheet = snap_rect(ui.painter(), ui.max_rect());
                self.editor_rect = sheet; // anchor for the find bar
                if let Some(pct) = self.cur().and_then(|t| match &t.doc {
                    TabDoc::Loading { progress, .. } => Some(*progress),
                    _ => None,
                }) {
                    // the document is still loading — a sheet with a progress caption instead of the editor
                    ui.painter().rect_filled(
                        sheet,
                        egui::CornerRadius::same(RADIUS_ISLAND),
                        p().field_bg,
                    );
                    crisp_border(ui.painter(), sheet, p().border_strong);
                    ui.painter().text(
                        sheet.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("Loading file… {pct}%"),
                        egui::FontId::proportional(BODY_SIZE),
                        p().text_dim,
                    );
                    return;
                }
                self.code_editor(ui, sheet);
            });
    }

    /// Editor wrapper: assembles a [`codeeditor::EditorCtx`] from the active tab (SQL highlight,
    /// Smart-Tab, F6 autocomplete) and unpacks the [`codeeditor::EditorOut`] back into the app state.
    fn code_editor(&mut self, ui: &mut egui::Ui, sheet: egui::Rect) {
        let ctx = &ui.ctx().clone();
        let idx = self.active_tab.min(self.tabs.len() - 1);
        let tab_id = self.tabs[idx].id;
        let ed_id = egui::Id::unique(("code_editor", tab_id));
        let Some(mut doc) = self.tabs[idx].take_doc() else {
            return;
        };
        let mut ed = std::mem::take(&mut self.tabs[idx].editor);
        // The editor is NEVER blocked — typing/autocomplete stay live even while a query, lazy fetch
        // or background search runs (the SQL text isn't used after launch; Search only reads a
        // snapshot).

        // autocomplete BEFORE the editor
        let focused = ctx.memory(|m| m.has_focus(ed_id));
        let mut edited = if focused {
            self.editor_completion(&mut doc, &mut ed, ctx, tab_id)
        } else {
            false
        };

        // The SQL highlighter; the editor itself is language-neutral (takes a callback).
        let sql_line = |text: &str, st: codeeditor::LexState| {
            let (job, end) =
                highlight::highlight_sql(text, highlight::LineState::from_key(st), CODE_SIZE);
            (job, end.key())
        };
        let sql_advance = |text: &str, st: codeeditor::LexState| {
            highlight::highlight_sql_state_only(text, highlight::LineState::from_key(st)).key()
        };
        // Tab: at the END of a line — always exactly two spaces (no grid/count). Inside a line —
        // the prior alignment: smart "hook" / 4-column stops.
        let sql_tab_insert = |d: &mut doc::Document, (l, c): doc::Pos| {
            if c >= d.line_length(l) {
                return "  ".to_owned();
            }
            let prev = if l > 0 { Some(d.get_line(l - 1)) } else { None };
            complete::tab_spaces(prev.as_deref(), c)
        };

        let out = {
            let Self {
                tabs,
                line_cache,
                focus_editor,
                focus_grace,
                ..
            } = self;
            let t = &mut tabs[idx];
            codeeditor::code_editor(
                ui,
                sheet,
                codeeditor::EditorCtx {
                    doc: &mut doc,
                    ed: &mut ed,
                    lex: &mut t.lex_cache,
                    line_cache,
                    search_hl: &mut t.search_hl,
                    pending_goto: &mut t.pending_goto,
                    focus_request: focus_editor,
                    focus_grace,
                    ed_id,
                    hl: codeeditor::Highlighter {
                        line: &sql_line,
                        advance: &sql_advance,
                    },
                    tab_insert: &sql_tab_insert,
                },
            )
        };
        edited |= out.edited;
        self.caret_line = out.caret.0 + 1;
        self.caret_col = out.caret.1 + 1;
        if let Some(e) = out.error {
            self.error_modal = Some(e);
        }

        // ---- completion popup (anchored to this frame's editor geometry) ----
        if self.autocomplete.open
            && !self.autocomplete.items.is_empty()
            && self.autocomplete.tab == tab_id
        {
            let (line, scol) = self.autocomplete.start;
            let ax = out.origin.x + scol as f32 * out.char_w;
            let ay = out.origin.y + (line + 1) as f32 * out.row_h + 2.0;
            self.completion_popup(ctx, tab_id, egui::pos2(ax, ay));
        }
        if let Some(i) = self.autocomplete.accept.take() {
            if let Some(item) = self.autocomplete.items.get(i) {
                complete::accept_completion(
                    &mut doc,
                    &mut ed,
                    self.autocomplete.start,
                    &item.insert,
                );
                self.focus_editor = true;
                edited = true;
            }
            self.autocomplete.close();
        }

        if edited {
            // the buffer changed → a finished Find verdict in the status bar is now
            // stale; drop it (but keep a live "…ing" message while a process is still running)
            let t = &mut self.tabs[idx];
            if t.proc.is_none() {
                t.proc_status = None;
            }
        }
        self.tabs[idx].editor = ed;
        self.tabs[idx].put_doc(doc);
    }

    // ============================================================
    //  Background processes (search)
    // ============================================================

    /// Start a background search for `query` over the active tab → a results sheet (ADD).
    /// The editor stays live during the search (it reads a snapshot); other processes and
    /// Execute are blocked on this tab until it finishes (one process per tab).
    fn start_search(&mut self, query: String) {
        if query.is_empty() || !self.is_editor_tab() || self.tab_busy() {
            return;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let Some(t) = self.cur_mut() else { return };
        let Some(d) = t.doc_mut() else { return };
        search::spawn_search(d.snapshot(), query, std::sync::Arc::clone(&cancel), tx);
        t.search_hl.clear();
        let tgt = t.upsert_find_sheet(proc::Results::new());
        t.proc_target = Some(tgt);
        t.proc = Some(proc::RunningProc::new(rx, cancel));
        t.proc_status = Some(("Searching…".to_owned(), false));
        self.focus_editor = true; // focus stays in the editor
    }

    /// Stop the process on the active tab (a soft cancel via the flag).
    fn stop_active_proc(&mut self) {
        if let Some(rp) = self.cur().and_then(|t| t.proc.as_ref()) {
            rp.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Poll the channels of all tabs' running processes (search). Match batches are appended into
    /// the target panel sheet (`proc_target`).
    fn poll_procs(&mut self, ctx: &egui::Context) {
        for i in 0..self.tabs.len() {
            let Tab {
                proc: proc_slot,
                proc_target,
                panel,
                search_hl,
                ..
            } = &mut self.tabs[i];
            let Some(rp) = proc_slot.as_mut() else {
                continue;
            };
            // the target Find sheet the batches are appended into
            let mut target: Option<&mut proc::Results> = match *proc_target {
                Some(ti) => match panel.get_mut(ti) {
                    Some(ResultTab::Find(res)) => Some(res),
                    _ => None,
                },
                None => None,
            };
            let mut fin: Option<proc::ProcMsg> = None;
            loop {
                match rp.rx.try_recv() {
                    Ok(proc::ProcMsg::SearchBatch(batch)) => {
                        if let Some(r) = target.as_deref_mut()
                            && Self::append_search(r, search_hl, batch)
                        {
                            rp.capped = true;
                            rp.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    Ok(m) => {
                        fin = Some(m);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        request_poll(ctx);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        fin = Some(proc::ProcMsg::Failed(
                            "the process thread ended unexpectedly".to_owned(),
                        ));
                        break;
                    }
                }
            }
            let Some(fin) = fin else { continue };
            self.finish_proc(ctx, i, fin);
        }
    }

    /// Append a batch of search matches into sheet `r`, honoring the memory cap. true → cap exceeded.
    fn append_search(
        r: &mut proc::Results,
        search_hl: &mut std::collections::HashMap<usize, Vec<(usize, usize)>>,
        batch: Vec<proc::SearchMatch>,
    ) -> bool {
        if r.truncated {
            return true;
        }
        for m in batch {
            r.bytes += m.approx_bytes();
            search_hl.entry(m.line).or_default().push((m.col, m.len));
            r.matches.push(m);
            if r.bytes > proc::RESULTS_CAP_BYTES {
                r.truncated = true;
                return true;
            }
        }
        false
    }

    /// Completion of tab `i`'s process: execution status → the tab's status bar; the RESULT
    /// (matches) is already in the panel.
    fn finish_proc(&mut self, ctx: &egui::Context, i: usize, fin: proc::ProcMsg) {
        let Some(rp) = self.tabs[i].proc.take() else {
            return;
        };
        let target = self.tabs[i].proc_target.take();
        let capped = rp.capped;
        // the number of matches in the target sheet (for the summary message)
        let n = target
            .and_then(|ti| self.tabs[i].panel.get(ti))
            .map_or(0, |s| match s {
                ResultTab::Find(res) => res.len(),
                _ => 0,
            });
        let msg: (String, bool) = match fin {
            proc::ProcMsg::Done | proc::ProcMsg::Cancelled if capped => (
                "Search: stopped — 100 MB result cap reached".to_owned(),
                true,
            ),
            proc::ProcMsg::Done => (format!("Search: {} found", fmt_thousands(n)), false),
            proc::ProcMsg::Cancelled => ("Search: stopped by user".to_owned(), true),
            proc::ProcMsg::Failed(e) => {
                // a process error — status bar only (no result sheet created)
                (format!("Search: error — {e}"), true)
            }
            // unreachable: batches are consumed by poll_procs and never passed as `fin`
            proc::ProcMsg::SearchBatch(_) => ("Search: done".to_owned(), false),
        };
        // the process status — into the status bar, bound to the editor tab (not the result sheet)
        self.tabs[i].proc_status = Some(msg);
        ctx.request_repaint();
    }

    /// Poll the background file-load channels: progress / done / error.
    fn poll_loading(&mut self, ctx: &egui::Context) {
        for i in 0..self.tabs.len() {
            let TabDoc::Loading { rx, progress } = &mut self.tabs[i].doc else {
                continue;
            };
            let mut done: Option<Result<Box<doc::Document>, String>> = None;
            loop {
                match rx.try_recv() {
                    Ok(doc::LoadMsg::Progress(p)) => *progress = p,
                    Ok(doc::LoadMsg::Done(d)) => {
                        done = Some(Ok(d));
                        break;
                    }
                    Ok(doc::LoadMsg::Failed(e)) => {
                        done = Some(Err(e));
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        // ~10 Hz poll while loading
                        request_poll(ctx);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        done = Some(Err("the load thread ended unexpectedly".to_owned()));
                        break;
                    }
                }
            }
            match done {
                Some(Ok(d)) => {
                    self.tabs[i].doc = TabDoc::Ready(d);
                    if i == self.active_tab {
                        self.focus_editor = true;
                    }
                }
                Some(Err(e)) => {
                    self.tabs[i].doc = TabDoc::Ready(Box::new(doc::Document::new_empty()));
                    self.error_modal = Some(format!("Open failed: {e}"));
                }
                None => {}
            }
        }
    }

    /// The F6 completion popup: a floating list anchored at `anchor`. Mouse hover moves the
    /// selection; a click records the row in `autocomplete.accept` (applied by `code_editor` right after
    /// the popup). Keyboard navigation is handled before the editor runs (`editor_completion`).
    fn completion_popup(&mut self, ctx: &egui::Context, tab_id: u64, anchor: egui::Pos2) {
        use complete::AcKind;
        let row_h = 20.0;
        let max_rows = 9usize;
        let n = self.autocomplete.items.len();
        let dw = ctx.fonts_mut(|f| f.glyph_width(&code_font(CODE_SIZE), '0'));
        let maxlen = self
            .autocomplete
            .items
            .iter()
            .map(|it| it.label.chars().count())
            .max()
            .unwrap_or(8);
        let w = (maxlen as f32 * dw + 28.0).clamp(150.0, 460.0);

        egui::Area::new(egui::Id::unique(("ac_popup", tab_id)))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p().panel2)
                    .stroke(egui::Stroke::new(
                        1.0 / ui.ctx().pixels_per_point(),
                        p().border_strong,
                    )) // crisp 1 device px
                    .corner_radius(CornerRadius::ZERO)
                    // rows run edge-to-edge (the row text carries the shared TEXT_INSET below, like the
                    // combo dropdown); only the top/bottom keep a little air
                    .inner_margin(egui::Margin {
                        left: 0,
                        right: 0,
                        top: 4,
                        bottom: 4,
                    })
                    .show(ui, |ui| {
                        ui.set_width(w);
                        // the box hugs the actual item count (≤ 9 rows scroll) — no empty
                        // reserved rows under a short list
                        crate::widgets::style_scrollbar(ui); // disappearing overlay bar, like everywhere else
                        egui::ScrollArea::vertical()
                            .max_height(n.min(max_rows) as f32 * row_h)
                            .auto_shrink([false, true])
                            .show_rows(ui, row_h, n, |ui, range| {
                                // virtualized: only the visible rows are laid out
                                ui.set_width(w);
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let sel = self.autocomplete.sel;
                                for i in range {
                                    let (label, kind) = {
                                        let it = &self.autocomplete.items[i];
                                        (it.label.as_str(), it.kind)
                                    };
                                    let (rect, resp) = ui.allocate_exact_size(
                                        egui::vec2(w, row_h),
                                        egui::Sense::click(),
                                    );
                                    let hov = resp.hovered();
                                    if i == sel {
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::ZERO,
                                            p().acc_bg2,
                                        );
                                    } else if hov {
                                        ui.painter().rect_filled(
                                            rect,
                                            CornerRadius::ZERO,
                                            p().acc_bg,
                                        );
                                    }
                                    let col = match kind {
                                        AcKind::Schema => p().syn_kw,
                                        AcKind::Table => p().syn_fn,
                                        AcKind::Column => p().text,
                                    };
                                    ui.painter().text(
                                        rect.left_center()
                                            + egui::vec2(crate::theme::TEXT_INSET, 0.0),
                                        egui::Align2::LEFT_CENTER,
                                        label,
                                        code_font(CODE_SIZE),
                                        col,
                                    );
                                    if hov {
                                        self.autocomplete.sel = i;
                                    }
                                    if resp.clicked() {
                                        self.autocomplete.accept = Some(i);
                                    }
                                }
                            });
                    });
            });
    }

    fn confirm_modal(&mut self, ctx: &egui::Context) {
        let action = match self.confirm.clone() {
            Some(a) => a,
            None => return,
        };
        let (title, msg, ok_label): (&str, String, &str) = match &action {
            ConfirmAction::ExitApp => (
                "Unsaved changes",
                "You have unsaved tabs. Exit without saving?".to_owned(),
                "Exit",
            ),
            ConfirmAction::CloseTab(_) => (
                "Unsaved changes",
                "This tab has unsaved changes. Close it anyway?".to_owned(),
                "Close tab",
            ),
            ConfirmAction::DeleteConnections(ids) => {
                let msg = if ids.len() == 1 {
                    let name = self
                        .connections
                        .iter()
                        .find(|c| c.id == ids[0])
                        .map(|c| c.name.clone())
                        .unwrap_or_default();
                    format!("Delete the connection \"{name}\"? This removes it from the saved connections.")
                } else {
                    format!(
                        "Delete {} connections? This removes them from the saved connections.",
                        ids.len()
                    )
                };
                ("Delete connection", msg, "Delete")
            }
            ConfirmAction::FetchRest(..) => (
                "Large result",
                format!(
                    "Another {} MB of data has been fetched for this result. Everything fetched \
                     is kept in memory — fetching further may exhaust it. Continue to the end \
                     of the result?",
                    self.settings.results.fetch_warn_mb
                ),
                "Continue",
            ),
            ConfirmAction::ForceStop(_) => (
                "Query not responding",
                "The query is not responding to cancellation — it may be stuck. Force-terminate \
                 the tab's session and reconnect? Session state (SET, temp tables, prepared \
                 statements) will be lost."
                    .to_owned(),
                "Force stop",
            ),
        };
        let mut go = false;
        let r = show_modal(ctx, "confirm", 360.0, |ui| {
            if crate::widgets::modal_header(ui, title) {
                self.confirm = None;
            }
            ui.add_space(12.0);
            ui.label(RichText::new(msg).color(p().text_dim));
            ui.add_space(18.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let bw = uniform_button_width(ui, &[ok_label, "Cancel"]);
                if primary_button_w(ui, ok_label, true, bw) {
                    go = true;
                }
                ui.add_space(8.0);
                if secondary_button_w(ui, "Cancel", true, bw) {
                    self.confirm = None;
                }
            });
        });
        // modal key contract: Enter = the confirming action, Esc = Cancel
        if go || r.enter {
            match action {
                ConfirmAction::ExitApp => {
                    self.allow_close = true;
                    self.confirm = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ConfirmAction::CloseTab(id) => {
                    if let Some(i) = self.tab_index(id) {
                        self.close_tab(i);
                    }
                    self.confirm = None;
                }
                ConfirmAction::DeleteConnections(ids) => {
                    // belt-and-braces: the toolbar gate already dims Delete while the live
                    // connection is selected, but a live id must never slip through here — its
                    // session, metadata actors and the status-bar chip all point at it
                    let active = self.active_conn_id.filter(|_| self.connected);
                    for id in ids {
                        if Some(id) == active {
                            continue;
                        }
                        self.delete_connection(id);
                    }
                    self.persist_connections(); // one store write for the whole selection
                    self.conn_sel.clear();
                    self.conn_anchor = None;
                    self.confirm = None;
                }
                ConfirmAction::FetchRest(id, stream) => {
                    // fetch THAT stream to the very end, no budget (a no-op if it is gone by now);
                    // Stop still pauses the run
                    if let Some(i) = self.tab_index(id) {
                        self.send_fetch_to(i, stream, connections::FetchCmd::Rest);
                    }
                    self.confirm = None;
                }
                ConfirmAction::ForceStop(id) => {
                    // terminate over the always-free control connection; the drain loop abandons
                    // the session if even that doesn't settle the worker within 3 s
                    let t = self.tab_index(id).map(|i| &mut self.tabs[i]);
                    if let (Some(control), Some(t)) = (&self.control, t) {
                        t.force_stop_at = Some(std::time::Instant::now());
                        control.terminate(t.backend_pid);
                        request_poll(ctx);
                    }
                    self.confirm = None;
                }
            }
        } else if r.escape {
            self.confirm = None;
        }
    }
}
