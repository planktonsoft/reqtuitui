# The .http format reqtuitui reads

reqtuitui reads the JetBrains HTTP Client format, plus VS Code REST Client's request variables. Files live in `http/` (folders nest); environments in `http/http-client.env.json` and `http/http-client.private.env.json`.

## A request

```http http/users.http
### create user
POST {{host}}/users?notify=true
Content-Type: application/json
Accept: application/json

{"name": "Ada", "email": "ada@example.com"}

### list users
GET {{host}}/users
```

- `###` starts a request; the text after it is its name, which `send`, `load` and `export` take after `#`. Without one, a `# @name login` line names it.
- Then the request line (`METHOD url`), header lines, a blank line, and the body.
- Methods: GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS, GRAPHQL, WEBSOCKET. Any other (`TRACE`) makes the request unreadable: `list` shows it with an `error`.
- `GRAPHQL`: the body is the query, then, after a blank line, the variables as a JSON object (`{"id": "{{id}}"}`); it goes out as a `POST` of `{"query": ..., "variables": ...}` with `Content-Type: application/json`. A last block that starts `{"` but isn't valid JSON stops the request. A response's `errors` array is noted (`graphql_errors` in `send --json`), not failed: add a handler test to fail on it.
- `WEBSOCKET ws://...` (or `wss://`): the body is the messages to send. A `===` line starts a message; `=== wait-for-server` waits for a server message before the next. `send`, `run` and `mcp` hold the conversation, reading until the server is quiet for a second or closes; `# @timeout` bounds it all (30 s default); `send` and `mcp` print it as `> sent` and `< received` lines (`messages` in `send --json`). The handshake carries the request's headers, not the jar's cookies. A handler reads the server's messages with `response.body.onEachMessage((message, unsubscribe) => ...)` and `onTerminate(() => ...)`, after the socket closed. In the app the socket stays open in the Response pane until the user (`x`) or the server closes it, the user typing messages as they go (`i`); it then becomes the request's response. The curl copies, `export oha` and `load` refuse it.
- A response sent as `text/event-stream`, `application/x-ndjson` or `application/stream+json` is a stream, read line by line. A handler reads it with `response.body.onEachLine((line, unsubscribe) => ...)`, called with each line in order after the script has run, until `unsubscribe()`: an event stream's lines as text (`data: ...`), a JSON stream's parsed. Reading ends when the server ends it, when every handler has unsubscribed, or at `# @timeout` (30 s in `run`, `send` and `mcp` without one; in the app until the user presses `x`); the body is every line received. Tests inside `onEachLine` count.
- Comments are lines starting with `#` or `//`.

## Variables

`{{name}}` is filled from, in order: a request variable a pre-request script set (`request.variables.set`), an in-place variable (an `@name = value` line anywhere in the file outside a body; the later of two lines for a name wins, but set each name once as `ijhttp` was seen leaving a name set twice empty or unfilled; its value may use other `{{names}}`), a global a handler set (`client.global.set`), then the environment chosen with `--env`. A `{{name}}` nothing fills stops that request in `run`, `send`, `load` and `export`.

The query goes out encoded as `ijhttp` sends it: it is split into `name=value` pairs as written, and each name and value is filled, `%XX`-decoded and form-encoded (letters, digits and `. - * _` stay, a space becomes `+`, anything else `%XX`), so `?q={{q}}` with `q` = `a=b&c d` sends `?q=a%3Db%26c+d`. A written `+` goes out as `%2B`: write a space as `%20`. A query that is one variable (`?{{query}}`) is filled first, then split. The path is not encoded.

Each env file maps an environment's name to its variables. A variable in both files takes the private value:

```json http/http-client.env.json
{"dev": {"host": "http://localhost:8080", "token": ""}, "prod": {"host": "https://api.example.com", "token": ""}}
```

```json http/http-client.private.env.json
{"dev": {"token": "dev-token"}, "prod": {"token": "prod-token"}}
```

An environment's `"SSLConfiguration"` may set `"verifyHostCertificate": false` (certificate checks off), and `"clientCertificate"` with `"clientCertificateKey"` to present a client certificate (mutual TLS). Both are PEM files, the key left out when it is in the certificate's file; a relative path is taken from the env file's folder. A PKCS#12 bundle (`.p12`, `.pfx`) may be named as `"clientCertificate"` alone. A key with a passphrase (an encrypted PEM key or a bundle) is opened with the environment variable `REQTUITUI_CERT_PASSPHRASE_<ENV>` (the environment's name in capitals, other characters as `_`), else `"clientCertificatePassphrase"` in the `SSLConfiguration` of `http-client.private.env.json`; `send`, `run` and `mcp` never ask for one. A missing or bad file, or a missing or wrong passphrase, stops each request that environment sends, naming the file.

Env files are found next to the file sent (or in the folder run). Dynamic variables are drawn fresh on every send, also inside env values: `{{$uuid}}` (`$random.uuid`, `$guid`), `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$datetime iso8601}}` (or `rfc1123`, an offset like `-1 d`), `{{$randomInt 1 100}}` (`$random.integer(1, 100)`, 1 to 99), `{{$random.float(0, 1)}}`, `{{$random.alphabetic(8)}}`, `{{$random.alphanumeric(8)}}`, `{{$random.hexadecimal(8)}}`, `{{$random.email}}` and `{{$processEnv NAME}}`. Times are UTC. An unknown `{{$name}}` stops the request. `{{$auth.token("id")}}` is filled by Auth (see Auth).

## Chaining: request variables

A request reads the latest response of another request by name, from its own file or one it imports (below):

```http http/session.http
### login
POST {{host}}/login

### me
GET {{host}}/me
Authorization: Bearer {{login.response.body.$.token}}
X-Trace: {{login.response.headers.X-Trace-Id}}
```

- `{{login.response.body.*}}` is the whole body; `{{login.response.body.$.data[0].id}}` the first JSONPath match in a JSON body; `{{login.response.headers.Name}}` a header, in any case.
- `send http/session.http#me` sends `login` first, then `me`. Give requests one-word names: a `.` in a name ends it here, and a space needs quoting on the command line.
- JetBrains' `ijhttp` sends request variables as text. For files both tools run, capture with a handler instead (below).

## Reusing requests: `import` and `run`

```http http/smoke.http
import ./session.http

### sign in
run #login (@user=ada, @role=admin)

### all of it
run ./session.http
```

- `import ./file.http` at the top of a file lets it name that file's requests, in `run #name` and in `{{name.response...}}` (its own file's requests win there). Paths start at the file's own folder. Imports don't carry over from the imported file.
- `run #name` sends the request of that name (`# @name`, else the `###` title) from the imported files, the first that has it; never from the file itself. `run ./file.http` sends all of a file's requests in order and needs no `import`.
- `(@name=value, ...)` passes variables to that `run`: they win over the run file's `@name = value` lines, which win over the running file's.
- `send "http/smoke.http#sign in"` sends a `run` block like any request; each request it sends is reported as `block > request`. The curl copies, `export` and `load` refuse one: name the request in its own file.
- What can't be found fails that line only, and `run` and `send` exit 1.
- Put one `run` line in a `###` block, and nothing else but comments: `ijhttp` sends only the first, where reqtuitui sends them all; a request, script or handler beside it is an error.

## Response handlers

JavaScript in `> {% %}` after a request runs when its response arrives:

```http http/checked.http
### login
POST {{host}}/login

> {%
  client.global.set("token", response.body.token);
  client.test("logged in", () => {
    client.assert(response.status === 200, "status was " + response.status);
    client.assert(response.headers.valueOf("Content-Type").includes("json"), "not JSON");
  });
%}

### me
GET {{host}}/me
Authorization: Bearer {{token}}
```

- `client.global.set(name, value)` fills `{{name}}` in later requests of the same run, ahead of the environment. An array or object keeps its structure; any other value is text. Also `get`, `isEmpty`, `clear`, `clearAll`. Each `run`, `send` and `mcp` call starts with no globals; the ones the app keeps for the project (F8 shows them) are never read or written by them.
- `client.test(name, fn)` passes unless `fn` throws; `client.assert(condition, message)` throws `message`. A failed test fails the request (exit 1).
- `client.log(...)` lines come back in the output's `logs`.
- `response.status`, `response.body` (parsed when JSON, else text), `response.headers.valueOf(name)` and `valuesOf(name)`, `response.contentType.mimeType` and `charset`.
- `list` leaves a global a handler sets out of `needs`, as no environment has to set it. `send` only has it when the request that sets it is sent too: name that one, or send the whole file.

## Pre-request scripts

JavaScript in `< {% %}` above the request line runs just before each send, to compute or sign what goes out:

```http http/signed.http
### orders
< {%
  const ts = Date.now().toString();
  request.variables.set("ts", ts);
  request.variables.set("sig", crypto.hmac.sha256().withTextSecret(request.environment.get("secret"))
    .updateWithText(request.method + request.url.tryGetSubstituted() + ts).digest().toHex());
%}
GET {{host}}/orders
X-Timestamp: {{ts}}
X-Signature: {{sig}}
```

- `request.variables.set(name, value)` fills `{{name}}` in this request only, ahead of globals, which are ahead of the environment. Also `get`.
- `request.environment.get(name)`, `client.global`, `client.assert` and `client.log` (no `client.test`).
- The request as written and as filled in so far: `request.method`, `request.url.getRaw()` / `tryGetSubstituted()`, `request.headers.all()` / `findByName(name)` (`name`, `getRawValue()`, `tryGetSubstitutedValue()`), `request.body.getRaw()` / `tryGetSubstituted()`.
- `crypto.md5()`, `sha1()`, `sha256()`, `sha384()`, `sha512()`, and `crypto.hmac.<same>().withTextSecret(s)` (or `withHexSecret`, `withBase64Secret`), then `updateWithText` / `updateWithHex` / `updateWithBase64` and `digest().toHex()` / `toBase64()`.
- They run on every send, `export` and each send of a `load` included. A script that throws stops its request: it is not sent, and the request fails (exit 1).
- `list` leaves names a script sets out of `needs`.

## One request for each value of a list

A request that uses a list goes out once per value:

```http http/users.http
### create users
< {%
  request.variables.set("users", [{"name": "ada", "role": "admin"}, {"name": "bob", "role": "viewer"}]);
%}
POST {{host}}/users
Content-Type: application/json

{"name": "{{$.users..name}}", "role": "{{$.users..role}}"}
```

- Lists come from `request.variables.set`, `client.global.set` or an array in an env file. Arrays and objects keep their structure; other values are text.
- `{{ids}}` is the next value of a list; `{{users[0].name}}` is one value, the same in every send; `{{$.users..name}}` is a JSONPath over all the variables, and a list when it can match more than once (`..`, `*`, a slice, a filter).
- Lists used together pair up by position. Different lengths, an empty list or a path that matches nothing stop the request before anything is sent (exit 1).
- Scripts run before each send. `request.iteration()` (from 0) works in scripts and handlers; `request.templateValue(i)` and `request.variables.get(name)` in handlers.
- `run` and `send` print each send as `create users (1 of 2)`; `send --json` prints one object each, with `iteration` and `iterations`. `load` takes the values in turn; `export oha` takes the first and says so on stderr.

## Script files and saved responses

```http http/orders.http
### orders
< ./scripts/sign.js
POST {{host}}/orders

> ./scripts/check.js
>> ./out/order.json
```

- `< ./file.js` above the request line is a pre-request script, `> ./file.js` after it a handler: the file's text runs as if it stood in `{% %}`, in the order written. A file that can't be read stops the request (pre-request) or is a handler error; either fails it (exit 1).
- `>> ./out/order.json` saves the response body as received. A file already there is kept and the body goes to `order-1.json` (then `-2`, ...); `>>! path` replaces it. Folders are made. `{{variables}}` in the path are filled, dynamic ones (`{{$uuid}}`) too, and `list` counts them in `reads` and `needs`. `send` prints `note response saved to <path>` and puts the path in `saved_to`; a save that fails fails the request.
- `run`, `send`, `mcp` and the app save; `load` doesn't. Relative paths start from the `.http` file's folder.

## Request directives

```http http/upload.http
### upload
# @no-redirect
# @no-cookie-jar
# @timeout 2 m
# @connection-timeout 500 ms
# @no-log
POST {{host}}/upload
```

- `# @` lines above the request line: `@no-redirect` answers with the `3xx` itself; `@no-cookie-jar` keeps the response's cookies out of the jar (the jar's cookies still go); `@timeout N` and `@connection-timeout N` (seconds, or `ms`, `s`, `m`) give up waiting; `@no-log` keeps the app's history out of it.
- Any other `# @` line (or a timeout it can't read) still sends the request: `send`, `run` and `list` print `note directive not used: # @...` and put it in `directive_notes`.

## Bodies from files and uploads

A body line `< ./path` sends that file's bytes as they are; `<@ ./path` sends a text file with its `{{variables}}` filled in. A relative path starts from the `.http` file's folder.

```http http/upload.http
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

- Multipart is written by hand: `--boundary` before each part (its headers, a blank line, text or one file line), `--boundary--` at the end. Its lines are sent ending in CRLF.
- A file that can't be read stops the request: it is not sent, and the request fails (exit 1) naming the file.

## Auth

Auth is an `Authorization` header, with its values in `{{variables}}`:

```http http/auth.http
### bearer
GET {{host}}/me
Authorization: Bearer {{token}}

### basic
GET {{host}}/me
Authorization: Basic {{user}} {{password}}

### oauth2
GET {{host}}/me
Authorization: Bearer {{$auth.token("my-api")}}
```

`Basic user password` is sent base64-encoded, as JetBrains does. `{{$auth.token("my-api")}}` fetches an OAuth2 client-credentials token with the config `my-api` under `Security.Auth` in the environment, with the client secret in the private file:

```json http/http-client.env.json
{"dev": {"host": "http://localhost:8080", "user": "me", "Security": {"Auth": {"my-api": {
  "Type": "OAuth2", "Grant Type": "Client Credentials",
  "Token URL": "https://idp.example.com/oauth/token",
  "Client ID": "my-app", "Client Secret": "{{client_secret}}", "Scope": "read"}}}}}
```

```json http/http-client.private.env.json
{"dev": {"token": "dev-token", "password": "the-password", "client_secret": "the-secret"}}
```

To sign in as a user, set `"Grant Type": "Password"` and add `"Username"` and `"Password"` (a variable from the private file); `"Client Secret"` is then optional. With `"Authorization Code"` or `"Device Authorization"` the user signs in at a browser, which only the app asks for: `run`, `send` and `mcp` fail such a request, unless an app window is open for the project and the user has already signed in there. Then ask them to send it from the app once. A token that runs out is renewed with its refresh token when the server gave one. JetBrains' `ijhttp` doesn't fill `{{$auth.token(...)}}`.
