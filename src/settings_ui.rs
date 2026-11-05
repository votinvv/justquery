//! Settings Manager — the third left-dock manager: the list of preference sections, each opening
//! (double-click) as its own tab, a singleton per section. A section tab edits a DRAFT copy of the
//! preferences (`Tab::settings_draft`); its `*` marker means "the draft's section differs from the
//! live values", so reverting an edit by hand clears it again. Save (Ctrl+S / the toolbar) writes
//! `settings.json` and applies the section at once. The data model is `settings.rs`.

use crate::settings::Section;
use crate::theme::{self, p};
use crate::widgets::{island_box, island_shadow_under, manager_row, style_scrollbar, styled_combo};
use crate::{ic, JustQueryApp, LeftPanel, Tab, TabKind};
use eframe::egui;
use egui::{Margin, RichText, Vec2};

impl JustQueryApp {
    /// The Settings Manager dock — header + the section list in a white island. Early-returns
    /// unless it owns the dock. No sub-toolbar: the sections have no verbs of their own
    /// (double-click opens a section, Save lives on its tab).
    pub(crate) fn settings_manager_panel(&mut self, ui: &mut egui::Ui) {
        if self.left_panel != Some(LeftPanel::Settings) {
            return;
        }
        let mut open: Option<Section> = None;
        // the dock width is shared by every manager via the common panel id "left_panel"
        let closed = crate::widgets::manager_dock(ui, "Settings Manager", |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(p().panel2).inner_margin(Margin {
                    left: crate::CHROME_GUTTER as i8,
                    right: crate::CHROME_GUTTER as i8,
                    top: crate::CHROME_GUTTER as i8, // 4px between the header and the island
                    bottom: 0,
                }))
                .show(ui, |ui| {
                    // (section, unsaved): a section whose open tab carries unsaved edits reads
                    // "Title *" — the tab-title convention, mirrored in the list
                    let rows: Vec<(Section, bool)> = Section::ALL
                        .iter()
                        .map(|&s| {
                            let unsaved = self.tabs.iter().any(|t| {
                                matches!(t.kind, TabKind::Settings(k) if k == s)
                                    && self.settings_unsaved(t)
                            });
                            (s, unsaved)
                        })
                        .collect();
                    crate::widgets::island_panel(ui, p().ivory, |ui| {
                        ui.set_min_size(ui.available_size());
                        // rows fill to the very frame — the border is redrawn ON TOP after the list
                        let clip = ui.max_rect();
                        ui.set_clip_rect(clip);
                        crate::widgets::style_scrollbar_overlay(ui);
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for (s, unsaved) in rows {
                                    let label = if unsaved {
                                        format!("{} *", s.title())
                                    } else {
                                        s.title().to_owned()
                                    };
                                    let selected = self.settings_sel == Some(s);
                                    let resp = manager_row(ui, 0.0, ic::SETTINGS, &label, selected);
                                    // double-click opens the section's tab; a plain click selects
                                    // on PRESS (as the Connection Manager does)
                                    if resp.double_clicked() {
                                        open = Some(s);
                                    } else if resp.is_pointer_button_down_on() {
                                        self.settings_sel = Some(s);
                                        ui.ctx().request_repaint();
                                    }
                                }
                            });
                    });
                });
        });
        if closed {
            self.left_panel = None;
        }
        if let Some(s) = open {
            self.settings_sel = Some(s);
            self.open_settings_tab(s);
        }
    }

    /// Open (or focus) the tab of `section` — a singleton per section. A fresh tab's draft starts
    /// as a copy of the live values.
    pub(crate) fn open_settings_tab(&mut self, section: Section) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::Settings(s) if s == section))
        {
            self.active_tab = i;
            self.focus_editor = true;
            return;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id, section.title().to_owned());
        tab.kind = TabKind::Settings(section);
        tab.settings_draft = Some(self.settings.clone());
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.focus_editor = true;
    }

    /// True when `t` is a settings tab whose draft differs from the live values of its section —
    /// the `*` marker, the lit Save and the close-confirm. Edits reverted by hand read as saved.
    pub(crate) fn settings_unsaved(&self, t: &Tab) -> bool {
        match (&t.kind, &t.settings_draft) {
            (TabKind::Settings(s), Some(d)) => d.section_differs(&self.settings, *s),
            _ => false,
        }
    }

    /// Save the active settings tab: its section goes live, `settings.json` is written, and the
    /// section applies at once — every value is read live from `App::settings` where it matters,
    /// and the theme is pushed into egui by the frame loop (`sync_theme`), since Save has no ctx.
    pub(crate) fn save_settings_tab(&mut self) {
        let Some(t) = self.cur() else { return };
        let (TabKind::Settings(section), Some(draft)) = (&t.kind, &t.settings_draft) else {
            return;
        };
        let (section, draft) = (*section, draft.clone());
        // write first, apply only once the file took it — a failed write reports and leaves
        // the tab unsaved (its draft still differs from the live section)
        let mut next = self.settings.clone();
        next.take_section(&draft, section);
        match next.save() {
            Ok(()) => self.settings = next,
            Err(e) => self.error_modal = Some(format!("Settings not saved: {e}")),
        }
    }

    /// Push a theme that changed outside the shortcut path (a saved Appearance section) into egui.
    /// Cheap; runs every frame.
    pub(crate) fn sync_theme(&self, ctx: &egui::Context) {
        if theme::current_theme() != self.settings.app_theme() {
            theme::set_theme(ctx, self.settings.app_theme());
        }
    }

    /// A settings section page: the section title, then its fields — each a label, the control and
    /// a one-line hint — editing the tab's draft. Laid flat on the data sheet like the Scan page.
    pub(crate) fn settings_tab(&mut self, ui: &mut egui::Ui) {
        let idx = self.active_tab.min(self.tabs.len().saturating_sub(1));
        let margin = self.island_margin();
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        let TabKind::Settings(section) = t.kind else {
            return;
        };
        let Some(draft) = t.settings_draft.as_mut() else {
            return; // `open_settings_tab` always seeds the draft
        };

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p().panel2).inner_margin(margin))
            .show(ui, |ui| {
                let sheet = ui.max_rect();
                island_shadow_under(ui.painter(), sheet);
                island_box(ui.painter(), sheet, p().data_bg, crate::RADIUS_ISLAND);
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
                                theme::style_modal_widgets(ui);
                                ui.set_max_width(600.0);
                                ui.label(
                                    RichText::new(section.title())
                                        .font(theme::ui_bold_font(crate::HEADING_SIZE))
                                        .color(p().text),
                                );
                                ui.add_space(12.0);
                                match section {
                                    Section::Appearance => {
                                        let themes = ["Light".to_owned(), "Dark".to_owned()];
                                        setting_row(
                                            ui,
                                            "Theme",
                                            "Ctrl+Shift+D toggles it too; the choice is remembered \
                                             across launches.",
                                            |ui| {
                                                let cur = usize::from(draft.appearance.theme == "dark");
                                                if let Some(i) = styled_combo(
                                                    ui,
                                                    "settings_theme",
                                                    160.0,
                                                    crate::BODY_SIZE,
                                                    true,
                                                    Some(cur),
                                                    &themes,
                                                ) {
                                                    draft.appearance.theme =
                                                        if i == 1 { "dark" } else { "light" }.to_owned();
                                                }
                                            },
                                        );
                                    }
                                    Section::Editor => {
                                        setting_row(
                                            ui,
                                            "Mouse wheel — rows per notch",
                                            "One click of the wheel scrolls this many rows, in the \
                                             SQL editor and the result grid alike.",
                                            |ui| {
                                                draft.editor.wheel_lines =
                                                    num(ui, "wheel_lines", draft.editor.wheel_lines, 1, 30);
                                            },
                                        );
                                    }
                                    Section::Results => {
                                        setting_row(
                                            ui,
                                            "Rows on a fresh result panel",
                                            "The panel is sized to show this many rows until you \
                                             drag it; a run also fetches this many rows first.",
                                            |ui| {
                                                draft.results.default_rows =
                                                    num(ui, "default_rows", draft.results.default_rows, 1, 500);
                                            },
                                        );
                                        setting_row(
                                            ui,
                                            "Parked stream idle timeout, s",
                                            "A result still fetchable from the server holds a snapshot \
                                             and locks; after this long with no fetch it is closed and \
                                             the grid keeps what was fetched.",
                                            |ui| {
                                                draft.results.stream_idle_secs = num(
                                                    ui,
                                                    "stream_idle_secs",
                                                    draft.results.stream_idle_secs,
                                                    10,
                                                    86_400,
                                                );
                                            },
                                        );
                                        setting_row(
                                            ui,
                                            "Fetch-to-end warning, MB",
                                            "\"Fetch to end\" pauses after this much raw data and asks \
                                             before going on — everything fetched stays in memory.",
                                            |ui| {
                                                draft.results.fetch_warn_mb = num(
                                                    ui,
                                                    "fetch_warn_mb",
                                                    draft.results.fetch_warn_mb,
                                                    1,
                                                    100_000,
                                                );
                                            },
                                        );
                                    }
                                }
                            });
                    });
            });
    }
}

/// One setting: a dim label, the control, a dim one-line hint, then the form's 16px air.
fn setting_row(ui: &mut egui::Ui, label: &str, hint: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.label(
        RichText::new(label)
            .color(p().text_dim)
            .size(crate::LABEL_SIZE),
    );
    ui.add_space(4.0);
    add(ui);
    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            RichText::new(hint)
                .color(p().text_dim)
                .size(crate::LABEL_SIZE),
        )
        .wrap(),
    );
    ui.add_space(16.0);
}

/// A numeric setting field (the Scan page's `num_field`, keyed under the settings namespace).
fn num(ui: &mut egui::Ui, key: &str, value: u32, min: u32, max: u32) -> u32 {
    crate::meta_manager_modal::num_field(
        ui,
        &format!("settings/{key}"),
        Vec2::new(96.0, theme::FIELD_H),
        value as u64,
        min as u64,
        max as u64,
    ) as u32
}
