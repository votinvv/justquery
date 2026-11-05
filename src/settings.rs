//! App-wide preferences — `%APPDATA%\JustQuery\settings.json`.
//!
//! One JSON object per SECTION (`appearance`, `editor`, `results`); the Settings Manager shows
//! the same sections and opens each as its own tab. Unknown keys are ignored and missing ones take
//! their defaults, so the file stays forward/backward compatible. Saving a section applies it at
//! once — the values are read live from `App::settings` wherever they matter (the theme is pushed
//! into egui on save).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The whole preferences file. `PartialEq` drives the tabs' unsaved marker (draft ≠ saved).
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub(crate) struct Settings {
    pub appearance: Appearance,
    pub editor: Editor,
    pub results: Results,
    /// Legacy (≤ 0.11): the theme lived at the top level as `"theme"`. Read once for the
    /// migration — `appearance.theme` wins when present — and never written again.
    #[serde(skip_serializing)]
    theme: String,
}

/// Look and feel.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub(crate) struct Appearance {
    /// `"light"` / `"dark"`; anything else reads as light.
    pub theme: String,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: "light".to_owned(),
        }
    }
}

/// The SQL editor.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub(crate) struct Editor {
    /// Rows one mouse-wheel notch scrolls (the editor and the result grid alike).
    pub wheel_lines: u32,
}

impl Default for Editor {
    fn default() -> Self {
        Self { wheel_lines: 3 }
    }
}

/// The result panel and its lazy streams.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub(crate) struct Results {
    /// Rows a fresh result panel is sized to show (until the user drags the panel).
    pub default_rows: u32,
    /// A parked stream (a result still fetchable from the server) is cancelled after this long
    /// with no fetch — it holds a server snapshot and locks the whole time.
    pub stream_idle_secs: u32,
    /// "Fetch to end" pauses after this much raw data (MB) and asks before going on.
    pub fetch_warn_mb: u32,
}

impl Default for Results {
    fn default() -> Self {
        Self {
            default_rows: 10,
            stream_idle_secs: 300,
            fetch_warn_mb: 100,
        }
    }
}

/// A section of the preferences — one row in the Settings Manager, one tab when opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Section {
    Appearance,
    Editor,
    Results,
}

impl Section {
    /// Every section, in the manager's order.
    pub const ALL: [Section; 3] = [Section::Appearance, Section::Editor, Section::Results];

    /// The row / tab title.
    pub fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Editor => "Editor",
            Section::Results => "Results",
        }
    }
}

impl Settings {
    fn path() -> Option<PathBuf> {
        Some(crate::appdata_dir()?.join("settings.json"))
    }

    /// Read the file (defaults when missing / unreadable), folding the legacy top-level `theme`
    /// into `appearance` when the file predates the sections.
    pub fn load() -> Self {
        let text = Self::path().and_then(|p| std::fs::read_to_string(p).ok());
        Self::parse(text.as_deref().unwrap_or("{}"))
    }

    /// Parse the file's text (defaults for anything missing or malformed). A pre-sections file
    /// carries the theme as a top-level `theme` key and no `appearance` object — then, and only
    /// then, the legacy key is the truth.
    fn parse(text: &str) -> Self {
        let value: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        let legacy_only = value.get("appearance").is_none();
        let mut s: Self = serde_json::from_value(value).unwrap_or_default();
        if legacy_only && !s.theme.is_empty() {
            s.appearance.theme = std::mem::take(&mut s.theme);
        }
        s.theme.clear();
        s
    }

    /// Write the file. The error is the caller's: a Save from a settings tab reports it (and
    /// keeps the tab unsaved), the theme shortcut shrugs it off.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::path().ok_or("no %APPDATA% — nowhere to keep settings.json")?;
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::write_atomic(&path, text.as_bytes())
            .map_err(|e| format!("could not write {}: {e}", path.display()))
    }

    pub fn app_theme(&self) -> crate::theme::AppTheme {
        if self.appearance.theme == "dark" {
            crate::theme::AppTheme::Dark
        } else {
            crate::theme::AppTheme::Light
        }
    }

    pub fn set_app_theme(&mut self, t: crate::theme::AppTheme) {
        self.appearance.theme = match t {
            crate::theme::AppTheme::Dark => "dark",
            crate::theme::AppTheme::Light => "light",
        }
        .to_owned();
    }

    /// True when `section` differs between `self` and `other` — the unsaved test of a section tab.
    pub fn section_differs(&self, other: &Self, section: Section) -> bool {
        match section {
            Section::Appearance => self.appearance != other.appearance,
            Section::Editor => self.editor != other.editor,
            Section::Results => self.results != other.results,
        }
    }

    /// Copy `section` from `from` into `self` (a section tab's Save).
    pub fn take_section(&mut self, from: &Self, section: Section) {
        match section {
            Section::Appearance => self.appearance = from.appearance.clone(),
            Section::Editor => self.editor = from.editor.clone(),
            Section::Results => self.results = from.results.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_flat_theme_migrates_only_without_a_section() {
        // a pre-sections file: the flat key is the truth
        let s = Settings::parse(r#"{ "theme": "dark" }"#);
        assert_eq!(s.appearance.theme, "dark");
        // an edited file with both: the section wins, even at its default value
        let s = Settings::parse(r#"{ "theme": "dark", "appearance": { "theme": "light" } }"#);
        assert_eq!(s.appearance.theme, "light");
        // malformed → defaults; the legacy key is never written back
        assert_eq!(Settings::parse("not json"), Settings::default());
        let out = serde_json::to_string(&Settings::parse(r#"{ "theme": "dark" }"#)).unwrap();
        assert!(out.starts_with("{\"appearance\""), "{out}");
    }

    #[test]
    fn unknown_keys_and_missing_sections_take_defaults() {
        let s: Settings =
            serde_json::from_str(r#"{ "results": { "default_rows": 25, "bogus": 1 }, "x": {} }"#)
                .unwrap();
        assert_eq!(s.results.default_rows, 25);
        assert_eq!(s.results.stream_idle_secs, 300);
        assert_eq!(s.editor.wheel_lines, 3);
        assert_eq!(s.appearance.theme, "light");
    }

    #[test]
    fn section_diff_and_take() {
        let saved = Settings::default();
        let mut draft = saved.clone();
        draft.editor.wheel_lines = 5;
        assert!(draft.section_differs(&saved, Section::Editor));
        assert!(!draft.section_differs(&saved, Section::Results));
        let mut target = saved.clone();
        target.take_section(&draft, Section::Editor);
        assert_eq!(target, draft);
    }
}
