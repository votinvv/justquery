//! SQL editor assistance: the F6 completion popup's data layer + the Smart-Tab edit and the
//! completion key plumbing that runs BEFORE the virtual editor each frame.
//!
//! The completer reads the live in-memory catalog (the store the scanner keeps current): on an
//! empty context it offers schemas; after `schema.` it offers that schema's relations; after
//! `alias.` it resolves the alias against the statement's FROM/JOIN list and offers that
//! relation's columns.

use crate::codeeditor;
use crate::doc::{Document, Pos};
use crate::{metadata, JustQueryApp};
use eframe::egui;

/// What a suggestion represents (drives its colour in the popup).
#[derive(Clone, Copy)]
pub(crate) enum AcKind {
    Schema,
    Table,
    Column,
}

/// One row in the completion popup.
#[derive(Clone)]
pub(crate) struct AcItem {
    pub label: String,  // shown text (columns carry their type)
    pub insert: String, // what gets written into the buffer
    pub kind: AcKind,
}

/// The completion popup's whole state (one editor at a time).
#[derive(Default)]
pub(crate) struct Autocomplete {
    pub open: bool,
    pub request: bool, // F6 was pressed → (re)build the list on the next editor pass
    pub tab: u64,      // the tab the popup belongs to (close it if the active tab changes)
    pub start: Pos,    // (line, col) where the editable prefix begins (anchor for replace + popup)
    pub sel: usize,    // selected row in `items`
    pub all: Vec<AcItem>, // the full list for this context (re-filtered as the user types)
    pub items: Vec<AcItem>, // `all` filtered by the current prefix
    pub last_prefix: Option<String>, // the prefix `items` was built for (gates redundant rebuilds)
    pub accept: Option<usize>, // a mouse click in the popup picked this row → apply after show
}

impl Autocomplete {
    pub fn close(&mut self) {
        self.open = false;
        self.all.clear();
        self.items.clear();
        self.last_prefix = None;
        self.sel = 0;
        self.accept = None;
    }
}

use crate::codeeditor::is_word;

/// Column where the word ending at `col` starts — the completion prefix is `chars[start..col]`.
fn word_start(chars: &[char], col: usize) -> usize {
    let mut start = col.min(chars.len());
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    start
}

/// Accept a suggestion: the whole word at `start` — the typed prefix AND any tail right of the
/// caret — is replaced with `insert`. Shared by the keyboard (Enter / Tab) and a mouse click.
pub(crate) fn accept_completion(
    doc: &mut Document,
    ed: &mut codeeditor::EditorState,
    start: Pos,
    insert: &str,
) {
    let (line, col) = start;
    let word_len = doc
        .get_line(line)
        .chars()
        .skip(col)
        .take_while(|c| is_word(*c))
        .count();
    ed.select_range(doc, start, (line, col + word_len));
    ed.replace(doc, insert);
}

/// Smart Tab (PL/SQL-Developer style): the spaces to insert at column `col` to reach the next
/// "hook" — the start of the next word on the previous line `prev` that lies right of the caret.
/// With no such hook (or no previous line) it falls back to the next 4-column tab stop.
pub(crate) fn tab_spaces(prev: Option<&str>, col: usize) -> String {
    let mut target: Option<usize> = None;
    if let Some(prev) = prev {
        let chars: Vec<char> = prev.chars().collect();
        let mut j = 0;
        while j < chars.len() {
            let ws = chars[j] == ' ' || chars[j] == '\t';
            let after_ws = j == 0 || chars[j - 1] == ' ' || chars[j - 1] == '\t';
            if !ws && after_ws && j > col {
                target = Some(j);
                break;
            }
            j += 1;
        }
    }
    let n = match target {
        Some(j) => j - col,
        None => ((col / 4) + 1) * 4 - col,
    };
    " ".repeat(n)
}

/// Window of text around the caret for parsing FROM/JOIN: ±400 lines — a statement is never
/// longer than that in practice, and there's no point parsing a whole huge dump just for aliases.
fn context_text(doc: &mut Document, caret: Pos) -> String {
    const WINDOW: usize = 400;
    let last = doc.line_count() - 1;
    let a = caret.0.saturating_sub(WINDOW);
    let b = (caret.0 + WINDOW).min(last);
    let e = doc.line_length(b);
    doc.get_text_range((a, 0), (b, e)).unwrap_or_default()
}

/// Parse the statement's table references: `[schema.]table [[AS] alias]`, including comma lists
/// after FROM. Deliberately small — enough to resolve an alias/table to a relation, not a full SQL
/// grammar. Returns `(schema, table, alias)` triples.
fn collect_refs(text: &str) -> Vec<(Option<String>, String, Option<String>)> {
    #[derive(PartialEq)]
    enum T {
        W(String),
        Dot,
        Comma,
    }
    let cs: Vec<char> = text.chars().collect();
    let n = cs.len();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < n {
        let c = cs[i];
        if is_word(c) {
            let s = i;
            while i < n && is_word(cs[i]) {
                i += 1;
            }
            toks.push(T::W(cs[s..i].iter().collect()));
        } else if c == '.' {
            toks.push(T::Dot);
            i += 1;
        } else if c == ',' {
            toks.push(T::Comma);
            i += 1;
        } else {
            i += 1;
        }
    }
    // keywords that end a table reference (so they're never mistaken for a table or an alias)
    let is_kw = |w: &str| {
        const K: &[&str] = &[
            "from",
            "join",
            "inner",
            "left",
            "right",
            "outer",
            "full",
            "cross",
            "on",
            "using",
            "where",
            "group",
            "order",
            "having",
            "limit",
            "offset",
            "union",
            "select",
            "as",
            "and",
            "or",
            "set",
            "values",
            "returning",
            "into",
            "by",
            "with",
            "window",
            "fetch",
            "for",
        ];
        let l = w.to_ascii_lowercase();
        K.contains(&l.as_str())
    };

    let mut refs = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let trigger = matches!(&toks[i], T::W(w) if { let l = w.to_ascii_lowercase(); l == "from" || l == "join" });
        if !trigger {
            i += 1;
            continue;
        }
        i += 1;
        loop {
            while i < toks.len() && toks[i] == T::Comma {
                i += 1;
            }
            // name: word ('.' word)*
            let mut parts = Vec::new();
            match toks.get(i) {
                Some(T::W(w)) if !is_kw(w) => {
                    parts.push(w.clone());
                    i += 1;
                }
                _ => break,
            }
            while i + 1 < toks.len() && toks[i] == T::Dot {
                if let T::W(w) = &toks[i + 1] {
                    parts.push(w.clone());
                    i += 2;
                } else {
                    break;
                }
            }
            let (schema, table) = if parts.len() >= 2 {
                (
                    Some(parts[parts.len() - 2].clone()),
                    parts[parts.len() - 1].clone(),
                )
            } else {
                (None, parts[0].clone())
            };
            // optional AS
            if let Some(T::W(w)) = toks.get(i)
                && w.eq_ignore_ascii_case("as")
            {
                i += 1;
            }
            // optional alias (any non-keyword word)
            let mut alias = None;
            if let Some(T::W(w)) = toks.get(i)
                && !is_kw(w)
            {
                alias = Some(w.clone());
                i += 1;
            }
            refs.push((schema, table, alias));
            if i < toks.len() && toks[i] == T::Comma {
                continue;
            }
            break;
        }
    }
    refs
}

/// Resolve `qual` (the identifier before a `.`) to a `(schema, table)` via the statement's
/// FROM/JOIN list: first as an alias, then as a bare table name. Per spec, when several
/// references match, the first one wins.
fn resolve_alias(text: &str, qual: &str) -> Option<(Option<String>, String)> {
    let refs = collect_refs(text);
    refs.iter()
        .find(|(_, _, a)| a.as_deref().is_some_and(|al| al.eq_ignore_ascii_case(qual)))
        .or_else(|| refs.iter().find(|(_, t, _)| t.eq_ignore_ascii_case(qual)))
        .map(|(s, t, _)| (s.clone(), t.clone()))
}

/// True if `name` is a schema we know about — either in the schema list or carrying scanned
/// objects (so system schemas like `pg_catalog` resolve even when hidden from the list).
fn is_known_schema(store: &metadata::MetaStore, name: &str) -> bool {
    store.schemas.iter().any(|s| s.eq_ignore_ascii_case(name))
        || store
            .objects
            .iter()
            .any(|o| o.schema.eq_ignore_ascii_case(name))
}

/// Column suggestions for the relation named `table` (optionally in `schema`). First match wins.
fn columns_items(store: &metadata::MetaStore, schema: Option<&str>, table: &str) -> Vec<AcItem> {
    store
        .objects
        .iter()
        .find(|o| {
            metadata::is_relation(&o.kind)
                && o.name.eq_ignore_ascii_case(table)
                && schema.is_none_or(|sc| o.schema.eq_ignore_ascii_case(sc))
        })
        .map(|o| {
            o.cols
                .iter()
                .map(|c| AcItem {
                    label: format!("{}  {}", c.name, c.ty),
                    insert: c.name.clone(),
                    kind: AcKind::Column,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Relation-name suggestions inside `schema` (deduplicated, sorted).
fn table_items(store: &metadata::MetaStore, schema: &str) -> Vec<AcItem> {
    let mut seen = std::collections::HashSet::new();
    let mut v: Vec<AcItem> = store
        .objects
        .iter()
        .filter(|o| o.schema.eq_ignore_ascii_case(schema) && metadata::is_relation(&o.kind))
        .filter(|o| seen.insert(o.name.as_str()))
        .map(|o| AcItem {
            label: o.name.clone(),
            insert: o.name.clone(),
            kind: AcKind::Table,
        })
        .collect();
    v.sort_by_key(|a| a.label.to_lowercase());
    v
}

impl JustQueryApp {
    /// Build the completion list for the caret context (called on F6). Sets `autocomplete.start`/`autocomplete.all` and
    /// opens the popup if anything matched the current prefix.
    pub(crate) fn build_completions(&mut self, doc: &mut Document, caret: Pos, tab_id: u64) {
        let line = caret.0.min(doc.line_count() - 1);
        let chars: Vec<char> = doc.get_line(line).chars().collect();
        let caret_col = caret.1.min(chars.len());
        let ws = word_start(&chars, caret_col);
        let prefix: String = chars[ws..caret_col].iter().collect();
        let dotted = ws > 0 && chars[ws - 1] == '.';

        // completion reads the LIVE store the scanner keeps current — not the Metadata Manager's
        // tree snapshot, which only moves on its Refresh button (so a table created a minute ago
        // completes without a trip to the panel). The snapshot stands in while the store is empty.
        let shared = std::sync::Arc::clone(&self.meta_store);
        let guard = shared.store.read().ok();
        let store = match guard.as_deref() {
            Some(live) if !(live.schemas.is_empty() && live.objects.is_empty()) => live,
            _ => &self.meta_view,
        };
        let all: Vec<AcItem> = if dotted {
            // qualifier = the word just before the dot
            let qe = ws - 1;
            let qual: String = chars[word_start(&chars, qe)..qe].iter().collect();
            // schema first: `schema.` → that schema's relations (works for system schemas like
            // pg_catalog too, even when they aren't in the dropdown's `schemas` list)
            if is_known_schema(store, &qual) {
                table_items(store, &qual)
            } else {
                let ctx_text = context_text(doc, caret);
                match resolve_alias(&ctx_text, &qual) {
                    Some((schema, table)) => columns_items(store, schema.as_deref(), &table),
                    // fall back to treating the qualifier as a bare table name
                    None => columns_items(store, None, &qual),
                }
            }
        } else {
            store
                .schemas
                .iter()
                .map(|s| AcItem {
                    label: s.clone(),
                    insert: s.clone(),
                    kind: AcKind::Schema,
                })
                .collect()
        };
        drop(guard);

        self.autocomplete.tab = tab_id;
        self.autocomplete.start = (line, ws);
        self.autocomplete.all = all;
        self.autocomplete.last_prefix = None; // new context → force the first filtering pass
        self.autocomplete.sel = 0;
        self.filter_completions(&prefix);
        self.autocomplete.open = !self.autocomplete.items.is_empty();
    }

    /// F6 completion: build on request, track the prefix, drive the popup keys, accept on
    /// Enter/Tab. Runs BEFORE the editor's input pass each frame (consumes the keys it
    /// uses). Returns true if it edited the buffer (accept).
    pub(crate) fn editor_completion(
        &mut self,
        doc: &mut Document,
        ed: &mut codeeditor::EditorState,
        ctx: &egui::Context,
        tab_id: u64,
    ) -> bool {
        use egui::{Key, Modifiers};
        if self.autocomplete.open && self.autocomplete.tab != tab_id {
            self.autocomplete.close();
        }
        if std::mem::take(&mut self.autocomplete.request) {
            self.build_completions(doc, ed.caret(), tab_id);
        }
        if !self.autocomplete.open {
            return false;
        }
        // keep the prefix in sync; close on a context change
        let caret = ed.caret();
        let line = caret.0.min(doc.line_count() - 1);
        let chars: Vec<char> = doc.get_line(line).chars().collect();
        let caret_col = caret.1.min(chars.len());
        let ws = word_start(&chars, caret_col);
        if (line, ws) != self.autocomplete.start || ed.has_sel() {
            self.autocomplete.close();
            return false;
        }
        let prefix: String = chars[ws..caret_col].iter().collect();
        self.filter_completions(&prefix);
        if self.autocomplete.items.is_empty() {
            self.autocomplete.close();
            return false;
        }
        let (up, down, enter, tab, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if up {
            self.autocomplete.sel = self.autocomplete.sel.saturating_sub(1);
        }
        if down {
            self.autocomplete.sel =
                (self.autocomplete.sel + 1).min(self.autocomplete.items.len().saturating_sub(1));
        }
        if esc {
            self.autocomplete.close();
        }
        if (enter || tab)
            && let Some(item) = self.autocomplete.items.get(self.autocomplete.sel)
        {
            accept_completion(doc, ed, self.autocomplete.start, &item.insert);
            self.autocomplete.close();
            return true;
        }
        false
    }

    /// Re-filter `autocomplete.all` by `prefix` (case-insensitive prefix match) into `autocomplete.items`.
    /// If the prefix hasn't changed since the last call, `items` is already current (the popup
    /// repaints every frame; without this gate that would clone the whole filtered list per frame).
    pub(crate) fn filter_completions(&mut self, prefix: &str) {
        if self.autocomplete.last_prefix.as_deref() == Some(prefix) {
            return;
        }
        let p = prefix.to_lowercase();
        self.autocomplete.items = self
            .autocomplete
            .all
            .iter()
            .filter(|it| it.insert.to_lowercase().starts_with(&p))
            .cloned()
            .collect();
        self.autocomplete.last_prefix = Some(prefix.to_owned());
        if self.autocomplete.sel >= self.autocomplete.items.len() {
            self.autocomplete.sel = self.autocomplete.items.len().saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_tab_aligns_under_previous_word() {
        // previous line "select a, b"; caret at col 0 of the empty next line:
        // next hook after col 0 is the 'a' at column 7
        assert_eq!(tab_spaces(Some("select a, b"), 0), " ".repeat(7));
    }

    #[test]
    fn smart_tab_falls_back_to_four_stops() {
        // no previous line, caret at col 3 → next 4-stop = 1 space
        assert_eq!(tab_spaces(None, 3), " ");
    }

    #[test]
    fn collect_refs_parses_schema_table_alias() {
        let refs = collect_refs("select * from public.users u join orders o on u.id = o.uid");
        assert_eq!(
            refs,
            vec![
                (
                    Some("public".to_string()),
                    "users".to_string(),
                    Some("u".to_string())
                ),
                (None, "orders".to_string(), Some("o".to_string())),
            ]
        );
    }

    #[test]
    fn collect_refs_handles_comma_list_and_as() {
        let refs = collect_refs("select * from a x, b as y where x.k = y.k");
        assert_eq!(
            refs,
            vec![
                (None, "a".to_string(), Some("x".to_string())),
                (None, "b".to_string(), Some("y".to_string())),
            ]
        );
    }
}
