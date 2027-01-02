# What reqtuitui prints

Every `--json` object carries `"version": 1`. A later version only adds fields, so read the fields you need and ignore the rest. Results go to stdout; the reason a command could not start goes to stderr.

## Exit status

| Command | 0 | 1 | 2 |
|---|---|---|---|
| `send` | every request sent passed | a request was not answered, or a test failed | nothing sent: bad options, no such file, request or environment |
| `remote send` | as `send` | as `send` | as `send`, or no reqtuitui window is open in this directory |
| `run` | every request passed | a request or test failed | the run could not start |
| `load` | every threshold held | a threshold broke, or a request it reads from failed | the load could not start |
| `export oha` | the command was printed | a request it reads from failed | the request could not be filled in |
| `list` | everything was read | a request or env file could not be read | a path does not exist |

A request passes when it was answered and every `client.test` passed. A 404 or 500 alone passes: assert the status you expect.

## `send --json`

One object per request sent, one per line, in the order sent. The requests sent only for their response come first, with `"asked": false`:

```json send-json
{"version": 1, "file": "http/api.http", "name": "me", "asked": true, "passed": true, "error": null,
 "tests": [{"name": "authorized", "passed": true, "message": null}],
 "request": "GET {{host}}/me", "status": 200, "duration_ms": 12,
 "headers": [{"name": "content-type", "value": "application/json"}],
 "body": "{\"id\":7}", "cookie_notes": [], "logs": [], "saved_to": null,
 "directive_notes": [], "graphql_errors": [], "messages": null, "stream": null}
```

- `request` is the method and URL as written, `{{variables}}` unfilled, so it is safe to quote.
- A request that wasn't answered has its `error` (why) and none of the fields from `request` on.
- `body` is the body as text; parse it yourself when it is JSON.
- A request sent once for each value of a list prints one object per send, each with `iteration` (from 0) and `iterations` (how many); no other request has them.
- `saved_to` is the file a `>>` line saved the body to (it may be a new `-N` name), else `null`.
- `directive_notes` has a note for each `# @` line above the request that reqtuitui doesn't act on (`directive not used: # @what`); the request was still sent. The text output prints each as `    note directive not used: ...`.
- `graphql_errors` has the `message` of each entry in a `GRAPHQL` request's `errors` array (an entry without one is given as JSON); it is empty for any other request. The request still passes: decide yourself, or let a handler test fail it. The text output prints `    note GraphQL errors: <first message>` with `(and N more)`.
- `messages` is a `WEBSOCKET` request's conversation in order, each `{"direction": "sent"|"received", "text": ...}`; it is `null` for any other request. `body` then holds the same as `> sent` / `< received` lines, and `status` is the handshake's `101`.
- `stream` is a streamed response's (`text/event-stream`, `application/x-ndjson`, `application/stream+json`) lines and how its reading ended: `{"lines": [{"text": ..., "elapsed_ms": ...}], "ending": "closed"|"stopped"|"unsubscribed"|"timed_out"}`; it is `null` for any other response. `body` holds every line received.

## `list --json`

One object: the requests of each file, then the environments beside them:

```json list-json
{"version": 1,
 "files": [{"file": "http/api.http", "requests": [
   {"name": "me", "method": "GET", "url": "{{host}}/me", "reads": ["login"], "needs": ["host"],
    "directive_notes": []}]}],
 "environments": [{"folder": "http", "environments": [
   {"name": "dev", "variables": [{"name": "host", "private": false}, {"name": "password", "private": true}]}]}]}
```

- A `run` block has the method `RUN` and what its first line runs as the `url`.
- `reads`: the requests whose responses it reads, which `send` sends first.
- `directive_notes`: a note for each `# @` line above the request that reqtuitui doesn't act on; the text output prints each under its request as `    note directive not used: ...`.
- `needs`: the variables the environment must set. Request variables, `{{$auth.token(…)}}` and globals set by a handler in the same file are left out.
- A request that can't be read has `name` (`request 3`) and `error` instead; so does an env folder whose files can't be read.
- Variable values are never listed; `private` marks those from the private env file.

## `load --json`

One object when the load ends; latencies in milliseconds:

```json load-json
{"version": 1, "name": "me", "request": "GET {{host}}/me", "rate": "20/s", "duration_ms": 10000,
 "max_in_flight": 256, "scheduled": 200, "sent": 200, "skipped": 0, "achieved_per_second": 20.0,
 "errors": 0, "without_answer": 0, "status_errors": 0, "error_percent": 0.0,
 "latency_ms": {"p50": 41.0, "p90": 88.0, "p95": 120.0, "p99": 210.0, "max": 340.0},
 "passed": true, "broken": []}
```

`broken` names each threshold that failed; `skipped` counts requests not sent because `--max-in-flight` were already waiting, which means the client, not the server, was the limit.

## The MCP server

`reqtuitui mcp` serves these tools on stdin and stdout, in the folder it starts in:

| Tool | Arguments | Answers |
|---|---|---|
| `list_requests` | `paths` (default `["http"]`) | the `list --json` object |
| `list_environments` | `paths` (default `["http"]`) | `{"version", "environments"}` from it |
| `send_request` | `file`, `name`, `env` | `{"sent": [...]}`, the `send --json` objects |

A call that can't be answered (no such file, request or environment, wrong arguments) is a tool error whose text is the cause. To add it to Claude Code: `claude mcp add reqtuitui -- reqtuitui mcp`.
