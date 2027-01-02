# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Comparing two responses of a request (#203): in its history (`h`), `d` shows what changed between the selected response and the newest in the request sent, the status, the body and the headers. JSON is compared by field and the items of a list are lined up by the ones that stayed equal; any other body is compared by line. `x` hides a field that is new every time, such as a timestamp, from that request's comparisons until you quit.

## [0.14.0] - 2027-01-02

### Added
- One request sent for each value of a list (#200), as JetBrains HTTP Client does: `request.variables.set("users", [...])`, `client.global.set` or an array in an environment file holds the list, and `{{$.users..name}}` or `{{ids}}` takes its values in turn. In the app `F5` sends them one after the other, the Response pane shows the last answer and the status line says how many passed; `run`, `send` and `mcp` report each as `create user (1 of 2)`. Lists used together pair up by position, and if their lengths differ, one is empty or a path matches nothing, the request is refused before anything is sent, where `ijhttp` sends the `{{...}}` as text. `load` takes the values in turn; `Y` and `export oha` take the first and say so.
- `{{boss.name}}`, `{{users[0].name}}` and `{{$.boss.name}}` read one value out of an object or a list (#200), from scripts, handlers and the environment files.
- `request.iteration()` in pre-request scripts and handlers, and `request.templateValue(i)` and `request.variables.get(name)` in handlers (#200).

### Changed
- `client.global.set` and `request.variables.set` keep an array or an object as it is (#200). They used to turn it into text, such as `[object Object]`.

## [0.13.0] - 2026-12-27

### Added
- `reqtuitui --version` (or `-V`) prints the version and exits. It used to start the app, which crashed where there is no terminal.
- `reqtuitui --help` (or `-h`) lists the commands.
- OAuth2 sign-in with a user name and password (#190): an auth config with `"Grant Type": "Password"`, `Username` and `Password`, as JetBrains HTTP Client reads it, fills `{{$auth.token("id")}}` in the app and every command. Its `Client Secret` is optional.
- OAuth2 refresh tokens (#190): a token that has run out is renewed with the refresh token the server gave, and fetched afresh if the server refuses it. Refresh tokens are kept in memory only.
- OAuth2 sign-in at a browser (#190): with `"Grant Type": "Authorization Code"` or `"Device Authorization"`, as JetBrains HTTP Client reads them, the app shows the page to sign in on and sends the request once you have. It listens at a `Redirect URL` on this machine; for any other, you paste the address your browser ends on. `run`, `send`, `mcp`, `load` and `export oha` never ask, and fail saying so.

### Changed
- An unknown command, such as `reqtuitui snd`, is an error that lists the commands and exits 2. It used to start the app.

## [0.12.0] - 2026-12-27

### Added
- Requests from other files (#185), as JetBrains HTTP Client reuses them: `import ./auth.http` lets a file name that file's requests, `run #login` sends one and `run ./smoke.http` sends all of them, with `(@user=ada)` passing variables that win over the run file's own. `{{login.response...}}` also looks in imported files, and `send` sends the imported request first. In the app a `run` block is one entry: `F5` sends its requests in order, the Response pane shows the last and the status line says how many passed; `run`, `send` and `mcp` report each as `block > request`. A name or file that can't be found fails that line, naming where it looked, and the rest still go out. Unlike ijhttp, every `run` line of a block is sent rather than the first alone, and a request, script or handler beside one is an error rather than ignored.

### Fixed
- Editing a request that has both a `###` title and a `# @name` line keeps the `# @name` (#185); saving dropped it.

## [0.11.0] - 2026-12-26

### Added
- Streamed responses (#181), as JetBrains HTTP Client reads them: a `text/event-stream`, `application/x-ndjson` or `application/stream+json` response is read line by line, and a handler's `response.body.onEachLine((line, unsubscribe) => ...)` gets each line after its script has run, until it unsubscribes: an event stream's lines as text, a JSON stream's parsed. Reading ends when the server ends the stream, when every handler has unsubscribed, or at `@timeout`, which `run`, `send` and `mcp` take as 30 s without one; they note how it ended, and `send --json` gains `stream`. The body is every line received. In the app the Response pane shows the lines as they come, with their times, until the stream ends or `x` stops it; it then becomes the request's response, its handlers running over every line. Unlike ijhttp, a stream the server ends never hangs, and tests inside `onEachLine` count.
- WebSocket requests in the app (#162): `F5` opens a `WEBSOCKET` request's socket and the Response pane shows the conversation live, each line with the time since it opened (`+0.412s > hello`). The written messages go out, then the socket stays open until you or the server close it. In the Response pane `i` opens a line to type a message on (`Enter` sends, `Esc` leaves) and `x` closes the socket; a server's close shows its code and reason. Once closed, the conversation becomes the request's response (status `101`, the handshake's headers, the timed transcript as the body), so its handlers run and it goes to the history as for any response. Each request holds one socket, and sending it again opens a fresh one; HTTP keeps working meanwhile, and the status bar counts the open sockets.
- Client certificate keys with a passphrase (#161): an encrypted PEM key (`BEGIN ENCRYPTED PRIVATE KEY`) or a PKCS#12 bundle (`.p12`, `.pfx`, holding the certificate and key) is opened with the passphrase from `REQTUITUI_CERT_PASSPHRASE_<ENV>`, else `clientCertificatePassphrase` in the environment's `SSLConfiguration` in the private env file. In the app, the first send without one (or with a wrong one) asks in a popup that shows dots and asks again after a wrong passphrase; it is kept in memory until the app closes. `run`, `send`, `mcp` and `load` never ask, and a missing or wrong passphrase stops the request naming the environment, the file and where it looked. The passphrase is never saved, logged or copied; the curl copies add `--cert-type P12` for a bundle. Old-style `Proc-Type: 4,ENCRYPTED` keys are refused with the `openssl` command that converts them.
- Globals kept between app sessions (#160), as JetBrains HTTP Client keeps them: what scripts and handlers set with `client.global.set` is saved for the project, in its `.reqtuitui_db` beside the cookie jar, after each change, and is back when the app restarts in the same folder. **`F8`** lists them; `d` deletes the selected one and `D` all of them. Globals that can't be read leave the app running with none, saying why. `run`, `send` and `mcp` still start every run with no globals.
- WebSocket requests from the command line (#159), as JetBrains HTTP Client writes them: a `WEBSOCKET ws://` or `wss://` request's body is its messages, each after a `===` line, and `=== wait-for-server` waits for a server message before the next. `send`, `run` and `mcp` connect with the environment's TLS settings and client certificate, send the messages with `{{variables}}` filled in, read until the server is quiet for a second or closes (`@timeout` bounds it, 30 s without it), and `send` and `mcp` print the conversation as `> sent` / `< received` lines; `send --json` gains `messages`. The handshake carries the request's headers but not the jar's cookies, as in JetBrains HTTP Client. A handler reads the server's messages with `response.body.onEachMessage` and `onTerminate`. The curl copies, `export oha` and `load` refuse one.
- Client certificates (#158), as JetBrains HTTP Client sets them: an environment's `SSLConfiguration` `clientCertificate` and `clientCertificateKey` name PEM files (the key may be in the certificate's file), with relative paths taken from the env file's folder. They are read at each send and presented in the app, `run`, `send`, `mcp` and `load`; a missing or bad file stops the request, naming the file. The curl copies and `export oha` add `--cert` and `--key`; the status bar names the certificate while its environment is active.
- In-place variables (#164), as JetBrains HTTP Client reads them: an `@name = value` line in a `.http` file fills `{{name}}` in every request of the file, the later of two lines for a name winning. They fill after pre-request script variables, and before globals and the environment; a value may use other names (`@base = {{host}}/api`). They apply in the app, `Y`, `run`, `send`, `mcp`, `load` and `export`, and `list` leaves the names they set out of `needs`.
- GraphQL requests (#157), as JetBrains HTTP Client writes them: a `GRAPHQL` request's body is the query, then its variables as a JSON object after a blank line. It goes out as a JSON `POST` of `{"query", "variables"}`, in the app (where `Ctrl + Y` reaches `GRAPHQL`), `run`, `send`, `mcp` and `load`, and the curl copies and `export oha` write the same. A variables block that isn't valid JSON stops the request. A response's `errors` array is noted by `run` and `send` (`graphql_errors` in `send --json`), and the request still passes. A Postman GraphQL body is imported as a `GRAPHQL` request.
- Request directives (#154), as JetBrains HTTP Client reads them: `# @no-redirect` answers with the redirect itself, `# @no-cookie-jar` keeps the response's cookies out of the jar, `# @timeout N` and `# @connection-timeout N` (seconds, or `ms`, `s`, `m`) give up waiting, and `# @no-log` keeps the request out of the app's history. They apply in the app, `run`, `send`, `mcp` and `load`, and in the curl copies and `export oha`. A `# @` line reqtuitui doesn't act on is noted by `run`, `send`, `list` (`directive_notes` in their JSON) and the app, and the request still goes.
- Script files and saved responses (#152), as JetBrains HTTP Client writes them. `< ./sign.js` above a request line runs that file as a pre-request script and `> ./check.js` after the request as a response handler, read on every send. `>> ./out/r.json` saves the response body to a file, keeping a file already there by writing `r-1.json` beside it; `>>! ./out/r.json` replaces it. Paths start from the request's `.http` file. The app, `run`, `send` and `mcp` save; `load` doesn't. `send --json` gains `saved_to`.
- Request bodies from files and multipart uploads (#150), written as JetBrains HTTP Client and VS Code REST Client write them. A body line `< ./path` sends that file's bytes as they are, and `<@ ./path` a text file with its `{{variables}}` filled in; relative paths start from the request's `.http` file. A hand-written `multipart/form-data` body goes out with CRLF line ends, its file parts read from disk. A file that can't be read stops the request. The curl copies write `--data-binary @path` and `-F name=@path`, `export oha` writes `-D path` and `-F`, `load` reads each file once, and the curl import reads `--data-binary @path` back as a file body.
- Pre-request scripts (#148): JavaScript in `< {% ... %}` above a request line runs before each send, in the app, `Y`, `run`, `send`, `mcp`, `export` and every send of a `load`. It sets request variables (`request.variables.set`) that fill that request ahead of globals and the environment, reads the request as written and as filled in, the environment and `client.global`, and hashes or signs with `crypto` (MD5, SHA-1, SHA-2 and their HMACs, as hex or base64). A script that fails stops its request, which is not sent.
- Dynamic variables (#142): `{{$uuid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$random.integer(1, 7)}}`, `{{$random.email}}` and the rest of JetBrains HTTP Client's `$random.*` (no faker names), plus REST Client's `$guid`, `$datetime iso8601|rfc1123`, `$randomInt min max`, offsets such as `-1 d` and `$processEnv`. Each occurrence gets a fresh value as the request goes out, in the app, `run`, `send`, `mcp`, and on every send of a `load`. A name reqtuitui doesn't know stops the request and says why.
- `reqtuitui import openapi <spec>` imports an OpenAPI 3.0 or 3.1 description, JSON or YAML, into `./http` (#138). The API becomes one folder with a `.http` file per tag. Each operation is a request on `{{baseUrl}}`: path parameters as variables, required parameters filled with their example, and a JSON body from the example or a sample built from its schema. Each server becomes an environment holding `baseUrl`, and Bearer, Basic and API-key auth become headers or query parameters whose variables go, empty, into the private env file. Nothing is overwritten, and everything left out is listed.

### Changed
- A URL's query goes out encoded as JetBrains' `ijhttp` sends it (#166), so a filled `{{variable}}` can't break it apart: `?q={{q}}` with `q` = `a=b&c d` sends `?q=a%3Db%26c+d`. Each `name=value` pair as written is filled, `%XX`-decoded and form-encoded (a space as `+`); a query that is one variable is split once filled; the path is not encoded. A query written by hand is encoded the same way, so a `+` now goes out as `%2B`. The app, `run`, `send`, `mcp`, `load`, `Y` and `export oha` send the same URL.
- `send`, `run`, `load`, `export` and `list` find the env files of a request below `./http` that has none beside it (#139): they look in the folders above it, up to `./http`, and read the shared and private files from the nearest folder holding either. Env files beside the request and `--env-file` / `--private-env-file` still come first, and files outside `./http` are looked up as before.

### Fixed
- A request under a `< {%` pre-request script that never closes is never rewritten (#172): a `%}` in its new text would have closed the script and taken the request into it, losing it from the file. Unclosed scripts are now named by the line they open on (`the pre-request script '< {%' on line 5 has no closing '%}'`), in the app's status line and in `run`, `send`, `list` and `mcp`.

## [0.10.0] - 2026-12-12

### Added
- Agents drive an open window on Windows too (#128), over a named pipe only your user can open and that other machines can't reach. The pipe is named for your user's SID and the project, and `reqtuitui remote` and `reqtuitui mcp` check that the pipe is served by your own user before they send anything.

### Fixed
- On Windows, `reqtuitui run` and `reqtuitui list` print the paths of a folder's files with `\` throughout, instead of mixing in `/` (`api\a/c.http`).
- On Windows, a request to a port nothing listens on now gets the "nothing is listening at that host and port" hint too. The hint used to look for Unix's error wording; it now looks at the kind of error.

## [0.9.0] - 2026-12-11

### Added
- An open window can be driven by a coding agent from the same directory while you watch (#122). `reqtuitui remote send <file>#<name>` sends as `reqtuitui send` does, with its options, output and exit status, and the window moves to each request sent and shows its response; `remote select` and `remote show [--response]` move the window to a request. The status bar shows what the agent asked. The window doesn't move while you are busy in it. It listens on a Unix socket only your user can open, never on the network; not yet on Windows. `reqtuitui mcp`'s `send_request` sends through the window when one is open.
- An agent skill for coding agents, `plugin/skills/reqtuitui` (#121): how to write `.http` requests reqtuitui reads (variables, env files, request variables, handlers, auth), which command to run for what, and the exit codes and JSON each prints. Installable in Claude Code from this repository as a plugin marketplace; other agents read the same files. A test checks every example in it against the app: each request reads, each command runs and passes against a fake server, and the documented JSON has the fields the commands print.
- `reqtuitui mcp` runs a Model Context Protocol server on stdio for coding agents (#120). Its tools: `list_requests` and `list_environments` answer what `reqtuitui list --json` prints, and `send_request` sends a request after the requests it reads from and answers the objects `reqtuitui send --json` prints. Sending is marked as reaching the network, so clients ask before each call; errors come back as tool errors with their cause.
- `reqtuitui list [<files or folders>] [--json]` lists the requests of `.http` files (`./http` by default) with each one's method, URL as written, the requests it reads a response from and the variables it needs from an environment, then the environments beside them with their variables' names, private ones marked and values never shown (#119). Made for coding agents choosing what to send; `--json` prints one versioned object.

## [0.8.0] - 2026-12-10

### Added
- `reqtuitui load <file>#<name> --rate 50/s --duration 30s` sends one request of a `.http` file at a fixed rate for a fixed time, after the requests it reads from, and reports latency percentiles (p50 to max) and the error rate (#42). Each request is timed from when it was due. `--p95 300ms`, `--max-errors 1%` and the other thresholds fail the run with exit 1; `--max-in-flight` (256 by default) caps the requests waiting at once and counts those skipped; `--json` prints the report as one versioned object.

## [0.7.0] - 2026-12-09

### Added
- Mouse (#55): a click focuses a pane, selects a sidebar row (a double click does what `Enter` does), puts the cursor in the URL bar or an editor, or changes the method from its label; the wheel moves the sidebar's selection and scrolls the response. Clicks run the same actions as the keys. **`F9`** turns the mouse off so the terminal selects text again (or hold `Shift` while dragging); `mouse = false` in `config.toml` starts with it off. The mouse is let go on quit, on a crash and while the external editor runs. `reqtuitui keys` checks clicks and the wheel too.

### Changed
- A response filter typed without JSONPath's `$` root (`.data`, `data[0]`) now says so and offers the query with it (`try $.data`), instead of "at position 0, parser error".

## [0.6.0] - 2026-12-09

### Added
- Key check (#54): `reqtuitui keys` shows every key reqtuitui uses, your rebinds included, ticks each as the terminal sends it, and prints the ones that never arrived with a row for the README's new table of terminals (tmux checked so far). The README lists the keys to use when one doesn't arrive. Key releases from the kitty keyboard protocol are dropped, so no key acts twice, and on Windows a character typed with AltGr (reported as Ctrl+Alt) is typed in text fields instead of being taken as a shortcut.
- Save a response (#53): **`s`** in the response pane, or **`F7`** from any pane, saves the response body to a file, byte for byte, binary bodies included. The path offered comes from the URL and the `Content-Type` (`posts-1.json`), in the folder reqtuitui started in, and can be edited; `~/` is the home folder. A file already there is replaced only after a yes; a failed write shows the path and the reason. A body in a charset other than UTF-8 is now decoded as its `Content-Type` says, as before, while its bytes are kept for saving.
- Fuller Vim mode (#52): `d`, `c` and `y` with motions or doubled (`dw`, `ce`, `yy`), `p`/`P`, Visual and Visual Line modes (`v`, `V`), `/` search with `n`/`N`, `gg`/`G` and counts (`3j`, `2dd`, `d3w`). Deletes and yanks fill one register and are copied to the system clipboard. The focused editor shows the Vim mode.
- Request search (#51): **`/`** in the sidebar searches the requests by method, name and URL, each word's letters in order and ignoring case, showing the found ones under their folders. **`Enter`** goes to the selected request in the whole tree, opening its folders; **`Esc`** goes back to the tree and the row as they were.
- Query parameters (#49): a **Params** pane beside Headers shows the URL's query as `name=value` lines, decoded, in order and with repeated names kept, and writes edits back into the URL percent-encoded, leaving `{{variables}}` as they are. Editing either side updates the other.
- Edit in your own editor (#50): **`F6`** in the Params, Headers or Body editor opens its text in `$VISUAL` or `$EDITOR`, as a `.json` file for a JSON body and `.txt` otherwise. The app hands the terminal over while the editor runs and redraws in full after. The saved text replaces the editor's; a missing editor or a failed exit is reported and the text is kept.
- Your own key bindings (#48): `[keys.<place>]` tables in `config.toml` replace an action's keys in a pane or popup, or unbind it with `[]`. The `F1` help shows the keys in use. An unknown place, action or key, a key that would do two things where it is pressed, or a plain character where text is typed stops the app at startup, naming the table and the problem. `Ctrl+C` always quits and `F1` always opens the help.
- Send from any pane (#47): **`Ctrl+Enter`** or **`F5`** sends the selected request from the URL bar, the editors or the response pane, with the edits not yet saved. `Ctrl+Enter` needs a terminal with the kitty keyboard protocol, which reqtuitui turns on where it is supported; `F5` works everywhere.
- Key help (#43): **`F1`** anywhere, or **`?`** in the sidebar and the response pane, lists the keys of the pane or popup you are in. Every key binding now lives in one table, which both handles the keys and writes the help.
- `reqtuitui export oha <file>#<name> [--env name]` prints the oha command that sends one request of a `.http` file, with its variables, captures, auth and cookies filled in after sending the requests it reads from, for a smoke-load step in CI (#96). The README shows a recipe that fails the step on p95 latency, success rate and 5xx answers.
- Themes (#41): colours come from a theme, `dark` (the default) or `light`, chosen with `theme = "light"` in `config.toml` in reqtuitui's config folder or `REQTUITUI_THEME` for one run. Your own themes go in `themes/<name>.toml` there, with colour names, `#rrggbb` (the nearest 256-colour shade unless `COLORTERM` is truecolor) or 256-colour numbers. `NO_COLOR` turns colours off, keeping focus in bold and warnings in reverse. A bad theme or setting stops the app at startup with the reason.
- `reqtuitui send <file>[#name] [--env name] [--json]` sends one request of a `.http` file without the terminal UI, after only the requests it reads a response from, and prints its whole response: status, timing, headers, body and test results (#40). `--json` prints one versioned JSON object per request sent, one per line, for coding agents. Exits 1 if a request or test failed, 2 if nothing could be sent.
- Auth helpers (#39): **`a`** in the sidebar sets a request's auth, or every request's in a folder, as Bearer, Basic or OAuth2 client credentials, written as JetBrains' `Authorization` header. `Basic user password` is sent base64-encoded. OAuth2 configs are read from `Security.Auth` in the env files and used as `{{$auth.token("id")}}`; the token is fetched once and reused until it expires, in memory only. A request created in a folder copies the auth its requests share.
- Copy a request as `curl` (#38): **`y`** in the sidebar copies the selected request as a shell-quoted `curl` command with its `{{variables}}` kept; **`Y`** fills them in and adds the cookie jar's cookies. The app's own curl import reads the command back as the same request.
- `reqtuitui import postman <collection.json> [<environment.json>...]` imports a Postman Collection v2.1 export into `./http` as one folder, with folders, requests, headers, bodies, query parameters and auth, and Postman environments into the env files, secrets in the private one (#37). It never overwrites a folder or environment, and lists everything it left out (scripts, file bodies, other auth types, disabled values, header lines without `:`).
- `reqtuitui run <files or folders> [--env name] [--report junit|tap]` sends the requests of `.http` files in order without the terminal UI, for CI (#35). It applies captures and response handler tests, prints each request's result to stdout, writes a JUnit or TAP report, and exits 1 if any request or test failed (2 if the run could not start). A CI job checks that sample files do the same under JetBrains' `ijhttp`.
- Request history (#32): every response is kept, and **`h`** in the sidebar lists the selected request's past responses, newest first; **`Enter`** shows one. History is kept per request (by name and folder), the last 50 each, with bodies over 1 MiB cut. It lives in your data directory, one folder per project, so it is never committed.
- Chaining requests (#34): REST Client request variables (`{{login.response.body.$.token}}`, `{{login.response.headers.X}}`) fill in values from the latest response of another request in the same file, and JetBrains response handlers (`> {% ... %}`) run after a response to capture values with `client.global.set` and check it with `client.test` / `client.assert`. Each test shows pass or fail in the response pane, and a failing handler is reported without holding up the request.
- When a request fails, the status line says what is likely wrong for the common failures (#33): host not found, nothing listening, untrusted certificate, no connection, redirect loop, or a `Host` header over HTTPS.

### Changed
- **`Ctrl+C`** now quits from anywhere (#43), as in most terminal programs; it used to copy the response. Copy the response with **`c`** in the response pane or **`Ctrl+K`** from any pane.
- A connection that is not made within 30 seconds fails with an error, instead of the request loading forever.
- A header given twice (in the editor, a `.http` file or an imported command) is sent once with both values, joined by `, ` (`; ` for `Cookie`).
- The headers and variables editors refuse a line without a name and a `:` (or `=`), naming it in the status line, instead of dropping it. Lines starting with `#` are comments.

### Fixed
- A header the editor could not read, or a second copy of a header, was dropped without a word, so the request went out without it (#33).
- Two spellings of one header (`Accept`, `accept`) are both sent; before, one replaced the other at random.
- A `Set-Cookie` the cookie rules refuse is reported in the status line instead of disappearing.

### Removed
- The `query_params` field of a request, which was never filled or sent; the URL holds the query (#49). Requests saved with it still load.

## [0.5.0] - 2026-12-04

### Fixed
- Cookies are sent only to the host or domain and path that set them, `Secure` cookies only over HTTPS, and expired cookies never (#29). Previously every cookie was sent to every host.
- Cookies a server deletes (`Max-Age=0` or a past `Expires`) are removed from the jar.
- The local database folder is now readable by its owner only.
- The local database folder (`.reqtuitui_db`) holds a `.gitignore` of `*`, so git skips it in any project; it holds cookies.

### Removed
- Release builds for Intel macOS (`x86_64-apple-darwin`). Install with `cargo install reqtuitui` on an Intel Mac.

### Changed
- Requests are saved as `.http` files in the `http/` folder of the directory reqtuitui starts in, instead of the local database (#28, ADR 0001). Directories and `.http` files are folders; saving rewrites only the requests you changed, so comments, variables and response handlers in the files stay. A workspace saved by an earlier version moves to files on first start.
- Environments are saved in `http/http-client.env.json`, and their secrets in `http/http-client.private.env.json`, the files JetBrains HTTP Client reads, instead of the local database (#28). In the variables editor (`v`), lines under `# private` are secrets. The private file is added to `http/.gitignore` and made readable by its owner only. Environments saved by an earlier version move to the files on first start, with every value in the private file.
- An environment's name must be new, and can't start with `$`.
- The response viewer shows JSON keys in the order the server sent them, instead of sorted.
- The Cookie Jar editor (`Ctrl+G`) uses `host name=value; attributes` lines, and reports a bad line instead of dropping it.
- Cookies saved by earlier versions have no host, so they are removed on first start; the status line lists their names so you can re-add them.

## [0.4.1] - 2026-12-02

### Fixed
- `Ctrl + Y` cycles through all seven HTTP methods, OPTIONS and HEAD included. They could not be chosen from the keyboard before, and cycling from them (in a request imported from cURL) jumped back to GET.
- Pasted text arrives as one edit instead of as keystrokes. A pasted newline no longer acts as `Enter`, and pasted letters no longer run as Vim commands or shortcuts. Multi-line cURL commands paste straight into the import popup. Bracketed paste is turned on at start and off on exit, also after a crash.
- Deleting in the sidebar asks first. `Delete` or `Backspace` names the request or folder (and how many items are inside a folder); `y` or `Enter` deletes it and `n` or `Esc` keeps it. A stray `Backspace` no longer deletes a folder and everything in it, and the status line names what was deleted.
- The status line no longer shows a stray character after a warning or delete message. Those used `⚠️` and `🗑️`, which some terminals (tmux among them) draw a different width than the app expects; they are now `❗` and `🚮`, the same width everywhere.

## [0.4.0] - 2026-12-01

### Added
- The response pane can show a JSON response as a tree: `Tab` to the pane and press `t`. Objects and arrays fold with `Enter` or `Space`, `j`/`k` move the selection, and the top two levels start unfolded. Raw text stays the default view.
- The response pane can filter a JSON response with a JSONPath (RFC 9535) query: `Tab` to the pane and press `/`, type the query, and press `Enter`. The matches replace the body as one JSON array, in either view, and the pane's title shows the query and the match count. The filter stays on for later responses until it is cleared with an empty line.

## [0.3.0] - 2026-11-30

### Fixed
- The cookie jar is merged into a request's own `Cookie` header instead of replacing it; on a name clash the request's cookie wins.
- Vim mode: `Esc` in Insert mode returns to Normal mode instead of leaving the editor; `Esc` in Normal mode leaves it.
- A request with a header that is not valid HTTP (after `{{variable}}` substitution) now fails with an error naming the header, instead of being sent without it. The header's value is never shown.
- Response pane: a large response is highlighted and wrapped once instead of on every frame, and each frame draws only the lines in view. For an 80 kB body a frame takes about 0.2 ms, down from 15-21 ms, wherever the pane is scrolled.
- Response pane: scrolling stops at the last wrapped row instead of running past the end, and the scrollbar follows wrapped rows, reaching each end with the content.
- Response pane: Status and Time show on separate rows.
- cURL import reads the command the way a shell does, so text inside a quoted body or URL (such as ` -s ` or `-b `) is no longer rewritten or stripped.
- cURL import: `-I` / `--head` imports as HEAD, and `-X HEAD` and `-X OPTIONS` import as themselves instead of GET. An unknown method is an error instead of GET.
- cURL import: `--data-urlencode` now percent-encodes its content.
- cURL import: the body type follows the Content-Type curl would send (form-urlencoded by default) instead of always JSON.

### Added
- The response pane shows every response header (a header sent twice shows twice), the status reason ("200 OK") and the body size.
- cURL import understands `-G`, `--json`, `-u`, `-A`, `-e`, combined short options (`-sSL`, `-XPOST`), `$'…'` quoting from "Copy as cURL", a shell prompt before the command, and a pipe after it.

### Changed
- **TLS certificates are now checked.** Requests used to accept any certificate. To reach a dev server with a self-signed certificate, select its environment in the Environments popup (`Ctrl + E`) and press `c`; the status bar shows in red while the active environment skips checks. Requests with no environment are always checked.
- cURL import reports options it cannot honour (`@file` data, `-F`, `-T`, `-x`, unknown options) as errors instead of dropping them.

### Removed
- Removed the unused `rhai` dependency and the `pre_script` / `post_script` request fields. The 0.2.0 entry below listed Rhai scripting as added, but no script was ever run or editable. Requests saved with those fields still load.

## [0.2.1] - 2026-08-25

### Fixed
- Fixed cURL import parsing for quoted HTTP methods (`-X 'METHOD'`).
- Added support for `--data-raw`, `--data-binary`, `--data-ascii`, and `--data-urlencode` flags in cURL import.
- Added support for header definitions ending in semicolon (empty value headers) in cURL import.
- Stripped unsupported boolean cURL flags (`--compressed`, `-s`, `-v`, `-i`, etc.) to prevent parse failures.

## [0.2.0] - 2026-08-23

### Added
- Integrated Rhai scripting engine with support for pre-request and post-request scripts on Request models.
- Cross-platform clipboard copying for response bodies via `Ctrl+C` shortcut with automatic JSON formatting.
- Quality enforcement and mutation testing tooling (`cargo-crap`, `cargo-mutants`, and git pre-commit hooks).

### Changed
- Improved JSON response formatting performance using `std::sync::LazyLock` regex compilation.
- Refactored `HttpManager` request execution logic into modular helper functions.
- Optimized sidebar tree manipulation, node renaming, and zen mode editor rendering.

## [0.1.4] - 2026-07-17

### Added
- Asynchronous, per-request state tracking for API calls.
- Optional Vim emulation mode for text editors with toggleable `F4` keybinding.

### Changed
- Improved curl import parsing with newline handling and flag aliases.

## [0.1.3] - 2026-07-14

### Added
- Word wrapping in response viewer for better readability.

## [0.1.2] - 2026-07-12

### Added
- Manual body type cycling shortcut `Ctrl+B` (None, RawJson, RawText, FormData).
- Automatic body type transitions when cycling HTTP methods (defaulting to `RawJson` for `POST`/`PUT`/`PATCH` and `None` for others).
- Automatic default `Content-Type` header injection based on request body type.
- Zen Mode for Headers and Body editors (via `F2` key) to zoom/expand the text editor for focused editing.
- Automatic JSON formatting for request body in the Body Editor (via `F3` key).

### Fixed
- Fixed client request engine incorrectly defaulting `PUT`, `DELETE`, `PATCH`, `OPTIONS`, and `HEAD` methods to `GET`.
- Fixed potential socket/request hangs by automatically stripping manual/stale `Content-Length` headers from outgoing requests.

## [0.1.1] - 2026-07-11

### Added
- Persistent global cookie jar with management UI, automatic header injection, and response-based cookie extraction persistence.
- Local mock server for request inspection and debugging (`test_server.py`).
- Detailed documentation for the Cookie Jar and shortcut mappings in the project README.

## [0.1.0] - 2026-07-10

### Added
- Import cURL command via `Ctrl+O` popup.
- Folder creation logic and sibling insertion in the sidebar tree.
- Configured HTTP client to accept invalid SSL certificates.
- Configured automated GitHub Actions release workflow via `cargo-dist` with Homebrew tap publishing.
- Keyboard shortcut documentation to the project README.
