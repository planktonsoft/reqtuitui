# reqtuitui: load testing

Research date: 2026-12-08. Issue: #42. Repo claims cite file paths in this checkout (after commit `6a5fdb1`). Links to other projects point at their default branch as read on that date and will drift.

**Limits on the evidence.** These limits are why the note recommends a cheap step first.

- **Not run:** oha, k6, Vegeta and the other tools were read, not run. Running downloaded binaries is off-limits in this environment.
- **Sources:** tool claims come from each project's README, docs source or JSON schema. Versions come from crates.io, the Go module proxy and npm. Postman claims come from web-search snippets of learning.postman.com, not the full pages; they are marked *(snippet)*.
- **Who needs it:** the answer to that question comes from the user who opened the issue. It was not surveyed.

## Outcome (2026-12-09)

Both steps were taken. `reqtuitui export oha` shipped in 0.6.0 (#96). The user then chose to build `reqtuitui load` as well, without waiting for the team's verdict on the oha recipe, to the scope in section 3 with these choices: `--rate` and `--duration` required; thresholds as named flags (`--p95 300ms`, `--max-errors 1%`); an error is no answer or status 400 and up; `--max-in-flight` 256 by default, with requests over it skipped and counted.

## Recommendation (as written on 2026-12-08)

**Do not build a load engine now. Add `reqtuitui export oha <file>#<name> [--env …]`. It prints the oha command for one request, with its values filled in, after first sending the requests it reads from (such as a login). Document a CI recipe that gates on oha's JSON report. Build a `reqtuitui load` subcommand (scope below) only if teams adopt that recipe and find it lacking.**

Reasons:

1. **The need is small and well served.**
   - The need is a smoke check in CI: one endpoint holds a modest rate with a latency and error bound.
   - That is one request at a fixed rate for a fixed time, then a pass or fail.
   - oha does exactly that: rate (`-q`), duration (`-z`), latency correction for coordinated omission, and p50 to p99.99 in a JSON report.
   - oha is MIT-licensed, written in Rust on tokio and ratatui like reqtuitui, and releases regularly (1.17.0 on 2026-11-14).
2. **The hard part is the request, not the load.**
   - What oha can't read is the `.http` file: variables, env files, `{{login.response.body.$.token}}`, and `$auth.token`.
   - reqtuitui already resolves all of these:
     - `reqtuitui send` sends the requests a request reads from, first (`src/send.rs`, #40).
     - The copy-as-curl export fills values in (`src/curl_export.rs` `filled`, #38).
   - An oha export is those two put together. oha's flags (`-m`, `-H`, `-d`, `--insecure`) mirror the curl words the export already writes.
3. **A built-in engine is a new product to keep honest.**
   - Accurate load generation is its own field: open versus closed models, coordinated omission, and client-side saturation.
   - Every load tool in the comparison below has its own design for these; reqtuitui would start from zero.
   - The shipped `.http` clients that measure latency stop short of load. resterm's `@profile` runs one request repeatedly, one at a time, and reports P95 and P99. httpyac has `--repeat` and `--parallel` and no latency report.
4. **It is reversible.** If the export proves too clumsy, the minimum built-in scope below reuses the same resolution code. Nothing built for the export is thrown away.

## 1. Who needs it, and for what

**Smoke load in CI**, per the user, 2026-12-08.

- **Who and why:** developers who keep their requests in `.http` files want a pipeline step that fails when an endpoint regresses under a modest load. For example: "`GET /me` at 50 req/s for 30 s keeps p95 under 300 ms and errors under 1%".
- **Not the need: capacity tests.** Ramp-up profiles, thousands of virtual users, distributed load and long soak runs are not wanted. Those are k6's and Gatling's job, and nothing here should aim at them.
- **Outside demand:** in the wider field, load testing is Bruno's top-voted roadmap idea ([discussion #1218](https://github.com/usebruno/bruno/discussions/1218), 35 upvotes; see `docs/research/product-direction.md` §4). Postman sells it as a paid feature (below). So the ask is real, but users of HTTP clients ask for it far less often than for core features.

## 2. What the existing tools do

| Tool | Input | Load model | Report | Pass/fail in CI | Licence, latest release |
|---|---|---|---|---|---|
| [oha](https://github.com/hatoo/oha) | One URL plus curl-like flags; or a URL list file (`--urls-from-file`, a random URL per request) | `-c` connections, optional `-q` QPS (overall), `-n` count or `-z` duration; `--latency-correction` measures from the scheduled time | Text, live TUI, or JSON ([schema](https://github.com/hatoo/oha/blob/master/schema.json): `latencyPercentiles` p10 to p99.99 in seconds, `summary.successRate`, `requestsPerSec`, `statusCodeDistribution`) | None built in; gate the JSON with `jq -e` | MIT; 1.17.0, 2026-11-14 (crates.io) |
| [Vegeta](https://github.com/tsenart/vegeta) | Targets file: `METHOD URL`, header lines, body only as `@file`; or JSON targets | Constant `-rate` for `-duration` | `vegeta report`: text, JSON (`latencies` 50th to 99th, `status_codes`), histograms, HTML plot | None built in; gate the JSON | MIT; v12.13.0, 2025-10-31 (Go proxy) |
| [hey](https://github.com/rakyll/hey) | One URL plus flags | `-c` workers, `-q` QPS per worker, `-n` or `-z` | Text or CSV | None | Apache-2.0; v0.1.5, 2026-01-10 |
| [k6](https://github.com/grafana/k6) | JavaScript script | Open model (`constant-arrival-rate`) or closed model (virtual users), ramps, scenarios | Rich end-of-test summary and outputs | **Thresholds**, e.g. `http_req_duration: ['p(95)<200']`, `http_req_failed: ['rate<0.01']`; a failed threshold exits **99** ([`codes.go`](https://github.com/grafana/k6/blob/master/errext/exitcodes/codes.go)) | AGPL-3.0; v1.8.3, 2026-11-13 |
| [drill](https://github.com/fcsonline/drill) | YAML plan with steps, asserts, cookies | `concurrency`, `iterations`, `rampup` | `--stats` | Compares with a stored run against a `--threshold` in ms | GPL-3.0; 0.9.1, 2026-06-18 |
| [Goose](https://github.com/tag1consulting/goose) | A Rust program you write and compile | Simulated users running scenarios you code | Live dashboard (RPS, users, latency) | Your code | Apache-2.0; 0.19.2, 2026-11-15 |
| [Postman](https://learning.postman.com/docs/collections/performance-testing/performance-test-configuration/) *(snippet)* | Collection | Virtual users looping the collection; fixed or ramp/spike profile | p90, p95, p99 | Postman CLI `--pass-if "less_than(p90, 500)"` | Proprietary; cloud runs need at least 10 users; scripts lower the user count |
| [resterm](https://github.com/unkn0wn-root/resterm/blob/main/docs/profiling.md) | `.http` request with `# @profile count=50 warmup=5 delay=100ms` | **Sequential**, one request at a time: profiling, not load | P95, P99, histogram, a comparison with the last run, saved to history | Any failed run fails the profile | Apache-2.0 |
| [httpyac](https://github.com/AnWeber/httpyac) | `.http` | `--repeat <n>`, `--parallel <n>` | None beyond the responses | Its normal tests | MIT |
| [Hurl](https://github.com/Orange-OpenSource/hurl) | `.hurl` | `--repeat`, `--parallel` over files | Per request, `duration < 1000` asserts | Asserts | Apache-2.0 |

### Getting `.http` requests into these tools

- **No converter exists.** Nothing turns `.http` into any of these tools' input.
- **k6's converters start from other formats:** [har-to-k6](https://grafana.com/docs/k6/latest/using-k6/test-authoring/create-tests-from-recordings/using-the-har-converter/) (0.14.17 on npm) and [@grafana/openapi-to-k6](https://www.npmjs.com/package/@grafana/openapi-to-k6) (0.4.1). `postman-to-k6` is **deprecated on npm** ("Package no longer supported").
- **One outside project is adding it.** A pull request to a third-party runner (deicon/httprunner) adds `.http` to k6 conversion. It was found in search results and not read.

### Export to which tool

| Target | Fit for CI smoke load | Cost to reqtuitui | Catch |
|---|---|---|---|
| **oha** | Good: rate, duration, latency correction, percentiles in JSON | Small. One request is resolved, then written as flags; the shape matches `curl_export`. | No built-in gate. The recipe needs `jq`. The schema doesn't say whether a 5xx counts toward `successRate`, so the gate also checks `statusCodeDistribution`. |
| Vegeta | Good: constant rate, JSON report | Small. Its targets format is close to `.http`. | Bodies only as `@file`, so inline bodies need a temporary file. No gate either. Last release 2025-10-31. |
| k6 | Best gate: thresholds and exit code 99 | Large. It means generating JavaScript and reproducing JetBrains handlers (`client.global`, `client.test`) in k6's API to keep chaining. | AGPL. A second scripting model next to the handlers. Its strengths (capacity tests) aren't the need. |
| Build it in | Best fit: one tool, same files, same env, own exit code | Medium (below), plus lasting care for load accuracy | See reason 3 above |

## 3. If it is built in: the minimum scope

Build this only if the oha export is adopted and found lacking. In that case, the smallest thing that meets CI smoke load is:

```text
reqtuitui load <file>#<name> --rate 50/s --duration 30s
               [--env ci] [--p95 300ms] [--p99 1s] [--max-errors 1%] [--json]
```

- **Scope: one request.** Its dependencies (login) are sent once first, as `send` does. Captures run once, not per request.
- **Model: open, fixed rate.** Each request is scheduled at `start + i/rate` and timed from its scheduled time, so a slow server can't hide its delay (oha's `--latency-correction`, k6's `constant-arrival-rate`). Concurrency is unbounded up to a cap. Hitting the cap is reported, because then the client, not the server, is the limit. There are no virtual users and no ramps.
- **Report:**
  - count, rate achieved, error rate by kind (transport, status ≥ 400), p50/p90/p95/p99/max.
  - text by default; one versioned JSON object with `--json`, like `send --json`.
- **Gate:** thresholds as data, `(metric, bound)` pairs. The exit code is 0 if all pass, 1 if one fails, and 2 if it could not start, matching `run` and `send`.
- **Shape (pure core, thin shell):**
  - The core is pure functions: the schedule, percentiles over recorded durations, threshold checks, and the report.
  - The shell owns the clock and the tokio tasks around the existing `HttpManager` (`src/engine.rs`).
  - Property tests check percentile laws (monotone in p, bounded by min and max) against a sort-based spec.
- **TUI: none at first.** A smoke check belongs in CI, not in the editor. If one is wanted later, the fitting precedent is resterm's `@profile`: run the selected request N times, then show percentiles and the change since the last run in the response pane. That is a separate, smaller feature.

Rough size: comparable to `reqtuitui send` (#40). Most of the request side already exists; the new code is the scheduler, statistics and report.

## 4. Next steps

1. Done: [#96](https://github.com/planktonsoft/reqtuitui/issues/96), `reqtuitui export oha`, with the README CI recipe.
2. Done: `reqtuitui load`, to section 3's scope (#42). The oha recipe stays in the README for teams that already run oha.
3. Open: a TUI profile of the selected request, after resterm's `@profile`, if one is asked for.
