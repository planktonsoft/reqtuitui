# Blind Project Audit — Antigravity (Gemini)

- **Commit audited:** current working tree on `main`
- **Standards applied:** `CLAUDE.md`, `CODING_STANDARDS.md`, `docs/agents/mutual-review.md`, `scrutinize`
- **Mechanical checks:**
  - `cargo fmt --all -- --check`: PASS
  - `cargo clippy --all-targets --all-features -- -D warnings`: PASS
  - `cargo test`: 107 passed, 1 failed in sandbox (`engine::tests::test_http_manager_execute_success` binds `127.0.0.1:0`; expected to pass outside sandbox)

---

## Blockers

- **[BLOCKER]** `src/shell.rs:35,41,63-69` — Startup silently swallows DB read/deserialization errors and risks overwriting user data
  - **Rule / Defect:** `CLAUDE.md` ("Fail fast and loudly: every error is returned, wrapped, or stops the program. Never ignore an error value or catch one and carry on silently.")
  - **Evidence:** `open` (`src/shell.rs:35`) calls `storage.get_global_cookies().unwrap_or_default()`, `load_environments` (`src/shell.rs:41`) calls `storage.get_all_environments().unwrap_or_default()`, and `load_workspace` (`src/shell.rs:63-69`) calls `storage.get_collection(ROOT_WORKSPACE_ID).ok().flatten().unwrap_or_else(sample_workspace)`. If `sled` returns an I/O error or corrupt/incompatible JSON, the app boots with `sample_workspace()` and the first edit/save permanently overwrites the stored workspace.
  - **Fix:** Propagate `Err` from `get_collection`, `get_all_environments`, and `get_global_cookies` in `shell::open` with operation + key context; only fall back to defaults on `Ok(None)` / `Ok(vec![])`.

- **[BLOCKER]** `src/input.rs:237,255,564,807` — `Then::Nothing` silently drops persistence failures after reporting success
  - **Rule / Defect:** `CLAUDE.md` (Fail fast and loudly — never ignore an error value).
  - **Evidence:** `cookie_popup_key` (`src/input.rs:235-237`), `import_popup_key` (`src/input.rs:254-255`), `edit_selected` (`src/input.rs:563-564`), and `store_response` (`src/input.rs:807`) emit `Effect::new(Io::Save..., Then::Nothing)`. `input::after` (`src/input.rs:80`) ignores `result` for `Then::Nothing`, so a failed `sled` write/flush leaves the status bar claiming the data was saved.
  - **Fix:** Replace `Then::Nothing` on all `Io::Save*` effects with `Effect::report(...)` (or a `Then::ReportOnError` variant for background cookie saves) so write failures always surface in the status bar.

- **[BLOCKER]** `src/storage.rs:160-167` — `save_global_cookies` never flushes to disk and shares keyspace with `collections_tree`
  - **Rule / Defect:** Data-loss bug and namespace collision risk.
  - **Evidence:** `save_environment` (`src/storage.rs:39`), `save_collection` (`src/storage.rs:75`), and `save_request` (`src/storage.rs:104`) all call `.flush()?`, but `save_global_cookies` (`src/storage.rs:164-166`) inserts into `collections_tree` under key `"global_cookies"` without flushing. An abrupt exit drops recent cookie updates, and a collection with id `"global_cookies"` would collide with the cookie jar.
  - **Fix:** Call `self.collections_tree.flush()?;` immediately, and consider moving global cookies to a dedicated `meta`/`cookies` tree (with a one-time fallback read from `collections_tree` for backwards compatibility).

- **[BLOCKER]** `src/engine.rs:130-133` — `HttpManager::execute` turns response-body read errors into a fake `Ok(ApiResponse)`
  - **Rule / Defect:** `CLAUDE.md` & `CODING_STANDARDS.md` (Errors and logging — never catch an error and carry on silently).
  - **Evidence:** `response.text().await.unwrap_or_else(|_| "Failed to read response body".to_string())` returns `Ok(ApiResponse { status_code, body: "Failed to read response body", ... })`. Upstream, `input::show_result` (`src/input.rs:813-815`) marks it `"✅ Request completed."` and caches the fake body in `app.responses`.
  - **Fix:** Propagate the error (`response.text().await.map_err(|e| ...)?`) with the operation and URL context while preserving the original `reqwest::Error` cause.

- **[BLOCKER]** `src/input.rs:681-684` — Global cookie jar overwrites explicit `Cookie` headers and races on case-variant keys
  - **Rule / Defect:** Correctness / nondeterminism bug.
  - **Evidence:** `send_request` (`src/input.rs:681-684`) inserts `"Cookie"` directly into `req.headers: HashMap<String, String>`. If the request already has `"Cookie"`, it is overwritten; if it has lowercase `"cookie"` (e.g. from cURL import, where `reqwest::header::HeaderName::to_string()` is always lowercase — see `src/importer.rs:133`), `req.headers` holds both `"cookie"` and `"Cookie"`, and `build_headers` (`src/engine.rs:46-64`) iterates the `HashMap` in random order so whichever comes last wins.
  - **Fix:** Merge global cookies with any existing case-insensitive `cookie` header (or define and document explicit precedence) and remove duplicate case-variant keys before building `HeaderMap`.

- **[BLOCKER]** `src/input.rs:744-749` — Vim `Esc` from Insert mode immediately exits the editor instead of staying in Normal mode
  - **Rule / Defect:** Broken Vim state machine transition.
  - **Evidence:** `vim::handle_vim_key` (`src/vim.rs:92-95`) handles `Esc` in `VimMode::Insert` by switching `*vim_mode = VimMode::Normal` and moving cursor back 1 char. Immediately afterward, `input::editor_key` (`src/input.rs:746-748`) checks `if key.code == KeyCode::Esc && app.vim_mode == VimMode::Normal { leave_editor(app); }`, which is now `true`! Pressing `Esc` in Insert mode kicks focus out to `Sidebar`, making Normal-mode editing unreachable after typing.
  - **Fix:** Record `let was_normal = app.vim_mode == VimMode::Normal;` before calling `handle_vim_key`, and only call `leave_editor(app)` when `key.code == KeyCode::Esc && was_normal`.

- **[BLOCKER]** `src/ui.rs:190` & `src/input.rs:297-300` — Unchecked slice indexing on `app.environments`
  - **Rule / Defect:** Potential runtime panic in TUI render / input paths.
  - **Evidence:** `render_env_var_popup` (`src/ui.rs:190`) indexes `app.environments[app.env_popup_selected_idx - 1]` and `env_var_popup_key` (`src/input.rs:298`) indexes `app.environments[app.env_popup_selected_idx.saturating_sub(1)]`. If `environments` is empty or `env_popup_selected_idx` is out of bounds, the TUI panics.
  - **Fix:** Use `app.environments.get(...)` and handle `None` gracefully (close popup / show status message).

- **[BLOCKER]** `src/storage.rs:18-167` & `src/shell.rs:119,192` — Errors lack operation/input context and drop original causes
  - **Rule / Defect:** `CODING_STANDARDS.md` ("Every error the change creates or passes on names the operation and the input, and keeps the original cause.")
  - **Evidence:** `StorageManager` methods return raw `sled::Error` / `serde_json::Error` via `?` with no indication of which operation or key (`id`) failed. `Shell::perform` (`src/shell.rs:119`) and `http_executor` (`src/shell.rs:192`) flatten errors into bare `e.to_string()`.
  - **Fix:** Introduce a small typed error enum (or wrapper carrying operation, input/id, and `#[source]` / `source()`) at the `storage` and `engine` boundaries so context and cause are preserved.

- **[BLOCKER]** `src/engine.rs:93-96` — TLS verification disabled globally without opt-in and client build error silently swallowed
  - **Rule / Defect:** Security default + silent error fallback.
  - **Evidence:** `HttpManager::new` hardcodes `.danger_accept_invalid_certs(true)` for all HTTPS requests, and `.build().unwrap_or_default()` silently falls back to a default client (with cert verification enabled) if builder setup fails.
  - **Fix:** Return `Result<Self, reqwest::Error>` from `HttpManager::new` (failing fast at startup) and make invalid-cert acceptance an explicit opt-in config/flag rather than unconditional.

---

## Nits & Structural Simplifications

- **[NIT]** `src/app.rs:69-98`, `src/input.rs:126-133`, `src/ui.rs:32-58` — 7 boolean popup flags allow impossible states and have mismatched priority tables
  - **Rule / Defect:** `CLAUDE.md` ("Types hold the model: each state's data lives in its own case.")
  - **Evidence:** `App` tracks 6 modal popups + `zoom_editor_open` as independent `bool`s. `ui::POPUPS` (`src/ui.rs:32-58`) draws `env_popup` first and `zoom_editor` last (top), while `input::POPUPS` (`src/input.rs:126-133`) routes keys to `cookie_popup` first and omits `zoom_editor`. Note `open_env_var_popup` (`src/input.rs:334-346`) even leaves `env_popup_open = true` while setting `env_var_popup_open = true`.
  - **Fix:** Replace modal popup booleans with a single `active_popup: Option<ActivePopup>` enum holding each popup's state in its own variant.

- **[NIT]** `src/engine.rs:101-142` & `src/models.rs:58,96` — Unused model fields (`ApiRequest.query_params`, `ApiResponse.headers`)
  - **Rule / Defect:** Dead surface / misleading data model.
  - **Evidence:** `ApiRequest.query_params` is never sent by `HttpManager::execute`, and `ApiResponse.headers` is hardcoded to `HashMap::new()` (`src/engine.rs:137`) instead of populating from `response.headers()`.
  - **Fix:** Either wire `query_params` into `request_builder.query(...)` and populate `ApiResponse.headers`, or document/remove unused fields until implemented.

- **[NIT]** `src/formatter.rs:13-18` vs `src/input.rs:403-408` — Duplicated JSON prettification helper
  - **Rule / Defect:** Duplication across modules.
  - **Evidence:** `formatter::prettify_json` and `input::pretty_body` implement the same `serde_json::from_str` → `to_string_pretty` fallback.
  - **Fix:** Make `formatter::prettify_json` `pub(crate)` and call it from `input::copy_response`.

- **[NIT]** `src/formatter.rs:9` — JSON syntax highlighter regex breaks on escaped quotes and negative/scientific numbers
  - **Rule / Defect:** Edge-case display bug.
  - **Evidence:** `(".*?")` stops early at `\"` inside JSON string values; `(\b\d+\.?\d*\b)` skips leading `-` and exponents (`1e-5`).
  - **Fix:** Match JSON strings with `"(?:\\.|[^"\\])*"` and numbers with `-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b`.

- **[NIT]** `src/importer.rs:81,89,106` — Compiles 5 regexes on every `parse_curl` call
  - **Rule / Defect:** Unnecessary repeated work (inconsistent with `LazyLock<Regex>` in `src/formatter.rs:8`).
  - **Evidence:** `normalize_flags` and `strip_output_flags` call `Regex::new(...).unwrap()` inside the function body on every call.
  - **Fix:** Hoist the static regexes into `LazyLock<Regex>`.

- **[NIT]** `Cargo.toml:13,25` — Unused dependencies `lazy_static` and `rhai`
  - **Rule / Defect:** Unnecessary dependencies / compile overhead (`src/formatter.rs` already uses `std::sync::LazyLock`; `rhai` is not referenced anywhere in `src/`).
  - **Fix:** Remove `lazy_static`; remove or gate `rhai` until pre/post-script execution is actually implemented.

- **[NIT]** `src/app.rs:11` — Typo in enum field name `NodeType::Folder { expended: bool }`
  - **Rule / Defect:** Naming clarity.
  - **Fix:** Rename `expended` → `expanded`.

---

## Verdict

**Fix-then-ship** — The pure-core / thin-shell architecture (`input.rs` + `shell.rs`) and spec-equivalence tests (`importer.rs`, `vim.rs`) are solid, but silent error swallowing on DB startup/saves/HTTP body reads, the `Cookie` header overwrite/case race, and the Vim `Esc` exit bug should be fixed before relying on persisted workspaces.
