//! Regression tests — run with `cargo test`.
//!
//! Two layers, no extra crates / no GPU:
//!   * logic tests for the search, tab and helper behaviour;
//!   * headless "smoke" tests that render each screen through `egui::Context::run` so a panic
//!     or layout error (clipping, `min_rect`, sticky-header maths, …) fails the build.

use super::*;
use std::path::Path;

/// Replace the entire active tab's buffer with the text `sql` (document model).
fn set_sql(a: &mut JustQueryApp, sql: &str) {
    let i = a.active_tab;
    if let Some(d) = a.tabs[i].doc_mut() {
        let last = d.line_count() - 1;
        let e = d.line_length(last);
        d.replace_range((0, 0), (last, e), sql);
    }
}

fn app_with_sql(sql: &str) -> JustQueryApp {
    let mut a = JustQueryApp::default();
    a.new_tab();
    set_sql(&mut a, sql);
    a
}

// ---------------------------------------------------------------- find

// ---------------------------------------------------------------- search (background → grid)

/// Run the background search to completion (bounded poll loop).
fn run_search(a: &mut JustQueryApp, query: &str) {
    a.start_search(query.to_owned());
    let ctx = test_ctx();
    for _ in 0..500 {
        a.poll_procs(&ctx);
        if a.tabs[a.active_tab].proc.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(a.tabs[a.active_tab].proc.is_none(), "search did not finish");
}

fn match_count(a: &JustQueryApp) -> usize {
    a.tabs[a.active_tab]
        .panel
        .iter()
        .filter_map(|s| match s {
            crate::ResultTab::Find(res) => Some(res.len()),
            _ => None,
        })
        .sum()
}

#[test]
fn search_case_insensitive_ascii() {
    let mut a = app_with_sql("foo Foo FOO bar");
    run_search(&mut a, "foo");
    assert_eq!(match_count(&a), 3);
}

#[test]
fn search_cyrillic_case_insensitive() {
    // regression: an ASCII-only fold never matched Cyrillic — the background search folds the Unicode way
    let mut a = app_with_sql("Под подвал ПОДарок");
    run_search(&mut a, "под");
    assert_eq!(match_count(&a), 3);
}

#[test]
fn search_multiline_highlights_editor() {
    let mut a = app_with_sql("ab\n..ab\nx"); // matches at (0,0) and (1,2)
    run_search(&mut a, "ab");
    assert_eq!(match_count(&a), 2);
    // matches are highlighted in the editor per line (search_hl)
    assert_eq!(a.tabs[0].search_hl.get(&1), Some(&vec![(2usize, 2usize)]));
}

#[test]
fn search_blocks_other_processes_while_running() {
    // while a process runs the tab is busy — a repeat start is ignored (one process per tab)
    let mut a = app_with_sql("aaaa");
    a.start_search("a".into());
    assert!(a.tab_busy(), "the tab should be busy with the search");
    a.start_search("a".into()); // does not spawn a second process
    let ctx = test_ctx();
    for _ in 0..200 {
        a.poll_procs(&ctx);
        if a.tabs[a.active_tab].proc.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(a.tabs[a.active_tab].proc.is_none());
}

// ---------------------------------------------------------------- tabs / helpers

#[test]
fn new_tabs_are_untitled() {
    let mut a = JustQueryApp::default();
    a.new_tab();
    a.new_tab();
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.tabs[0].title, "Untitled");
    assert_eq!(a.tabs[1].title, "Untitled");
    assert_eq!(a.active_tab, 1);
}

#[test]
fn close_tab_activates_previous() {
    let mut a = JustQueryApp::default();
    a.new_tab();
    a.new_tab();
    a.new_tab();
    a.close_tab(2);
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.active_tab, 1);
    a.close_tab(0);
    assert_eq!(a.tabs.len(), 1);
    assert_eq!(a.active_tab, 0);
}

#[test]
fn title_from_path_uses_filename() {
    assert_eq!(
        JustQueryApp::title_from_path(Path::new(r"C:\queries\report.sql")),
        "report.sql"
    );
}

#[test]
fn highlighter_keeps_text() {
    let (job, st) = crate::highlight::highlight_sql(
        "select 1 from t -- c",
        crate::highlight::LineState::Text,
        12.0,
    );
    assert!(!job.sections.is_empty());
    assert_eq!(job.text, "select 1 from t -- c");
    assert_eq!(st, crate::highlight::LineState::Text);
}

#[test]
fn sample_grid_shape() {
    assert_eq!(crate::sample::GRID_COLS.len(), 20);
    assert_eq!(crate::sample::grid_cell(0, "#"), "1");
    assert!(!crate::sample::grid_cell(5, "email").is_empty());
}

// ---------------------------------------------------------------- headless render smoke tests

fn test_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    theme::setup_fonts(&ctx);
    theme::apply(&ctx, &theme::LIGHT);
    ctx
}

#[test]
fn scrollbar_thumb_follows_slow_pulls_and_track_clicks_page() {
    // Regression: the bar sensed click_and_drag, so egui held a slow pull in its click-or-drag
    // limbo (nothing moves until 6 px of travel or 0.8 s) — "the scroll doesn't follow the
    // pointer". The thumb is drag-only now: it must track while the pull is still BELOW the
    // click-distance threshold, and a track click must page one viewport, not jump to the pointer.
    let id = egui::Id::unique("tbar");
    // content 2000, view 100 → max_off 1900; bar geometry: len 24, travel 76 track px
    let track = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(8.0, 100.0));
    let handle_top = |off: f64| track.top() + (off / 1900.0 * 76.0) as f32;
    let press_at = |pos: egui::Pos2| {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    };
    let release_at = |pos: egui::Pos2| {
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]
    };

    // ---- thumb: press at the handle center, creep to +2 px, then +4 px (all under 6 px) ----
    let ctx = test_ctx();
    let mut off = 950.0_f64;
    let run = |off: &mut f64, events: Vec<egui::Event>| {
        let mut input = test_input();
        input.events = events;
        let mut o = *off;
        run_headless(&ctx, input, |ui| {
            ui.set_min_size(egui::vec2(200.0, 130.0));
            crate::vscroll::vbar(ui, track, id, &mut o, 2000.0, 100.0, 1.0);
        });
        *off = o;
    };
    // egui hit-tests against the widget rects of the PREVIOUS frame — warm the bar in first
    run(&mut off, Vec::new());
    run(&mut off, Vec::new());
    let center = egui::pos2(track.center().x, handle_top(950.0) + 12.0);
    run(&mut off, {
        let mut ev = press_at(center);
        ev.push(egui::Event::PointerMoved(egui::pos2(
            center.x,
            center.y + 2.0,
        )));
        ev
    });
    let after_press = off; // the grab offset absorbs the first frame's creep — no jump
    run(
        &mut off,
        vec![egui::Event::PointerMoved(egui::pos2(
            center.x,
            center.y + 4.0,
        ))],
    );
    let moved_track_px = (off - after_press) as f32 * 76.0 / 1900.0;
    assert!(
        moved_track_px > 1.0,
        "thumb ignored a sub-threshold pull (moved {moved_track_px} track px)"
    );

    // ---- track click: one viewport toward the click, both directions ----
    let ctx = test_ctx();
    let mut off = 950.0_f64;
    let run = |off: &mut f64, events: Vec<egui::Event>| {
        let mut input = test_input();
        input.events = events;
        let mut o = *off;
        run_headless(&ctx, input, |ui| {
            ui.set_min_size(egui::vec2(200.0, 130.0));
            crate::vscroll::vbar(ui, track, id, &mut o, 2000.0, 100.0, 1.0);
        });
        *off = o;
    };
    run(&mut off, Vec::new()); // warm the bar in (hit-test uses last frame's rects)
    run(&mut off, Vec::new());
    let below = egui::pos2(track.center().x, track.top() + 90.0); // clear of the handle
    run(&mut off, press_at(below));
    run(&mut off, release_at(below));
    assert_eq!(
        off, 1050.0,
        "click below the handle must page down one viewport"
    );
    run(&mut off, press_at(below));
    run(&mut off, release_at(below));
    assert_eq!(off, 1150.0);
    let above = egui::pos2(track.center().x, track.top() + 5.0); // above the (paged) handle
    run(&mut off, press_at(above));
    run(&mut off, release_at(above));
    assert_eq!(
        off, 1050.0,
        "click above the handle must page up one viewport"
    );
}

#[test]
fn end_key_lands_at_true_line_end_with_tabs() {
    // A tab is one char but renders several cells wide, so `col * char_w` puts the End caret in the
    // MIDDLE of the line. The caret x must come from the line galley instead — it should sit at the
    // line's real right edge (caret_local_x ≈ line width), not short of it.
    let mut app = JustQueryApp::default();
    app.new_tab();
    set_sql(&mut app, &"a\t".repeat(400)); // 800 chars, but far wider once tabs expand
    app.focus_editor = true;
    let ctx = test_ctx();
    for _ in 0..3 {
        run_headless(&ctx, test_input(), |ui| app.main_screen(ui));
    }
    let mut input = test_input();
    input.events = vec![egui::Event::Key {
        key: egui::Key::End,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }];
    run_headless(&ctx, input, |ui| app.main_screen(ui));
    for _ in 0..3 {
        run_headless(&ctx, test_input(), |ui| app.main_screen(ui));
    }
    let (cx, vl, vr, lx, lw): (f32, f32, f32, f32, f32) = ctx
        .data(|d| d.get_temp(egui::Id::unique("dbg_caret")))
        .unwrap();
    // caret is at the line's true end (galley width), not at col*char_w (which would be ~half of it)
    assert!(
        (lx - lw).abs() < 1.0,
        "End caret x {lx} not at line end {lw}"
    );
    assert!(
        cx >= vl && cx <= vr,
        "End caret {cx} not in view [{vl},{vr}]"
    );
}

#[test]
fn end_key_reveals_line_end() {
    for ppp in [1.0_f32, 1.5] {
        let mut app = JustQueryApp::default();
        app.new_tab();
        set_sql(&mut app, &"0".repeat(10000));
        app.focus_editor = true;
        let ctx = test_ctx();
        ctx.set_pixels_per_point(ppp);
        for _ in 0..3 {
            run_headless(&ctx, test_input(), |ui| app.main_screen(ui));
        }
        // a SINGLE End press, then a few idle frames to let the scroll converge
        let mut input = test_input();
        input.events = vec![egui::Event::Key {
            key: egui::Key::End,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        run_headless(&ctx, input, |ui| app.main_screen(ui));
        for _ in 0..3 {
            run_headless(&ctx, test_input(), |ui| app.main_screen(ui));
        }
        let (cx, vl, vr, _lx, _lw): (f32, f32, f32, f32, f32) = ctx
            .data(|d| d.get_temp(egui::Id::unique("dbg_caret")))
            .unwrap();
        // the caret at End must not sit PAST the right edge or flush on the border — it clears it by the
        // small caret-air margin (I-beam 2px + 1px), enough that the 2px cursor doesn't overlap the frame.
        assert!(
            cx >= vl && vr - cx >= 2.0,
            "ppp={ppp}: caret {cx} past/flush against the right edge [{vl},{vr}] (gap {})",
            vr - cx
        );
    }
}

fn test_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    }
}

/// `ctx.run_ui` + swallow the texture delta safely. A headless test has no renderer to apply the
/// font-atlas deltas, and since egui 0.36 dropping a non-empty `TexturesDelta` panics — so every
/// test run must `clear()` it instead of discarding the whole `FullOutput`.
fn run_headless(ctx: &egui::Context, input: egui::RawInput, f: impl FnMut(&mut egui::Ui)) {
    let mut out = ctx.run_ui(input, f);
    out.textures_delta.clear();
}

/// Render a few frames of the main screen (+ all overlays) — panics fail the test.
fn render_main(app: &mut JustQueryApp, frames: usize) {
    let ctx = test_ctx();
    for _ in 0..frames {
        run_headless(&ctx, test_input(), |ui| {
            // main_screen renders the chrome + manager + editor into the root ui; the floating
            // modals attach to the context (Window/Area), so they take ctx.
            app.main_screen(ui);
            app.disconnect_modal(ui.ctx());
            app.busy_modal(ui.ctx());
            app.connecting_modal(ui.ctx());
            app.error_modal_box(ui.ctx());
        });
    }
}

#[test]
fn smoke_editor_renders() {
    let mut app = JustQueryApp::default();
    app.new_tab();
    set_sql(
        &mut app,
        "select id, name\nfrom users\nwhere active = true;",
    );
    render_main(&mut app, 3);
}

#[test]
fn completion_columns_after_alias_dot() {
    use crate::metadata::{MetaCol, MetaObjRow, MetaStore};
    let mut app = JustQueryApp::default();
    app.new_tab();
    let tab_id = app.tabs[0].id;
    app.meta_view = MetaStore {
        schemas: vec!["public".to_owned()],
        objects: vec![MetaObjRow {
            schema: "public".to_owned(),
            kind: "Tables".to_owned(),
            name: "users".to_owned(),
            cols: vec![
                MetaCol {
                    name: "id".to_owned(),
                    ty: "int4".to_owned(),
                    nullable: false,
                    default: String::new(),
                },
                MetaCol {
                    name: "name".to_owned(),
                    ty: "text".to_owned(),
                    nullable: true,
                    default: String::new(),
                },
            ],
        }],
    };
    let sql = "select * from public.users u where u.";
    set_sql(&mut app, sql);
    let mut d = app.tabs[0].take_doc().unwrap();
    app.build_completions(&mut d, (0, sql.chars().count()), tab_id);
    app.tabs[0].put_doc(d);
    assert!(app.autocomplete.open);
    let cols: Vec<_> = app
        .autocomplete
        .items
        .iter()
        .map(|i| i.insert.clone())
        .collect();
    assert_eq!(cols, vec!["id".to_owned(), "name".to_owned()]);
}

#[test]
fn editor_select_all_copy_keeps_text() {
    // repro guard: a tall buffer, then select-all + copy several times. Must not panic and must
    // not mutate the text (the scroll-clamp path runs here; over-scroll is fixed in `editor`).
    let mut app = JustQueryApp::default();
    app.new_tab();
    set_sql(&mut app, &"x\n".repeat(240));
    app.focus_editor = true;
    let ctx = test_ctx();
    for _ in 0..3 {
        run_headless(&ctx, test_input(), |ui| {
            app.main_screen(ui);
        });
    }
    for _ in 0..4 {
        let mut input = test_input();
        input.events = vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Copy,
        ];
        run_headless(&ctx, input, |ui| {
            app.main_screen(ui);
        });
    }
    assert_eq!(app.tabs[0].full_sql().unwrap().matches('\n').count(), 240);
}

#[test]
fn completion_tables_after_system_schema_dot() {
    // pg_catalog is a system schema: it may carry scanned objects but not appear in `schemas`.
    // `schema.` must still list its relations (regression: it was resolved as a table → empty).
    use crate::metadata::{MetaObjRow, MetaStore};
    let mut app = JustQueryApp::default();
    app.new_tab();
    let tab_id = app.tabs[0].id;
    app.meta_view = MetaStore {
        schemas: vec![], // hidden from the dropdown
        objects: vec![MetaObjRow {
            schema: "pg_catalog".to_owned(),
            kind: "Tables".to_owned(),
            name: "pg_class".to_owned(),
            cols: vec![],
        }],
    };
    let sql = "select * from pg_catalog.";
    set_sql(&mut app, sql);
    let mut d = app.tabs[0].take_doc().unwrap();
    app.build_completions(&mut d, (0, sql.chars().count()), tab_id);
    app.tabs[0].put_doc(d);
    assert!(app.autocomplete.open);
    assert!(app
        .autocomplete
        .items
        .iter()
        .any(|i| i.insert == "pg_class"));
}

#[test]
fn completion_schemas_on_empty_context() {
    use crate::metadata::MetaStore;
    let mut app = JustQueryApp::default();
    app.new_tab();
    app.meta_view = MetaStore {
        schemas: vec!["public".to_owned(), "analytics".to_owned()],
        objects: vec![],
    };
    app.autocomplete.request = true; // F6
    render_main(&mut app, 2);
    assert!(app.autocomplete.open);
    assert!(app.autocomplete.items.iter().any(|i| i.insert == "public"));
}

#[test]
fn smoke_result_grid_renders() {
    let mut app = JustQueryApp::default();
    app.new_tab();
    if let Some(t) = app.cur_mut() {
        // a data sheet in the unified result panel → virtualized grid
        t.panel = vec![crate::ResultTab::Data(crate::sample::demo_result(120))];
        t.panel_active = 0;
    }
    render_main(&mut app, 3);
}

#[test]
fn smoke_result_grid_maximized() {
    let mut app = JustQueryApp::default();
    app.new_tab();
    if let Some(t) = app.cur_mut() {
        t.panel = vec![crate::ResultTab::Data(crate::sample::demo_result(120))];
        t.panel_active = 0;
        t.result_maximized = true;
    }
    render_main(&mut app, 2);
}

#[test]
fn smoke_unified_panel_mixed_sheets() {
    // unified panel: a data grid + a single-line status-OK + status-error — all in one
    // tab strip; switching the active sheet goes through a real frame without panicking
    let mut app = JustQueryApp::default();
    app.new_tab();
    if let Some(t) = app.cur_mut() {
        t.panel = vec![
            crate::ResultTab::Data(crate::sample::demo_result(30)),
            crate::ResultTab::Data(crate::ResultSet::status(true, "CREATE", 1, "CREATE TABLE")),
            crate::ResultTab::Data(crate::ResultSet::status(
                false,
                "INSERT",
                4,
                "relation \"x\" does not exist",
            )),
        ];
        t.panel_active = 0;
    }
    for active in 0..3 {
        if let Some(t) = app.cur_mut() {
            t.panel_active = active;
        }
        render_main(&mut app, 1);
    }
}

#[test]
fn smoke_find_and_about() {
    let mut app = JustQueryApp::default();
    app.new_tab();
    app.open_find();
    app.open_about();
    render_main(&mut app, 3);
}

#[test]
fn smoke_connection_dialogs() {
    let mut app = JustQueryApp::default();
    app.connections.push(Connection {
        id: 1,
        name: "local".into(),
        host: "localhost".into(),
        port: "5432".into(),
        db: "app".into(),
        user: "me".into(),
        password: String::new(),
        created: 0,
        ..Default::default()
    });
    app.left_panel = Some(LeftPanel::Connections); // manager side panel

    // the connect path's dialogs: the "Connecting…" overlay (a live, unanswered probe channel —
    // its sender is held alive here so the poll stays Empty), the disconnect confirm, and the
    // busy prompt waiting on a "kill & connect"
    let (_tx, rx) = std::sync::mpsc::channel();
    app.connect_rx = Some(rx);
    app.disconnect_confirm = true;
    app.busy_prompt = Some(PendingConn::Connect);
    render_main(&mut app, 3);
}

#[test]
fn smoke_manager_connect_verbs() {
    // The manager toolbar's per-selection verbs: a NON-active connection selected → live ▶ and a
    // dimmed lightning; the ACTIVE one selected → dimmed ▶ and a live lightning; both states must
    // paint without panicking. Also covers the plain row-select path (no inline rename anymore).
    let mut app = JustQueryApp::default();
    app.connections.push(Connection {
        id: 7,
        name: "live".into(),
        host: "localhost".into(),
        port: "5432".into(),
        db: "app".into(),
        user: "me".into(),
        password: String::new(),
        created: 0,
        ..Default::default()
    });
    app.connections.push(Connection {
        id: 8,
        name: "other".into(),
        port: "5432".into(),
        ..Default::default()
    });
    app.left_panel = Some(LeftPanel::Connections);
    app.connected = true;
    app.active_conn_id = Some(7);
    app.conn_sel = vec![8]; // a non-active connection → ▶ live
    render_main(&mut app, 3);
    app.conn_sel = vec![7]; // the active connection → lightning live
    render_main(&mut app, 3);
    app.conn_sel = vec![7, 8]; // multi-selected → both dim
    render_main(&mut app, 3);
}

#[test]
fn smoke_connection_tab() {
    // a connection tab renders its settings form instead of the SQL editor
    let mut app = JustQueryApp {
        left_panel: Some(LeftPanel::Connections),
        ..Default::default()
    };
    app.open_conn_tab(Connection {
        port: "5432".into(),
        ..Default::default()
    });
    assert!(app.is_connection_tab());
    render_main(&mut app, 3);
}

#[test]
fn connection_tab_save_commits() {
    let mut app = JustQueryApp::default();
    app.open_conn_tab(Connection {
        name: "newconn".into(),
        ..Default::default()
    });
    assert!(app.cur().is_some_and(|t| app.conn_unsaved(t))); // a new connection starts unsaved
    app.commit_conn_tab(); // in-memory only (no disk write in tests)
    assert_eq!(app.connections.len(), 1);
    assert_eq!(app.connections[0].name, "newconn");
    assert!(app.connections[0].id != 0);
    assert!(app.cur().is_some_and(|t| !app.conn_unsaved(t))); // saved → clean
}

#[test]
fn connection_tab_undo_redo_and_dirty_reconcile() {
    // Tab-level undo on a connection page: a step restores the six FORM fields only (the id the
    // first Save assigned survives), redo walks forward again, and the dirty flag reconciles —
    // back at the saved state the tab reads clean, diverged it reads dirty.
    let mut app = JustQueryApp::default();
    let saved = Connection {
        id: 3,
        name: "c".into(),
        host: "old-host".into(),
        port: "5432".into(),
        db: "d".into(),
        user: "u".into(),
        ..Default::default()
    };
    app.connections.push(saved.clone());
    app.open_conn_tab(saved.clone());
    // simulate one committed field edit session (focus → change → blur): the pre-edit snapshot
    // sits on the tab's undo stack, the form carries the new value
    if let Some(t) = app.cur_mut() {
        if let crate::TabKind::Connection(c) = &mut t.kind {
            c.host = "new-host".into();
            c.user = "someone".into();
        }
        t.conn_undo.push(saved.clone());
    }
    app.conn_tab_undo();
    let c = app.cur().unwrap().conn().unwrap().clone();
    assert_eq!(c.host, "old-host");
    assert_eq!(c.user, "u");
    assert_eq!(c.id, 3, "identity fields never travel through undo");
    assert!(
        !app.conn_unsaved(app.cur().unwrap()),
        "back at the saved state → clean"
    );

    app.conn_tab_redo();
    let c = app.cur().unwrap().conn().unwrap().clone();
    assert_eq!(c.host, "new-host");
    assert!(app.conn_unsaved(app.cur().unwrap()));

    // an undo with nothing on the stack is a no-op (no panic, nothing changes)
    app.conn_tab_undo();
    app.conn_tab_undo();
    assert_eq!(app.cur().unwrap().conn().unwrap().host, "old-host");
}

// ---------------------------------------------------------------- toolbar command-map gating

#[test]
fn toolbar_save_gating_by_tab_kind() {
    // A SQL editor with edits: Save (to its file) and Save As (a new file) both apply.
    let app = app_with_sql("select 1");
    assert!(app.can_save()); // the buffer was modified → dirty
    assert!(app.can_save_as());

    // A fresh SQL tab has no backing file yet → Save applies even without edits (it routes to
    // Save As, so an empty buffer can still be written to disk), and Save As applies as always.
    let mut app = JustQueryApp::default();
    app.new_tab();
    assert!(app.can_save());
    assert!(app.can_save_as());

    // A new connection form starts dirty (unsaved): Save persists to the store, Save As exports it
    // to a `.conn` file.
    let mut app = JustQueryApp::default();
    app.open_conn_tab(Connection {
        port: "5432".into(),
        ..Default::default()
    });
    assert!(app.can_save()); // brand-new connection → conn_dirty
    assert!(!app.can_save_as()); // a connection has no Save As (Export is gone)

    // The About page is read-only — neither Save nor Save As applies (its whole verb row is dimmed).
    let mut app = JustQueryApp::default();
    app.open_about();
    assert!(!app.can_save());
    assert!(!app.can_save_as());
}

#[test]
fn scan_tab_unsaved_tracking_and_reopen() {
    // A connected app with one saved connection so active_conn_id resolves and can_apply_scan works.
    let mut app = JustQueryApp {
        connected: true,
        ..Default::default()
    };
    app.connections.push(Connection {
        name: "c".into(),
        meta_interval: 30,
        ..Default::default()
    });
    app.connections[0].id = 1;
    app.active_conn_id = Some(1);

    app.open_scan(); // fresh tab → reload_meta_edits syncs edit_* from the connection (interval 30)
    let scan_idx = app.active_tab;
    assert!(app.is_scan_tab());
    assert_eq!(app.scan_draft.interval, 30);
    assert!(!app.can_apply_scan()); // nothing staged
    assert!(!app.tab_unsaved(scan_idx));

    // stage an edit → Save lights up AND the tab reads unsaved (drives `*` + close-confirm)
    app.scan_draft.interval = 45;
    assert!(app.can_apply_scan());
    assert!(app.tab_unsaved(scan_idx));

    // switch away, then re-open via the chip: re-selecting must NOT reload/discard the staged edit
    app.open_active_conn_tab(); // switch away (open the active connection's settings tab)
    app.open_scan();
    assert_eq!(app.active_tab, scan_idx); // same singleton tab, re-selected
    assert_eq!(app.scan_draft.interval, 45); // staged edit survived the re-open
    assert!(app.can_apply_scan());

    // a broken connection gates Apply off even with staged edits (body is disabled then)
    app.conn_lost = Some("server closed the connection".to_owned());
    assert!(!app.can_apply_scan());
    assert!(!app.tab_unsaved(scan_idx));
    app.conn_lost = None;

    // once the staged value matches what's persisted, it's clean again (no disk write in the test)
    app.connections[0].meta_interval = 45;
    assert!(!app.can_apply_scan());
    assert!(!app.tab_unsaved(scan_idx));
}

// ---------------------------------------------------------------- statement splitter

#[test]
fn split_basic_and_trailing() {
    let s = crate::connections::split_statements("select 1; select 2");
    assert_eq!(s, vec!["select 1".to_owned(), "select 2".to_owned()]);
}

#[test]
fn split_keeps_semicolon_in_string() {
    let s = crate::connections::split_statements("select 'a;b'; select 2");
    assert_eq!(s, vec!["select 'a;b'".to_owned(), "select 2".to_owned()]);
}

#[test]
fn split_keeps_semicolon_in_dollar_quote() {
    // a function body / DO block must not be torn apart on its inner semicolons
    let sql = "do $$ begin perform 1; perform 2; end $$; select 9";
    let s = crate::connections::split_statements(sql);
    assert_eq!(s.len(), 2);
    assert_eq!(s[1], "select 9");
    assert!(s[0].contains("perform 1; perform 2"));
}

#[test]
fn split_keeps_semicolon_in_comments() {
    let s = crate::connections::split_statements("select 1 -- a; b\n; /* c; d */ select 2");
    assert_eq!(s.len(), 2);
    assert!(s[0].starts_with("select 1"));
    assert_eq!(s[1], "/* c; d */ select 2");
}

#[test]
fn split_dollar_param_is_not_a_tag() {
    // $1 is a parameter placeholder, not a dollar-quote opener — the ; still splits
    let s = crate::connections::split_statements("select $1; select 2");
    assert_eq!(s.len(), 2);
}

#[test]
fn split_with_lines_maps_statements_to_source_lines() {
    // lines are 1-based; blank/comment lines at the start are accounted for by the newlines
    let sql = "select 1;\n\nselect 2;\nselect\n  3";
    let s = crate::connections::split_statements_lines(sql);
    assert_eq!(s.len(), 3);
    assert_eq!(s[0], ("select 1".to_owned(), 1));
    assert_eq!(s[1], ("select 2".to_owned(), 3));
    assert_eq!(s[2].1, 4); // the third statement starts on line 4
}

// ---------------------------------------------------------------- metadata

#[test]
fn smoke_metadata_panel_renders() {
    use crate::metadata::{MetaObjRow, MetaStore};
    let mut app = JustQueryApp {
        left_panel: Some(LeftPanel::Metadata),
        connected: true,
        ..Default::default()
    };
    let store = MetaStore {
        schemas: vec!["public".to_owned()],
        objects: vec![
            MetaObjRow {
                schema: "public".to_owned(),
                kind: "Tables".to_owned(),
                name: "users".to_owned(),
                cols: vec![],
            },
            MetaObjRow {
                schema: "public".to_owned(),
                kind: "Views".to_owned(),
                name: "v_users".to_owned(),
                cols: vec![],
            },
        ],
    };
    app.meta_store = std::sync::Arc::new(crate::metadata::SharedStore {
        store: std::sync::RwLock::new(store.clone()),
        generation: std::sync::atomic::AtomicU64::new(1),
    });
    app.meta_view = store;
    app.meta_view_gen = 1;
    app.meta_schema_sel = Some("public".to_owned());
    app.meta_folders_open.insert("public/Tables".to_owned());
    render_main(&mut app, 2);
}

#[test]
fn smoke_metadata_tab_renders() {
    use crate::metadata::{MetaCol, MetaObject, MetaState};
    let mut app = JustQueryApp::default();
    app.new_tab();
    if let Some(t) = app.cur_mut() {
        t.kind = TabKind::Meta(MetaObject {
            schema: "public".to_owned(),
            name: "users".to_owned(),
            kind: "Tables".to_owned(),
            state: MetaState::Loaded(vec![MetaCol {
                name: "id".to_owned(),
                ty: "integer".to_owned(),
                nullable: false,
                default: "nextval('users_id_seq')".to_owned(),
            }]),
        });
    }
    render_main(&mut app, 2);
}

#[test]
fn smoke_scan_tab_renders() {
    use crate::metadata::{LogLine, MetaStore};
    let mut app = JustQueryApp {
        connected: true,
        ..Default::default()
    };
    let store = MetaStore {
        schemas: vec!["public".to_owned(), "app".to_owned(), "audit".to_owned()],
        objects: vec![],
    };
    app.meta_store = std::sync::Arc::new(crate::metadata::SharedStore {
        store: std::sync::RwLock::new(store),
        generation: std::sync::atomic::AtomicU64::new(1),
    });
    app.scan_draft.schemas = Some(vec!["public".to_owned()]); // public monitored; app/audit available
    app.meta_sel_avail = vec!["app".to_owned()]; // a highlighted row → the "›" transfer is enabled
    app.collector_log.push_back(LogLine {
        time: "12:00:00".to_owned(),
        text: "scan ok".to_owned(),
    });
    // Scan tab — the collector controls, across the lifecycle states the header colour + the
    // toolbar Enable/Disable (Execute/Stop) gating reflect.
    app.open_scan();
    for st in [
        crate::metadata::CollectorStatus::default(),
        crate::metadata::CollectorStatus {
            asleep: true,
            ..Default::default()
        },
        crate::metadata::CollectorStatus {
            stopped: true,
            ..Default::default()
        },
        crate::metadata::CollectorStatus {
            stopped: true,
            last_error: Some("budget".into()),
            ..Default::default()
        },
    ] {
        app.collector_status = st;
        render_main(&mut app, 1);
    }
}

// The broken branch: a dropped control connection shows the failure reason + the (retained)
// Session block on the ACTIVE connection's settings tab (red "● disconnected"), and disables the
// Scan tab's controls entirely. `connection_lost` is what the control connection's liveness ping
// triggers: it drops the credentials and every session, but keeps the identity and the Session
// block of the session that was lost.
#[test]
fn smoke_conn_tab_active_broken() {
    let mut app = JustQueryApp {
        connected: true,
        active_label: "admin@shop".to_owned(),
        conn_params: Some(crate::connections::ConnParams {
            host: "localhost".to_owned(),
            port: "5432".to_owned(),
            db: "shop".to_owned(),
            user: "admin".to_owned(),
            password: String::new(),
        }),
        session_info: Some(crate::SessionInfo {
            server: "localhost:5432".to_owned(),
            database: "shop".to_owned(),
            user: "admin".to_owned(),
            pid: Some(18_432),
            ssl: Some(true),
            since: "14:02:11".to_owned(),
        }),
        ..Default::default()
    };
    app.connection_lost("server closed the connection".to_owned());
    assert!(!app.connected);
    assert!(app.conn_params.is_none(), "no new session can open");
    app.connections.push(Connection {
        name: "shop".into(),
        ..Default::default()
    });
    app.connections[0].id = 1;
    app.active_conn_id = Some(1);
    app.open_active_conn_tab(); // the active connection's page shows the broken Session block
    render_main(&mut app, 1);
    app.open_scan(); // the Scan tab disables its controls wholesale when broken
    render_main(&mut app, 1);
    // the Session block still describes the session that was lost
    let info = app.session_info.as_ref().expect("retained while lost");
    assert_eq!(info.pid, Some(18_432));
    assert_eq!(info.server, "localhost:5432");
}

// The connection chip in the status bar opens the ACTIVE connection's settings tab when clicked,
// and re-selects (never duplicates) it on a second click.
#[test]
fn smoke_conn_chip_opens_connection() {
    let mut app = JustQueryApp {
        connected: true,
        active_label: "admin@shop".to_owned(),
        ..Default::default()
    };
    app.connections.push(Connection {
        name: "shop".into(),
        ..Default::default()
    });
    app.connections[0].id = 1;
    app.active_conn_id = Some(1);
    render_main(&mut app, 1);
    assert!(
        !app.tabs
            .iter()
            .any(|t| matches!(t.kind, crate::TabKind::Connection(_))),
        "no connection tab is opened until the chip is clicked"
    );
    app.open_active_conn_tab();
    assert!(app
        .tabs
        .iter()
        .any(|t| matches!(t.kind, crate::TabKind::Connection(_))));
    // opening again re-selects the existing tab (dedup by connection id), not a duplicate
    let n = app.tabs.len();
    app.open_active_conn_tab();
    assert_eq!(app.tabs.len(), n);
}

// ---------------------------------------------------------------- live metadata (needs a DB)

/// Connection params of the live-DB tests (`#[ignore]`): postgres/postgres @ 127.0.0.1, port 5432
/// unless `JQ_TEST_HOST` / `JQ_TEST_PORT` say otherwise (so a throwaway container can sit beside
/// a dev server). Not "localhost": on Windows that tries ::1 first, and a Docker-published port
/// does not answer there — every connect would eat a 5 s timeout before falling back.
fn live_params() -> crate::connections::ConnParams {
    crate::connections::ConnParams {
        host: std::env::var("JQ_TEST_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port: std::env::var("JQ_TEST_PORT").unwrap_or_else(|_| "5432".into()),
        db: "postgres".into(),
        user: "postgres".into(),
        password: "postgres".into(),
    }
}

// Exercises the catalog helpers against a real PostgreSQL (the local `postrust-pg` dev container:
// postgres/postgres @ localhost:5432). Ignored by default — run with:
//   cargo test --release live_metadata -- --ignored --nocapture
#[test]
#[ignore]
fn live_metadata_smoke() {
    use crate::catalog::{list_objects_in_schema, list_schemas, object_columns};
    use crate::connections::connect_session;
    let p = live_params();
    let mut c = connect_session(&p).expect("connect");
    c.batch_execute(
        "DROP TABLE IF EXISTS jq_meta_test; \
         CREATE TABLE jq_meta_test(id int primary key, name text not null, note text);",
    )
    .expect("create table");

    let schemas = list_schemas(&mut c).expect("schemas");
    assert!(
        schemas.iter().any(|s| s == "public"),
        "schemas: {schemas:?}"
    );
    // system schemas are now monitored too (lots of objects to browse)
    assert!(
        schemas.iter().any(|s| s == "pg_catalog"),
        "pg_catalog missing: {schemas:?}"
    );
    assert!(
        schemas.iter().any(|s| s == "information_schema"),
        "info_schema missing"
    );
    let pg_objs = list_objects_in_schema(&mut c, "pg_catalog").expect("pg_catalog objects");
    assert!(
        pg_objs.len() > 100,
        "pg_catalog should have many objects, got {}",
        pg_objs.len()
    );

    let objs = list_objects_in_schema(&mut c, "public").expect("objects");
    assert!(
        objs.iter()
            .any(|(k, n)| k == "Tables" && n == "jq_meta_test"),
        "objects: {objs:?}"
    );

    let cols = object_columns(&mut c, "public", "jq_meta_test")
        .expect("columns query")
        .expect("table exists");
    assert_eq!(cols.len(), 3);
    let id = cols.iter().find(|c| c.name == "id").unwrap();
    assert_eq!(id.ty, "integer");
    assert!(!id.nullable, "id should be NOT NULL");
    let note = cols.iter().find(|c| c.name == "note").unwrap();
    assert!(note.nullable, "note should be nullable");

    // deleted-object detection
    let gone = object_columns(&mut c, "public", "jq_no_such_obj_zzz").expect("missing query");
    assert!(gone.is_none(), "missing relation should be None");

    c.batch_execute("DROP TABLE jq_meta_test").expect("drop");
    println!(
        "live_metadata_smoke OK: {} schemas, {} objects in public",
        schemas.len(),
        objs.len()
    );
}

// Exercises the incremental-scan helpers against the same local PostgreSQL: a baseline scan, then
// an ALTER, then asserts the per-schema fingerprint moved and the new column was picked up. Ignored
// by default — run with:
//   cargo test --release live_fingerprint -- --ignored --nocapture
#[test]
#[ignore]
fn live_fingerprint_diff() {
    use crate::catalog::{count_meta_rows, scan_schema, schema_fingerprints};
    use crate::connections::connect_session;
    let p = live_params();
    let mut c = connect_session(&p).expect("connect");
    // isolate in a dedicated schema so the assertions are deterministic
    c.batch_execute(
        "DROP SCHEMA IF EXISTS jq_fp_test CASCADE; \
         CREATE SCHEMA jq_fp_test; \
         CREATE TABLE jq_fp_test.t(id int primary key, name text not null);",
    )
    .expect("setup");
    let schemas = vec!["jq_fp_test".to_owned()];

    // --- baseline: fingerprint, count, full scan ---
    let d1 = schema_fingerprints(&mut c, &schemas)
        .expect("fp1")
        .get("jq_fp_test")
        .cloned()
        .unwrap_or_default();
    assert!(!d1.is_empty(), "schema should have a fingerprint");
    let cnt1 = count_meta_rows(&mut c, &schemas).expect("cnt1");
    let scan1 = scan_schema(&mut c, "jq_fp_test").expect("scan1");
    let t1 = scan1.iter().find(|(_, n, _)| n == "t").expect("table t");
    assert_eq!(t1.2.len(), 2, "two columns initially");

    // --- ALTER: add a column AND change a column's type (the latter only touches pg_attribute) ---
    c.batch_execute(
        "ALTER TABLE jq_fp_test.t ADD COLUMN note text; \
         ALTER TABLE jq_fp_test.t ALTER COLUMN name TYPE varchar(64);",
    )
    .expect("alter");

    let d2 = schema_fingerprints(&mut c, &schemas)
        .expect("fp2")
        .get("jq_fp_test")
        .cloned()
        .unwrap_or_default();
    assert_ne!(d1, d2, "fingerprint must change after ALTER");
    let cnt2 = count_meta_rows(&mut c, &schemas).expect("cnt2");
    assert!(
        cnt2 > cnt1,
        "attr count must grow after ADD COLUMN ({cnt1} -> {cnt2})"
    );
    let scan2 = scan_schema(&mut c, "jq_fp_test").expect("scan2");
    let t2 = scan2
        .iter()
        .find(|(_, n, _)| n == "t")
        .expect("table t after alter");
    assert_eq!(t2.2.len(), 3, "three columns after ADD COLUMN");
    let name_col = t2.2.iter().find(|c| c.name == "name").expect("name col");
    assert!(
        name_col.ty.starts_with("character varying"),
        "ALTER COLUMN TYPE should be reflected, got {}",
        name_col.ty
    );

    // --- no-op: a re-read with nothing changed keeps the same fingerprint (no false positives) ---
    let d3 = schema_fingerprints(&mut c, &schemas)
        .expect("fp3")
        .get("jq_fp_test")
        .cloned()
        .unwrap_or_default();
    assert_eq!(d2, d3, "fingerprint must be stable when nothing changed");

    c.batch_execute("DROP SCHEMA jq_fp_test CASCADE")
        .expect("cleanup");
    println!("live_fingerprint_diff OK: count {cnt1} -> {cnt2}, fp {d1} -> {d2}");
}

// Drives the live collector worker against the local PostgreSQL with a 1s interval and asserts the
// cadence: it scans on its own timer (several heartbeats over ~3.5s) without runaway nonstop scans.
// Ignored by default — run with:
//   cargo test --release live_collector -- --ignored --nocapture
#[test]
#[ignore]
fn live_collector_cadence() {
    use crate::meta_collector::{start, CollectorMsg};
    use crate::metadata::{CollectorSettings, SharedStore};
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    let p = live_params();
    // 5s is the smallest interval the worker honours (`interval.max(5)`, matching the UI's 5..=3600)
    let settings = CollectorSettings {
        enabled: true,
        interval: 5,
        budget: 1_000_000,
        idle: 300, // stay in the active window for the whole test
        schemas: Some(vec!["public".to_owned()]), // small scan
    };
    let shared = std::sync::Arc::new(SharedStore::default());
    let handle = start(p, settings, shared, None);

    let mut scans = 0usize;
    let deadline = Instant::now() + Duration::from_millis(12_500);
    while Instant::now() < deadline {
        match handle.rx.recv_timeout(Duration::from_millis(250)) {
            Ok(CollectorMsg::Log(l)) => {
                println!("{} {}", l.time, l.text);
                if l.text.starts_with("scan:") {
                    scans += 1;
                }
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(handle); // Drop sends Shutdown

    // ~12.5s at a 5s interval → scans at ≈0/5/10 (3). Lower bound proves it keeps scanning on its
    // timer; upper bound proves it respects the cooldown (no nonstop loop).
    assert!(
        scans >= 2,
        "expected the scanner to keep ticking, got {scans} scans"
    );
    assert!(
        scans <= 6,
        "scanner ran far too often (nonstop?), got {scans} scans"
    );
    println!("live_collector_cadence OK: {scans} scans in ~12.5s at 5s interval");
}

// ---------------------------------------------------------------- crypt helpers

#[test]
fn hex_roundtrip() {
    let bytes = [0u8, 1, 15, 16, 127, 128, 255];
    let hex = crate::crypt::to_hex(&bytes);
    assert_eq!(hex, "00010f107f80ff");
    assert_eq!(crate::crypt::from_hex(&hex).unwrap(), bytes);
}

#[test]
fn dpapi_roundtrip() {
    let secret = "пароль p@ss 123".as_bytes();
    let enc = crate::crypt::protect(secret).expect("DPAPI protect");
    assert_ne!(enc, secret); // actually encrypted
    let dec = crate::crypt::unprotect(&enc).expect("DPAPI unprotect");
    assert_eq!(dec, secret);
}

#[test]
fn editor_many_enters_render() {
    // Smart Enter path: pressing Enter past the viewport must keep rendering (the gutter/active-
    // line/caret use the galley's real row height now, so no drift / scroll overshoot) and grow
    // the buffer by one line per press.
    let mut app = JustQueryApp::default();
    app.new_tab();
    app.focus_editor = true;
    let ctx = test_ctx();
    for _ in 0..2 {
        run_headless(&ctx, test_input(), |ui| app.main_screen(ui));
    }
    for _ in 0..150 {
        let mut input = test_input();
        input.events = vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        run_headless(&ctx, input, |ui| app.main_screen(ui));
    }
    assert_eq!(app.tabs[0].full_sql().unwrap().matches('\n').count(), 150);
}

#[test]
fn editor_renders_at_fractional_dpi() {
    // gutter/active-line/caret position from the galley's real per-row rects, so they stay aligned
    // with the text even when the row pitch isn't an integer number of pixels (Windows scaling).
    let mut app = JustQueryApp::default();
    app.new_tab();
    set_sql(&mut app, &"select a\nfrom t\n".repeat(120));
    app.focus_editor = true;
    let ctx = test_ctx();
    ctx.set_pixels_per_point(1.5);
    render_main(&mut app, 3);
}

// ---------------------------------------------------------------- tab kind

#[test]
fn new_tab_is_sql() {
    let mut a = JustQueryApp::default();
    a.new_tab();
    assert!(a.is_sql_tab());
}

// End-to-end test of the lazy COPY stream worker against the local `postrust-pg` dev container
// (postgres/postgres @ localhost:5432). Validates: first screenful + More + All page through the
// whole result via COPY, values come back as text, the total is exact, and the session connection
// is reusable after abandoning the stream mid-way (drain-to-end resync). Run with:
//   cargo test --release live_lazy_copy -- --ignored --nocapture
#[test]
#[ignore]
fn live_lazy_copy_stream() {
    use crate::connections::{run_statements_worker, ExecMsg, FetchCmd};
    use std::sync::mpsc;

    let p = live_params();

    // ---- page through 1000 rows via the lazy stream: first page → More → All → end ----
    let (tx, rx) = mpsc::channel();
    let stmts = vec![(
        "SELECT g AS n, 'v' || g AS label FROM generate_series(1, 1000) g".to_owned(),
        1usize,
    )];
    let h = std::thread::spawn(move || run_statements_worker(None, p.clone(), stmts, tx, 50));

    let mut cols: Vec<String> = Vec::new();
    let mut cmd_tx: Option<mpsc::Sender<FetchCmd>> = None; // handed over by LazyBegin
    let mut rows = 0usize;
    let mut more_seen = 0usize;
    let mut first_cell = String::new();
    let reclaimed = loop {
        match rx.recv().expect("worker channel") {
            ExecMsg::Ready { .. } => {}
            ExecMsg::LazyBegin { cols: c, cmd, .. } => {
                cols = c;
                cmd_tx = Some(cmd);
            }
            ExecMsg::LazyRows { rows: batch, .. } => {
                if first_cell.is_empty()
                    && let Some(r) = batch.first()
                {
                    first_cell = r.cell(0).unwrap_or_default().to_owned();
                }
                rows += batch.len();
            }
            ExecMsg::LazyMore { .. } => {
                more_seen += 1;
                // first pause → fetch one more page; second → fetch the rest
                let _ = cmd_tx.as_ref().unwrap().send(if more_seen == 1 {
                    FetchCmd::More(100)
                } else {
                    FetchCmd::All { budget: 100 << 20 }
                });
            }
            ExecMsg::LazyEnd { error, .. } => {
                assert!(error.is_none(), "clean stream, got error: {error:?}")
            }
            ExecMsg::Done(c) => break c,
            ExecMsg::BatchDone => {} // session runs never send it; exhaustive match
            ExecMsg::Result(_) | ExecMsg::Status { .. } => {
                panic!("unexpected buffered output for a single lazy SELECT")
            }
        }
    };
    h.join().unwrap();
    assert_eq!(
        cols,
        vec!["n".to_owned(), "label".to_owned()],
        "columns from prepare"
    );
    assert_eq!(rows, 1000, "all rows paged in via COPY");
    assert_eq!(first_cell, "1", "first cell is the text rendering of n=1");
    let client = *reclaimed.expect("connection handed back");

    // ---- abandon a stream mid-way (Close), then reuse the SAME connection for a buffered query ----
    let (tx2, rx2) = mpsc::channel();
    let stmts2 = vec![(
        "SELECT g FROM generate_series(1, 100000) g".to_owned(),
        1usize,
    )];
    let p2 = live_params();
    let h2 = std::thread::spawn(move || run_statements_worker(Some(client), p2, stmts2, tx2, 20));
    let client2 = loop {
        match rx2.recv().expect("worker2 channel") {
            ExecMsg::LazyBegin { cmd, .. } => {
                let _ = cmd.send(FetchCmd::Close); // abandon after the first screenful
            }
            ExecMsg::Done(c) => break c,
            _ => {}
        }
    };
    h2.join().unwrap();
    let mut client2 = *client2.expect("connection survived an abandoned stream");

    // the reclaimed connection must be clean (resynced past the aborted COPY)
    let n: i32 = client2
        .query_one("SELECT 42", &[])
        .expect("reuse after abandon")
        .get(0);
    assert_eq!(n, 42, "session usable after an abandoned lazy stream");
}

// A non-last SELECT in a multi-statement batch is capped SERVER-SIDE (its COPY subselect gets
// `LIMIT first_page+1` — see `head_capped_sql`): exactly one first page shows, flagged truncated,
// and the multi-GB tail is never produced, let alone transferred. In a MULTI-statement session run
// EVERY statement is capped this way — including the last one (the defetchable COPY stream is a
// single-statement-run / separate-sessions affair); a last statement whose result fits the page
// yields a complete, un-truncated grid. Run with:
//   cargo test --release live_lazy_copy_intermediate -- --ignored --nocapture
#[test]
#[ignore]
fn live_lazy_copy_intermediate() {
    use crate::connections::{run_statements_worker, ExecMsg};
    use std::sync::mpsc;

    let p = live_params();
    let (tx, rx) = mpsc::channel();
    let stmts = vec![
        // 10M rows → far beyond the first page → capped server-side to first_page (+1 probe row)
        (
            "SELECT g FROM generate_series(1, 10000000) g".to_owned(),
            1usize,
        ),
        ("SELECT 99 AS v".to_owned(), 2usize), // last of a batch → capped too (1 row = complete)
    ];
    let h = std::thread::spawn(move || run_statements_worker(None, p, stmts, tx, 20));

    let mut results: Vec<(usize, bool)> = Vec::new(); // (rows, truncated) per statement grid
    loop {
        match rx.recv().expect("worker channel") {
            ExecMsg::Result(rs) => results.push((rs.rows.len(), rs.truncated)),
            ExecMsg::LazyBegin { .. } => panic!("a multi-statement session run parks no stream"),
            ExecMsg::Done(c) => {
                assert!(
                    c.is_some(),
                    "nothing parked → the session comes back with Done"
                );
                break;
            }
            _ => {}
        }
    }
    h.join().unwrap();
    assert_eq!(results.len(), 2, "both statements produced their grids");
    assert_eq!(
        results[0],
        (20, true),
        "the big statement capped to exactly the first page, flagged truncated"
    );
    assert_eq!(
        results[1],
        (1, false),
        "the last statement capped too — but complete (1 row fits the page)"
    );
}

// Multisession run against the local `postrust-pg` dev container: every statement gets its own
// session, so BOTH row-returning statements park defetchable streams (not just the last one), the
// INSERT between them runs buffered in autocommit, and sequential start preserves
// read-your-writes (the later SELECT sees the committed rows). Fetching BOTH streams to the end
// AFTER `BatchDone` proves the defetch-every-grid property. Run with:
//   cargo test --release live_multisession -- --ignored --nocapture
#[test]
#[ignore]
fn live_multisession() {
    use crate::connections::{run_statements_multisession, ExecMsg, FetchCmd};
    use std::collections::HashMap;
    use std::sync::mpsc;

    let p = live_params();
    let (tx, rx) = mpsc::channel();
    let stmts = vec![
        ("DROP TABLE IF EXISTS _jq_ms".to_owned(), 1usize),
        ("CREATE TABLE _jq_ms (v int)".to_owned(), 2usize),
        (
            "INSERT INTO _jq_ms SELECT g FROM generate_series(1, 42) g".to_owned(),
            3usize,
        ),
        // parks its own stream (500 rows > the 20-row first page)
        ("SELECT g FROM generate_series(1, 500) g".to_owned(), 4usize),
        // parks its own stream; embeds count(*) over the INSERTed rows → read-your-writes check
        // (NO trailing DDL on _jq_ms here — a parked SELECT holds ACCESS SHARE, the DDL would block)
        (
            "SELECT g, (SELECT count(*) FROM _jq_ms)::text AS c FROM generate_series(1, 300) g"
                .to_owned(),
            5usize,
        ),
    ];
    std::thread::spawn(move || run_statements_multisession(p, stmts, tx, 20));

    // ---- start phase: collect each stream's handle until the batch settles ----
    let mut streams: HashMap<u32, mpsc::Sender<FetchCmd>> = HashMap::new();
    // every stream's rows, the first page (sent during the start phase) included
    let mut rows: HashMap<u32, Vec<Row>> = HashMap::new();
    let mut saw_insert_status = false;
    loop {
        match rx.recv().expect("worker channel") {
            ExecMsg::LazyRows {
                stream, rows: b, ..
            } => rows.entry(stream).or_default().extend(b),
            ExecMsg::Status { ok, text, .. } => {
                assert!(ok, "batch statement failed: {text}");
                if text.contains("42 rows") {
                    saw_insert_status = true;
                }
            }
            ExecMsg::Result(rs) => assert!(!rs.truncated, "a short result completes, not parks"),
            ExecMsg::LazyBegin { stream, cmd, .. } => {
                assert!(streams.insert(stream, cmd).is_none(), "stream ids unique");
            }
            ExecMsg::BatchDone => break,
            _ => {}
        }
    }
    assert!(saw_insert_status, "the INSERT ran buffered in autocommit");
    assert_eq!(
        streams.len(),
        2,
        "both long SELECTs parked their own stream"
    );

    // ---- after the batch: defetch BOTH grids to their ends ----
    for cmd in streams.values() {
        let _ = cmd.send(FetchCmd::All { budget: 100 << 20 });
    }
    let mut ended = 0usize;
    loop {
        match rx.recv().expect("worker channel") {
            ExecMsg::LazyRows {
                stream, rows: b, ..
            } => rows.entry(stream).or_default().extend(b),
            ExecMsg::LazyEnd { error, .. } => {
                assert!(error.is_none(), "stream error: {error:?}");
                ended += 1;
                if ended == streams.len() {
                    break;
                }
            }
            ExecMsg::Status {
                ok: false, text, ..
            } => panic!("unexpected error: {text}"),
            _ => {}
        }
    }
    let mut all: Vec<Vec<Row>> = rows.into_values().collect();
    all.sort_by_key(|v| v.len());
    assert_eq!(all.len(), 2, "both parked streams delivered their rows");
    assert_eq!(all[0].len(), 300, "the count-embedding stream");
    assert_eq!(
        all[0][0].cell(1),
        Some("42"),
        "the later SELECT sees the committed INSERT (sequential start)"
    );
    assert_eq!(all[1].len(), 500, "the plain generate_series stream");
}

// Regression: a non-last row-returning statement whose first page is CAPPED must resync by draining
// the rest of the COPY — NOT by firing a CancelRequest, which targets the backend by PID, races the
// (fast) drain and lands on the NEXT statement, aborting it. Reproduces the
// `select * from pg_class; select pg_sleep(N)` bug where pg_sleep returned instantly. Run with:
//   cargo test --release live_intermediate_cancel_does_not_leak -- --ignored --nocapture
#[test]
#[ignore]
fn live_intermediate_cancel_does_not_leak() {
    use crate::connections::{run_statements_worker, ExecMsg};
    use std::sync::mpsc;
    use std::time::Instant;

    let p = live_params();
    let (tx, rx) = mpsc::channel();
    let stmts = vec![
        (
            "SELECT g FROM generate_series(1, 5000) g".to_owned(),
            1usize,
        ), // first → capped page
        ("SELECT pg_sleep(2)".to_owned(), 2usize), // last (capped too) → must run its full ~2s
    ];
    let start = Instant::now();
    let h = std::thread::spawn(move || run_statements_worker(None, p, stmts, tx, 20));

    let mut grids = 0usize; // the pg_sleep statement produced its grid (wasn't cancelled)
    let mut error: Option<String> = None;
    loop {
        match rx.recv().expect("worker channel") {
            ExecMsg::Result(_) => grids += 1,
            ExecMsg::Status {
                ok: false, text, ..
            } => error = Some(text),
            ExecMsg::Done(_) => break,
            _ => {}
        }
    }
    h.join().unwrap();
    let secs = start.elapsed().as_secs_f64();
    assert!(
        error.is_none(),
        "no statement should error/cancel — got {error:?}"
    );
    assert_eq!(
        grids, 2,
        "pg_sleep must produce its grid, not be cancelled by a leaked cancel"
    );
    assert!(
        secs >= 1.5,
        "pg_sleep(2) must actually run (~2s); got {secs:.2}s — a leaked cancel aborted it"
    );
}

// Build a 10M-row, 10-column test table (mixed types incl. arrays / jsonb / a tab in text, to
// exercise COPY escaping) on the local dev DB for manually testing the lazy incremental fetch. Run with:
//   cargo test --release live_make_bigtest -- --ignored --nocapture
#[test]
#[ignore]
fn live_make_bigtest() {
    use crate::connections::connect_session;
    let p = live_params();
    let mut c = connect_session(&p).expect("connect");
    let _ = c.batch_execute("SET statement_timeout = 0; SET maintenance_work_mem = '512MB';");
    c.batch_execute(
        "DROP TABLE IF EXISTS jq_bigtest;
         CREATE TABLE jq_bigtest (
             id         bigint PRIMARY KEY,
             name       text,
             amount     numeric(12,2),
             created_at timestamptz,
             active     boolean,
             score      double precision,
             tags       text[],
             data       jsonb,
             uid        uuid,
             note       text
         );
         INSERT INTO jq_bigtest
         SELECT
             g,
             'name_' || g,
             (g % 100000)::numeric / 100,
             timestamptz '2020-01-01 00:00:00+00' + (g % 1000000) * interval '1 minute',
             (g % 2 = 0),
             (g % 1000)::float8 + 0.5,
             ARRAY['tag' || (g % 10), 'grp' || (g % 3)],
             jsonb_build_object('k', g, 'even', g % 2 = 0),
             md5(g::text)::uuid,
             'row ' || g || chr(9) || 'has a tab'
         FROM generate_series(1, 10000000) AS g;",
    )
    .expect("create + fill jq_bigtest");
    let n: i64 = c
        .query_one("SELECT count(*) FROM jq_bigtest", &[])
        .unwrap()
        .get(0);
    let size: String = c
        .query_one(
            "SELECT pg_size_pretty(pg_total_relation_size('jq_bigtest'))",
            &[],
        )
        .unwrap()
        .get(0);
    println!("jq_bigtest: {n} rows, {size} on disk");
    assert_eq!(n, 10_000_000);
}

// ── result-grid client-side sort ──────────────────────────────────────────────────────

#[test]
fn rebuild_view_multi_key() {
    let mk = |a: &str, b: &str| Row::from_texts([a, b]);
    let mut rs = ResultSet::new(
        vec!["n".to_owned(), "s".to_owned()],
        vec![mk("1", "b"), mk("1", "a"), mk("2", "a")],
    );
    // first key ties (both "1") → second key (asc) breaks it: "a" < "b"
    rs.sort = vec![(0, false), (1, false)];
    rs.rebuild_view();
    assert_eq!(rs.view, vec![1, 0, 2]);
    // second key descending flips the tiebreak
    rs.sort = vec![(0, false), (1, true)];
    rs.rebuild_view();
    assert_eq!(rs.view, vec![0, 1, 2]);
    // first key descending dominates
    rs.sort = vec![(0, true)];
    rs.rebuild_view();
    assert_eq!(rs.view[0], 2);
}

#[test]
fn toggle_sort_single_column_cycle() {
    let mut rs = ResultSet::new(vec!["c0".to_owned()], Vec::new());
    rs.toggle_sort(0, false); // asc
    assert_eq!(rs.sort, vec![(0, false)]);
    rs.toggle_sort(0, false); // desc
    assert_eq!(rs.sort, vec![(0, true)]);
    rs.toggle_sort(0, false); // reset
    assert!(rs.sort.is_empty());
}

#[test]
fn toggle_sort_plain_click_replaces() {
    let mut rs = ResultSet::new(vec!["c0".to_owned(), "c1".to_owned()], Vec::new());
    rs.toggle_sort(0, false);
    rs.toggle_sort(1, true); // additive → two keys
    assert_eq!(rs.sort, vec![(0, false), (1, false)]);
    // a plain (non-additive) click on a different column clears everything and starts fresh (asc)
    rs.toggle_sort(0, false);
    assert_eq!(rs.sort, vec![(0, false)]);
}

#[test]
fn toggle_sort_additive_multi() {
    let mut rs = ResultSet::new(
        vec!["c0".to_owned(), "c1".to_owned(), "c2".to_owned()],
        Vec::new(),
    );
    rs.toggle_sort(0, false); // [c0 asc]
    rs.toggle_sort(2, true); // [c0 asc, c2 asc] — new column joins at lowest priority
    assert_eq!(rs.sort, vec![(0, false), (2, false)]);
    rs.toggle_sort(2, true); // c2 asc → desc, c0 kept
    assert_eq!(rs.sort, vec![(0, false), (2, true)]);
    rs.toggle_sort(2, true); // c2 desc → removed, c0 kept
    assert_eq!(rs.sort, vec![(0, false)]);
    rs.toggle_sort(0, true); // additive on the lone key: asc → desc
    assert_eq!(rs.sort, vec![(0, true)]);
}

#[test]
fn rebuild_view_sorts_and_re_sorts_on_growth() {
    let mk = |a: Option<&str>, b: &str| Row::from_cells([a, Some(b)]);
    let mut rs = ResultSet::new(
        vec!["n".to_owned(), "s".to_owned()],
        vec![
            mk(Some("3"), "b"),
            mk(Some("10"), "a"),
            mk(Some("2"), "c"),
            mk(None, "d"),
        ],
    );
    // no sort → identity (empty view, data_row is identity)
    assert!(rs.view.is_empty());
    assert_eq!(rs.data_row(1), 1);

    rs.toggle_sort(0, false); // sort by the numeric column ascending
    rs.rebuild_view();
    // numeric order 2,3,10 then NULL last → row indices [2,0,1,3]
    assert_eq!(rs.view, vec![2, 0, 1, 3]);
    let visible: Vec<Option<&str>> = (0..rs.rows.len())
        .map(|r| rs.rows[rs.data_row(r)].cell(0))
        .collect();
    assert_eq!(visible, vec![Some("2"), Some("3"), Some("10"), None]);

    // a lazy batch arrives → mark dirty, rebuild, and the new row slots into place
    rs.rows.push(mk(Some("5"), "e"));
    rs.rebuild_view();
    let visible: Vec<Option<&str>> = (0..rs.rows.len())
        .map(|r| rs.rows[rs.data_row(r)].cell(0))
        .collect();
    assert_eq!(
        visible,
        vec![Some("2"), Some("3"), Some("5"), Some("10"), None]
    );

    // clearing the sort restores identity
    rs.toggle_sort(0, false); // asc → desc
    rs.toggle_sort(0, false); // desc → cleared
    rs.rebuild_view();
    assert!(rs.view.is_empty());
}

#[test]
fn incremental_fetch_drops_sort_markers_keeps_order_appends_at_end() {
    let mk = |a: &str| Row::from_texts([a]);
    let mut rs = ResultSet::new(vec!["n".to_owned()], vec![mk("3"), mk("1"), mk("2")]);
    rs.toggle_sort(0, false);
    rs.rebuild_view();
    assert_eq!(rs.view, vec![1, 2, 0]); // sorted 1,2,3

    // a lazy batch arrives — emulate the LazyRows handler: append + drop the sort markers, keep view
    rs.rows.push(mk("0"));
    rs.rows.push(mk("5"));
    rs.sort.clear(); // markers gone; we do NOT rebuild_view

    assert!(
        rs.sort.is_empty(),
        "sort markers cleared on an incremental fetch"
    );
    // already-shown rows keep their sorted order; the new rows land at the end in natural order
    let visible: Vec<&str> = (0..rs.rows.len())
        .map(|r| rs.rows[rs.data_row(r)].cell(0).unwrap())
        .collect();
    assert_eq!(visible, vec!["1", "2", "3", "0", "5"]);
}

// The panel default height and the incremental-fetch page size are exact inverses: a panel sized for N rows
// reports exactly N (the h-bar's home strip lives in the grid CONTENT, not the viewport, so it no
// longer skews the pair).
#[test]
fn panel_height_roundtrips_row_count() {
    for n in [1usize, 5, 10, 42] {
        assert_eq!(grid::rows_fit(grid::panel_height_for(n)), n);
    }
}

#[test]
fn row_selection_click_ctrl_alt() {
    let mut a = JustQueryApp::default();
    let as_vec = |a: &JustQueryApp| a.grid_rows.iter().copied().collect::<Vec<_>>();

    a.update_row_sel(5, false, false); // plain click → single row
    assert_eq!(as_vec(&a), vec![5]);
    a.update_row_sel(8, true, false); // Ctrl → add
    assert_eq!(as_vec(&a), vec![5, 8]);
    a.update_row_sel(5, true, false); // Ctrl on a selected row → remove (anchor → 5)
    assert_eq!(as_vec(&a), vec![8]);
    a.update_row_sel(2, false, true); // Alt → range from anchor 5 down to 2 (replaces)
    assert_eq!(as_vec(&a), vec![2, 3, 4, 5]);
    a.update_row_sel(10, false, false); // plain click resets to single
    assert_eq!(as_vec(&a), vec![10]);
    a.update_row_sel(12, true, false); // Ctrl add (anchor → 12)
    a.update_row_sel(14, true, true); // Ctrl+Alt → additive range from anchor 12
    assert_eq!(as_vec(&a), vec![10, 12, 13, 14]);
}

// ---------------------------------------------------------------- regressions (2026-10 audit)

/// One frame of the main screen with a single key press in the input.
fn press_key(app: &mut JustQueryApp, key: egui::Key, modifiers: egui::Modifiers) {
    let ctx = test_ctx();
    let mut input = test_input();
    input.events.push(egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    });
    run_headless(&ctx, input, |ui| app.main_screen(ui));
}

#[test]
fn ctrl_shift_z_redoes_instead_of_undoing() {
    // `consume_key(Ctrl, Z)` also matches Ctrl+Shift+Z, so redo must be checked first
    let mut a = app_with_sql("");
    if let Some(d) = a.tabs[0].doc_mut() {
        d.replace_range((0, 0), (0, 0), "abc");
    }
    let ctrl = egui::Modifiers::COMMAND;
    press_key(&mut a, egui::Key::Z, ctrl);
    assert_eq!(a.tabs[0].doc_mut().unwrap().get_line(0), "");
    press_key(&mut a, egui::Key::Z, ctrl | egui::Modifiers::SHIFT);
    assert_eq!(a.tabs[0].doc_mut().unwrap().get_line(0), "abc");
}

#[test]
fn closing_a_background_tab_keeps_the_active_one() {
    let mut a = JustQueryApp::default();
    for _ in 0..4 {
        a.new_tab();
    }
    a.active_tab = 2;
    let active_id = a.tabs[2].id;
    a.close_tab(3); // right of the active tab
    assert_eq!(a.tabs[a.active_tab].id, active_id);
    a.close_tab(0); // left of the active tab: its index shifts, the tab stays
    assert_eq!(a.tabs[a.active_tab].id, active_id);
}

#[test]
fn refresh_error_replaces_the_refreshed_sheet() {
    let mut a = app_with_sql("select 1");
    let t = &mut a.tabs[0];
    let mut first = ResultSet::new(vec!["a".into()], vec![Row::from_texts(["1"])]);
    first.sql = "select 1".into();
    t.panel.push(ResultTab::Data(first));
    t.panel
        .push(ResultTab::Data(ResultSet::new(vec!["b".into()], vec![])));
    // a Refresh of sheet 0 is in flight and the statement fails
    let (tx, rx) = std::sync::mpsc::channel();
    t.exec_rx = Some(rx);
    t.refresh_idx = Some(0);
    t.running = true;
    tx.send(connections::ExecMsg::Status {
        ok: false,
        label: "Result".into(),
        line: 0,
        text: "boom".into(),
    })
    .unwrap();
    tx.send(connections::ExecMsg::Done(None)).unwrap();
    a.poll_exec(&test_ctx());
    let t = &a.tabs[0];
    assert_eq!(
        t.panel.len(),
        2,
        "the error must not be appended as a third sheet"
    );
    assert!(matches!(&t.panel[0], ResultTab::Data(rs) if rs.err));
}

#[test]
fn write_atomic_creates_the_directory_and_replaces() {
    let dir = std::env::temp_dir().join(format!("jq-atomic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("nested").join("store.json");
    crate::write_atomic(&path, b"one").unwrap();
    crate::write_atomic(&path, b"two").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
    assert!(
        !path.with_extension("tmp").exists(),
        "no temp file left behind"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn split_respects_quoted_identifiers_e_strings_and_nested_comments() {
    use crate::connections::split_statements as split;
    assert_eq!(split(r#"select 1 as "a;b"; select 2"#).len(), 2);
    assert_eq!(split(r"select E'it\'s; fine'; select 2").len(), 2);
    assert_eq!(
        split("select 1 /* outer /* inner; */ still; */; select 2").len(),
        2
    );
    // a plain string still ends at the doubled-quote rule (no backslash escapes)
    assert_eq!(split(r"select 'a\'; select 2").len(), 2);
}

#[test]
fn split_lines_track_each_statement_start() {
    let sql = "select 1;\n\n-- note\nselect 2;\n\n\n  select 3";
    let got = crate::connections::split_statements_lines(sql);
    let lines: Vec<usize> = got.iter().map(|(_, l)| *l).collect();
    // a leading comment belongs to its statement (it starts the statement's text)
    assert_eq!(lines, vec![1, 3, 7]);
}

#[test]
fn completion_reads_the_live_store_not_the_tree_snapshot() {
    use crate::metadata::MetaStore;
    let mut app = JustQueryApp::default();
    app.new_tab();
    // the tree snapshot is stale (taken before `fresh` was created); the live store has it
    app.meta_view = MetaStore {
        schemas: vec!["public".to_owned()],
        objects: vec![],
    };
    *app.meta_store.store.write().unwrap() = MetaStore {
        schemas: vec!["public".to_owned(), "fresh".to_owned()],
        objects: vec![],
    };
    app.autocomplete.request = true; // F6
    render_main(&mut app, 2);
    assert!(app.autocomplete.items.iter().any(|i| i.insert == "fresh"));
}

#[test]
fn editor_columns_map_through_the_galley_on_tabbed_lines() {
    // a tab renders wider than one cell: clicks / selection / match bands must take x from the
    // line's galley (like the caret), not `col × char_w`
    let ctx = test_ctx();
    let mut out = None;
    run_headless(&ctx, test_input(), |ui| {
        let font = code_font(CODE_SIZE);
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
        let job =
            egui::text::LayoutJob::simple_singleline("\tabc".into(), font, egui::Color32::WHITE);
        out = Some((ui.fonts_mut(|f| f.layout_job(job)), char_w));
    });
    let (g, char_w) = out.unwrap();
    let x_b = crate::codeeditor::x_at_col(&g, 2); // the 'b'
    assert!(
        x_b > 2.0 * char_w + 1.0,
        "the tab is wider than a cell: {x_b} vs {char_w}"
    );
    for col in 0..=4 {
        let x = crate::codeeditor::x_at_col(&g, col);
        assert_eq!(crate::codeeditor::col_at_x(&g, x + 0.5, 20.0), col);
    }
}

#[test]
fn lost_control_connection_keeps_identity_and_turns_the_chip_red() {
    let mut app = JustQueryApp {
        connected: true,
        active_label: "shop".to_owned(),
        active_conn_id: Some(1),
        conn_params: Some(crate::connections::ConnParams {
            host: "localhost".to_owned(),
            port: "5432".to_owned(),
            db: "shop".to_owned(),
            user: "admin".to_owned(),
            password: String::new(),
        }),
        ..Default::default()
    };
    app.new_tab();
    app.connection_lost("server closed the connection unexpectedly".to_owned());
    assert!(!app.connected);
    assert_eq!(
        app.conn_lost.as_deref(),
        Some("server closed the connection unexpectedly")
    );
    // the identity stays so the red chip + the page's "● disconnected" can show
    assert_eq!(app.active_label, "shop");
    assert_eq!(app.active_conn_id, Some(1));
    // nothing runs against a dead server
    assert!(app.conn_params.is_none());
    render_main(&mut app, 1);
}

/// Run `sql` through the session worker (split like the editor does) and collect every message
/// until `Done`; returns them plus the session client handed back.
fn live_run(
    client: Option<postgres::Client>,
    sql: &str,
    first_page: usize,
) -> (Vec<connections::ExecMsg>, Option<postgres::Client>) {
    use crate::connections::{run_statements_worker, split_statements_lines, ExecMsg};
    let (tx, rx) = std::sync::mpsc::channel();
    let stmts = split_statements_lines(sql);
    let p = live_params();
    std::thread::spawn(move || run_statements_worker(client, p, stmts, tx, first_page));
    let mut out = Vec::new();
    loop {
        match rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("worker reply")
        {
            ExecMsg::Done(c) => return (out, c.map(|b| *b)),
            // a single-statement run parks its stream: close it so the worker hands the client back
            ExecMsg::LazyMore { .. } => {
                if let Some(ExecMsg::LazyBegin { cmd, .. }) =
                    out.iter().find(|m| matches!(m, ExecMsg::LazyBegin { .. }))
                {
                    let _ = cmd.send(connections::FetchCmd::Close);
                }
            }
            m => out.push(m),
        }
    }
}

// The session worker end to end on a real server: real NULLs (distinct from '' and '—') on the
// COPY path, the DDL / DML notes, an empty row-returning buffered result keeping its headers, a
// quoted identifier holding a `;`, and an error linked to ITS statement's line. Run with:
//   cargo test --release live_session_script -- --ignored --nocapture
#[test]
#[ignore]
fn live_session_script() {
    use crate::connections::ExecMsg;
    let sql = "DROP TABLE IF EXISTS _jq_nulls;\n\
               CREATE TABLE _jq_nulls (id int, t text);\n\
               INSERT INTO _jq_nulls VALUES (1, NULL), (2, ''), (3, '—');\n\
               SELECT id, t AS \"a;b\" FROM _jq_nulls ORDER BY id;\n\
               UPDATE _jq_nulls SET t = 'x' WHERE false RETURNING id, t;\n\
               SELECT nope FROM _jq_nulls;\n\
               SELECT 'never runs';";
    let (msgs, client) = live_run(None, sql, 20);
    let mut it = msgs
        .into_iter()
        .filter(|m| !matches!(m, ExecMsg::Ready { .. }));
    fn status(it: &mut impl Iterator<Item = ExecMsg>, want_ok: bool, want_line: usize) -> String {
        match it.next() {
            Some(ExecMsg::Status { ok, line, text, .. }) => {
                assert_eq!((ok, line), (want_ok, want_line), "status: {text}");
                text
            }
            _ => panic!("expected a status sheet for line {want_line}"),
        }
    }
    assert_eq!(
        status(&mut it, true, 1),
        "Done",
        "DDL reports success, not a row count"
    );
    assert_eq!(status(&mut it, true, 2), "Done");
    assert_eq!(status(&mut it, true, 3), "3 rows affected");
    match it.next() {
        Some(ExecMsg::Result(rs)) => {
            assert_eq!(
                rs.grid.columns,
                ["id", "a;b"],
                "a quoted `;` didn't split the statement"
            );
            let t: Vec<Option<&str>> = rs.rows.iter().map(|r| r.cell(1)).collect();
            assert_eq!(
                t,
                [None, Some(""), Some("—")],
                "NULL ≠ '' ≠ '—' on the COPY path"
            );
        }
        _ => panic!("expected the SELECT's grid"),
    }
    match it.next() {
        Some(ExecMsg::Result(rs)) => {
            assert_eq!(
                rs.grid.columns,
                ["id", "t"],
                "an empty RETURNING keeps its headers"
            );
            assert!(rs.rows.is_empty());
        }
        _ => panic!("expected the empty RETURNING grid"),
    }
    let err = status(&mut it, false, 6);
    assert!(
        err.contains("nope"),
        "the error names the bad column: {err}"
    );
    assert!(
        it.next().is_none(),
        "the batch stops at the failed statement"
    );

    // the returned session runs a single statement on the live (lazy) path: NULLs there too
    let (msgs, _) = live_run(client, "SELECT NULL::text AS n, 'x' AS s", 20);
    let rows: Vec<Row> = msgs
        .into_iter()
        .filter_map(|m| match m {
            ExecMsg::LazyRows { rows, .. } => Some(rows),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(rows, [Row::from_cells([None, Some("x")])]);
}

// Catalog probes with a schema name that needs quoting (`we'ird`) — the names travel as bound
// parameters, so nothing is escaped by hand. Run with:
//   cargo test --release live_catalog_params -- --ignored --nocapture
#[test]
#[ignore]
fn live_catalog_params() {
    use crate::catalog::*;
    let mut c = crate::connections::connect_session(&live_params()).expect("connect");
    c.batch_execute(
        r#"DROP SCHEMA IF EXISTS "we'ird" CASCADE; CREATE SCHEMA "we'ird";
           CREATE TABLE "we'ird".t1 (a int NOT NULL DEFAULT 7, b text);
           CREATE FUNCTION "we'ird".f(x int) RETURNS int LANGUAGE sql AS 'SELECT x';"#,
    )
    .expect("setup");
    let schema = "we'ird".to_owned();
    assert!(list_schemas(&mut c).unwrap().contains(&schema));
    let objs = list_objects_in_schema(&mut c, &schema).unwrap();
    assert!(objs.contains(&("Tables".into(), "t1".into())), "{objs:?}");
    assert!(
        objs.contains(&("Functions".into(), "f(x integer)".into())),
        "{objs:?}"
    );
    let cols = object_columns(&mut c, &schema, "t1")
        .unwrap()
        .expect("t1 exists");
    let col = |name: &str, ty: &str, nullable: bool, default: &str| crate::metadata::MetaCol {
        name: name.to_owned(),
        ty: ty.to_owned(),
        nullable,
        default: default.to_owned(),
    };
    assert_eq!(cols[0], col("a", "integer", false, "7"));
    assert_eq!(cols[1], col("b", "text", true, ""));
    assert_eq!(object_columns(&mut c, &schema, "gone").unwrap(), None);
    let scanned = scan_schema(&mut c, &schema).unwrap();
    assert!(scanned
        .iter()
        .any(|(_, n, cols)| n == "t1" && cols.len() == 2));
    let fps = schema_fingerprints(&mut c, std::slice::from_ref(&schema)).unwrap();
    assert!(fps.get(&schema).is_some_and(|f| f.len() == 32), "{fps:?}");
    // t1 + f + 2 attributes
    assert_eq!(
        count_meta_rows(&mut c, std::slice::from_ref(&schema)).unwrap(),
        4
    );
    c.batch_execute(r#"DROP SCHEMA "we'ird" CASCADE"#).unwrap();
}

// The control connection: its kill switch ends another backend, and when its own backend dies the
// liveness ping reports it lost (within one ping interval). Run with:
//   cargo test --release live_control_connection -- --ignored --nocapture
#[test]
#[ignore]
fn live_control_connection() {
    use crate::connections::connect_session;
    let p = live_params();
    let pid_of = |c: &mut postgres::Client| -> i32 {
        c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0)
    };
    let mut control = connect_session(&p).expect("connect");
    let control_pid = pid_of(&mut control);
    let h = crate::control::start(control, egui::Context::default());

    // kill switch
    let mut victim = connect_session(&p).expect("connect");
    let victim_pid = pid_of(&mut victim);
    h.terminate(victim_pid);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        victim.simple_query("SELECT 1").is_err(),
        "the victim session was terminated"
    );
    assert!(
        h.rx.try_recv().is_err(),
        "terminating ANOTHER backend doesn't lose the control connection"
    );

    // liveness: the control's own backend is killed from the side
    let mut side = connect_session(&p).expect("connect");
    side.execute("SELECT pg_terminate_backend($1)", &[&control_pid])
        .unwrap();
    match h.rx.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(crate::control::ControlMsg::Lost(reason)) => println!("lost: {reason}"),
        Err(e) => panic!("the lost control connection was not reported: {e}"),
    }
}

// ---------------------------------------------------------------- run model (channel-driven)

/// A fake parked stream on tab 0: its handle on the tab, its command receiver returned.
fn park_fake_stream(
    a: &mut JustQueryApp,
    stream: u32,
) -> std::sync::mpsc::Receiver<connections::FetchCmd> {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    a.tabs[0].streams.push(crate::StreamCtl {
        stream,
        pid: 0,
        cmd: cmd_tx,
        stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    cmd_rx
}

fn lazy_begin(
    stream: u32,
) -> (
    connections::ExecMsg,
    std::sync::mpsc::Receiver<connections::FetchCmd>,
) {
    let (cmd, cmd_rx) = std::sync::mpsc::channel();
    let msg = connections::ExecMsg::LazyBegin {
        stream,
        pid: 0,
        cols: vec!["a".into()],
        sql: "select 1".into(),
        label: "Select_1".into(),
        cmd,
        stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    (msg, cmd_rx)
}

#[test]
fn multisession_start_phase_keeps_the_tab_busy_while_a_grid_parks() {
    // statement 1 parks after its first page while statement 2 is still executing: the tab
    // stays running (Execute dimmed, Stop live) until BatchDone — and the parked servant's
    // cancel token / pid are dropped so a Stop can't hit the parked backend
    let mut a = app_with_sql("select 1; select 2");
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let t = &mut a.tabs[0];
        t.exec_rx = Some(rx);
        t.exec_mode = crate::RunMode::Multi;
        t.running = true;
        t.executing = true;
        t.backend_pid = 4242;
    }
    let (begin, _cmd_rx) = lazy_begin(7);
    tx.send(begin).unwrap();
    tx.send(connections::ExecMsg::LazyMore {
        stream: 7,
        budget_hit: false,
    })
    .unwrap();
    a.poll_exec(&test_ctx());
    let t = &a.tabs[0];
    assert!(t.running && t.executing, "later statements still execute");
    assert!(
        t.exec_cancel.is_none() && t.backend_pid == 0,
        "parked servant: no Stop target"
    );
    assert_eq!(t.streams.len(), 1);

    tx.send(connections::ExecMsg::BatchDone).unwrap();
    a.poll_exec(&test_ctx());
    let t = &a.tabs[0];
    assert!(
        !t.running && !t.executing,
        "the start phase is over; the parked grid is idle"
    );
    assert!(
        t.exec_rx.is_some(),
        "a parked stream keeps the run channel open"
    );
}

#[test]
fn stop_escalation_ends_with_the_execution_phase() {
    // a force-stop confirmed during a multisession batch must not linger: once BatchDone lands
    // the next fetch on a parked grid would otherwise trip the 3 s "abandon the session" check
    let mut a = app_with_sql("select 1; select 2");
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let t = &mut a.tabs[0];
        t.exec_rx = Some(rx);
        t.exec_mode = crate::RunMode::Multi;
        t.running = true;
        t.executing = true;
        t.stop_requested = true;
        t.stop_since = Some(std::time::Instant::now());
        t.force_stop_at = Some(std::time::Instant::now());
    }
    let _cmd_rx = park_fake_stream(&mut a, 7);
    tx.send(connections::ExecMsg::BatchDone).unwrap();
    a.poll_exec(&test_ctx());
    let t = &a.tabs[0];
    assert!(t.force_stop_at.is_none() && t.stop_since.is_none() && !t.stop_requested);
    assert!(!t.running);
}

#[test]
fn parked_stream_idle_clock_restarts_when_a_fetch_settles() {
    // the idle timeout counts from the last SETTLED fetch, not from when it was sent: a page that
    // took longer than the timeout must not be closed the instant it lands
    let mut a = app_with_sql("select 1");
    a.settings.results.stream_idle_secs = 300;
    let (tx, rx) = std::sync::mpsc::channel();
    let cmd_rx = park_fake_stream(&mut a, 0);
    {
        let t = &mut a.tabs[0];
        t.exec_rx = Some(rx);
        t.exec_mode = crate::RunMode::Session;
        t.running = true;
        t.last_fetch = Some(std::time::Instant::now() - std::time::Duration::from_secs(1000));
        let mut rs = ResultSet::new(vec!["a".into()], vec![]);
        rs.lazy = true;
        rs.fetching = true;
        t.panel.push(ResultTab::Data(rs));
    }
    tx.send(connections::ExecMsg::LazyMore {
        stream: 0,
        budget_hit: false,
    })
    .unwrap();
    a.poll_exec(&test_ctx());
    assert!(!a.tabs[0].running);
    assert!(a.tabs[0]
        .last_fetch
        .is_some_and(|l| l.elapsed().as_secs() < 5));
    a.close_idle_streams();
    assert_eq!(
        a.tabs[0].streams.len(),
        1,
        "a freshly settled stream is not idle"
    );
    assert!(cmd_rx.try_recv().is_err(), "no Close was sent");
    // …but one idle for longer than the timeout is closed (Close, not Abandon: the session stays)
    a.tabs[0].last_fetch = Some(std::time::Instant::now() - std::time::Duration::from_secs(301));
    a.close_idle_streams();
    assert!(a.tabs[0].streams.is_empty());
    assert!(matches!(
        cmd_rx.try_recv(),
        Ok(connections::FetchCmd::Close)
    ));
}

#[test]
fn a_run_launched_while_the_worker_closes_a_stream_is_queued_and_stop_drops_it() {
    // the worker still owns the session while it drains a closed stream (`exec_rx` lives until
    // `Done`): a run launched then waits for it instead of opening a second session; a Stop
    // meanwhile simply drops the queued run
    let mut a = app_with_sql("select 2");
    let (_tx, rx) = std::sync::mpsc::channel::<connections::ExecMsg>();
    {
        let t = &mut a.tabs[0];
        t.exec_rx = Some(rx);
        t.exec_mode = crate::RunMode::Session;
        t.running = false; // the drain window: nothing visibly runs
    }
    a.launch_run(
        0,
        vec![("select 2".into(), 1)],
        None,
        crate::RunMode::Session,
    );
    let t = &a.tabs[0];
    assert!(t.pending_exec.is_some(), "queued behind the closing stream");
    assert!(t.running, "busy at once, so a second launch can't race in");
    a.cancel_running_query();
    let t = &a.tabs[0];
    assert!(t.pending_exec.is_none() && !t.running && !t.stop_requested);
}

#[test]
fn closing_a_tab_abandons_its_streams_and_the_panel_close_keeps_the_session() {
    let mut a = app_with_sql("select 1");
    let cmd_rx = park_fake_stream(&mut a, 0);
    a.tabs[0].exec_mode = crate::RunMode::Session;
    a.close_lazy_stream(0);
    assert!(
        matches!(cmd_rx.try_recv(), Ok(connections::FetchCmd::Close)),
        "session stream: Close"
    );

    let mut a = app_with_sql("select 1");
    let cmd_rx = park_fake_stream(&mut a, 3);
    a.tabs[0].exec_mode = crate::RunMode::Multi;
    a.close_lazy_stream(0);
    assert!(
        matches!(cmd_rx.try_recv(), Ok(connections::FetchCmd::Abandon)),
        "disposable session: Abandon"
    );

    let mut a = app_with_sql("select 1");
    let cmd_rx = park_fake_stream(&mut a, 0);
    a.tabs[0].exec_mode = crate::RunMode::Session;
    a.close_tab(0);
    assert!(
        matches!(cmd_rx.try_recv(), Ok(connections::FetchCmd::Abandon)),
        "tab gone: Abandon"
    );
}

#[test]
fn disarming_a_live_grid_marks_it_partial_and_a_status_sheet_has_a_null_line() {
    let mut rs = ResultSet::new(vec!["a".into()], vec![]);
    rs.lazy = true;
    let mut panel = vec![ResultTab::Data(rs)];
    crate::disarm_lazy_grids(&mut panel);
    let ResultTab::Data(rs) = &panel[0] else {
        panic!()
    };
    assert!(rs.stale && rs.truncated && !rs.lazy);

    let st = ResultSet::status(false, "x", 0, "boom");
    assert!(
        st.rows[0].is_null(1),
        "no source line → a real NULL, not the dash as text"
    );
    assert_eq!(
        ResultSet::status(true, "x", 12, "ok").rows[0].cell(1),
        Some("12")
    );
}

// ---------------------------------------------------------------- live: stream close verbs

/// A direct control connection (never through the pooler) for `pg_stat_activity` checks.
fn live_control() -> postgres::Client {
    crate::connections::connect_session(&live_params()).expect("control connection")
}

fn backend_state(c: &mut postgres::Client, pid: i32) -> Option<(String, String)> {
    c.query_opt(
        "SELECT state, coalesce(wait_event, '') FROM pg_stat_activity WHERE pid = $1",
        &[&pid],
    )
    .expect("pg_stat_activity")
    .map(|r| (r.get::<_, Option<String>>(0).unwrap_or_default(), r.get(1)))
}

/// Park a huge COPY stream (the worker reads one page and stops; the backend fills the socket
/// and blocks in `ClientWrite` — the user's PgBouncer scenario) and return everything needed to
/// end it: the stream's command sender, the backend pid, the message receiver and the thread.
fn park_huge_stream(
    p: crate::connections::ConnParams,
) -> (
    std::sync::mpsc::Sender<crate::connections::FetchCmd>,
    i32,
    std::sync::mpsc::Receiver<crate::connections::ExecMsg>,
    std::thread::JoinHandle<()>,
) {
    use crate::connections::{run_statements_worker, ExecMsg};
    let (tx, rx) = std::sync::mpsc::channel();
    let stmts = vec![(
        "SELECT g, repeat('x', 200) AS pad FROM generate_series(1, 5000000) g".to_owned(),
        1usize,
    )];
    let h = std::thread::spawn(move || run_statements_worker(None, p, stmts, tx, 20));
    let (mut pid, mut cmd) = (0i32, None);
    loop {
        match rx.recv().expect("worker channel") {
            ExecMsg::Ready { pid: id, .. } => pid = id,
            ExecMsg::LazyBegin { cmd: c, .. } => cmd = Some(c),
            ExecMsg::LazyRows { .. } => {}
            ExecMsg::LazyMore { .. } => break, // the first page landed: parked
            other => panic!("unexpected message before the park: {}", msg_name(&other)),
        }
    }
    assert!(pid > 0, "backend pid probed");
    (
        cmd.expect("LazyBegin handed the command channel"),
        pid,
        rx,
        h,
    )
}

fn msg_name(m: &crate::connections::ExecMsg) -> &'static str {
    use crate::connections::ExecMsg::*;
    match m {
        Ready { .. } => "Ready",
        Result(_) => "Result",
        Status { .. } => "Status",
        LazyBegin { .. } => "LazyBegin",
        LazyRows { .. } => "LazyRows",
        LazyMore { .. } => "LazyMore",
        LazyEnd { .. } => "LazyEnd",
        BatchDone => "BatchDone",
        Done(_) => "Done",
    }
}

/// Wait (≤ `secs`) for the backend to reach `ClientWrite` — the parked state.
fn wait_client_write(ctl: &mut postgres::Client, pid: i32, secs: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if backend_state(ctl, pid).is_some_and(|(_, w)| w == "ClientWrite") {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

fn abandon_scenario(p: crate::connections::ConnParams, via: &str) {
    let (cmd, pid, rx, h) = park_huge_stream(p);
    let mut ctl = live_control();
    assert!(
        backend_state(&mut ctl, pid).is_some(),
        "{via}: backend {pid} is there while parked"
    );
    let parked = wait_client_write(&mut ctl, pid, 5);
    println!("live_abandon ({via}): backend {pid} parked in ClientWrite: {parked}");
    let t0 = std::time::Instant::now();
    cmd.send(crate::connections::FetchCmd::Abandon).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while backend_state(&mut ctl, pid).is_some() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        backend_state(&mut ctl, pid).is_none(),
        "{via}: backend {pid} still alive {:?} after Abandon",
        t0.elapsed()
    );
    // the worker reports the session gone and ends
    let mut done_none = false;
    while let Ok(m) = rx.recv_timeout(std::time::Duration::from_secs(5)) {
        if let crate::connections::ExecMsg::Done(c) = m {
            done_none = c.is_none();
            break;
        }
    }
    assert!(
        done_none,
        "{via}: Abandon ends with Done(None) — the session was dropped"
    );
    h.join().unwrap();
    println!(
        "live_abandon ({via}) OK: backend gone in {:?}",
        t0.elapsed()
    );
}

fn close_scenario(p: crate::connections::ConnParams, via: &str) {
    let (cmd, pid, rx, h) = park_huge_stream(p);
    let mut ctl = live_control();
    let parked = wait_client_write(&mut ctl, pid, 5);
    println!("live_close ({via}): backend {pid} parked in ClientWrite: {parked}");
    let t0 = std::time::Instant::now();
    cmd.send(crate::connections::FetchCmd::Close).unwrap();
    // Close = cancel + bounded drain: within the budget the worker either hands the session back
    // (the cancel landed) or gives it up (Done(None)); either way the backend must not stay
    // parked — it is idle (reusable session) or gone
    let mut outcome = None;
    while let Ok(m) = rx.recv_timeout(std::time::Duration::from_secs(10)) {
        if let crate::connections::ExecMsg::Done(c) = m {
            outcome = Some(c.is_some());
            break;
        }
    }
    let kept = outcome.expect("Done within 10 s");
    let took = t0.elapsed();
    assert!(
        took < std::time::Duration::from_secs(6),
        "{via}: Close took {took:?} — the drain must be bounded"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let settled = loop {
        match backend_state(&mut ctl, pid) {
            None => break true,
            Some((state, _)) if state == "idle" => break true,
            _ if std::time::Instant::now() > deadline => break false,
            _ => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    };
    assert!(
        settled,
        "{via}: backend {pid} neither idle nor gone after Close"
    );
    h.join().unwrap();
    println!(
        "live_close ({via}) OK in {took:?}: session {}",
        if kept {
            "kept (cancel landed)"
        } else {
            "dropped (drain budget)"
        }
    );
}

fn pgbouncer_params() -> Option<crate::connections::ConnParams> {
    std::env::var("JQ_TEST_PGB_PORT")
        .ok()
        .map(|port| crate::connections::ConnParams {
            port,
            ..live_params()
        })
}

// A tab close must end a parked backend at once — the socket close is the only thing that
// reliably stops a backend blocked in ClientWrite, directly or behind a pooler. Run with:
//   JQ_TEST_PORT=54329 JQ_TEST_PGB_PORT=64329 cargo test --release live_abandon -- --ignored --nocapture
#[test]
#[ignore]
fn live_abandon_ends_the_parked_backend() {
    abandon_scenario(live_params(), "direct");
    match pgbouncer_params() {
        Some(p) => abandon_scenario(p, "pgbouncer"),
        None => println!("live_abandon: JQ_TEST_PGB_PORT unset — pooler scenario skipped"),
    }
}

// A panel close keeps the tab's session when the cancel lands, and gives the session up within
// the drain budget when it does not — never a drain of the whole tail. Run with:
//   JQ_TEST_PORT=54329 JQ_TEST_PGB_PORT=64329 cargo test --release live_close -- --ignored --nocapture
#[test]
#[ignore]
fn live_close_is_bounded_and_leaves_no_parked_backend() {
    close_scenario(live_params(), "direct");
    match pgbouncer_params() {
        Some(p) => close_scenario(p, "pgbouncer"),
        None => println!("live_close: JQ_TEST_PGB_PORT unset — pooler scenario skipped"),
    }
}

// A failing statement stops a multisession batch exactly like a session run: nothing after it
// starts. Run with:
//   JQ_TEST_PORT=54329 cargo test --release live_multisession_stops -- --ignored --nocapture
#[test]
#[ignore]
fn live_multisession_stops_at_the_failed_statement() {
    use crate::connections::{run_statements_multisession, ExecMsg};
    let p = live_params();
    let (tx, rx) = std::sync::mpsc::channel();
    let stmts = vec![
        ("DROP TABLE IF EXISTS _jq_ms_stop".to_owned(), 1usize),
        ("SELECT nope".to_owned(), 2),
        ("CREATE TABLE _jq_ms_stop (id int)".to_owned(), 3),
    ];
    std::thread::spawn(move || run_statements_multisession(p, stmts, tx, 20));
    let mut statuses = Vec::new();
    while let Ok(m) = rx.recv() {
        match m {
            ExecMsg::Status { ok, line, text, .. } => statuses.push((ok, line, text)),
            ExecMsg::BatchDone => break,
            _ => {}
        }
    }
    assert_eq!(
        statuses.len(),
        2,
        "the DROP, then the error — nothing after: {statuses:?}"
    );
    assert!(statuses[0].0 && statuses[0].1 == 1, "{statuses:?}");
    assert!(
        !statuses[1].0 && statuses[1].1 == 2 && statuses[1].2.contains("nope"),
        "{statuses:?}"
    );
    let mut c = live_control();
    let exists: bool = c
        .query_one("SELECT to_regclass('_jq_ms_stop') IS NOT NULL", &[])
        .unwrap()
        .get(0);
    assert!(
        !exists,
        "the CREATE after the failed statement must never run"
    );
}

#[test]
fn a_connect_attempt_times_out_instead_of_pinning_the_overlay() {
    // the probe thread never answers (its sender is held alive, unanswered): past the deadline
    // the attempt is reported as timed out, the staged identity dropped, the overlay gone
    let mut app = JustQueryApp::default();
    let (_tx, rx) = std::sync::mpsc::channel();
    app.connect_rx = Some(rx);
    app.connect_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(21));
    app.pending_label = "x".into();
    app.poll_connect(&test_ctx());
    assert!(app.connect_rx.is_none(), "the attempt was given up");
    assert!(
        app.error_modal
            .as_deref()
            .is_some_and(|m| m.contains("timed out")),
        "{:?}",
        app.error_modal
    );
    assert!(
        app.pending_label.is_empty(),
        "the staged identity is dropped"
    );
}

// ---------------------------------------------------------------- the grid selection's owner

// The grid selection is app-level state (one grid on screen at a time) but belongs to the tab it
// was made on: switching tabs must drop it, or the same row numbers light up in the other tab's
// grid and Ctrl+C copies rows nobody selected there.
#[test]
fn grid_selection_stays_with_its_tab() {
    let mut app = JustQueryApp::default();
    for _ in 0..2 {
        app.new_tab();
        let rows = (0..5).map(|i| Row::from_texts([i.to_string()])).collect();
        let grid = ResultSet::new(vec!["n".to_owned()], rows);
        app.tabs[app.active_tab].panel.push(ResultTab::Data(grid));
    }
    app.active_tab = 0;
    render_main(&mut app, 1);
    app.update_row_sel(2, false, false); // a "#"-gutter click on row 3 of tab 0's grid
    render_main(&mut app, 2);
    assert!(
        app.grid_rows.contains(&2),
        "the selection survives frames on its own tab"
    );
    app.active_tab = 1;
    render_main(&mut app, 1);
    assert!(
        app.grid_rows.is_empty() && app.grid_sel.is_none(),
        "the selection must not follow the user to another tab"
    );
}

// ---------------------------------------------------------------- live: nothing outlives its tab / the app

/// A live app: connected (its control connection on its own thread, a direct session — never
/// through the pooler), no tabs yet. Returns the app and the control connection's backend pid.
fn live_app() -> (JustQueryApp, i32) {
    let params = live_params();
    let mut control = crate::connections::connect_session(&params).expect("control connection");
    let control_pid: i32 = control
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let app = JustQueryApp {
        connected: true,
        conn_params: Some(params),
        control: Some(crate::control::start(control, test_ctx())),
        ..Default::default()
    };
    (app, control_pid)
}

/// Open a tab on `sql` and launch it in session mode; returns the tab's index.
fn live_launch(app: &mut JustQueryApp, sql: &str) -> usize {
    app.new_tab();
    set_sql(app, sql);
    app.execute(RunMode::Session);
    app.active_tab
}

/// Drive the app's worker message loop until `done` holds (the test fails after 20 s).
fn pump_until(app: &mut JustQueryApp, what: &str, done: impl Fn(&JustQueryApp) -> bool) {
    let ctx = test_ctx();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done(app) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        app.poll_exec(&ctx);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Wait (at most `secs`) for backend `pid` to leave `pg_stat_activity`; whether it did.
fn backend_gone_within(side: &mut postgres::Client, pid: i32, secs: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if backend_state(side, pid).is_none() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

// Closing a tab mid-statement must end that statement on the server — even when the gentle
// CancelRequest never lands (simulated here by taking the token away, so NO cancel is sent at
// all): the backend is terminated over the control connection. Run with:
//   JQ_TEST_PORT=54329 cargo test --release live_closing_a_tab -- --ignored --nocapture
#[test]
#[ignore]
fn live_closing_a_tab_ends_its_running_statement() {
    let (mut app, _) = live_app();
    let tab = live_launch(&mut app, "SELECT pg_sleep(600)");
    pump_until(&mut app, "the worker's backend pid", |a| {
        a.tabs[tab].backend_pid != 0
    });
    let pid = app.tabs[tab].backend_pid;
    let mut side = live_control();
    // let the statement actually start before pulling the tab out from under it
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while backend_state(&mut side, pid).map(|(state, _)| state) != Some("active".to_owned()) {
        assert!(
            std::time::Instant::now() < deadline,
            "pg_sleep never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    app.tabs[tab].exec_cancel = None; // the cancel is "lost": only the terminate can end it
    app.close_tab(tab);
    assert!(
        backend_gone_within(&mut side, pid, 5),
        "the statement of a closed tab kept running on the server: {:?}",
        backend_state(&mut side, pid)
    );
}

// Exiting the app must leave NOTHING of ours on the server: a statement still executing, a
// parked result stream, an idle tab session and the control connection itself all end before
// `on_exit` returns control to `main` (a backend only notices a vanished client when it next
// talks to it — a long statement would otherwise run on, and commit). Run with:
//   JQ_TEST_PORT=54329 cargo test --release live_exit -- --ignored --nocapture
#[test]
#[ignore]
fn live_exit_leaves_no_session_behind() {
    let (mut app, control_pid) = live_app();
    // tab 0: an idle session (a finished two-statement run hands the connection back)
    let idle = live_launch(&mut app, "SELECT 1; SELECT 2");
    pump_until(&mut app, "the idle tab's session", |a| {
        a.tabs[idle].client.is_some()
    });
    let idle_pid = app.tabs[idle].backend_pid;
    // tab 1: a parked stream — the backend blocks in ClientWrite on a huge result
    let parked = live_launch(
        &mut app,
        "SELECT g, repeat('x', 200) AS pad FROM generate_series(1, 5000000) g",
    );
    pump_until(&mut app, "the parked stream", |a| {
        !a.tabs[parked].streams.is_empty() && !a.tabs[parked].running
    });
    let parked_pid = app.tabs[parked].streams[0].pid;
    // tab 2: a statement still executing
    let busy = live_launch(&mut app, "SELECT pg_sleep(600)");
    pump_until(&mut app, "the executing tab's backend pid", |a| {
        a.tabs[busy].backend_pid != 0
    });
    let busy_pid = app.tabs[busy].backend_pid;
    assert!(idle_pid > 0 && parked_pid > 0 && busy_pid > 0);

    let started = std::time::Instant::now();
    eframe::App::on_exit(&mut app);
    let took = started.elapsed();
    assert!(
        took < std::time::Duration::from_secs(5),
        "the exit must stay prompt, took {took:?}"
    );
    // `on_exit` has returned: from here the process would be gone, so nothing may still be
    // "about to" close — every backend is checked without driving the app any further
    let mut side = live_control();
    for (what, pid) in [
        ("the executing statement", busy_pid),
        ("the parked stream", parked_pid),
        ("the idle tab session", idle_pid),
        ("the control connection", control_pid),
    ] {
        assert!(
            backend_gone_within(&mut side, pid, 3),
            "{what} outlived the app: {:?}",
            backend_state(&mut side, pid)
        );
    }
    println!("live_exit: every session gone, on_exit took {took:?}");
}

// A `terminate` queued right before the control connection shuts down is still delivered (the
// thread runs every queued command first), and the shutdown closes the control session itself.
//   JQ_TEST_PORT=54329 cargo test --release live_control_shutdown -- --ignored --nocapture
#[test]
#[ignore]
fn live_control_shutdown_delivers_queued_terminates() {
    use crate::connections::connect_session;
    let p = live_params();
    let pid_of = |c: &mut postgres::Client| -> i32 {
        c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0)
    };
    let mut control = connect_session(&p).expect("connect");
    let control_pid = pid_of(&mut control);
    let handle = crate::control::start(control, egui::Context::default());
    let mut victims: Vec<postgres::Client> = (0..3)
        .map(|_| connect_session(&p).expect("connect"))
        .collect();
    let victim_pids: Vec<i32> = victims.iter_mut().map(pid_of).collect();
    for pid in &victim_pids {
        handle.terminate(*pid);
    }
    handle.shutdown(std::time::Duration::from_secs(5));
    let mut side = live_control();
    for pid in victim_pids.into_iter().chain([control_pid]) {
        assert!(
            backend_gone_within(&mut side, pid, 2),
            "backend {pid} survived the shutdown"
        );
    }
}
