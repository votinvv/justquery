//! Open / Save / Save As for editor tabs, backed by the native Win32 dialogs in [`crate::dialog`].
//! All methods hang off [`crate::JustQueryApp`].
//!
//! The file is NOT read in full: the document is mapped via mmap (see [`crate::doc`]); files
//! larger than the threshold open in the background with progress shown on the editor sheet.

use crate::doc::{Document, ASYNC_THRESHOLD};
use crate::{dialog, JustQueryApp, Tab, TabDoc, TabKind};
use std::path::Path;

impl JustQueryApp {
    pub(crate) fn title_from_path(path: &Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled.sql".to_owned())
    }

    /// Open a file in a new tab via the native dialog.
    pub(crate) fn open_file(&mut self) {
        let Some(path) = dialog::open_file() else {
            return;
        };
        // already open? just switch to that tab instead of opening a duplicate (a second tab on
        // the same file would hold it mapped and block every later Save of either)
        if self.select_tab(|t| t.path.as_deref().is_some_and(|open| same_file(open, &path))) {
            self.focus_editor = true;
            return;
        }
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let doc = if size <= ASYNC_THRESHOLD {
            match Document::open_sync(&path, None) {
                Ok(d) => TabDoc::Ready(Box::new(d)),
                Err(e) => {
                    self.error_modal = Some(format!("Open failed: {e}"));
                    return;
                }
            }
        } else {
            // large file → opened in the background with progress on the editor sheet
            TabDoc::Loading {
                rx: Document::spawn_open(path.clone()),
                progress: 0,
            }
        };
        let tab = self.push_tab(Self::title_from_path(&path), TabKind::Sql);
        tab.path = Some(path);
        tab.doc = doc;
        self.focus_editor = true;
        self.caret_line = 1;
        self.caret_col = 1;
    }

    /// Save the active tab; falls back to "Save As" when it has no backing file yet.
    pub(crate) fn save_active(&mut self) {
        // a connection-settings tab persists to the saved-connections store instead
        if self.is_connection_tab() {
            self.save_conn_tab();
            return;
        }
        // the Scan tab's Save IS Apply: push the staged scan settings to the live collector + disk
        if self.is_scan_tab() {
            self.apply_scan_draft();
            return;
        }
        // a settings section tab: write settings.json and apply the section at once
        if self.is_settings_tab() {
            self.save_settings_tab();
            return;
        }
        let has_path = self.cur().and_then(|t| t.path.as_ref()).is_some();
        if !has_path {
            self.save_active_as();
            return;
        }
        if let Some(Err(e)) = self.cur_mut().map(|t| save_tab_document(t, None)) {
            self.error_modal = Some(format!("Save failed: {e}"));
        }
    }

    /// Save the active tab under a new path chosen in the native dialog. Pages without a text
    /// document (connection form, About, …) have no Save-As target and are a no-op.
    pub(crate) fn save_active_as(&mut self) {
        if !self.can_save_as() {
            return; // no loaded text document on this tab: nothing to "Save As"
        }
        let suggested = self.cur().map(|t| t.title.clone());
        let Some(path) = dialog::save_file(suggested.as_deref()) else {
            return;
        };
        let Some(t) = self.cur_mut() else { return };
        match save_tab_document(t, Some(&path)) {
            Ok(()) => {
                t.title = Self::title_from_path(&path);
                t.path = Some(path);
            }
            Err(e) => self.error_modal = Some(format!("Save failed: {e}")),
        }
    }
}

/// Whether two paths name the same file. Windows paths compare case-insensitively and come in
/// several spellings, so both are resolved first; a path that can't be resolved (the file is
/// gone) falls back to the case-insensitive text.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

/// Save `tab`'s document — to `path`, or to its own file when `None`. A background search holds
/// a snapshot of the file's mapping, and Windows refuses to replace a mapped file (sharing
/// violation): so the search is stopped first, and the save retried briefly while its thread
/// lets the mapping go. A tab with no loaded document saves nothing.
fn save_tab_document(tab: &mut Tab, path: Option<&Path>) -> std::io::Result<()> {
    const SHARING_VIOLATION: i32 = 32;
    if let Some(search) = &tab.proc {
        search
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let Some(doc) = tab.doc_mut() else {
        return Ok(());
    };
    let mut attempt = 0;
    loop {
        match doc.save(path) {
            Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_file;

    #[test]
    fn same_file_sees_through_case_and_spelling() {
        let dir = std::env::temp_dir().join(format!("jq_same_file_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("Query.sql");
        let b = dir.join("other.sql");
        std::fs::write(&a, "select 1").unwrap();
        std::fs::write(&b, "select 2").unwrap();
        // the same file under another case and through a `.` segment
        assert!(same_file(&a, &dir.join("QUERY.SQL")));
        assert!(same_file(&a, &dir.join(".").join("Query.sql")));
        assert!(!same_file(&a, &b));
        // files that are gone can't be resolved: the text still compares case-insensitively
        let gone = dir.join("gone.sql");
        assert!(same_file(&gone, &dir.join("GONE.sql")));
        assert!(!same_file(&gone, &a));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
