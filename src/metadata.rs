//! Metadata Manager — the in-memory object model, the left-dock panel (schema dropdown + a
//! simplified type→object tree rendered from memory), and the per-object metadata tab whose
//! attributes are fetched on demand. The two background workers live in
//! [`crate::meta_collector`] (periodic object-list scan) and [`crate::meta_details`]
//! (on-demand attributes); this module owns the shared data types and all the UI/state glue.

use crate::theme::p;
use crate::widgets::{
    empty_hint, manager_row, qbtn_off_sm, qbtn_sm, select_click, style_scrollbar, subbar,
};
use crate::{ic, JustQueryApp, LeftPanel, TabKind};
use eframe::egui;
use egui::{Margin, RichText};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

/// Icon glyph for an object-type folder / its leaf objects.
fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "Tables" | "Foreign Tables" => ic::OBJ_TABLE,
        "Views" => ic::OBJ_VIEW,
        "Materialized Views" => ic::OBJ_MATVIEW,
        "Sequences" => ic::OBJ_SEQUENCE,
        "Functions" => ic::OBJ_FUNCTION,
        _ => ic::OBJ_OTHER,
    }
}

/// Display order of the object-type folders within a schema.
pub(crate) const FOLDER_ORDER: &[&str] = &[
    "Tables",
    "Views",
    "Materialized Views",
    "Foreign Tables",
    "Sequences",
    "Functions",
];

/// True for object types that have columns to show in the metadata tab.
pub(crate) fn is_relation(kind: &str) -> bool {
    matches!(
        kind,
        "Tables" | "Views" | "Materialized Views" | "Foreign Tables"
    )
}

/// Per-connection collector settings (built from the active [`crate::connections::Connection`]).
#[derive(Clone)]
pub(crate) struct CollectorSettings {
    pub enabled: bool,
    pub interval: u64,                // seconds, pause between scans
    pub budget: usize,                // max object count
    pub idle: u64,                    // seconds of inactivity before the scanner sleeps
    pub schemas: Option<Vec<String>>, // None = all user schemas
}

impl Default for CollectorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: 30,
            budget: 1_000_000,
            idle: 300,
            schemas: None,
        }
    }
}

/// The Scan tab's staged settings: edited freely on the page, pushed to the running collector
/// and persisted with the connection only on Apply (the toolbar Save).
#[derive(Clone, PartialEq)]
pub(crate) struct ScanDraft {
    pub interval: u64,                // seconds, pause between scans
    pub budget: usize,                // max objects + attributes
    pub idle: u64,                    // seconds of inactivity before the scanner sleeps
    pub schemas: Option<Vec<String>>, // None = all schemas
}

impl Default for ScanDraft {
    fn default() -> Self {
        Self::from(&CollectorSettings::default())
    }
}

impl From<&CollectorSettings> for ScanDraft {
    fn from(s: &CollectorSettings) -> Self {
        Self {
            interval: s.interval,
            budget: s.budget,
            idle: s.idle,
            schemas: s.schemas.clone(),
        }
    }
}

impl From<&crate::connections::Connection> for ScanDraft {
    /// What is persisted on a saved connection.
    fn from(c: &crate::connections::Connection) -> Self {
        Self {
            interval: c.meta_interval,
            budget: c.meta_budget,
            idle: c.meta_idle,
            schemas: c.meta_schemas.clone(),
        }
    }
}

/// Status the collector reports (drives the status-bar chip + the Scan tab).
#[derive(Clone, Default)]
pub(crate) struct CollectorStatus {
    pub stopped: bool, // parked (user-disabled or over budget) — resumes only via Enable scan
    pub asleep: bool,  // idle-paused: no user activity, sleeping until the next ping
    /// Last scan failure (a failed scan parks the scanner, so it arrives with `stopped`);
    /// the reason for any stop is also the last activity-log line.
    pub last_error: Option<String>,
}

/// One line of the collector's short activity log.
#[derive(Clone)]
pub(crate) struct LogLine {
    pub time: String,
    pub text: String,
}

/// The in-memory object list (one source of truth; the tree/dropdown read a snapshot of it).
#[derive(Clone, Default)]
pub(crate) struct MetaStore {
    pub schemas: Vec<String>,     // all known user schemas (for the dropdown)
    pub objects: Vec<MetaObjRow>, // flat list across schemas
}

#[derive(Clone)]
pub(crate) struct MetaObjRow {
    pub schema: String,
    pub kind: String,       // folder label
    pub name: String,       // functions carry their full signature: name(argtypes)
    pub cols: Vec<MetaCol>, // relations: their columns (for hints); empty for sequences/functions
}

/// The live store shared between the collector thread (writer) and the UI thread (reader). The
/// collector replaces objects per-schema under the write lock; the UI snapshots it into `meta_view`
/// under the read lock (on Refresh / first load) so the tree never shifts mid-frame. `generation`
/// bumps on every write — the UI compares it against the snapshot's to show the "new data" marker.
#[derive(Default)]
pub(crate) struct SharedStore {
    pub store: RwLock<MetaStore>,
    pub generation: AtomicU64,
}

impl SharedStore {
    /// Current write generation (0 = nothing scanned yet).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

/// One column of a relation, shown on the metadata tab.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MetaCol {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub default: String,
}

/// State of a metadata tab: which object it views + its on-demand attributes.
pub(crate) struct MetaObject {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub state: MetaState,
}

pub(crate) enum MetaState {
    Loading(u64), // awaiting the details reply with this req id
    Loaded(Vec<MetaCol>),
    NoColumns,      // sequences / functions: no column view (v1)
    Deleted,        // the object no longer exists
    Failed(String), // fetch error / timeout
}

impl JustQueryApp {
    /// Start the collector + details workers for the just-opened connection.
    pub(crate) fn start_meta_actors(&mut self) {
        let Some(p) = self.conn_params.clone() else {
            return;
        };
        let settings = self.pending_meta_settings.take().unwrap_or_default();
        self.reset_meta_state();
        let shared = std::sync::Arc::clone(&self.meta_store);
        // details: page attributes get an 8s statement timeout; the socket idles closed after the
        // same inactivity window as the scanner (updates on the next reconnect)
        self.details = Some(crate::meta_details::start(
            p.clone(),
            8000,
            std::time::Duration::from_secs(settings.idle.max(30)),
            self.egui_ctx.clone(),
        ));
        self.collector = Some(crate::meta_collector::start(
            p,
            settings,
            shared,
            self.egui_ctx.clone(),
        ));
    }

    /// Stop both workers and drop the in-memory metadata (on disconnect / before reconnect).
    pub(crate) fn stop_meta_actors(&mut self) {
        self.collector = None; // Drop sends Shutdown
        self.details = None;
        // a tab still waiting for the details worker would wait forever
        for t in &mut self.tabs {
            if let Some(m) = t.meta_mut()
                && matches!(m.state, MetaState::Loading(_))
            {
                m.state = MetaState::Failed("disconnected before the columns arrived".to_owned());
            }
        }
        self.reset_meta_state();
    }

    /// A blank metadata slate: a fresh shared store (the old one may still be held by a
    /// collector thread on its way out), an empty tree snapshot, status and activity log.
    fn reset_meta_state(&mut self) {
        self.meta_store = std::sync::Arc::new(SharedStore::default());
        self.meta_view = MetaStore::default();
        self.meta_view_gen = 0;
        self.collector_status = CollectorStatus::default();
        self.collector_log.clear();
        self.meta_schema_sel = None;
    }

    /// Append a line to the scanner activity log (shown on the Scan tab), capped to 200.
    pub(crate) fn log_scan_event(&mut self, text: String) {
        self.push_collector_log(LogLine {
            time: crate::dialog::now_hms(),
            text,
        });
    }

    /// Push one pre-stamped log line, enforcing the 200-line cap.
    fn push_collector_log(&mut self, l: LogLine) {
        self.collector_log.push_back(l);
        while self.collector_log.len() > 200 {
            self.collector_log.pop_front();
        }
    }

    /// Snapshot the live shared store into the displayed view (`meta_view`), capturing its
    /// generation under the same read lock so the pair stays consistent. A schema selection the
    /// new snapshot no longer has falls back to `public`, else to the first schema.
    fn snapshot_meta_view(&mut self) {
        if let Ok(s) = self.meta_store.store.read() {
            self.meta_view = s.clone();
            self.meta_view_gen = self.meta_store.generation(); // read under the lock → consistent
        }
        let schemas = &self.meta_view.schemas;
        if self
            .meta_schema_sel
            .as_ref()
            .is_none_or(|selected| !schemas.contains(selected))
        {
            self.meta_schema_sel = schemas
                .iter()
                .find(|s| s.as_str() == "public")
                .or_else(|| schemas.first())
                .cloned();
        }
    }

    /// Drain both workers' channels: collector → store/status/log, details → the waiting tabs.
    pub(crate) fn poll_metadata(&mut self) {
        use crate::meta_collector::CollectorMsg;
        use crate::meta_details::DetailsErr;
        // --- collector --- (store is shared memory now; the channel only carries status + log)
        let mut new_status = None;
        let mut logs: Vec<LogLine> = Vec::new();
        if let Some(h) = &self.collector {
            while let Ok(msg) = h.rx.try_recv() {
                match msg {
                    CollectorMsg::Status(st) => new_status = Some(st),
                    CollectorMsg::Log(l) => logs.push(l),
                }
            }
        }
        // first data lands → auto-snapshot it into the view so the tree shows something immediately.
        // Later scans only bump the generation (the "new data" marker); the user pulls them via Refresh.
        let generation = self.meta_store.generation();
        if generation != self.meta_view_gen
            && self.meta_view.schemas.is_empty()
            && self.meta_view.objects.is_empty()
        {
            self.snapshot_meta_view();
        }
        if let Some(st) = new_status {
            self.collector_status = st;
        }
        for l in logs {
            self.push_collector_log(l);
        }
        // --- details replies → matching tabs ---
        let mut replies = Vec::new();
        if let Some(h) = &self.details {
            while let Ok(r) = h.rx.try_recv() {
                replies.push(r);
            }
        }
        for reply in replies {
            for t in &mut self.tabs {
                let Some(m) = t.meta_mut() else { continue };
                if !matches!(m.state, MetaState::Loading(id) if id == reply.req_id) {
                    continue;
                }
                m.state = match &reply.result {
                    Ok(cols) => MetaState::Loaded(cols.clone()),
                    Err(DetailsErr::Deleted) => MetaState::Deleted,
                    Err(DetailsErr::Timeout) => {
                        MetaState::Failed("Could not fetch metadata (timeout).".to_owned())
                    }
                    Err(DetailsErr::Other(e)) => MetaState::Failed(e.clone()),
                };
            }
        }
        // no polling: both workers wake the UI themselves whenever they send a message
    }

    /// Open (or focus) a metadata tab for an object, kicking off its attribute fetch for relations.
    pub(crate) fn open_meta_object(&mut self, schema: String, name: String, kind: String) {
        let is_same_object = |t: &crate::Tab| {
            t.meta()
                .is_some_and(|m| m.schema == schema && m.name == name && m.kind == kind)
        };
        if self.select_tab(is_same_object) {
            return;
        }
        let state = if !is_relation(&kind) {
            MetaState::NoColumns
        } else if let Some(details) = &self.details {
            let req_id = self.meta_req_seq;
            self.meta_req_seq += 1;
            details.columns(req_id, schema.clone(), name.clone());
            self.log_scan_event(format!("lookup {schema}.{name}")); // record the detail request
            MetaState::Loading(req_id)
        } else {
            MetaState::Failed("Not connected to a database.".to_owned())
        };
        let object = MetaObject {
            schema,
            name: name.clone(),
            kind,
            state,
        };
        self.push_tab(name, TabKind::Meta(object));
    }

    /// The Metadata Manager side panel: schema dropdown + Refresh, then a type→object tree drawn
    /// from the in-memory snapshot (`meta_view`). The tree never shifts under the cursor — Refresh
    /// re-snapshots the latest scan from memory (no DB round-trip).
    pub(crate) fn metadata_manager_panel(&mut self, ui: &mut egui::Ui) {
        if self.left_panel != Some(LeftPanel::Metadata) {
            return;
        }
        let connected = self.connected;
        let mut refresh = false;
        let mut open_obj: Option<(String, String, String)> = None;
        // "new data": the live store has been written since we snapshotted the view — this is
        // the only case Refresh has anything to pull, so it gates the button below
        let stale = self.meta_store.generation() != self.meta_view_gen;
        let closed = crate::widgets::manager_dock(ui, "Metadata Manager", |ui| {
            // toolbar: schema dropdown (left) + Refresh — built on the SAME `subbar` scaffold as
            // the Connection Manager so the two docks are pixel-identical chrome siblings.
            subbar(ui, "meta_toolbar", crate::CHROME_GUTTER as i8, |ui| {
                ui.style_mut().visuals.override_text_color = None;
                // Refresh (left), then the schema dropdown filling the rest of the row.
                // Live only while a newer scan is waiting in the store — with nothing
                // new to pull the refresh would be a no-op, so the button is dimmed.
                if connected && stale {
                    if qbtn_sm(
                        ui,
                        ic::REFRESH,
                        p().text,
                        "Refresh tree (new data available)",
                    )
                    .clicked()
                    {
                        refresh = true;
                    }
                } else if connected {
                    qbtn_off_sm(ui, ic::REFRESH, "Refresh (no new data)");
                } else {
                    qbtn_off_sm(ui, ic::REFRESH, "Refresh (connect first)");
                }
                // schema dropdown — fills the remaining width so the panel shrinks to
                // the same minimum as the Connection Manager; disabled with no connection
                let schemas = self.meta_view.schemas.clone();
                let cur = self
                    .meta_schema_sel
                    .as_ref()
                    .and_then(|s| schemas.iter().position(|x| x == s));
                let w = ui.available_width().max(60.0);
                // BODY_SIZE (13), like every other combo/field — the schema name then
                // centres on the same line as the Refresh glyph and matches the tree rows
                // below (12pt used to read a hair low next to them)
                if let Some(i) = crate::widgets::styled_combo(
                    ui,
                    "meta_schema",
                    w,
                    crate::BODY_SIZE,
                    connected && !schemas.is_empty(),
                    cur,
                    &schemas,
                ) {
                    self.meta_schema_sel = schemas.get(i).cloned();
                }
            });
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(p().panel2).inner_margin(Margin {
                    left: crate::CHROME_GUTTER as i8, // shared gutter (same as the Connection Manager)
                    right: crate::CHROME_GUTTER as i8,
                    top: crate::CHROME_GUTTER as i8, // 4px between the schema dropdown and the object tree
                    bottom: 0,
                }))
                .show(ui, |ui| {
                    crate::widgets::island_panel(ui, p().ivory, |ui| {
                        ui.set_min_size(ui.available_size());
                        // rows fill to the very frame; the border is redrawn ON TOP below, so
                        // selection/hover runs edge-to-edge without a corner gap
                        let clip = ui.max_rect();
                        ui.set_clip_rect(clip);
                        // Floating overlay bar: reserves no width, so rows fill edge-to-edge (the
                        // accent reaches the frame) AND a bar appearing never reflows them — no
                        // manager-window jitter (the bar floats on top, content width is fixed).
                        crate::widgets::style_scrollbar_overlay(ui);
                        open_obj = self.metadata_tree_body(ui, connected);
                    });
                });
        });
        if closed {
            self.left_panel = None;
        }
        if refresh {
            self.snapshot_meta_view();
        }
        if let Some((s, n, k)) = open_obj {
            self.open_meta_object(s, n, k);
        }
    }

    /// Render the simplified tree (type folders → objects) for the selected schema, from `meta_view`,
    /// in its own vertical scroll area. Virtualized: only the rows on screen are laid out (a schema
    /// with tens of thousands of tables used to lay out — and allocate a selection key for — every
    /// row on every frame). Returns the object to open on double-click, if any.
    fn metadata_tree_body(
        &mut self,
        ui: &mut egui::Ui,
        connected: bool,
    ) -> Option<(String, String, String)> {
        /// One rendered row: a folder header (folder index) or an object (folder, object index).
        enum Line {
            Folder(usize),
            Object(usize, usize),
        }
        if !connected {
            ui.add_space(crate::SPACE_2);
            empty_hint(ui, "Connect to a database\nto browse metadata.");
            return None;
        }
        let Some(schema) = self.meta_schema_sel.clone() else {
            ui.add_space(crate::SPACE_2);
            empty_hint(ui, "Scanning metadata…");
            return None;
        };
        // group the selected schema's objects by folder, in FOLDER_ORDER (non-empty folders only)
        let mut folders: Vec<(&str, Vec<&str>)> =
            FOLDER_ORDER.iter().map(|f| (*f, Vec::new())).collect();
        for o in self.meta_view.objects.iter().filter(|o| o.schema == schema) {
            if let Some(slot) = folders.iter_mut().find(|(label, _)| *label == o.kind) {
                slot.1.push(o.name.as_str());
            }
        }
        folders.retain(|(_, objs)| !objs.is_empty());
        if folders.is_empty() {
            ui.add_space(crate::SPACE_2);
            empty_hint(ui, "No objects in this schema.");
            return None;
        }
        let folder_key = |label: &str| format!("{schema}/{label}");
        let object_key = |label: &str, name: &str| format!("{schema}/{label}/{name}");
        let open: Vec<bool> = folders
            .iter()
            .map(|(label, _)| self.meta_folders_open.contains(&folder_key(label)))
            .collect();
        let mut lines: Vec<Line> = Vec::new();
        for (fi, (_, objs)) in folders.iter().enumerate() {
            lines.push(Line::Folder(fi));
            if open[fi] {
                lines.extend((0..objs.len()).map(|oi| Line::Object(fi, oi)));
            }
        }
        // flat index of an object among the visible ones (the Shift-range coordinate)
        let flat_index = |fi: usize, oi: usize| -> usize {
            (0..fi)
                .filter(|&f| open[f])
                .map(|f| folders[f].1.len())
                .sum::<usize>()
                + oi
        };

        let (ctrl, shift) = ui.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
        let mut open_obj = None;
        let mut toggle: Option<String> = None; // a folder header was clicked
        let mut plain: Option<usize> = None; // plain-pressed object (flat index)
        let mut modified: Option<usize> = None; // Ctrl/Shift-clicked object
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, crate::widgets::MGR_ROW_H, lines.len(), |ui, range| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                for line in &lines[range] {
                    match *line {
                        Line::Folder(fi) => {
                            let (label, objs) = &folders[fi];
                            let chev = if open[fi] {
                                ic::TREE_EXPANDED
                            } else {
                                ic::TREE_COLLAPSED
                            };
                            let text = format!("{label} ({})", objs.len());
                            if manager_row(ui, 0.0, chev, &text, false).clicked() {
                                toggle = Some(folder_key(label));
                            }
                        }
                        Line::Object(fi, oi) => {
                            let (label, objs) = &folders[fi];
                            let name = objs[oi];
                            let selected = self.meta_obj_sel.contains(&object_key(label, name));
                            // indent one glyph-column so the object icon lines up under the folder's label
                            let resp = manager_row(
                                ui,
                                crate::widgets::MGR_GLYPH_COL,
                                kind_icon(label),
                                name,
                                selected,
                            );
                            if resp.double_clicked() {
                                open_obj =
                                    Some((schema.clone(), name.to_owned(), (*label).to_owned()));
                            } else if resp.is_pointer_button_down_on() && !ctrl && !shift {
                                // plain select on PRESS (not release): the old row's accent drops
                                // the instant you press the new one, not after the whole button-hold
                                plain = Some(flat_index(fi, oi));
                            } else if resp.clicked() {
                                modified = Some(flat_index(fi, oi)); // Ctrl/Shift resolve on release
                            }
                        }
                    }
                }
            });
        if let Some(key) = toggle
            && !self.meta_folders_open.remove(&key)
        {
            self.meta_folders_open.insert(key);
        }
        if plain.is_some() || modified.is_some() {
            // the visible object keys, in render order — built only when a click needs them
            let visible: Vec<String> = folders
                .iter()
                .zip(&open)
                .filter(|(_, o)| **o)
                .flat_map(|((label, objs), _)| objs.iter().map(|n| object_key(label, n)))
                .collect();
            if let Some(i) = plain {
                if self.meta_obj_sel.as_slice() != [visible[i].clone()] {
                    self.meta_obj_sel = vec![visible[i].clone()];
                }
                self.meta_obj_anchor = Some(i);
            } else if let Some(i) = modified {
                select_click(
                    &mut self.meta_obj_sel,
                    &mut self.meta_obj_anchor,
                    &visible,
                    i,
                    ctrl,
                    shift,
                );
            }
            ui.ctx().request_repaint();
        }
        open_obj
    }

    /// Render the active metadata tab: object identity + columns (fetched on demand) / note / error.
    pub(crate) fn metadata_tab(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p().panel2)
                    .inner_margin(self.island_margin()),
            )
            .show(ui, |ui| {
                let sheet = ui.max_rect();
                crate::widgets::island_shadow_under(ui.painter(), sheet);
                crate::widgets::island_box(ui.painter(), sheet, p().data_bg, crate::RADIUS_ISLAND);
                let idx = self.active_tab.min(self.tabs.len().saturating_sub(1));
                let Some(m) = self.tabs.get(idx).and_then(|t| t.meta()) else {
                    return;
                };
                // scroll INSIDE the island border: otherwise rows overrun the top/bottom of the border while scrolling
                let inner = sheet.shrink(1.0);
                let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                ui.set_clip_rect(inner);
                style_scrollbar(&mut ui);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(&mut ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(Margin::symmetric(18, 16))
                            .show(ui, |ui| {
                                ui.style_mut().visuals.override_text_color = None;
                                ui.label(
                                    RichText::new(format!("{}.{}", m.schema, m.name))
                                        .size(crate::HEADING_SIZE)
                                        .strong()
                                        .color(p().text),
                                );
                                ui.label(
                                    RichText::new(&m.kind)
                                        .color(p().text_dim)
                                        .size(crate::LABEL_SIZE),
                                );
                                ui.add_space(12.0);
                                match &m.state {
                                    MetaState::Loading(_) => {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new("Loading columns…")
                                                    .color(p().text_dim),
                                            );
                                        });
                                    }
                                    MetaState::Deleted => {
                                        ui.colored_label(
                                            p().danger,
                                            "This object no longer exists (deleted).",
                                        );
                                    }
                                    MetaState::Failed(e) => {
                                        ui.colored_label(p().danger, e);
                                    }
                                    MetaState::NoColumns => {
                                        ui.colored_label(
                                            p().text_dim,
                                            "No column metadata for this object type.",
                                        );
                                    }
                                    MetaState::Loaded(cols) => {
                                        if cols.is_empty() {
                                            ui.colored_label(p().text_dim, "No columns.");
                                        } else {
                                            egui::Grid::new("meta_cols")
                                                .num_columns(4)
                                                .striped(true)
                                                .spacing([18.0, 6.0])
                                                .show(ui, |ui| {
                                                    for h in
                                                        ["Column", "Type", "Nullable", "Default"]
                                                    {
                                                        ui.label(
                                                            RichText::new(h)
                                                                .strong()
                                                                .color(p().text_dim)
                                                                .size(crate::LABEL_SIZE),
                                                        );
                                                    }
                                                    ui.end_row();
                                                    for c in cols {
                                                        ui.label(
                                                            RichText::new(&c.name).color(p().text),
                                                        );
                                                        ui.label(
                                                            RichText::new(&c.ty).color(p().text),
                                                        );
                                                        ui.label(
                                                            RichText::new(if c.nullable {
                                                                "yes"
                                                            } else {
                                                                "no"
                                                            })
                                                            .color(p().text),
                                                        );
                                                        ui.label(
                                                            RichText::new(&c.default)
                                                                .color(p().text_dim),
                                                        );
                                                        ui.end_row();
                                                    }
                                                });
                                        }
                                    }
                                }
                            });
                    });
            });
    }
}
