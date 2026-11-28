# JustQuery — project rules for AI agents

These rules govern how any AI agent works in this repository. They are part of the
project: keep this file updated when a new rule is agreed on.

1. **English only.** The whole project is written in English: code, comments,
   documentation, commit messages, and anything else that lands in the repo.
2. **Versioning.** Before 1.0.0, bump only the second (minor) version component;
   the third (patch) component is always `0` (`0.7.0` — yes; `0.7.1` — never).
3. **No automatic commits.** Never commit or push on your own initiative.
   Commit only after an explicit go-ahead from the user for that specific change.
4. **Single session.** Do all the work in the current session. Do not spawn
   additional agents or subagents unless the user explicitly asks for them.
5. **Discuss before editing.** Propose changes and talk through the sharp edges
   first; wait for an explicit go-ahead from the user before touching files.
6. **Launch for a user test.** After making changes, build the app and launch it
   so the user can test the result by hand. If an instance is already running,
   close it first — the build cannot overwrite a running exe, and the user must
   test the new build, not the old one. Then confirm the new instance is still
   alive (process + window) before reporting the launch.
7. **Naming.** Follow the Rust API naming guidelines (RFC 430): `snake_case` for functions,
   variables, fields and modules, `UpperCamelCase` for types and enum variants,
   `SCREAMING_SNAKE_CASE` for constants. Beyond the casing:
   - a name says what the thing IS, in the product's own vocabulary (the UI's words:
     *Connection Manager*, *Find sheet*, *Scan tab*) — not how it came to be (`main_*`, a
     `*_modal` that is a tab) and not a private nickname;
   - no cryptic abbreviations for anything that lives longer than a few lines — fields,
     parameters, functions, types (`anchor_row`, not `ar`; `autocomplete`, not `ac`). Short
     names are fine for a closure argument or a loop index, and for the few established
     crate-wide ones: `p()` (the palette), `ic` (the icon aliases), `ui`, `ctx`, `rs` (a
     `ResultSet`), `t` (a `Tab` in a short borrow);
   - a boolean reads as a state or a predicate (`executing`, `is_active`, `can_save`), never
     as a noun or an action;
   - a quantity carries its unit when the type doesn't (`stream_idle_secs`, `fetch_warn_mb`,
     `DRAIN_MAX_MS`);
   - one concept — one word across code, comments and docs: rename everywhere (docs included)
     rather than leave two names for one thing.
8. **Formatting and lints.** The tree stays `cargo fmt`-clean and free of `cargo clippy
   --all-targets` warnings; run both before proposing a commit.
