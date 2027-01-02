# reqtuitui

A beautiful and efficient Terminal UI (TUI) for making HTTP requests, built with Rust and Ratatui.

## Features

- **Interactive TUI:** Fast, keyboard-driven interface for crafting and sending HTTP requests.
- **cURL Support:** Import and parse cURL commands directly into the UI, and copy any request back out as a cURL command.
- **JSON Support:** Built-in JSON formatting and request bodies.
- **Themes:** Dark and light built in, your own as TOML files, and `NO_COLOR` respected. See [Themes](#themes).
- **Query parameters:** A Params pane shows the URL's query as `name=value` lines and keeps both in step as you edit either. See [Query parameters](#query-parameters).
- **Zen Mode:** Full-screen zoom for the Params, Headers and Body editors to focus on editing.
- **Your own editor:** `F6` opens the params, headers or body in `$VISUAL` or `$EDITOR`. See [Editing in your own editor](#editing-in-your-own-editor).
- **Requests as `.http` files:** Requests are plain-text `.http` files (the format JetBrains IDEs, VS Code REST Client and Neovim clients read) in an `http/` folder of the directory you start reqtuitui in, so you can commit, diff and review them. See [Requests on disk](#requests-on-disk).
- **Agents in the loop:** A coding agent can send requests through your open window with `reqtuitui remote`, or with `reqtuitui mcp`'s tools, while you watch. See [Letting an agent drive the open window](#letting-an-agent-drive-the-open-window).
- **What changed:** Compare a past response with the newest, JSON field by field. See [Comparing two responses](#comparing-two-responses).
- **Smoke load:** `reqtuitui load` sends one request at a fixed rate and fails CI when its latency or error rate passes a bound. See [Smoke load in CI](#smoke-load-in-ci).
- **Request directives:** `# @no-redirect`, `# @no-cookie-jar`, `# @timeout`, `# @connection-timeout` and `# @no-log` above a request change how it is sent. See [Request directives](#request-directives).
- **GraphQL:** A `GRAPHQL` request holds a query and its variables as written, and goes out as the JSON `POST` a GraphQL server reads. See [GraphQL requests](#graphql-requests).
- **WebSocket:** the app holds a `WEBSOCKET` request's socket open in the Response pane, where you type messages as you go; `send`, `run` and `mcp` hold its conversation, sending its messages and printing the server's. See [WebSocket requests](#websocket-requests).
- **Files and uploads:** Send a body from a file, or upload files as `multipart/form-data`. See [Bodies from files and uploads](#bodies-from-files-and-uploads).
- **Chained requests:** Capture values from one response for the next, check responses with tests that show pass or fail, keep scripts in their own files, and save responses with `>>`. See [Chaining requests](#chaining-requests).
- **Requests from other files:** `import ./login.http` and `run #login` reuse a request, such as a login, across files. See [Reusing requests from other files](#reusing-requests-from-other-files).
- **Persistent Global Cookie Jar:** A central, state-saved store for cookies that automatically injects them into outgoing requests and extracts new cookies from server responses.

## Installation

### Using Homebrew (macOS/Linux)

```bash
brew install planktonsoft/tap/reqtuitui
```

Release builds cover macOS on Apple silicon, Linux (x86_64 and ARM64) and Windows (x86_64). On an Intel Mac, install with Cargo.

### Using Cargo

If you have Rust installed, you can easily install `reqtuitui` using `cargo`:

```bash
cargo install reqtuitui
```

### From Source

```bash
git clone https://github.com/planktonsoft/reqtuitui.git
cd reqtuitui
cargo build --release
```
The binary will be located in `target/release/reqtuitui`.

## Usage

Simply run the command in your terminal:

```bash
reqtuitui
```

`reqtuitui --help` lists the commands that work without the app, such as `run` and `send`, and `reqtuitui <command> --help` says more about one. `reqtuitui --version` (or `-V`) prints the version you have installed.

### Keyboard Shortcuts

`reqtuitui` is heavily keyboard-driven. Here are the primary shortcuts to navigate and use the application efficiently.

**Help:** **`F1`** anywhere, or **`?`** in the sidebar and the response pane, lists the keys of the pane or popup you are in, from the same table that handles the keys, so the list is always what the keys do. `j`/`k` scroll it; `Esc`, `q`, `?` or `F1` close it.

**Quitting:** **`Ctrl + C`** quits from anywhere, as in most terminal programs, and `q` quits from the sidebar. Copying the response is **`c`** in the response pane and **`Ctrl + K`** from any pane.

**Your own keys:** any of these can be changed in `config.toml`; see [Key bindings](#key-bindings).

**Pasting:** Text you paste with your terminal's paste shortcut arrives whole, as one edit, in the field that takes typing (the editors in any Vim mode, the URL bar, and the popups' text fields). A multi-line cURL command can be pasted straight into the import popup (`Ctrl + O`). Pasted text never runs as shortcuts; where no field takes text, such as the sidebar, the status line says so. This needs a terminal that supports bracketed paste, as most current terminals and tmux do.

#### Global Shortcuts
- **`Ctrl + C`**: Quit
- **`F1`**: Show the keys of the pane or popup you are in
- **`Ctrl + Enter`** or **`F5`**: Send the selected request from any pane, with the URL, headers and body as the editors show them, saved or not. `Ctrl + Enter` works in terminals that support the kitty keyboard protocol (kitty, WezTerm, foot, Ghostty, recent Alacritty), which reqtuitui turns on there; other terminals report it as plain `Enter`, so use `F5`.
- **`Tab`**: Switch focus between panes (Sidebar -> URL Bar -> Params -> Headers -> Body -> Response)
- **`Ctrl + N`**: Create a new request
- **`Ctrl + F`**: Create a new folder
- **`Ctrl + S`**: Save the current request/collection (or save within the Cookie Jar popup)
- **`Ctrl + E`**: Open Environment variables popup
- **`Ctrl + G`**: Open the Global Cookie Jar popup editor
- **`Ctrl + O`**: Import cURL command
- **`Ctrl + Y`**: Cycle HTTP method (GET, POST, PUT, DELETE, PATCH, OPTIONS, HEAD, [GRAPHQL](#graphql-requests), [WEBSOCKET](#websocket-requests))
- **`Ctrl + B`**: Cycle request body type (None, RawJson, RawText, FormData)
- **`Ctrl + R`**: Rename selected folder or request
- **`F2`**: Toggle Zen Mode (zoom/unzoom) for the Params, Headers and Body editors
- **`F3`**: Format JSON request body (when Body editor is focused)
- **`F4`**: Toggle Vim mode for the Params, Headers and Body editors (starts in Normal mode; `Esc` returns to Normal). See [Vim mode](#vim-mode).
- **`F6`**: Edit the focused Params, Headers or Body editor in `$VISUAL` or `$EDITOR`
- **`F7`**: Save the response body to a file (see [Saving a response](#saving-a-response))
- **`F8`**: Show the globals scripts and handlers set, to delete one or all (see [Keeping globals](#keeping-globals))
- **`F9`**: Turn the mouse off, so your terminal selects text as usual, or back on (see [Mouse](#mouse))
- **`PageUp` / `PageDown`**: Scroll response view up/down (also `Ctrl+U`/`Ctrl+D` and `Shift+Up`/`Shift+Down`)
- **`Ctrl + K`**: Copy response body to clipboard
- **`Esc`**: Close popups or cancel actions

#### Sidebar (List) Controls
When the sidebar is focused:
- **`Up` / `k`**: Move selection up
- **`Down` / `j`**: Move selection down
- **`Enter`**: Toggle folder expansion or execute the selected request
- **`e`**: Edit the URL of the selected request
- **`/`**: Search the requests by method, name and URL. Each word you type keeps the requests that have its letters in order, ignoring case (`gusr` finds `GET /users`); the found requests show under their folders, opened, and the first is selected. **`Up`/`Down`** move, **`Enter`** goes to the selected request in the whole tree with its folders opened, and **`Esc`** brings back the tree and the row as they were.
- **`Delete` / `Backspace`**: Delete the selected item, after a prompt that names it (and, for a folder, how many items are inside): **`y`** or **`Enter`** deletes, **`n`** or **`Esc`** keeps it. A delete is saved at once.
- **`h`**: Show the selected request's history: its past responses, newest first. In the list, **`Up` / `k`** and **`Down` / `j`** move, **`Enter`** shows that response in the response pane, **`d`** compares it with the newest, and **`Esc`** closes it. See [Request history](#request-history) and [Comparing two responses](#comparing-two-responses).
- **`a`**: Set the auth of the selected request, or of every request in the selected folder: none, a Bearer token, Basic (user and password) or OAuth2. **`Up`/`Down`** move between the type and its fields, **`Left`/`Right`** change the type, **`Enter`** sets it, **`Esc`** cancels. See [Auth](#auth).
- **`y`**: Copy the selected request to the clipboard as a `curl` command, with its `{{variables}}` as written and no cookies from the jar, so it holds nothing secret to paste into a chat or a bug report. **`Y`** copies it with globals, request variables and the active environment filled in and the jar's cookies added, so it sends what the app would, secrets included. See [Copying a request as curl](#copying-a-request-as-curl).
- **`?`**: Show the sidebar's keys
- **`q`**: Quit application

#### Response Pane
When the response pane is focused (`Tab` to it):
- **`t`**: Switch a JSON response between raw text and a tree. The tree opens with the top two levels unfolded; deeper objects and arrays show as one line, e.g. `"items": [… 12 items]`.
- **`Up` / `k`** and **`Down` / `j`**: Move the tree's selection (in raw text, scroll by a line)
- **`Enter` / `Space`**: Fold or unfold the selected object or array (on a closing `}` or `]`, its container)
- **`/`**: Filter a JSON response with a [JSONPath](https://www.rfc-editor.org/rfc/rfc9535) query, typed on a line at the bottom of the pane. `Enter` applies it; the pane then shows every match, in order, as one JSON array (in the raw or the tree view), and the title shows the query and how many matches it found. The filter stays on for the next responses until you clear it: press `/` again, empty the line, and press `Enter` or `Esc`. `Esc` with text on the line closes it and keeps the filter as it was. Queries start with `$`, the whole response (`$.data[0].name`). A query that is not valid JSONPath leaves the line open and the status line says where it broke, or, for one without the `$` (`.data`, `data`), what to type instead. A response that is not JSON is shown unfiltered. `c` still copies the whole response.
  - Examples: `$.items[*].name`, `$..id`, `$.items[?@.price > 10]`
- **`c`**: Copy the response body to the clipboard (JSON pretty-printed)
- **`s`**: Save the response body to a file (see [Saving a response](#saving-a-response))
- **`i`**: Type a message to the request's open [WebSocket](#websocket-requests) on a line at the bottom of the pane; **`Enter`** sends it and keeps the line for the next, **`Esc`** closes the line
- **`x`**: Close the request's open WebSocket (code 1000), or stop reading its [stream](#streamed-responses)
- **`?`**: Show the response pane's keys
- **`Esc`**: Return to the sidebar

#### Environments Popup (`Ctrl + E`)
- **`Up` / `k`** and **`Down` / `j`**: Move selection ("No Environment" is the first row)
- **`Enter`**: Make the selected environment active
- **`n`**: Create a new environment
- **`v`**: Edit the selected environment's variables, one `KEY=VALUE` per line. Lines under the `# private` line are secrets; see [Environments on disk](#environments-on-disk).
- **`c`**: Turn TLS certificate checks off, or back on, for the selected environment (for dev servers with self-signed certificates). While the active environment has checks off, the status bar says so in red.
- **`Esc`**: Close the popup

### Requests on disk

reqtuitui reads every `.http` file in the `http/` folder of the directory it starts in (skipping hidden folders), and saves your edits back to them. The folder is created on the first save. Other `.http` files in your project stay out of the sidebar.

- A directory is a folder, and a `.http` file is a folder of the requests in it.
- Requests directly in a folder are kept in that folder's own file, `<folder>/<folder>.http`; at the top level, `http/requests.http`.
- Requests are separated by `###` lines, and the text after `###` is the request's name.
- Saving rewrites only the requests you changed. Comments, `@variables`, [`# @directives`](#request-directives) and `> {% %}` response handlers stay as they are.
- A request reqtuitui can't read (a `TRACE` request, say) is named in the status line and left in its file untouched. A `< {%` or `> {%` script that never closes is named by the line it opens on, so you can close it with `%}`; until then everything after it is script, and the request under it is never rewritten.

Workspaces saved by earlier versions in the local database are moved to `.http` files in `http/` on first start, when it has none yet.

### In-place variables

An `@name = value` line in a `.http` file sets `{{name}}` for every request in the file, as in JetBrains HTTP Client:

```http
@host = https://staging.example.com
@base = {{host}}/api/v2

### users
GET {{base}}/users

### orders
GET {{base}}/orders
```

- A line applies to the requests above it too. A line inside a request's body is body text.
- Set each name once. Of two lines for the same name, reqtuitui uses the later one everywhere in the file; JetBrains' `ijhttp` was seen filling such a name as empty, and leaving it unfilled.
- `{{name}}` is filled from, in order: the request variables a pre-request script sets, the file's in-place variables, the globals, then the environment.
- A value can use other names: `{{host}}` in `@base` is filled from the in-place variables before it or the globals, else from the environment.
- They apply in the app, `Y`, `run`, `send`, `mcp`, `load` and `export`. The app keeps the lines as written; change them in the file (`F6` opens your editor). `list` leaves a name an in-place variable sets out of `needs`, but lists what its value needs, such as `host` above.

### Filled values in a URL

A URL's query goes out encoded as JetBrains' `ijhttp` sends it, so a filled value can't break it apart. With `@q = a=b&c d`:

```http
GET https://example.com/search?q={{q}}&page=2
```

goes out as `https://example.com/search?q=a%3Db%26c+d&page=2`.

- The query is split into `name=value` pairs as written, on `&` and then at the first `=`. Each name and value is filled, any `%XX` in it is decoded, and it is form-encoded: letters, digits and `. - * _` stay, a space becomes `+`, and anything else becomes `%XX`.
- This holds for every value: the environment, in-place variables, globals, request variables, dynamic variables and tokens. It holds for a query written by hand too: `a+b` goes out as `a%2Bb`, `x%20y` as `x+y`, and a `#` in the query as `%23`.
- A query that is one variable and nothing else (`?{{query}}`) is filled first, then split into pairs, so `query` can hold several (`page=2&sort=name`).
- The path goes out as filled, not encoded.
- An empty pair (`&&`) is left out, and `name=` goes out as `name`, as `ijhttp` sends it. A `%` without two hex digits after it goes out as `%25`; `ijhttp` refuses such a request.
- The app, `run`, `send`, `mcp`, `load`, `Y` and `export oha` send the same URL. `y` copies the URL as written.

### Environments on disk

Environments are kept in the two files JetBrains HTTP Client reads, in `http/`:

- `http-client.env.json` holds what your team shares, such as hosts. Commit it.
- `http-client.private.env.json` holds secrets, such as tokens. Don't commit it. reqtuitui adds it to `http/.gitignore` when it first writes it, and makes it readable by you only.

Both map an environment's name to its variables. A variable in both files takes the private value, so the shared file can list a secret with an empty value to tell teammates what to fill in:

```json
{ "dev": { "host": "http://localhost:8080", "token": "" } }
```

```json
{ "dev": { "token": "your-token" } }
```

An array or an object is a variable too (`{{$.users..name}}`, `{{boss.name}}`; see [Sending a request for each value of a list](#sending-a-request-for-each-value-of-a-list)); edit it in the file, as the app's environment list shows only plain values.

Saving changes only the values you edited; keys reqtuitui doesn't use, such as `$shared`, stay. Turning certificate checks off (`c`) writes JetBrains' `"SSLConfiguration": { "verifyHostCertificate": false }`.

#### Client certificates

A server that asks for a client certificate (mutual TLS) gets the one the environment names, as JetBrains writes it:

```json
{ "staging": { "SSLConfiguration": { "clientCertificate": "certs/me.crt", "clientCertificateKey": "certs/me.key" } } }
```

- Both are PEM files. Leave `clientCertificateKey` out when the key is in the certificate's own file. A PKCS#12 bundle (`.p12`, `.pfx`) can be named as `clientCertificate` with no key: it holds both. An X.509 version 1 certificate (what `openssl x509 -req` makes without `-extfile`) isn't read: sign it with v3 extensions such as `extendedKeyUsage=clientAuth`.
- A key with a passphrase (see [Keys with a passphrase](#keys-with-a-passphrase)) is an encrypted PEM key (`BEGIN ENCRYPTED PRIVATE KEY`, what `openssl pkcs8 -topk8` writes) or a PKCS#12 bundle. A key in the old OpenSSL format (`Proc-Type: 4,ENCRYPTED`) isn't read: convert it with `openssl pkcs8 -topk8 -in old.key -out new.key`.
- A relative path is taken from the folder of the env file that names it; each setting may be in either file, the private one winning. Keep the paths in the private file when they differ per person.
- The files are read at each send, so a renewed certificate is picked up without a restart. A file that is missing or isn't a PEM certificate or key stops that request, naming the file and what is wrong with it.
- The app, `run`, `send`, `mcp` and `load` present it. While the active environment has one, the status bar names it (`🪪 client certificate me.crt`) and the environment list marks it. Saving the environment from the app keeps both settings.

##### Keys with a passphrase

JetBrains HTTP Client marks such a key with `"hasCertificatePassphrase": true` and keeps the passphrase in its own password store. reqtuitui finds it here, first one first:

1. the environment variable `REQTUITUI_CERT_PASSPHRASE_<ENV>`, where `<ENV>` is the environment's name in capitals with each character other than a letter or digit as `_` (`dev-eu` reads `REQTUITUI_CERT_PASSPHRASE_DEV_EU`);
2. `"clientCertificatePassphrase"` in the environment's `SSLConfiguration` in the private file, `http-client.private.env.json` (never the shared one, which is committed):

```json
{ "staging": { "SSLConfiguration": { "clientCertificatePassphrase": "s3cret" } } }
```

- In the app, when neither has it (or it's wrong), the first send in that environment opens a popup naming the environment and the key's file, the passphrase typed shown as dots. **`Enter`** sends with it; a wrong one opens the popup again, saying so. **`Esc`** doesn't send. The app keeps the passphrase in memory until it closes.
- `run`, `send`, `mcp` and `load` never ask: a missing or wrong passphrase stops the request, naming the environment, the key file and both places above.
- The passphrase is never saved, logged, kept in history or put in a curl copy or `export oha`. A `y` or `Y` copy of a request whose environment presents a PKCS#12 bundle adds `--cert-type P12`, and curl asks for the passphrase. oha reads only PEM files.

Environments saved by earlier versions in the local database are moved to these files on first start. Every value goes to the private file, as reqtuitui can't tell which ones are secrets; move the others above the `# private` line to share them.

### Auth

Auth is an `Authorization` header written the way JetBrains HTTP Client writes it, so the same files work in IntelliJ and `reqtuitui run`. (`ijhttp` sends Bearer and Basic too, but it has no OAuth2: it sends `{{$auth.token(...)}}` as written.) Press **`a`** in the sidebar to set it without writing the header by hand:

- **Bearer:** `Authorization: Bearer {{token}}`.
- **Basic:** `Authorization: Basic {{user}} {{password}}`. reqtuitui sends it base64-encoded, as JetBrains does; `Basic user:password` (REST Client's form) works too, and an already-encoded value is sent as it is.
- **OAuth2:** `Authorization: Bearer {{$auth.token("my-api")}}`, with the config `my-api` in the environment (below).
- **On a folder:** the header is written into every request in the folder, nested ones included, and saved at once. A request you create in the folder later gets it too, while all the folder's requests share one. On a request, the line goes into the headers editor, and **`Ctrl + S`** saves it.

Keep tokens and passwords in `http-client.private.env.json` and use them as `{{variables}}`, so they stay out of git.

An OAuth2 config lives under `Security.Auth` in an environment, as JetBrains reads it. Keep the client secret in the private file, as a variable the config uses (below), or in a `Security.Auth` entry with the same id there, whose keys override the shared file's:

```json
{ "dev": { "Security": { "Auth": { "my-api": {
  "Type": "OAuth2",
  "Grant Type": "Client Credentials",
  "Token URL": "https://idp.example.com/oauth/token",
  "Client ID": "my-app",
  "Client Secret": "{{client_secret}}",
  "Scope": "read write"
} } } } }
```

```json
{ "dev": { "client_secret": "the-secret" } }
```

That is the client-credentials grant, which identifies an app. To sign in as a user, set `"Grant Type": "Password"` with a `Username` and `Password`; the `Client Secret` is then optional, for a client that has none:

```json
{ "dev": { "Security": { "Auth": { "my-login": {
  "Type": "OAuth2",
  "Grant Type": "Password",
  "Token URL": "https://idp.example.com/oauth/token",
  "Client ID": "my-app",
  "Username": "ada",
  "Password": "{{ada_password}}"
} } } } }
```

The first request that uses `{{$auth.token("my-api")}}` fetches a token from the token URL; later ones reuse it until 30 seconds before it expires (`expires_in`), then get a new one: with the refresh token, if the server gave one, else (or if the server refuses it) as the first was fetched. Tokens, refresh tokens included, are kept in memory only and never written to disk, so the app fetches a fresh one after a restart, and `reqtuitui run` fetches once per run. The client id and secret are sent as a Basic header; `"Client Credentials": "in body"` sends them in the form instead, and a client without a secret sends its id there. A request whose config is missing, incomplete or refused by the server fails with the reason.

#### Signing in at a browser

Two grants have you sign in on the server's own page. The first request that needs the token opens a popup with the page's address and waits; it goes out once you have signed in. **`Enter`** opens the page in your browser, **`Ctrl+K`** copies its address and **`Esc`** cancels, so the request isn't sent.

**`"Grant Type": "Authorization Code"`** sends your browser to the config's `Redirect URL` afterwards:

```json
{ "dev": { "Security": { "Auth": { "my-login": {
  "Type": "OAuth2",
  "Grant Type": "Authorization Code",
  "Auth URL": "https://idp.example.com/oauth/authorize",
  "Token URL": "https://idp.example.com/oauth/token",
  "Redirect URL": "http://localhost:12345/callback",
  "Client ID": "my-app",
  "PKCE": true
} } } } }
```

- When the `Redirect URL` is a plain `http` address of this machine (`localhost`, `127.0.0.1` or `[::1]`), reqtuitui listens there while the popup is open and signs you in as soon as your browser arrives.
- For any other address, or when your browser runs on another machine (over SSH), copy the address the browser ends on, paste it into the popup and press **`Enter`**. The page itself may show an error; only its address matters. JetBrains HTTP Client catches that address in a browser of its own, so its configs often name one that doesn't exist.
- Only an address from this sign-in is taken; for any other the popup says what is wrong and keeps waiting.
- `"PKCE": true` proves with a new SHA-256 key each time that the code is used by who asked for it. An object sets it up instead: `"Code Challenge Method"` (`"SHA-256"` or `"Plain"`) and `"Code Verifier"`.

**`"Grant Type": "Device Authorization"`** shows a code to type on the server's page, on this or any other device. It takes a `Device Auth URL` and a `Token URL`; the popup closes once you have entered the code.

`Client Secret` is optional for both. The token is reused and refreshed as any other, for as long as the app runs. `run`, `send`, `mcp`, `load` and `export oha` never ask: a request that needs such a sign-in fails there, saying so. What an agent sends through an open window doesn't ask either, but uses the token you signed in for.

JetBrains' Implicit grant isn't supported, and `Use ID Token`, `Acquire Automatically`, `Custom Request Parameters` and `Custom Request Headers` have no effect.

### Query parameters

The Params pane, beside Headers, shows the URL's query string as one `name=value` line per parameter, in order, with repeated names kept; a line without `=` is a parameter with no value (`?flag`). The URL is the one place the query is stored, and the pane follows it:

- Typing or pasting in the URL bar rewrites the pane's lines.
- Typing or pasting in the pane rewrites the URL's query, keeping the address and any `#fragment`. Empty lines are left out.

Lines are decoded so they read plainly and percent-encoded as they go into the URL: `q=hello world` becomes `q=hello%20world`, and `&`, `=`, `+`, `#` and `%` inside a name or value are encoded too. A `+` in the URL reads as a space, as servers read form-encoded queries. `{{variables}}` are left as they are, in names and values, so they still fill in when the request is sent. A URL typed by hand keeps its own encoding until you edit its params.

### Editing in your own editor

Press **`F6`** in the Params, Headers or Body editor to edit its text in your own editor: `$VISUAL` if it is set, else `$EDITOR` (for example `export EDITOR=vim`, or `EDITOR="code --wait"` for an editor that would otherwise return at once). The words of the variable are split at spaces; quotes are not read.

- The text goes into a temporary file whose extension fits it, so your editor highlights it: `.json` for a `RawJson` body, `.txt` for params, headers and other bodies. The file is removed afterwards.
- reqtuitui gives the editor the terminal as a shell would (normal screen, normal keys), and redraws itself in full when the editor exits.
- When the editor exits successfully, what you saved replaces the editor's text; press `Ctrl+S` to save the request.
- If neither variable is set, the editor can't be started, or it exits with an error, the status line says so and the text is kept as it was.

### Vim mode

**`F4`** turns Vim keys on or off in the Params, Headers and Body editors. The focused editor shows the mode at its bottom right (`NORMAL`, `INSERT`, `VISUAL`, `VISUAL LINE`, or the search being typed). `Esc` goes back to Normal mode, and from Normal mode leaves the editor.

| Keys | What they do |
|---|---|
| `h` `j` `k` `l` `w` `b` `e` `0` `$` | Move. |
| `gg`, `G` | First line, last line; `5G` or `5gg` goes to line 5. |
| `i` `I` `a` `A` `o` `O` | Insert at the cursor, line start, after the cursor, line end, on a new line below or above. |
| `d`, `c`, `y` + a motion | Delete, change or yank to where the motion goes: `dw`, `ce`, `y$`, `dG`. `j`, `k`, `gg` and `G` take whole lines. `cw` changes to the end of the word, as in Vim. |
| `dd`, `cc`, `yy` | Delete, change or yank the line. |
| `x` | Delete the character under the cursor. |
| `p`, `P` | Paste after or before the cursor; lines go below or above the cursor's line. |
| `v`, `V` | Select characters or whole lines; move to extend the selection, then `d`, `x`, `c` or `y`. `v` and `V` switch between the two; the same key again or `Esc` stops. |
| `/` text `Enter`, `n`, `N` | Search for the text, then the next or the one before. |
| `u`, `Ctrl + R` | Undo, redo. |

- **Counts:** a number before a motion, operator, `x` or `p` repeats it: `3j`, `2dd`, `d3w`, `2d3w` (six words), `4x`, `3p`. Counts stop at 9999.
- **Register:** deleting, changing and yanking fill one register, which `p` and `P` paste. The same text is also copied to the system clipboard, so you can paste it elsewhere. `p` pastes the register, not the clipboard: to bring in text from another app, use your terminal's paste. Where there is no system clipboard, as over SSH without a display, the status line says so once and `p` still works.
- **Search:** the text is matched as written, within a line; `.`, `?` and `{{variables}}` need no escaping. Case is ignored unless the text has a capital letter. The search wraps around the end of the text. An empty search (`/` then `Enter`) repeats the last one.
- **Per editor:** the mode belongs to the editor you use it in. Moving to another editor, or pressing `F4`, starts again in Normal mode with nothing selected; the register is kept.

### Saving a response

Press **`s`** in the response pane, or **`F7`** from any pane, to save the response body to a file. A popup offers a name from the URL and the `Content-Type`, such as `posts-1.json` for `GET /posts/1` answered with JSON, in the folder you started reqtuitui in; edit the path (a leading `~/` is your home folder) and press **`Enter`**, or **`Esc`** to cancel.

- The file holds the body exactly as the server sent it, byte for byte, for images, archives and other binary bodies as well as text. JSON is not pretty-printed (copy with `c` for that).
- A file already at the path is not touched until you answer **`y`** (or `Enter`) to replace it; **`n`** or **`Esc`** goes back to the path.
- If the write fails, the status line shows the path and the reason, and the popup stays open to change the path.
- A response reopened from the history has only its text, so a binary body from the history saves as that text.

### Headers

Write one `Name: value` per line in the headers editor. Blank lines and lines starting with `#` are skipped; any other line needs a name and a `:`, or the request is not sent or saved and the status line names the line. The same goes for `KEY=value` lines in the variables editor.

A header given twice, in the editor, a `.http` file or an imported command, is sent once with both values: joined by `, `, or by `; ` for `Cookie`, which HTTP treats as the same request.

Header names are sent in lower case and in no fixed order. This is a limit of the HTTP library (hyper), shared with other tools built on it (xh #484); HTTP itself ignores case and order, but a server that depends on them will not work with reqtuitui.

### Request directives

`# @` lines above a request line change how that request is sent, as in JetBrains HTTP Client:

```http
### upload
# @no-redirect
# @no-cookie-jar
# @timeout 2 m
# @connection-timeout 500 ms
# @no-log
POST {{host}}/upload
```

| Directive | Effect |
|---|---|
| `@no-redirect` | Redirects are not followed: the `3xx` response is the answer. |
| `@no-cookie-jar` | Cookies the response sets are not kept in the [jar](#cookie-jar-management). The jar's cookies still go out with it, as in JetBrains HTTP Client. |
| `@timeout N` | Give up waiting for the response after `N`. |
| `@connection-timeout N` | Give up connecting after `N` (30 seconds without it). |
| `@no-log` | The app keeps it out of the [request history](#request-history). |

- A timeout is in seconds unless it ends in `ms`, `s` or `m`: `600`, `600 ms`, `30s`, `2 m`. Without `@timeout`, a slow response is waited for.
- They apply in the app, `run`, `send`, `mcp` and each send of a `load`. The curl copies drop `-L` for `@no-redirect` and add `--max-time` and `--connect-timeout`; `export oha` writes `-r 0` and `-t`, and leaves `@connection-timeout` out, as oha has no connect timeout.
- A `# @` line reqtuitui doesn't act on, such as `# @no-auto-encoding` or `# @timeout soon`, doesn't stop the request. `run`, `send` and `list` print `note directive not used: # @...` under it (`directive_notes` in their `--json`), and the app shows it with the response and in the status line. `# @name` names the request.

### GraphQL requests

A `GRAPHQL` request's body is the query, then, after a blank line, its variables as a JSON object, as in JetBrains HTTP Client:

```http
### user
GRAPHQL {{host}}/graphql
Authorization: Bearer {{token}}

query ($name: String!) {
  user(name: $name) { id name }
}

{"name": "{{user}}"}
```

- It goes out as a `POST` with `Content-Type: application/json` and the body `{"query": "...", "variables": {...}}`; without a variables block there is no `variables` key. `{{variables}}` are filled in first, so a value with a quote in it stays inside its JSON string.
- The variables are the JSON object that ends the body after a blank line, from the first block that starts as one does: `{` then `"` or `}`. A query never does (`{ users { id } }` starts with a field name), so a shorthand query on its own stays the query. A block that starts as an object and isn't one stops the request: `GraphQL variables are not a JSON object: ...`.
- `{{variables}}`, dynamic variables, pre-request scripts, response handlers and `# @` directives work as for any request, in the app, `run`, `send`, `mcp` and `load`. In the app, `Ctrl + Y` reaches `GRAPHQL` after `HEAD`; the body editor holds the query and the variables as the file does.
- A GraphQL server answers `200` with an `errors` array when it can't answer all of a query. `run` and `send` print `note GraphQL errors: <first message>` under the request, and `send --json` lists the messages as `graphql_errors`; the request still passes. Fail it with a handler test, such as `client.test("no errors", () => client.assert(!response.body.errors))`.
- The curl copies (`y`, `Y`) and `export oha` write the same JSON `POST`. `y` keeps `{{variables}}` inside the JSON strings, so a variables block with a bare `{{n}}` (`{"n": {{n}}}`) can only be copied with `Y`, once it is filled in.

### WebSocket requests

A `WEBSOCKET` request's body is the messages to send, as in JetBrains HTTP Client. A `===` line starts a message; `=== wait-for-server` waits for a message from the server before the next one goes:

```http
### chat
WEBSOCKET ws://{{host}}/chat

===
{"hello": "server"}
=== wait-for-server
{"bye": true}

> {%
    response.body.onEachMessage((message, unsubscribe) => {
        client.test("a reply", () => client.assert(JSON.parse(message).ok));
        unsubscribe();
    });
%}
```

- `send`, `run` and `mcp` connect (`ws://` or `wss://`) and send the messages with `{{variables}}` filled in; `send` and `mcp` print the conversation in order, `> ` before each message sent, `< ` before each one received, and `run` reports its tests as for any request. `send --json` gives it as `messages`, `[{"direction": "sent"|"received", "text": ...}]`; the status is the handshake's `101` and the headers its answer's.
- After the last message, reqtuitui keeps reading until the server says nothing for a second, or closes. `# @timeout N` bounds the whole conversation, 30 seconds without it: a server still silent when a message is awaited fails the request, as does one that closes then.
- The handshake carries the request's headers but not the jar's cookies, as JetBrains HTTP Client leaves them off; `wss://` checks the certificate as an HTTPS request does, `verifyHostCertificate` and the [client certificate](#client-certificates) included. A failed connection or handshake fails the request with the cause.
- A response handler runs once the socket has closed. `response.body.onEachMessage((message, unsubscribe, output) => ...)` is called with each message the server sent, as text, until it calls `unsubscribe()`; `response.body.onTerminate(() => ...)` is called after them, once the handler has finished, wherever it was registered. `output(...)` can't send any more and fails the handler.
- In the app, `F5` opens the socket and the Response pane shows the conversation as it happens, each line with the time since the socket opened (`+0.412s > hello`). The written messages go out as on the command line, then the socket stays open until you or the server close it: `@timeout` bounds only connecting and each `=== wait-for-server`. In the Response pane, `i` opens a line to type a message on, `Enter` sends it, `Esc` closes the line, and `x` closes the socket. The pane's title says whether it is open and how many messages it holds, and the status bar counts the open sockets.
- Each request holds one socket: sending it again closes the open one and opens a fresh one. HTTP requests, and other WebSocket requests, keep working meanwhile, and selecting a request shows its own conversation.
- Once closed, by you or by the server (with its code and reason), the conversation becomes the request's response, as on the command line: status `101`, the handshake's headers, and the timed transcript ending with how it closed as the body. Its handlers run and their tests show, and it goes to the history, the copy and save keys like any response. A socket that fails to open, or breaks, leaves the conversation in the pane and says why on the status line.
- `Ctrl + Y` reaches `WEBSOCKET` after `GRAPHQL`. The curl copies, `export oha` and `load` refuse one, as it is a conversation, not one HTTP request.

### Streamed responses

A response sent as `text/event-stream` (Server-Sent Events), `application/x-ndjson` or `application/stream+json` is a stream: the server sends it a line at a time, for as long as it likes. A response handler reads it line by line, as in JetBrains HTTP Client:

```http
### events
GET {{host}}/events

> {%
    response.body.onEachLine((line, unsubscribe) => {
        client.test("an event", () => client.assert(line !== "data: error"));
        if (line === "data: done") unsubscribe();
    });
%}
```

- `onEachLine((line, unsubscribe) => ...)` is called with each line in order, once the handler's script has run, until it calls `unsubscribe()`. A line of an event stream is its text as sent (`data: {"n": 1}`, `: a comment`, the blank line between events); a line of a JSON stream is parsed, or its text when it isn't JSON. `application/jsonl`, `text/plain` and JSON sent in pieces are read whole, as any other body.
- Reading ends when the server ends the stream, when every handler that called `onEachLine` has unsubscribed, or at the request's `# @timeout`. `run`, `send` and `mcp` stop at 30 seconds without one, and the app when you stop it; a stream that reaches its limit is still a response, with what came before. They note how it ended (`note stream: 6 lines, ended by its handler`), and `send --json` gives the lines with their times as `stream`.
- In the app, the Response pane shows a stream's lines as they come, each with the time since the request went out (`+0.412s data: {"n": 1}`), and the pane's title counts them. It reads until the server ends the stream, the handlers are done with it, or `@timeout`; without one it reads until you press `x` in the Response pane. Once it has ended it is the request's response, its handlers run over every line, and it goes to the history as any response.
- The response's body is every line received, so the response viewer, copying and `>>` saving get the whole stream.
- Where reqtuitui differs from JetBrains HTTP Client: ijhttp waits for a handler to unsubscribe even after the server has ended the stream, and doesn't count the tests run inside `onEachLine`; reqtuitui stops at the end of the stream or the limit, and counts those tests as any other.

### When a request fails

The status line names the step that failed, the method and the URL as sent, and every cause. For the common failures it also says, first, what is likely wrong:

| Failure | Status line says |
|---|---|
| Host name not found | the host name could not be found (DNS) |
| Nothing at the host and port | nothing is listening at that host and port |
| Untrusted or self-signed certificate | the server's TLS certificate is not trusted; turn checks off for its environment (`c`) |
| No connection within 30 seconds (or the request's [`@connection-timeout`](#request-directives)) | no connection within 30 s |
| No whole answer within the request's [`@timeout`](#request-directives) | no complete answer within the request's @timeout |
| Redirect loop | the server redirected too many times |
| `Host` header on an HTTPS request answered over HTTP/2 | remove the `Host` header: the host comes from the URL (xh #493) |

### Request history

Every response a request gets is kept, so you can look back at it after a restart: select the request and press **`h`**.

- History is kept per request, by the request's name and the folders above it (which name its `.http` file). Renaming a request, or moving it to another folder, starts a fresh history.
- The last 50 responses per request are kept. A body over 1 MiB is cut, and the list marks it.
- History lives outside your project, so it is never committed: in `reqtuitui/history/` under your data directory (`~/.local/share` on Linux, `~/Library/Application Support` on macOS, `%APPDATA%` on Windows), one folder per project directory, readable by you only. A `project` file in each names the directory it belongs to.

### Comparing two responses

To see what a deploy or a code change did to an answer, open the request's history (**`h`**), move to an earlier response and press **`d`**. It is compared with the newest one; on the newest itself, `d` compares it with the one before.

```text
3 changes, 1 field hidden · 'me' from 2027-01-02 09:12:40Z to 2027-01-02 11:03:05Z
status
  - 200
  + 500
$.items[0]
  + {"id":9,"name":"new"}
header etag
  - "a1"
  + "b2"
```

- It compares the request sent (method and URL), the status, the body and the headers, and lists only what changed: `-` is what was there, `+` what is there now.
- Two JSON bodies are compared by field, so the order of keys and the layout don't count. Each change shows its JSONPath, which the response pane's `/` filter reads too. Any other body is compared by line.
- The items of a list are lined up by the ones that stayed equal, so one new item at the top shows as one added item.
- **`x`** hides the selected field from this request's comparisons until you quit, in every item of its list (`$.items[*].updated_at`). Use it for times and IDs that are new in every response: a hidden field doesn't count when items are lined up either. If every item of a list has a new time, no two items are equal and they are compared by position, so hide the time first. The title says how many are hidden, and **`X`** shows them all again. A line of a text body can't be hidden.
- **`Up` / `k`**, **`Down` / `j`**, **`PageUp`** and **`PageDown`** move, and **`Esc`** goes back to the history.
- A long value is cut to the width of the popup, starting just before the difference. To read all of it, go back and open the response with **`Enter`**.
- The history keeps the first 1 MiB of a body, so nothing after that is compared; the title says so.

### Copying a request as curl

Select a request in the sidebar and press **`y`** to copy it as a `curl` command, ready to paste into a terminal, a chat or a bug report:

```sh
curl \
  -X PUT \
  '{{base}}/users/7' \
  -L \
  -H 'Authorization: Bearer {{token}}' \
  -H 'Content-Type: application/json' \
  --data-raw '{"name": "Ada"}'
```

- **`y`** keeps `{{variables}}` as written and adds no cookies from the jar, so nothing secret is copied. **`Y`** fills in globals, request variables and the active environment, and adds the jar's cookies for the URL (a `Cookie` header on the request wins a clash), so the command sends what the app would. The status line warns that it may hold secrets.
- The command copies what is in the editors, saved or not. Headers come sorted by name, one per name, as the app holds them. The `Content-Type` the body type implies is added when the request sets none.
- `-L` follows redirects, as the app does; `-k` is added when the active environment turns certificate checks off, and `--cert` and `--key`, with absolute paths, when it has a [client certificate](#client-certificates) (with `--cert-type P12` for a PKCS#12 bundle; never its passphrase).
- Every word is quoted for a POSIX shell (bash, zsh), and the app's own curl import (`Ctrl + O`) reads the command back as the same request. It skips `--cert` and `--key`, as the client certificate belongs to the environment.

### Chaining requests

A request can use values from earlier responses, and check its own response, in two ways that JetBrains HTTP Client and VS Code REST Client also read.

**Request variables** (REST Client) read the latest response of another request, by its name (the text after `###`):

```http
### login
POST {{host}}/login

### me
GET {{host}}/me
Authorization: Bearer {{login.response.body.$.token}}
X-Trace: {{login.response.headers.X-Trace-Id}}
```

The name is looked for in the request's own file, then in the files it [imports](#reusing-requests-from-other-files).

`response.body.*` is the whole body, `response.body.$...` the first JSONPath match in a JSON body, and `response.headers.Name` a header, in any case. A value that can't be filled in (no such request, no response yet, no match) stops the send and the status line says which one and why.

**Response handlers** (JetBrains) run JavaScript after a request's response arrives:

```http
### login
POST {{host}}/login

> {%
  client.global.set("token", response.body.token);
  client.test("logged in", () => {
    client.assert(response.status === 200, "status was " + response.status);
    client.assert(response.headers.valueOf("Content-Type").includes("json"), "not JSON");
  });
%}
```

- `client.global.set(name, value)` keeps a value (in the app, [after a restart too](#keeping-globals)), and `{{name}}` then fills it into any request, ahead of the environment's variable of that name, but behind an [in-place variable](#in-place-variables). An array or an object [keeps its structure](#sending-a-request-for-each-value-of-a-list); any other value is kept as text. A value you change after `get` is kept only once you `set` it again. Also `get`, `isEmpty`, `clear`, `clearAll`.
- `client.test(name, fn)` passes unless `fn` throws; `client.assert(condition, message)` throws `message`. Each test shows ✅ or ❌ in the response pane, under the time line, and the status line sums them up.
- `client.log(...)` lines show in the response pane too.
- `response.status`, `response.body` (parsed when the response is JSON, else text), `response.headers.valueOf(name)` / `valuesOf(name)`, and `response.contentType.mimeType` / `charset`.
- The response shows before its handlers run. A handler that throws, or has a syntax error, is reported in the status line and stops the handlers after it; what it did before the error is kept. Loops stop after a million turns, and handlers that still haven't finished after 10 seconds are reported and their results not used, so a handler never hangs a request.

**Pre-request scripts** (JetBrains) run JavaScript above the request line, just before the request goes out, to compute or sign what it sends:

```http
### orders
< {%
  const ts = Date.now().toString();
  request.variables.set("ts", ts);
  request.variables.set("sig", crypto.hmac.sha256()
    .withTextSecret(request.environment.get("secret"))
    .updateWithText(request.method + request.url.tryGetSubstituted() + ts)
    .digest().toHex());
%}
GET {{host}}/orders
X-Timestamp: {{ts}}
X-Signature: {{sig}}
```

- `request.variables.set(name, value)` fills `{{name}}` in this request only, ahead of an in-place variable, a global or the environment's variable of that name. An array or an object keeps its structure, as above. Also `get`.
- `request.environment.get(name)` reads the active environment; `client.global`, `client.assert` and `client.log` work as in handlers (`client.test` is for handlers only).
- The request reads as written and as filled in so far: `request.method`, `request.url.getRaw()` / `tryGetSubstituted()`, `request.headers.all()` / `findByName(name)` (each with `name`, `getRawValue()`, `tryGetSubstitutedValue()`), and `request.body.getRaw()` / `tryGetSubstituted()` (`null` without a body). "Filled in so far" means globals, request variables and the environment, but not the script's own variables or dynamic variables.
- `crypto.md5()`, `sha1()`, `sha256()`, `sha384()`, `sha512()`, and the same under `crypto.hmac` with `.withTextSecret(s)`, `.withHexSecret(s)` or `.withBase64Secret(s)`; add data with `updateWithText`, `updateWithHex` or `updateWithBase64`, then `digest().toHex()` or `.toBase64()` (`.toBase64(true)` for URL-safe).
- They run on every send: from the app, `Y` (the filled curl copy), `run`, `send`, `mcp`, `export`, and each send of a `load`. Their `client.log` lines show with the response, ahead of the handlers' lines.
- A script that throws, has a syntax error or runs past the limits stops its request: it is not sent (or copied), the status line or the run says why, and what the script set is dropped.

**Script files and saved responses** (JetBrains): a script can live in a file of its own, and a response can be saved to a file:

```http
### orders
< ./scripts/sign.js
POST {{host}}/orders

> ./scripts/check.js
>> ./out/order-{{id}}.json
```

- `< ./sign.js` above the request line runs that file as a pre-request script, and `> ./check.js` after the request runs it as a response handler, exactly as if its text stood in `{% %}`. They run in the order written, mixed with inline scripts. Each file is read on every send, so an edited file runs as it now is. A file that can't be read stops its request, as a script that throws does; for a handler, it is a handler error.
- `>> ./out/order.json` saves the response's body, as received, to that file. A file already there is kept, and the body goes to a new file beside it with a number added (`order-1.json`, `order-2.json`, ...); `>>! ./out/order.json` replaces it. Missing folders are made. Only the first `>>` line counts. Globals, request variables, the environment and dynamic variables (`{{$timestamp}}`) fill `{{variables}}` in the path; one that can't be filled stops the request before it is sent.
- Responses are saved from the app (the response pane and the status line say where), `run` and `send` (a `note response saved to` line, and `saved_to` in `--json`), and `mcp`. `load` doesn't save, and `export` and the curl copies leave `>>` out. A response that can't be saved fails its request in `run` and `send`, and the app says why in the same places; the response still shows.
- Relative paths start from the folder of the request's `.http` file, as for [body files](#bodies-from-files-and-uploads).

#### Keeping globals

The app keeps the globals scripts and handlers set, one set per project, as JetBrains HTTP Client does: a token a login request saved is still there after reqtuitui restarts in the same folder, and isn't there in another. They are saved in the project's `.reqtuitui_db` beside the cookie jar after each change, so a crash loses none.

- **`F8`** lists them as `name = value`, values in full. **`Up`** / **`Down`** (or **`k`** / **`j`**) move, **`d`** deletes the selected one, **`D`** deletes them all, and **`Esc`** closes; the status line says what was deleted.
- Globals that can't be read at startup don't stop the app: it starts with none and the status line says why. A save that fails says so there too.
- `run`, `send` and `mcp` never read or write them: each run starts with no globals, as `ijhttp` does, so a CI run doesn't depend on what the app left.

### Reusing requests from other files

A file can send the requests of other `.http` files, as in JetBrains HTTP Client. With a `login` request in `http/auth.http`:

```http
import ./auth.http

### sign in
run #login (@user=ada, @role=admin)

### smoke
run ./smoke.http

### me
GET {{host}}/me
Authorization: Bearer {{login.response.body.$.token}}
```

- `import ./auth.http` lets the file name that file's requests. It goes at the top of the file; the path is taken from the file's own folder. Imports of the imported file don't carry over.
- `run #login` sends the request of that name: its `# @name`, or its `###` title when it has none. The imported files are searched in order and the first with that name wins; the file's own requests are not searched.
- `run ./smoke.http` sends every request of that file, in order, its own `run` lines included. It needs no `import`.
- `(@user=ada, @role=admin)` passes variables for that `run` only. They win over the `@name = value` lines of the file run, which win over those of the running file. A value may use the running file's in-place variables, the globals and the environment. (`ijhttp` was seen sending a `{{name}}` in a passed value as written.)
- A `{{login.response...}}` value looks in the request's own file first, then in the files it imports. `send` sends the imported request first, as it does one in the same file.
- A `run` block is one entry in the sidebar. `F5` sends its requests one after the other, the Response pane shows the last answer, and the status line says how many passed (`✅ 'smoke': 3 of 3 passed`). A WebSocket or a stream among them holds up the next until it closes. The app finds only files inside `http/`.
- `run`, `send` and `mcp` print each request it sends as `sign in > login`.
- A name or file that can't be found fails that line, saying where it looked; the other requests are still sent, and `run` exits 1.
- A block may hold several `run` lines, and all of them are sent. JetBrains' `ijhttp` sends only the first and drops the rest without a word, so give each its own `###` block in files meant for both. Anything else in the block (a request, a script, a handler), which `ijhttp` ignores too, is an error here.
- The curl copies, `export` and `load` refuse a `run` block: name the request itself.

### Sending a request for each value of a list

A variable can hold a list, and a request that uses one goes out once per value, as in JetBrains HTTP Client:

```http
### create user
< {%
  request.variables.set("users", [
    {"name": "ada", "role": "admin"},
    {"name": "bob", "role": "viewer"}
  ]);
%}
POST https://{{host}}/users
Content-Type: application/json

{"name": "{{$.users..name}}", "role": "{{$.users..role}}"}

> {%
  client.test("created " + request.templateValue(1), () => client.assert(response.status === 201));
%}
```

- A list comes from `request.variables.set`, `client.global.set` (also in a handler, so one request can find the ids the next one uses), or an array in the [environment files](#environments-on-disk). Arrays and objects keep their structure; any other value is kept as text.
- `{{ids}}` is the next value of a list. `{{users[0].name}}` and `{{boss.name}}` read one value, the same in every send. `{{$.users..name}}` is a JSONPath over all the variables: one that can match more than once (`..`, `*`, a slice or a filter) is a list, even when it matches once.
- Lists used together go out in pairs, first with first. If they differ in length, one is empty or a path matches nothing, the request isn't sent at all and the reason names each list: `{{$.a}} has 2 values, {{$.b}} has 3 values`. (JetBrains' `ijhttp` sends the `{{$.a}}` as text there.)
- Pre-request scripts run before each send, and `request.iteration()` says which it is, from 0. Handlers can read it too, with `request.templateValue(i)`, the value the `i`-th `{{...}}` took from its list (counted from 0 over the URL, the headers by name, then the body; `null` when it names no list), and `request.variables.get(name)`. A failed test or send doesn't stop the rest.
- In the app, `F5` sends them one after the other: the Response pane shows the last answer, the status line says how many passed (`✅ 'create user': 2 of 2 passed`), and each answer is in the [history](#request-history). `run` and `send` print each as `create user (1 of 2)`; `send --json` and `mcp` add `iteration` and `iterations`.
- [`load`](#smoke-load-in-ci) takes the values in turn, starting again after the last, so the rate stays the one you asked for. `Y` and `export oha` write the request for the first value and say so.

### Dynamic variables

`{{$...}}` placeholders are filled with a fresh value as each request goes out, under the names JetBrains HTTP Client and VS Code REST Client use, so a test can make a unique user or order every run:

```http
### sign up
POST {{host}}/users
Content-Type: application/json

{"id": "{{$uuid}}", "email": "{{$random.email}}", "age": {{$random.integer(18, 99)}}, "at": "{{$isoTimestamp}}"}
```

| Variable | Value |
|---|---|
| `$uuid`, `$random.uuid`, `$guid` | a random UUID (version 4) |
| `$timestamp` | Unix seconds |
| `$isoTimestamp` | `2026-12-14T09:30:05.123Z` (UTC) |
| `$datetime iso8601`, `$datetime rfc1123` | `2026-12-14T09:30:05.123Z`, `Mon, 14 Dec 2026 09:30:05 GMT` |
| `$randomInt`, `$random.integer` | an integer from 0 up to (not including) 1000 |
| `$randomInt 1 7`, `$random.integer(1, 7)` | an integer from 1 up to (not including) 7 |
| `$random.float`, `$random.float(0.5, 2)` | a number in the same kind of range |
| `$random.alphabetic(8)`, `$random.alphanumeric(8)`, `$random.hexadecimal(8)` | 8 letters; letters, digits and `_`; lowercase hex digits |
| `$random.email` | an address at `example.com` |
| `$processEnv NAME` | the environment variable `NAME` of the reqtuitui process |

- `$timestamp` and `$datetime` take an offset, as REST Client writes it: `{{$timestamp -1 d}}` is a day ago. Units: `ms`, `s`, `m`, `h`, `d`, `w`.
- Every occurrence gets its own value, even twice in one request. To use one value in several places, set a request variable in a pre-request script.
- An env file's values can hold them too (`"id": "{{$uuid}}"`); each variable is drawn once per request.
- The app, `run`, `send` and `mcp` draw values just before each request is sent, and `load` draws them on every send of the load. The response's URL and the request's history show the values sent; the `.http` file keeps the placeholders.
- `export` and the filled curl copy (`Y`) can't draw values later, so they carry one value of each. The curl copy with `{{variables}}` kept (`y`) keeps them as written.
- A `{{$...}}` reqtuitui doesn't know (such as faker's `$random.name`), or one with bad arguments, stops the request and says why. REST Client's `$localDatetime`, `$dotenv`, custom date formats and month or year offsets aren't read yet.

### Bodies from files and uploads

A body line `< ./path` sends that file's bytes in its place, and `<@ ./path` sends a text file with its `{{variables}}` filled in, as JetBrains HTTP Client and VS Code REST Client write them:

```http
### create
POST {{host}}/orders
Content-Type: application/json

<@ ./order.json

### upload
POST {{host}}/photos
Content-Type: multipart/form-data; boundary=WebAppBoundary

--WebAppBoundary
Content-Disposition: form-data; name="title"

Holiday
--WebAppBoundary
Content-Disposition: form-data; name="photo"; filename="beach.jpg"
Content-Type: image/jpeg

< ./beach.jpg
--WebAppBoundary--
```

- A relative path starts from the folder of the request's `.http` file (in the app, its folder under `http/`). `{{variables}}` in a path are filled in.
- `<` sends the file exactly as it is, so images and other binaries go through untouched; nothing in it is filled in. `<@` fills globals, request variables, dynamic variables and the environment, like the rest of the body.
- A multipart body is written out by hand: the `boundary` in its `Content-Type`, then `--boundary` before each part, each with its own headers, a blank line, and text or a file line, and `--boundary--` at the end. Its lines go out ending in CRLF, as multipart needs, whatever line ends the file has.
- A file that can't be read stops the request: it is not sent (or copied), and the status line or the run names the file and says why.
- The app, `run`, `send` and `mcp` read the files as each request goes out, so an edited file goes as it now is; `load` reads each once and sends the same bytes every time. A pre-request script sees the body as written, `<@` lines included.
- The curl copies (`y`, `Y`) send a body that is one `<` file line as `--data-binary @path`, and a multipart body of text and file fields as `--form-string` and `-F name=@path` options; `export oha` writes `-D path` and `-F`. The paths are written from the directory reqtuitui runs in, so the command reads the same files. A body that mixes text and file lines any other way is copied as written. The curl import (`Ctrl + O`) reads `--data-binary @path` back as a `< path` body.

### Running requests in CI

`reqtuitui run` sends the requests of `.http` files in order without the terminal UI, runs their response handlers, and prints what came of each:

```bash
reqtuitui run api/ --env dev --report junit
```

```text
api/login.http
  ok   login: POST {{host}}/login -> 200 (41 ms)
    ok   logged in
  FAIL me: GET {{host}}/me -> 401 (12 ms)
    FAIL has a name: no name
2 requests: 1 passed, 1 failed; 2 tests: 1 passed, 1 failed
```

- Files run in the order given; a folder runs its `.http` files by path, skipping hidden folders. Globals set by `client.global.set` last the whole run, and request variables read the request's own file and [those it imports](#reusing-requests-from-other-files), as in the TUI. Each run starts with an empty cookie jar.
- A request passes when it was answered and its handlers ran without an error and with every test passing. A status such as 404 does not fail a request on its own: assert what you expect in a handler. A `{{name}}` that nothing fills in stops that request, where the TUI would send it as text.
- `--env <name>` picks an environment from `http-client.env.json` and `http-client.private.env.json` next to the first file (or in the first folder), as JetBrains' `ijhttp` finds them. For a file inside `./http` with neither beside it, reqtuitui looks in the folders above it, up to `./http`, and reads both from the nearest folder that holds either one, so `send http/api/pets.http` finds the env files the app keeps in `http/`. `--env-file` and `--private-env-file` give other files.
- `--report junit` writes `reports/report.xml` (one test case per request and per test), `--report tap` writes `reports/report.tap`; `--report-file <path>` writes elsewhere.
- Results go to stdout, problems that stop the run to stderr. The exit status is 0 when every request passed, 1 when any request or test failed, and 2 when the run could not start (bad arguments, a file that can't be read, an unknown environment).
- URLs print as written in the file, so tokens filled into them stay out of CI logs.

[Script files and `>>` saves](#chaining-requests) work in a run as in the app. [Pre-request scripts](#chaining-requests) run before each request and [dynamic variables](#dynamic-variables) get fresh values for each request. CI checks that the files in `tests/ijhttp` send the same requests and pass or fail the same under `reqtuitui run` and JetBrains' `ijhttp`. `ijhttp` does not fill in request variables (`{{login.response...}}`, from REST Client): it sends them as text, so files meant for both should capture values with `client.global.set` instead.

### Sending one request from the command line

`reqtuitui send` sends a request of a `.http` file without the terminal UI and prints its whole response, for you or for a coding agent working on the same files:

```sh
reqtuitui send api/users.http#me --env dev
reqtuitui send api/users.http#me --env dev --json
reqtuitui send api/users.http          # every request of the file
```

The name after `#` is the request's `###` name. Before it, `send` sends only the requests it reads a response from (`{{login.response.body.$.token}}`), and theirs, those of imported files first and then its own file's in file order; nothing else is sent. Those print one line each; the request you named prints its status, timing, headers, body (JSON indented) and test results. The request line shows the URL as written, `{{variables}}` and all, so secrets stay out of what you paste.

With `--json`, every request sent prints one JSON object on its own line, as it finishes:

```json
{"version":1,"file":"api/users.http","name":"me","asked":true,"passed":true,"error":null,
 "tests":[{"name":"authorized","passed":true,"message":null}],"request":"GET {{base}}/me",
 "status":200,"duration_ms":12,"headers":[{"name":"content-type","value":"application/json"}],
 "body":"{\"id\":7}","cookie_notes":[],"logs":[],"saved_to":null}
```

(shown wrapped). `saved_to` is where a `>>` line saved the body, else `null`. `asked` is false for a request sent only for its response; a request that wasn't answered has its `error` and no response fields. A later version only adds fields; a request sent [for each value of a list](#sending-a-request-for-each-value-of-a-list) prints one object per send, with `iteration` (from 0) and `iterations`. Results go to stdout and errors to stderr; `send` exits 0 when every request sent passed, 1 when one failed or a test did, and 2 when nothing could be sent (no such file, request or environment). Environments, globals and cookies work as in [`reqtuitui run`](#running-requests-in-ci); a value a handler sets with `client.global.set` is only there if the request that sets it is sent too, so name that one, or send the whole file.

### Listing requests and environments

`reqtuitui list` shows what there is to send, for you or for a coding agent choosing a request: every request of the `.http` files (by default those in `./http`, as the app keeps them), and the environments in the env files that `send` and `run` would use for them. It sends nothing.

```sh
reqtuitui list
reqtuitui list api/users.http --json
```

```text
http/users.http
  login: POST https://{{host}}/login  needs host, password, user
  me: GET https://{{host}}/me  reads login  needs host
environments in http
  dev: host, user, password (private)
  prod: host
```

Each request shows its name (what goes after `#` in `send`, `export` and `load`), method and URL as written, the requests it `reads` a response from, and the variables it `needs` an environment to set: every `{{name}}` (for `{{$.users..name}}`, `users`) in its URL, headers and body except request variables, built-ins like `{{$uuid}}`, and globals an inline handler in the same file sets with `client.global.set("name", ...)`. Environments show their variables' names, marked `(private)` when they come from `http-client.private.env.json`; values are never shown.

With `--json`, the list is one object: `{"version":1,"files":[{"file":…,"requests":[{"name":…,"method":…,"url":…,"reads":[…],"needs":[…]}]}],"environments":[{"folder":…,"environments":[{"name":…,"variables":[{"name":…,"private":true}]}]}]}`. A request or env file that can't be read is listed with an `error` in its place. A later version only adds fields. `list` exits 0 when everything was read, 1 when a request or env file couldn't be, and 2 when a path doesn't exist.

### Tools for coding agents (MCP)

`reqtuitui mcp` runs a [Model Context Protocol](https://modelcontextprotocol.io) server on stdin and stdout, so a coding agent calls reqtuitui's commands as tools instead of parsing what they print. Start it in the project; it reads `./http` like the app.

| Tool | Arguments | Answers |
|---|---|---|
| `list_requests` | `paths` (default `["http"]`) | what [`reqtuitui list --json`](#listing-requests-and-environments) prints |
| `list_environments` | `paths` (default `["http"]`) | only its environments: names and variable names, never values |
| `send_request` | `file`, `name`, `env` | `{"sent": [...]}`, the objects [`reqtuitui send --json`](#sending-one-request-from-the-command-line) prints, the requests it reads from first |

The two lists only read files. `send_request` reaches the network with the environment's secrets, so it is marked as neither read-only nor closed-world, and clients that honour those hints (Claude Code does) ask you before each call. What stops a tool (no such file, request or environment, wrong arguments) comes back as a tool error with its cause. Nothing but the protocol goes to stdout.

Add it to Claude Code, for the project you are in:

```sh
claude mcp add reqtuitui -- reqtuitui mcp
```

Other clients take the same command in their MCP config, for example `.cursor/mcp.json` or `.vscode/mcp.json`:

```json
{"mcpServers": {"reqtuitui": {"command": "reqtuitui", "args": ["mcp"]}}}
```

While a reqtuitui window is open in the same directory, `send_request` sends through it, so you watch each request and its response there (see the next section). With no window open, it sends on its own.

### Letting an agent drive the open window

An open reqtuitui window listens for agents run from the same directory, so a coding agent can send a request while you watch it go out and come back in the window. Only your own user on the same machine can reach it, and nothing listens on the network. On Linux and macOS it listens on a Unix socket in a folder of your data directory (`~/.local/share/reqtuitui/remote` on Linux) that only you can open. On Windows it listens on a named pipe that only your user can open and that other machines can't reach; as every user's pipes share one namespace, the pipe's name holds your user's SID, and an agent checks that the pipe is served by your own user before it sends anything.

```sh
reqtuitui remote send http/api.http#me --env dev --json   # as `reqtuitui send` does, shown in the window
reqtuitui remote select http/api.http#me                  # select it in the sidebar
reqtuitui remote show http/api.http#me                    # show the request
reqtuitui remote show --response http/api.http#me         # show its latest response
```

`remote send` takes `send`'s options, prints what `send` prints and exits as it does: 0 when everything passed, 1 when a request or test failed, 2 when nothing could be sent. It sends as `send` does, with its own cookies and the environment you name, not the window's. The window moves to each request as it is sent and shows its response, tests and history as if you had sent it.

The window shows what the agent asked on the status bar (`🤖 agent: send http/api.http#me (dev) → done`). It doesn't move while you are busy in it, with a popup, a search or a zoomed editor open, or with edits to the selected request not yet in it (`Ctrl+S` saves them; `Enter` in the URL bar keeps the URL): a send still goes out and its response waits for you under its request, and `select` and `show` exit 2 saying why. An agent never changes a request; to change one, it edits the `.http` file. The window doesn't read changed files until you restart it, and it says so when an agent names a request it doesn't have.

`remote` exits 2 when no window is open in the directory, or when the pipe for it on Windows is served by another user.

### An agent skill for coding agents

The [`reqtuitui` skill](plugin/skills/reqtuitui/SKILL.md) teaches a coding agent to write `.http` requests reqtuitui reads, which command to run for what, and what each one prints and exits with. A test checks every example in it against the app, so it stays true to the version it ships with.

In Claude Code, add this repository as a plugin marketplace and install the plugin:

```sh
claude plugin marketplace add planktonsoft/reqtuitui
claude plugin install reqtuitui@reqtuitui
```

(or `/plugin marketplace add planktonsoft/reqtuitui` and `/plugin install reqtuitui@reqtuitui` inside a session). The skill loads when a task touches `.http` files or an API to call.

Other agents read the same files: copy the [`plugin/skills/reqtuitui`](plugin/skills/reqtuitui) folder into the project (`.claude/skills/`, `.agents/skills/` or wherever your agent looks), or add a line to the project's `AGENTS.md`:

```markdown
HTTP requests live in `http/*.http`; before writing or sending one, read `.agents/skills/reqtuitui/SKILL.md`.
```

### Smoke load in CI

`reqtuitui load` sends one request of a `.http` file at a fixed rate for a fixed time, and fails when it slows down or errors:

```sh
reqtuitui load api/users.http#me --env ci --rate 50/s --duration 30s --p95 300ms --max-errors 1%
# load me: GET https://{{host}}/me
# 1500 scheduled at 50/s for 30s, 1500 sent, 50.0/s achieved
# errors 0 (0.00%): 0 without an answer, 0 with status >= 400
# latency: p50 41 ms, p90 88 ms, p95 120 ms, p99 210 ms, max 340 ms
```

- **What is sent:** as with [`send`](#sending-one-request-from-the-command-line), the requests it reads a response from (such as a login) are sent once first. Then the named request is sent with the same variables, token and cookies every time.
- **Rate and time:** `--rate` (`50/s`, `600/m`) and `--duration` (`500ms`, `30s`, `2m`) are both required. Requests are sent on schedule whether or not earlier ones have answered, and each is timed from when it was due, so a slow server can't hide behind a queue.
- **Errors:** a request with no answer, or an answer with status 400 or above. The first reason a request got no answer is printed to stderr.
- **Thresholds:** `--p50`, `--p90`, `--p95`, `--p99`, `--max` bound the latency of the answered requests; `--max-errors` bounds the share of errors. Each threshold broken prints a `FAIL` line.
- **The client's limit:** at most `--max-in-flight` requests (256 by default) wait for an answer at once. A request due while that many are waiting is skipped and counted, and the report says the client, not the server, was the limit.
- **Output:** `--json` prints the report as one versioned JSON object, with latencies in milliseconds.
- **Exit status:** 0 when every threshold held, 1 when one broke or a request it reads from failed, 2 when the load could not start (bad options, no such file, request or environment).

#### With oha

`reqtuitui export oha` prints the [oha](https://github.com/hatoo/oha) command that sends one request of a `.http` file, so a CI job can put that endpoint under a modest load and fail when it slows down or errors:

```sh
reqtuitui export oha api/users.http#me --env ci
# oha -m GET -H 'Authorization: Bearer eyJ...' -r 10 https://api.example.com/me
```

As with [`send`](#sending-one-request-from-the-command-line), the requests it reads a response from (such as a login) are sent first, and nothing else. Its variables, captures, Basic auth, OAuth2 token and the cookies those requests set are filled in. The command carries the method, headers, body, `-r 10` (the app follows redirects; oha does not by default) and `--insecure` when the environment turns certificate checks off, and `--cert` and `--key` when it has a [client certificate](#client-certificates). It says nothing about load; add oha's options after it.

The command holds the values filled in, tokens included, so don't print it in a public CI log. Run it straight away:

```sh
eval "$(reqtuitui export oha api/users.http#me --env ci) -q 50 -z 30s --latency-correction --no-tui --output-format json" \
  | jq -e '.latencyPercentiles.p95 < 0.3 and .summary.successRate > 0.99
           and ([.statusCodeDistribution | to_entries[] | select(.key | startswith("5")) | .value] | add // 0) == 0'
```

This fails the step when p95 is 300 ms or more, fewer than 99% of requests succeed, or any answer is a 5xx (oha's JSON times are in seconds). `--latency-correction` times each request from when it was due, so a slow server can't hide behind a queue. `export` exits 1 if a request it reads from fails and 2 if the request can't be filled in (no such file, request, environment or variable); the oha command is printed only on success.

### Importing from Postman

```bash
reqtuitui import postman Shop.postman_collection.json dev.postman_environment.json
```

Run it in the directory you start reqtuitui in. It writes into `./http`:

- The collection becomes one folder named after it, with its folders and requests: method, URL (enabled query parameters; path variables like `:id` filled with their values, or written as `{{id}}`), enabled headers, the body (raw, `x-www-form-urlencoded`, and GraphQL as a [`GRAPHQL` request](#graphql-requests)), and the auth each request has or inherits from its folder (Bearer, Basic, API key) as a header or query parameter.
- Each Postman environment export becomes an environment in the env files. Variables Postman marks *secret*, and those whose name says they are one (`password`, `token`, `apiKey`, `secret`...), go into the git-ignored `http-client.private.env.json`. The collection's own variables are added to every imported environment that doesn't set them; with no environment given, they make one named after the collection.
- Nothing is overwritten: if the folder or an environment name is already taken, or two environment exports share a name, nothing is written. Collection v2.1 only (in Postman: *Export* → *Collection v2.1*).

It then prints what it imported and every item it left out or changed, so nothing goes missing without a word: scripts (`pm.*` can't run here), form-data and file bodies, other auth types (OAuth 2, AWS, Digest...), methods a `.http` file can't send, disabled headers, parameters and variables, saved example responses, dynamic variables reqtuitui can't draw, like `{{$randomFirstName}}`, and a literal password or token now written in a `.http` file (move it to a private env variable).

### Importing from OpenAPI

```bash
reqtuitui import openapi petstore.yaml
```

Run it in the directory you start reqtuitui in. It reads an OpenAPI 3.0 or 3.1 description, JSON or YAML, from a file (to import one from a URL, download it first with `curl -o`), and writes into `./http`:

- The API becomes one folder named after its title, with a `.http` file per tag. Each operation goes in the file of its first tag; untagged ones go in the folder's own file. A request is named after its `operationId`, or its method and path.
- A request is `{{baseUrl}}` and the path, with path parameters as variables (`/pets/{{petId}}`). Required query and header parameters are filled with their example, default or first enum value, or else a `{{name}}` variable. A JSON body is the spec's example, or a sample built from its schema: every property, a placeholder by type (`"string"`, `0`, `false`, a date for `format: date`) and an enum's first value. `$ref`s inside the spec are followed, and a schema that refers to itself stops at `null`.
- Each server becomes an environment holding `baseUrl`, its variables at their defaults, named after its description (else its URL). A request's Bearer, Basic or API-key auth becomes a header or query parameter holding a variable (`Authorization: Bearer {{bearerAuth}}`); those variables go, empty, into the git-ignored `http-client.private.env.json` for you to fill in. `reqtuitui send` and `run` find them there too, for any request below `./http`.
- Nothing is overwritten: if the folder or an environment name is already taken, nothing is written. A tag file whose name differs only in case from another, or matches the folder's own file, gets a number (`pets 2`), as macOS and Windows would see them as one file.

It then prints what it imported and everything it left out: OAuth 2, OpenID Connect and other auth, non-JSON bodies, cookie parameters, `TRACE` operations, callbacks and webhooks, servers set on one path or operation, `$ref`s into other files, and a count of the optional parameters it didn't add. Swagger 2.0 isn't read; convert it to OpenAPI 3 first (`swagger2openapi`, or editor.swagger.io's *Edit* → *Convert to OpenAPI 3*).

### Themes

Colours come from a theme. `dark` (the default) and `light` are built in; choose one in `config.toml` in reqtuitui's config folder (`~/.config/reqtuitui/` on Linux, `~/Library/Application Support/reqtuitui/` on macOS):

```toml
theme = "light"
```

`REQTUITUI_THEME=light reqtuitui` picks a theme for one run, over the file.

To make your own, copy [`themes/dark.toml`](themes/dark.toml) to `themes/<name>.toml` in the config folder, change its colours, and set `theme = "<name>"`. Each colour is one of the terminal's 16 colour names (`yellow`, `light-blue`, `dark-gray`, ...), `"#rrggbb"`, or a 256-colour number. A `#rrggbb` colour is shown as the nearest of the 256 colours unless `COLORTERM` is `truecolor` or `24bit`.

With `NO_COLOR` set, reqtuitui draws no colours; the focused pane shows in bold and the unchecked-certificates warning in reverse. An unknown theme, a broken theme file, or an unknown setting stops the app at startup with the reason.

### Key bindings

Any key in the tables above can be changed in `config.toml` (the same file as the [theme](#themes)), in a `[keys.<place>]` table per pane or popup. Listing an action replaces its keys there; `[]` unbinds it; everything you don't list keeps its built-in keys. The `F1` help always shows the keys in use.

```toml
[keys.panes]
send = ["ctrl+enter", "f5", "ctrl+r"]   # Ctrl+R is rename by default, so move it too:
rename = ["f10"]

[keys.sidebar]
select_next = ["down", "alt+j"]          # j no longer moves down
```

- **Places:** `always` (everywhere), `panes` (every pane), `sidebar`, `url_bar`, `editor` (the params, headers and body editors), `response`, `filter_line`, `message_line` (the WebSocket message line), `tree_search` (the sidebar's search line), and the popups: `environments`, `new_environment`, `variables`, `cookie_jar`, `import`, `rename`, `history`, `comparison`, `globals`, `auth`, `confirm_delete`, `save_response`, `confirm_overwrite`, `key_passphrase`, `sign_in`, `help`.
- **Actions** are named in snake case. A wrong name stops the app and lists the actions of that place, so a typo shows you the names.
- **Keys** are one character (`"j"`, `"Y"`, `"?"`), a name (`enter`, `esc`, `tab`, `backspace`, `delete`, `insert`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`, `pagedown`, `space`), or `f1` to `f24`, after any of `ctrl+`, `alt+` and `shift+`. Write a capital letter as itself (`"Y"`), not `shift+y`.

The app stops at startup, naming the table and what is wrong, for:
- an unknown place, action or key;
- a key that would do two things where it is pressed (for example a sidebar key that every pane already uses);
- a plain character in a place where you type text (`always`, `panes`, the URL bar, the editors and the popups' text fields), since it could no longer be typed there; hold `ctrl` or `alt` with it.

**`Ctrl + C`** always quits and **`F1`** always opens the help, whatever the file says, so a bad setting can't lock you out; you can add more keys for both. How Ctrl+Enter and some other keys arrive depends on your terminal (see [Terminals and keys](#terminals-and-keys)), which is often why a key needs changing.

### Mouse

reqtuitui takes the mouse when it starts. A click runs what a key does there:

| Where | Click | Wheel |
|---|---|---|
| A pane | focuses it | |
| A sidebar row | selects it; a double click does what `Enter` does (opens or closes a folder, sends a request) | moves the selection, as `Up` / `Down` do |
| The URL bar, Params, Headers or Body | focuses it and puts the cursor where you clicked | |
| The method label, such as `[GET]`, in the URL bar's title | next method, as `Ctrl + Y` does | |
| The response | focuses it | scrolls it, as `Shift + Up` / `Shift + Down` do |

While a popup, the sidebar search, the response filter or a zoomed editor is open, the mouse does nothing; use their keys.

**Selecting text.** While an app takes the mouse, dragging no longer selects text in the terminal. To copy a token or an ID out of a response:
- hold **`Shift`** while you drag, which most terminals let through to their own selection; or
- press **`F9`** to turn the mouse off, select as usual, and press `F9` again to turn it back on.

To start with the mouse off, add this to `config.toml` (see [Themes](#themes) for where it is):

```toml
mouse = false
```

The mouse is let go when reqtuitui quits or crashes, and while your editor runs (`F6`).

### Terminals and keys

Terminals differ in which key combinations they pass on to programs. To see what yours sends, run this in it:

```bash
reqtuitui keys
```

It shows every key reqtuitui uses, your own rebinds included, and ticks each one as it arrives. Press them all, then click and turn the wheel both ways, so the mouse is checked too. It stops once everything has arrived, or when you press `Ctrl + C` twice in a row. Then it prints:
- the keys that never arrived, with what each one does;
- the mouse gestures that never arrived;
- a row for the table below.

It exits 1 if a key or a gesture never arrived. Run it in the terminal itself, without redirecting its output: it draws its screen there.

| Terminal | Keys that arrived | Never arrived | Mouse |
|---|---|---|---|
| tmux 3.4 | 51 of 52 | Ctrl+Enter | not yet checked |
| Windows Terminal | not yet checked | | not yet checked |
| macOS Terminal | not yet checked | | not yet checked |
| iTerm2 | not yet checked | | not yet checked |
| GNU Screen | not yet checked | | not yet checked |
| a plain Linux console | not yet checked | | not yet checked |

For tmux, please check the mouse both with and without `set -g mouse on` in `~/.tmux.conf`, and say which in the row.

If you check one of these, please send its row in an issue or a pull request.

When a key doesn't arrive, use its other key, or bind one that does in [`config.toml`](#key-bindings):

| Key | Use instead |
|---|---|
| `Ctrl + Enter` (send) | `F5` |
| `Shift + Up` / `Shift + Down` (scroll the response) | `PageUp` / `PageDown`, or `Ctrl + U` / `Ctrl + D` |
| `F1` (help) | `?` in the sidebar and the response pane |
| `F7` (save the response) | `s` in the response pane |

More on how keys arrive:
- **Key releases.** Terminals with the kitty keyboard protocol can also report a key being let go. reqtuitui acts only on presses and on the repeats of a held key; releases are dropped, so no key acts twice.
- **AltGr on Windows.** Windows reports AltGr as Ctrl + Alt. On Windows, a printable character typed with Ctrl + Alt (such as `@`, `{` or `€` on many European layouts) is typed as that character in text fields, not taken as a shortcut.

### Cookie Jar Management

`reqtuitui` keeps a cookie jar that follows the browser rules (RFC 6265), so a cookie only goes back to the server it came from:

1. **Automatic storing:** When a response has `Set-Cookie` headers, the cookies are stored with the host that set them, their `Domain`, `Path`, `Secure` flag and expiry. Cookies a server deletes (`Max-Age=0` or a past `Expires`) are removed. A cookie the rules refuse (a `Domain` the host may not set, `Secure` over plain HTTP, or a malformed header) is not stored, and the status line says why.
2. **Automatic sending:** A request gets only the cookies whose host or domain, and path, match its URL. `Secure` cookies are sent only over HTTPS, and expired cookies are never sent. A `Cookie` header you set on the request yourself wins over a jar cookie with the same name.
3. **Viewing/Editing:** Press **`Ctrl + G`** to open the Cookie Jar. Each line is the host, then the cookie in `Set-Cookie` form:
   ```
   api.example.com session=abc123; Path=/; HttpOnly
   example.com theme=dark; Path=/; Domain=example.com
   ```
   Without `Domain`, the cookie is sent only to that exact host. With `Domain`, it is also sent to subdomains. Lines starting with `#` are ignored.
4. **Saving:** Press **`Ctrl + S`** to save. If a line can't be read, the editor stays open and the status line names the line.

Cookies are saved in the local database, whose folder is readable by your user only.

## Contributing

Contributions are welcome! Feel free to open an issue or submit a pull request.

### Releasing

1. Merge a pull request that bumps `version` in `Cargo.toml` and dates the `[Unreleased]` section of `CHANGELOG.md`.
2. On GitHub, open **Actions → Release → Run workflow**, keep **Use workflow from** on `main`, and enter the tag, e.g. `v0.5.0`. Only people with write access to the repository see this button.

The run builds the binaries, creates the tag and the GitHub release on that commit, and updates the Homebrew formula. Entering `dry-run` builds everything without publishing.

## License

This project is licensed under the terms of the MIT license.
