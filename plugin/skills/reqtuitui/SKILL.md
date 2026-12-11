---
name: reqtuitui
description: Write, send and test HTTP requests kept as .http files with the reqtuitui CLI. Use when a project has .http files or an http/ folder, when asked to call, test, chain or load-test an API endpoint, or when choosing between reqtuitui's send, run, load, export, list and mcp commands.
---

# reqtuitui

reqtuitui keeps HTTP requests as plain `.http` files (the JetBrains HTTP Client format) in the project's `http/` folder, with environments in two JSON files beside them. You write those files; the `reqtuitui` command reads, sends and checks them. Everything you write also works in the reqtuitui terminal UI and in JetBrains' `ijhttp`.

## Steps

1. **Look before you write.** List what exists:

   ```sh
   reqtuitui list --json
   ```

   Each request comes with its `name`, the requests it `reads` a response from, and the variables it `needs` from an environment; each environment with its variable names (never values). Done when you know the file, request name and environment you will use, or know you need a new one.

2. **Write the request** in a `.http` file under `http/`, one request per `###` block. Hosts and other per-environment values go in `{{variables}}`; secrets go in the private env file, never in the `.http` file:

   ```http http/api.http
   ### login
   POST {{host}}/login
   Content-Type: application/json

   {"user": "{{user}}", "password": "{{password}}"}

   > {%
     client.test("logged in", () => {
       client.assert(response.status === 200, "status was " + response.status);
     });
   %}

   ### me
   GET {{host}}/me
   Authorization: Bearer {{login.response.body.$.token}}

   > {%
     client.test("authorized", () => {
       client.assert(response.status === 200, "status was " + response.status);
     });
   %}
   ```

   ```json http/http-client.env.json
   {"dev": {"host": "http://localhost:8080", "user": "me", "password": ""}}
   ```

   ```json http/http-client.private.env.json
   {"dev": {"password": "the-password"}}
   ```

   The shared file lists every variable, with an empty value for a secret, so a teammate knows what to fill in. The private file holds the secret's value and stays out of git. For request variables, handlers, auth and what isn't supported, read [the format reference](http-format.md) before writing. Done when `reqtuitui list` shows the request with no `error`, and every name in its `needs` is set by the environment you will use.

3. **Send it** with the command that fits the job:

   | Job | Command |
   |---|---|
   | Try one request and read its response | `reqtuitui send http/api.http#me --env dev --json` |
   | Check a whole file or folder passes, as in CI | `reqtuitui run http --env dev` |
   | Put one endpoint under a steady load with thresholds | `reqtuitui load http/api.http#me --env dev --rate 20/s --duration 10s --p95 300ms` |
   | Hand one request to the `oha` load tester | `reqtuitui export oha http/api.http#me --env dev` |
   | Send while the user watches it in their open reqtuitui window | `reqtuitui remote send http/api.http#me --env dev --json` |
   | Call these as tools instead of a shell | `reqtuitui mcp` (an MCP server on stdio) |

   `remote send` takes `send`'s options and prints and exits as `send` does, while the user's open window shows each request and response. It exits 2 when no window is open in this directory; use `send` then. `reqtuitui mcp` sends through an open window by itself.

   The text after `#` is the request's `###` name. `send`, `load` and `export` first send the requests the named one reads a response from (here `login`), and nothing else. Prefer `--json` whenever you read the output yourself; [the output reference](output.md) has every JSON shape and exit code. Done when the exit status is 0, or you have read why it isn't from the failing request's `error`, status or tests.

## Exit status

Every command exits **0** when everything it sent passed, **1** when a request, test or threshold failed, and **2** when it could not start: bad options, no such file, request or environment. Results go to stdout, the reason for a 2 to stderr. A 404 or 500 alone does not fail `send` or `run`: assert the status you expect in a `client.test`.

## Secrets

- Put tokens and passwords in `http/http-client.private.env.json` only, and refer to them as `{{name}}`.
- Quote output as it comes: `send`, `run` and `list` print URLs as written, `{{variables}}` and all, so their output is safe to paste into logs, issues and pull requests.
- `reqtuitui export oha` prints the command with every value filled in, tokens included. Run it straight away (`eval "$(reqtuitui export oha …) -z 30s"`) and keep it out of logs and messages.
