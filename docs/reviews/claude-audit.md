# Claude Code — Blind Full-Project Audit

- **Protocol:** `docs/agents/mutual-review.md`, Workflow B (blind pass). `gemini-audit.md` was not read.
- **Scope:** every file in `src/` (5,591 lines), plus `Cargo.toml`, `Makefile`, `.cargo-crap.toml`, `.pre-commit-config.yaml` and `.github/workflows/`.
- **Measured against:** `CLAUDE.md` and `CODING_STANDARDS.md`.
- **Date:** 2026-11-29, at commit `a4f8e5f`.

## Ground truth (mechanical checks)

| Check | Result |
|---|---|
| `make fmt` | ✅ pass |
| `make lint` | ✅ pass (no warnings) |
| `make test` | ✅ pass (108 tests) |
| `make crap` | ⚠️ **not run**: `cargo-llvm-cov` and `cargo-crap` aren't installed in the audit container |

To confirm the findings marked *(verified)*, I ran throwaway probe tests and then reverted them. No source file was changed.

## Summary

| Severity | Count |
|---|---|
| BLOCKER | 13 |
| NIT | 20 |

The most serious problems:
1. **TLS verification is always off** (`engine.rs:94`).
2. **The global cookie jar sends every host's cookies to every other host** (`input.rs:681`, `input.rs:806`).
3. **A workspace or cookie jar that fails to load is silently replaced, and the first save overwrites the user's data** (`shell.rs:35`, `shell.rs:63`).
4. **The cURL importer rewrites text inside quoted header values, bodies and URLs** (`importer.rs:80–112`, *verified*).

---

## BLOCKERs

### Security

- **[BLOCKER]** `src/engine.rs:94` — Every request skips TLS certificate verification
  - **Rule / Defect:** A security defect. `danger_accept_invalid_certs(true)` is set unconditionally on the only `Client`, so every HTTPS request accepts any certificate (self-signed, expired, wrong host, or one presented by a man in the middle). It can't be turned off, and the README doesn't mention it. Bearer tokens and the cookie jar go out over these connections.
  - **Evidence:** `Client::builder().danger_accept_invalid_certs(true).build()`. There's no config flag or per-request option. `--insecure` in an imported cURL command is ignored, because everything is already insecure.
  - **Fix:** Verify certificates by default. Add an explicit opt-out, either per request (a field on `ApiRequest`, set by the importer when it sees `--insecure`) or per environment, and show it in the UI when it's on.

- **[BLOCKER]** `src/input.rs:681-684`, `src/input.rs:801-807` — The global cookie jar leaks cookies across hosts
  - **Rule / Defect:** A security defect. `Set-Cookie` values from any response are merged into one jar with no domain, path or `Secure` attributes (`engine.rs:76-87` keeps only `name=value`). The whole jar is then sent as the `Cookie` header on **every** request to **any** host. A session cookie from `api.bank.example` is sent to `httpbin.org`, and a cookie planted by any server is sent to all the others. The README documents this behavior (lines 85–86), but that doesn't make it safe.
  - **Evidence:** `store_response` runs `app.global_cookies.extend(response.new_cookies.clone())`. `send_request` inserts `cookie_header(&app.global_cookies)` whenever the jar is non-empty, whatever the request URL.
  - **Fix:** Key the jar by host (domain) as the smallest step, store the `Domain`, `Path` and `Secure` attributes, and send only the matching cookies. Alternatively, scope the jar to the active environment.

### Data loss and silent error swallowing

- **[BLOCKER]** `src/shell.rs:63-69` — A workspace that fails to load is replaced by the sample, and the first edit overwrites it on disk
  - **Rule / Defect:** Silent error swallowing that leads to data loss. CLAUDE.md says "Never … catch one and carry on silently".
  - **Evidence:** `storage.get_collection(ROOT_WORKSPACE_ID).ok().flatten().unwrap_or_else(sample_workspace)`. Any sled error or `serde_json` failure (for example, after a schema change to `ApiRequest`) becomes the sample workspace, with **the same id** `root_workspace`. The next Ctrl+N, Ctrl+S, rename or delete emits `Io::SaveCollection`, which writes the sample over the user's whole collection. Nothing is reported.
  - **Fix:** Treat only `Ok(None)` as "first run". Return `Err` from `open` with context (`"loading workspace 'root_workspace' from <path>: <cause>"`) and exit non-zero before the TUI starts.

- **[BLOCKER]** `src/shell.rs:35` — A cookie jar that fails to load is replaced by an empty jar, then overwritten
  - **Rule / Defect:** Silent error swallowing that leads to data loss.
  - **Evidence:** `storage.get_global_cookies().unwrap_or_default()`. After a read or parse failure the jar is empty. The next response with a `Set-Cookie` header triggers `Io::SaveCookies` (`input.rs:807`), which writes the near-empty jar over the stored one.
  - **Fix:** Propagate the error from `open` with context, as in the finding above.

- **[BLOCKER]** `src/shell.rs:41` — Failing to load environments hides all of them and writes a default
  - **Rule / Defect:** Silent error swallowing.
  - **Evidence:** `storage.get_all_environments().unwrap_or_default()`. One corrupt entry makes `get_all_environments` fail as a whole (`storage.rs:321-324` uses `?` per item). The user then sees only a freshly saved "Local Dev", with no message.
  - **Fix:** Propagate the error with context (and the key of the bad entry). Don't seed defaults on error.

- **[BLOCKER]** `src/input.rs:333-346`, `src/input.rs:833-842` — Editing an environment's variables re-enables every disabled variable
  - **Rule / Defect:** A correctness bug that silently changes saved data.
  - **Evidence:** `open_env_var_popup` renders every variable as `key=value`, ignoring `enabled`. `parse_env_vars_from_ui` sets `enabled: true` on every line. Opening the editor and pressing Ctrl+S with no edits turns all disabled variables on, and `TemplateParser` starts substituting them.
  - **Fix:** Round-trip the flag, for example by rendering disabled variables as `# key=value` and parsing a leading `#` as `enabled: false`. Add a round-trip property test: `parse(render(vars)) == vars`.

- **[BLOCKER]** `src/engine.rs:58-63` — Invalid header names and values are dropped silently
  - **Rule / Defect:** Silent error swallowing. CODING_STANDARDS.md says errors must name the operation and the input.
  - **Evidence:** `if let (Ok(name), Ok(value)) = (...) { headers.insert(..) }`. A header with a space in its name, or a value containing a newline after templating, is left out of the request with no indication. The user sees a 401 and can't tell why. The test at `engine.rs:183-189` locks this behavior in.
  - **Fix:** Have `build_headers` return `Result<HeaderMap, String>`, with errors like ``"invalid header name `{k}`: {e}"``, and fail `execute` with that error.

- **[BLOCKER]** `src/engine.rs:130-133` — A failure to read the response body becomes a fake body
  - **Rule / Defect:** Silent error swallowing.
  - **Evidence:** `response.text().await.unwrap_or_else(|_| "Failed to read response body".to_string())`. A truncated transfer or a decode error is shown as a successful response whose body is that literal string. The status line says "✅ Request completed." and the cause is lost.
  - **Fix:** `.map_err(|e| format!("reading response body from {url}: {e}"))?`.

- **[BLOCKER]** `src/engine.rs:93-96` — A client build failure falls back to the default client
  - **Rule / Defect:** Silent error swallowing. Also, the fallback client has different TLS behavior from the configured one.
  - **Evidence:** `.build().unwrap_or_default()`.
  - **Fix:** Have `HttpManager::new` return `Result` and propagate it from `main` with context.

- **[BLOCKER]** `src/input.rs:785-799` — A failed request is forgotten unless its row is selected
  - **Rule / Defect:** Error ignored ("every error is returned, wrapped, or stops the program").
  - **Evidence:** In `request_completed`, an `Err` is never stored; `show_result` runs only when `active_request_id == id`. If the user moved to another row while the request was in flight, the error disappears: no status message, no stored result. Returning to the row shows the *previous* successful response from `app.responses`, as if it were current.
  - **Fix:** Store `Result<ApiResponse, String>` per id (`responses: HashMap<String, Result<..>>`) and render the error when the row is selected.

### Correctness

- **[BLOCKER]** `src/importer.rs:80-112` — The cURL importer's text rewrites corrupt quoted headers, bodies and URLs *(verified)*
  - **Rule / Defect:** A correctness bug: imported requests differ silently from the command that was pasted.
  - **Evidence:** `FLAG_REWRITES`, `strip_output_flags` and `COOKIE_REWRITES` run plain `str::replace` and regex passes over the whole command, including the text inside quotes. A probe gave these results:
    - `-H 'X-Note: a -s b'` imports as `x-note: a b`.
    - `-d 'q=1 -b 2'` imports as the body `q=1 --header Cookie:2`.
    - `'https://h/-b x'` fails with "Failed to parse URL".

    Any body containing ` -v `, ` -i `, `--url ` or `--data-raw ` is altered the same way.
  - **Fix:** Tokenize the command shell-style first (handle quotes and escapes; the `shlex` crate, or a small tokenizer). Rewrite only tokens in flag position, then re-quote the tokens for `curl_parser`. Keep `parse_curl_spec` as the spec for inputs without quoted flag-like text, and add property tests saying that quoted header values and `--data` payloads come out unchanged.

- **[BLOCKER]** `src/input.rs:681-684` together with `src/engine.rs:46-63` — The `Cookie` header that gets sent is non-deterministic
  - **Rule / Defect:** A correctness bug.
  - **Evidence:** Headers are a `HashMap<String, String>`. `send_request` inserts the key `"Cookie"`. If the user typed `cookie: x=1` (lower case, as cURL imports produce), the map holds both keys. `build_headers` iterates in `HashMap` order and calls `HeaderMap::insert` (which replaces), so which value is sent varies from run to run. With `"Cookie"` typed exactly, the user's value is always replaced by the jar.
  - **Fix:** Merge case-insensitively and deterministically: user cookies plus jar cookies in one header, with a documented rule for which side wins.

### Process

- **[BLOCKER]** `.github/workflows/test.yml:33-38`, `.cargo-crap.toml:4`, `Makefile:30` — CI doesn't enforce the protocol's ground truth
  - **Rule / Defect:** `mutual-review.md` says fmt, lint, test and crap "must pass" before review, and CLAUDE.md says "every warning fails". None of that is enforced outside a contributor's machine.
  - **Evidence:**
    - CI never runs `cargo fmt --check` or `cargo clippy -D warnings`.
    - The CRAP step is labelled "Non-blocking" and runs with `|| true`, and `.cargo-crap.toml` sets `fail-above = false`.
    - Mutation testing also runs with `|| true`.
    - `make pre-commit` runs only `fmt`, although `make help` says "(fmt, lint, crap)", and `make install-hooks` installs that fmt-only hook.
  - **Fix:**
    - Add `make fmt` and `make lint` steps to `test.yml`.
    - Drop `|| true` from the CRAP step (`make crap` already passes `--fail-above`).
    - Make the `pre-commit` target depend on `fmt lint crap`.
  - **Update after merging `main` (9a2abdc):** planktonsoft/reqtuitui#60 made the CI CRAP gate blocking (`--fail-above`, no `|| true`) and moved mutation testing to its own `mutants.yml`. Still open: CI runs neither fmt nor clippy, `.cargo-crap.toml` still sets `fail-above = false`, and `make pre-commit` / `make install-hooks` still run only fmt.

---

## NITs

- **[NIT]** `src/app.rs:48-103` — Popup state is six independent `bool`s plus `zoom_editor_open`
  - **Rule / Defect:** CLAUDE.md, "Types hold the model … each state's data lives in its own case". The model allows impossible states (several popups open at once). Because of that, precedence has to be written down twice, and in different orders: `input.rs:126-133` and `ui.rs:32-58`.
  - **Evidence:** The `*_popup_open` fields, each with its own input buffer. Input checks cookie, import, new_env, env_var, env, rename in that order; the UI draws env, rename, new_env, env_var, import, cookie.
  - **Fix:** Use `enum Popup { None, Env { selected }, EnvVars { env_idx, input }, NewEnv(Input), Rename(Input), Import(TextArea), Cookies(TextArea) }`, with one dispatch in input and one in render.

- **[NIT]** `src/app.rs:54-62`, `src/input.rs:774-819` — The request lifecycle is implicit and its state is duplicated
  - **Rule / Defect:** CLAUDE.md, "Lifecycles are state machines". The state lives in `loading_requests`, `responses`, `is_loading` and `active_response`, and the last two are cached copies of the first two that can drift.
  - **Evidence:** Pressing Enter twice on one request sends it twice. The first `RequestCompleted` removes the id from `loading_requests` while the second request is still in flight, so the UI shows "done" too early.
  - **Fix:** Use `enum RequestState { Idle, Loading { in_flight: u32 }, Done(ApiResponse), Failed(String) }` per id, driven by a pure `step`. Derive `is_loading` and `active_response` instead of storing them. This also fixes the "failed request forgotten" BLOCKER above.

- **[NIT]** `src/input.rs` (`select_next`, `select_previous`, `delete_selected`) — Unsaved editor text is discarded when the selection moves
  - **Evidence:** `sync_ui_to_selected_node` overwrites the URL, headers and body editors. Only Enter in the URL bar (`commit_url`) or Ctrl+S copies the editor text back. Text typed into headers or body, followed by Tab to the sidebar and `j`, is lost without a prompt.
  - **Fix:** Commit the editors into the tree (in memory) before the selection changes, or mark the request dirty and warn.

- **[NIT]** `src/input.rs:639` — Delete or Backspace in the sidebar removes a folder and its whole subtree immediately, and saves
  - **Fix:** Ask for confirmation (y/n) for folders, or keep a single-level undo.

- **[NIT]** `src/input.rs:447`, `src/input.rs:270`, `src/input.rs:473` — The "pure core" generates random UUIDs
  - **Rule / Defect:** CLAUDE.md, "Pure core, thin shell". `step` isn't deterministic, so tests can't predict ids and have to look them up after the fact.
  - **Fix:** Pass ids in from the shell (an id source on `App`, or a `fresh_id` argument), or have the effect carry the id the shell generates.

- **[NIT]** `src/storage.rs:297-428` — Storage errors carry no context
  - **Rule / Defect:** CODING_STANDARDS.md, "Every error … names the operation and the input". Every function uses `?` on raw `sled` and `serde_json` errors. A user sees "expected value at line 1 column 1" with no tree or key. (Graded NIT only because the callers that matter are already listed above as BLOCKERs.)
  - **Fix:** Wrap each error: ``format!("decoding collection `{id}`: {e}")`` and so on, keeping the source (a small error enum or `Box<dyn Error>` with `source`).

- **[NIT]** `src/storage.rs:413-428` — The global cookies are stored in `collections_tree` under the key `"global_cookies"`, and `save_global_cookies` doesn't `flush()`, unlike every other save
  - **Rule / Defect:** One tree should hold one data type. A future "list collections" would fail to decode this entry as a `Collection`.
  - **Fix:** Give cookies their own `cookies` tree (migrating the old key on open), and flush like the other saves.

- **[NIT]** `src/storage.rs:268-411` — Five dead API methods and a dead tree, kept with `#[allow(dead_code)]` "for a planned history view"
  - **Rule / Defect:** CLAUDE.md, "Simplest thing that works". The tests exercise code no feature uses.
  - **Fix:** Delete them and bring them back with the feature (git keeps the history).

- **[NIT]** `Cargo.toml:13`, `Cargo.toml:25` — The `lazy_static` and `rhai` dependencies are unused
  - **Evidence:** Neither appears anywhere in `src/` (`formatter.rs` moved to `std::sync::LazyLock`). `rhai` is a large compile-time and supply-chain cost for nothing.
  - **Fix:** Remove both. Add `rhai` back when `pre_script` and `post_script` are implemented.

- **[NIT]** `src/models.rs:61-67` — `query_params`, `pre_script` and `post_script` are stored but never read
  - **Evidence:** `engine::execute` ignores `query_params`, and nothing runs the scripts. Data in these fields from an import or future UI would be dropped without notice.
  - **Fix:** Implement them, or mark them clearly as reserved; at minimum, keep the engine from silently ignoring a non-empty `query_params`.

- **[NIT]** `src/models.rs:56-67`, `src/app.rs:169-174` — Headers are a `HashMap`
  - **Evidence:** Header order is random every time a request is selected (`sync_ui_to_selected_node`), so saving reorders the headers. Repeated headers can't be expressed.
  - **Fix:** Use `Vec<(String, String)>` (with serde compatibility for existing data through a custom deserializer or `#[serde(alias)]`-style migration).

- **[NIT]** `src/engine.rs:135-141` — `ApiResponse.headers` is always `HashMap::new()`
  - **Evidence:** The field exists and the UI could show it, but response headers are never captured.
  - **Fix:** Fill it from `response.headers()` (or remove the field).

- **[NIT]** `src/engine.rs:126` — `duration_ms` is measured before the body is downloaded
  - **Evidence:** It reports time to the headers, not the total time, which differs a lot for large bodies.
  - **Fix:** Measure after `text().await`, or report both and label them.

- **[NIT]** `src/response_viewer.rs:46-49` — "Status" and "Time" render on one line *(verified)*
  - **Evidence:** `Line::from("Status: {}\nTime: {}ms\n")`: a `Line` doesn't break on `\n`. The output is `│Status: 200Time: 42ms`. The test at `response_viewer.rs:207-209` asserts that both appear on the *same* line, which locks the bug in.
  - **Fix:** Push two `Line`s, and update the test to expect separate lines.

- **[NIT]** `src/response_viewer.rs:39-56`, `src/ui.rs:430` — The response is re-prettified and re-highlighted on every frame (every 50 ms)
  - **Evidence:** `format_json_response` runs `serde_json` parse, pretty-print and a regex pass on each draw, even when nothing changed. That is noticeable for multi-MB bodies. Scrolling also has no upper bound (`scroll_down` saturates at `u16::MAX`).
  - **Fix:** Cache the formatted `Text` per response (computed once in `store_response`), and clamp the scroll to the content length. Per CLAUDE.md, profile before optimising further.

- **[NIT]** `src/formatter.rs:277` — The highlight regex mishandles escaped quotes and negative numbers
  - **Evidence:** `".*?"` ends at the `\"` in `"a\"b"`, and `\b\d+` leaves the `-` of `-5` uncoloured.
  - **Fix:** Use `"(?:[^"\\]|\\.)*"` for strings and `-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?` for numbers.

- **[NIT]** `src/importer.rs:114`, `src/importer.rs:137-148`, `src/importer.rs:81`, `src/importer.rs:105` — The importer's documentation is wrong and its regexes are rebuilt on every call
  - **Evidence:**
    - The doc says "OPTIONS and HEAD … import as GET", but `-X HEAD` and `-X OPTIONS` actually fail with "Failed to parse input string with pest rules" *(verified)*.
    - Every `--data` body is labelled `RawJson`, including form data. The request still goes out correctly, because `curl_parser` adds `content-type: application/x-www-form-urlencoded`, but the UI label is wrong.
    - The regexes are compiled on every call with `.unwrap()`.
  - **Fix:**
    - Correct the doc comment.
    - Choose the `BodyType` from the parsed `content-type`.
    - Move the regexes into `LazyLock` statics, as `formatter.rs` does.

- **[NIT]** `src/ui.rs:88-110`, `src/ui.rs:11` — Rendering mutates application state
  - **Evidence:** `render_zoomed_editor` sets `app.zoom_editor_open = false`, and `render` takes `&mut App` and calls `set_block` on the editors. The view should be a function of the state, and the invariant "zoom is only open for an editor" belongs in `input.rs`, which already partly enforces it.
  - **Fix:** Enforce the invariant in the core (it already resets zoom on Tab and Esc) and make `render` take `&App` where ratatui allows (build blocks at draw time).

- **[NIT]** `src/app.rs:11`, plus `ui.rs:350` "STSTUS", `ui.rs:60` "out popup", `ui.rs:209` "consisitency", `app.rs:180` "highligh" — Typos, one of them in the API
  - **Evidence:** `NodeType::Folder { expended }` should be `expanded`. It is pattern-matched across the crate.
  - **Fix:** Rename it.

- **[NIT]** Crate-wide — There are no property tests for the collection-tree laws or the parsers
  - **Rule / Defect:** CLAUDE.md, "Test laws, not just examples". `importer` and `vim` keep their specs and compare against them on generated inputs, which is good. But there are no property tests for:
    - the tree operations: insert then delete is the identity; rename keeps the node count; `get_visible_nodes` length is at most the total node count;
    - the editor-text round trips: `parse_headers_from_ui(render(h)) == h`; the same for env vars and cookies, which would have caught the enabled-flag BLOCKER.
  - **Fix:** Add `proptest` as a dev-dependency and cover these laws.

---

## Areas reviewed with no findings

- `src/vim.rs`: the Normal-mode key table is data-driven, with the old `match` kept as an exhaustive spec test. It's clean.
- `src/shell.rs` event loop and worker: the effects are well separated, and the dropped `results.send` errors (lines 209 and 213) are documented as intentional (the UI has gone).
- `src/parser.rs`: correct and tested. The ambiguous readings (keys are case-sensitive, values aren't expanded recursively, and among duplicate enabled keys the last wins) could be written into the doc comment of `parse_string`.
