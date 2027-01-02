//! JetBrains response handlers (`> {% ... %}`), run with the Boa JavaScript engine.
//!
//! The rule: a handler runs once its request's response has arrived, with that response
//! as `response` and the JetBrains `client` object. What it does comes back as data: the
//! changes it made to the global variables (`client.global`), in order, each
//! `client.test` with pass or fail, the lines it logged, and the error that stopped it, if
//! one did. A handler touches nothing else, so a broken one can only fail itself. Globals
//! come back as changes, not as a whole map, because two requests' handlers can run at
//! once: applying each one's changes keeps both, where a whole map would undo the other's.
//!
//! Supported API, the subset that captures and asserts need:
//! - `client.global.set(name, value)`, `get`, `isEmpty`, `clear`, `clearAll`; a list or an
//!   object keeps its structure (see [`crate::value_lists`]), any other value is kept as a
//!   string. One changed after `get` is kept only once it is `set` again.
//! - `request.iteration()` (from 0) and `request.templateValue(i)` when the request went out
//!   once per value of a list, and `request.variables.get(name)`.
//! - `client.test(name, fn)`: runs `fn`; it passes unless `fn` throws.
//! - `client.assert(condition, message)`: throws `message` when `condition` is false.
//! - `client.log(...)`.
//! - `response.status`, `response.body` (parsed when the type is JSON, else the text),
//!   `response.headers.valueOf(name)` / `valuesOf(name)`, `response.contentType.mimeType`
//!   / `charset`.

use boa_engine::{Context, JsResult, Source};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{ApiResponse, Handler};
use crate::stream;
use crate::value_lists::{Sent, Variables};
use crate::websocket::Direction;

/// The most times one loop may run: stops `while (true) {}` at once, as an error.
const LOOP_LIMIT: u64 = 1_000_000;
/// The deepest a handler's calls may nest.
const RECURSION_LIMIT: usize = 512;

/// What a handler did.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HandlerOutcome {
    /// The changes it made to the global variables, in order.
    pub changes: Vec<GlobalChange>,
    pub tests: Vec<TestResult>,
    pub logs: Vec<String>,
    /// Why the handler stopped early. Globals it set and tests it ran before that stand.
    #[serde(default)]
    pub error: Option<String>,
}

/// One change a handler made to the global variables.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum GlobalChange {
    Set { name: String, value: Value },
    Clear { name: String },
    ClearAll,
}

/// Makes `changes` to `globals`, in order.
pub fn apply(globals: &mut Variables, changes: &[GlobalChange]) {
    for change in changes {
        match change {
            GlobalChange::Set { name, value } => {
                globals.insert(name.clone(), value.clone());
            }
            GlobalChange::Clear { name } => {
                globals.remove(name);
            }
            GlobalChange::ClearAll => globals.clear(),
        }
    }
}

/// One `client.test`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TestResult {
    pub name: String,
    pub passed: bool,
    /// Why it failed.
    #[serde(default)]
    pub message: Option<String>,
}

impl HandlerOutcome {
    /// How many tests failed.
    pub fn failed(&self) -> usize {
        self.tests.iter().filter(|t| !t.passed).count()
    }
}

/// The response as the prelude reads it.
#[derive(Serialize)]
struct ResponseData<'a> {
    status: u16,
    headers: &'a [(String, String)],
    body: &'a str,
    /// The messages the server sent, for a WebSocket response; null otherwise.
    received: Option<Vec<&'a str>>,
    /// What `onEachLine` gets for each line, for a streamed response; null otherwise.
    lines: Option<Vec<serde_json::Value>>,
}

/// What `onEachLine` gets for each line of `response`, if it streamed.
fn lines(response: &ApiResponse) -> Option<Vec<serde_json::Value>> {
    let kind = stream::kind(response.content_type())?;
    let lines = stream::lines(&response.body);
    Some(
        lines
            .into_iter()
            .map(|line| stream::value(kind, line))
            .collect(),
    )
}

/// The texts of the messages the server sent in `response`'s conversation, if it had one.
fn received(response: &ApiResponse) -> Option<Vec<&str>> {
    let messages = response.messages.as_ref()?;
    let from_server = messages
        .iter()
        .filter(|message| message.direction == Direction::Received);
    Some(from_server.map(|message| message.text.as_str()).collect())
}

/// Defines `client` over `__globals`, recording into `__out`, which the runner defines
/// before it and reads back. Plain JavaScript, so the API lives in one place; pre-request
/// scripts share it.
pub(crate) const CLIENT: &str = r#"
// Lists and objects keep their structure; any other value is kept as its text.
const __kept = (value) =>
  Array.isArray(value) || Object.prototype.toString.call(value) === "[object Object]"
    ? value : String(value);
const client = {
  global: {
    set(name, value) {
      const [n, v] = [String(name), __kept(value)];
      __globals[n] = v;
      __out.changes.push({ op: "set", name: n, value: v });
    },
    get(name) {
      const value = __globals[String(name)];
      return value === undefined ? null : value;
    },
    isEmpty() { return Object.keys(__globals).length === 0; },
    clear(name) {
      delete __globals[String(name)];
      __out.changes.push({ op: "clear", name: String(name) });
    },
    clearAll() {
      for (const name of Object.keys(__globals)) delete __globals[name];
      __out.changes.push({ op: "clearAll" });
    },
  },
  test(name, fn) {
    try {
      fn();
      __out.tests.push({ name: String(name), passed: true });
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      __out.tests.push({ name: String(name), passed: false, message });
    }
  },
  assert(condition, message) {
    if (!condition) throw new Error(message === undefined ? "Assertion failed" : String(message));
  },
  log(...args) { __out.logs.push(args.map(String).join(" ")); },
};
"#;

/// Defines `response` from `__response`, which the runner puts before it.
const RESPONSE: &str = r#"
const response = (() => {
  const named = (name) =>
    __response.headers.filter(([n]) => n.toLowerCase() === String(name).toLowerCase())
      .map(([, value]) => value);
  const type = named("content-type")[0] || "";
  const [mimeType, ...params] = type.split(";").map((part) => part.trim());
  const charset = params.find((p) => p.toLowerCase().startsWith("charset="));
  let body = __response.body;
  if (__response.received !== null) {
    // The socket is closed when a handler runs, so the conversation is replayed to it:
    // each server message in order until it unsubscribes, then the end.
    body = {
      onEachMessage(fn) {
        let subscribed = true;
        const unsubscribe = () => { subscribed = false; };
        const output = () => {
          throw new Error("output() can't send: handlers run after the WebSocket closed");
        };
        for (const message of __response.received) {
          if (!subscribed) break;
          fn(message, unsubscribe, output);
        }
      },
      // The end comes after every message, so it waits for the script to finish.
      onTerminate(fn) { __terminated.push(fn); },
    };
  } else if (__response.lines !== null) {
    // A stream: each subscriber gets the lines in order, from when the script has run
    // (as they arrive after it), until it unsubscribes.
    body = {
      onEachLine(fn) {
        const subscriber = { fn, on: true };
        subscriber.off = () => { subscriber.on = false; };
        __subscribers.push(subscriber);
      },
    };
  } else if (/[/+]json$/i.test(mimeType)) {
    try { body = JSON.parse(body); } catch (_) { /* a broken JSON body stays text */ }
  }
  return {
    status: __response.status,
    body,
    headers: {
      valueOf(name) { const all = named(name); return all.length ? all[0] : null; },
      valuesOf(name) { return named(name); },
    },
    contentType: { mimeType, charset: charset ? charset.slice(8) : null },
  };
})();
"#;

/// Defines `request`, what was sent, from `__sent`, which the runner puts before it.
const REQUEST: &str = r#"
const request = {
  iteration() { return __sent.iteration; },
  templateValue(index) {
    const value = __sent.templates[index];
    return value === undefined ? null : value;
  },
  variables: {
    get(name) {
      const value = __sent.variables[String(name)];
      return value === undefined ? null : value;
    },
  },
};
"#;

/// Gives `line` to each subscriber still subscribed; whether any still is.
const FEED: &str = r#"
const __subscribers = [];
function __feed(line) {
  for (const subscriber of __subscribers) {
    if (subscriber.on) subscriber.fn(line, subscriber.off);
  }
  return __subscribers.some((subscriber) => subscriber.on);
}
"#;

/// What handlers run with besides the response: the globals, as `client.global` holds them
/// before the first runs, and what was sent.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Scope {
    pub globals: Variables,
    pub sent: Sent,
}

/// The prelude a handler runs after: `client` and `request` with `scope`, and `response`
/// from `data`.
fn setup(scope: &Scope, data: &ResponseData) -> String {
    // JSON is valid JavaScript, so the data goes in as literals.
    format!(
        "const __globals = {};\nconst __sent = {};\nconst __response = {};\n\
         const __out = {{ changes: [], tests: [], logs: [] }};\nconst __terminated = [];\n\
         {FEED}{CLIENT}{REQUEST}{RESPONSE}",
        json(&scope.globals),
        json(&scope.sent),
        json(data),
    )
}

/// Runs `script` for `response`, with `scope`.
pub fn run(script: &str, response: &ApiResponse, scope: &Scope) -> HandlerOutcome {
    let data = ResponseData {
        status: response.status_code,
        headers: &response.headers,
        body: &response.body,
        received: received(response),
        lines: lines(response),
    };
    // A new line first, so a closing `//` comment in the script can't swallow the calls.
    let script = format!(
        "{script}\nfor (const line of __response.lines || []) if (!__feed(line)) break;\n\
         for (const fn of __terminated) fn();"
    );
    match evaluate::<HandlerOutcome>(&setup(scope, &data), &script, |_| Ok(())) {
        Ok((outcome, error)) => HandlerOutcome { error, ..outcome },
        Err(e) => stopped(format!("handler {e}")),
    }
}

/// `value` as a JSON literal, which is also a JavaScript one.
pub(crate) fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("maps and lists of strings always serialize")
}

/// Runs `script` after `setup` in a fresh engine with the loop and recursion limits, after
/// `natives` adds its Rust functions: what the script left in `__out`, and the error that
/// stopped it, if one did. An error from `setup` or `natives` is a bug in our prelude, but
/// still reported, not a panic.
pub(crate) fn evaluate<T: DeserializeOwned>(
    setup: &str,
    script: &str,
    natives: impl FnOnce(&mut Context) -> JsResult<()>,
) -> Result<(T, Option<String>), String> {
    let mut context = engine();
    natives(&mut context)
        .and_then(|()| context.eval(Source::from_bytes(setup)).map(|_| ()))
        .map_err(|e| format!("setup failed: {e}"))?;
    let error = context
        .eval(Source::from_bytes(script))
        .err()
        .map(|e| e.to_string());
    let out = read_out(&mut context).map_err(|e| format!("results unreadable: {e}"))?;
    Ok((out, error))
}

/// A fresh engine with the loop and recursion limits.
fn engine() -> Context {
    let mut context = Context::default();
    context
        .runtime_limits_mut()
        .set_loop_iteration_limit(LOOP_LIMIT);
    context
        .runtime_limits_mut()
        .set_recursion_limit(RECURSION_LIMIT);
    context
}

/// Watches a stream's lines as they arrive for the moment its handlers are done with it:
/// they ran when the response began, and every one that subscribed with `onEachLine` has
/// unsubscribed. What they do here is thrown away; they run again once the stream has
/// ended, over all its lines, for what they did (see [`run_all`]).
pub struct LineWatch {
    context: Context,
    kind: stream::Kind,
}

impl LineWatch {
    /// Runs `scripts` for the start of `response` (its status and headers), with `scope`;
    /// none if it doesn't stream, or no script subscribed, as then nothing ends it early.
    pub fn start(scripts: &[String], response: &ApiResponse, scope: &Scope) -> Option<Self> {
        let kind = stream::kind(response.content_type())?;
        let data = ResponseData {
            status: response.status_code,
            headers: &response.headers,
            body: "",
            received: None,
            lines: Some(vec![]),
        };
        let mut context = engine();
        context
            .eval(Source::from_bytes(&setup(scope, &data)))
            .ok()?;
        for script in scripts {
            // Each in its own scope, as each runs alone once the stream has ended.
            let scoped = format!("{{\n{script}\n}}");
            if context.eval(Source::from_bytes(&scoped)).is_err() {
                return None;
            }
        }
        let mut watch = Self { context, kind };
        watch.subscribed().then_some(watch)
    }

    /// Gives `line` to the handlers: whether any of them still wants the next one. One that
    /// throws is done, as it stops there once the stream has ended too.
    pub fn line(&mut self, line: &str) -> bool {
        let call = format!("__feed({})", json(&stream::value(self.kind, line)));
        match self.context.eval(Source::from_bytes(&call)) {
            Ok(still) => still.as_boolean().unwrap_or(false),
            Err(_) => false,
        }
    }

    fn subscribed(&mut self) -> bool {
        let any = self
            .context
            .eval(Source::from_bytes("__subscribers.length > 0"));
        any.is_ok_and(|any| any.as_boolean() == Some(true))
    }
}

/// `__out`, as the script left it.
fn read_out<T: DeserializeOwned>(context: &mut Context) -> Result<T, String> {
    let json = context
        .eval(Source::from_bytes("JSON.stringify(__out)"))
        .map_err(|e| format!("stringify __out: {e}"))?;
    let text = json
        .as_string()
        .ok_or("__out did not stringify")?
        .to_std_string_escaped();
    serde_json::from_str(&text).map_err(|e| format!("read __out as results: {e}"))
}

/// Runs `handlers` in order, each seeing the globals the one before left; a handler in a
/// file is the script `read` gives for its path. A handler that stops with an error (one
/// whose file can't be read too) stops the rest, as they may need what it was to set.
pub fn run_all(
    handlers: &[Handler],
    read: &dyn Fn(&str) -> Result<String, String>,
    response: &ApiResponse,
    scope: &Scope,
) -> HandlerOutcome {
    let mut all = HandlerOutcome {
        changes: vec![],
        tests: vec![],
        logs: vec![],
        error: None,
    };
    let mut now = scope.clone();
    for handler in handlers {
        let next = match handler {
            Handler::Script(script) => run(script, response, &now),
            Handler::File(path) => match read(path) {
                Ok(script) => run(&script, response, &now),
                Err(why) => stopped(format!("handler file {path:?}: {why}")),
            },
        };
        apply(&mut now.globals, &next.changes);
        all.changes.extend(next.changes);
        all.tests.extend(next.tests);
        all.logs.extend(next.logs);
        if next.error.is_some() {
            all.error = next.error;
            break;
        }
    }
    all
}

/// The outcome of handlers that did not finish within `seconds`: nothing they did is used,
/// as they may still be running.
pub fn timed_out(seconds: u64) -> HandlerOutcome {
    stopped(format!(
        "did not finish within {seconds} s, so nothing it did is used"
    ))
}

/// The status line for `outcome`: its error, else its failed tests, else how many passed;
/// `None` when it ran no tests and stopped on no error.
pub fn summary(outcome: &HandlerOutcome) -> Option<String> {
    let total = outcome.tests.len();
    if let Some(error) = &outcome.error {
        let first = error.lines().next().unwrap_or_default();
        return Some(format!("❌ Response handler failed: {first}"));
    }
    match outcome.tests.iter().find(|t| !t.passed) {
        Some(test) => Some(format!(
            "❌ {} of {total} tests failed: {}{}",
            outcome.failed(),
            test.name,
            test.message
                .as_deref()
                .map(|m| format!(": {m}"))
                .unwrap_or_default()
        )),
        None if total == 1 => Some("✅ 1 test passed".into()),
        None if total > 0 => Some(format!("✅ {total} tests passed")),
        None => None,
    }
}

/// Whether `outcome` passed: it ended with no error and no failed test. Else why not.
pub fn passed(outcome: &HandlerOutcome) -> Result<(), String> {
    match outcome.error.is_some() || outcome.failed() > 0 {
        true => Err(summary(outcome).unwrap_or_default()),
        false => Ok(()),
    }
}

/// One row per test, then the error and the logs, for the response pane.
pub fn report(outcome: &HandlerOutcome) -> Vec<String> {
    let tests = outcome.tests.iter().map(|t| match (t.passed, &t.message) {
        (true, _) => format!("✅ {}", t.name),
        (false, Some(message)) => format!("❌ {}: {message}", t.name),
        (false, None) => format!("❌ {}", t.name),
    });
    let error = outcome
        .error
        .iter()
        .map(|e| format!("❌ Handler error: {}", e.lines().next().unwrap_or_default()));
    let logs = outcome.logs.iter().map(|l| format!("📝 {l}"));
    tests.chain(error).chain(logs).collect()
}

/// `outcome` with `logs`, the pre-request scripts' lines, before its own; an outcome of
/// those lines alone when the request has no handlers.
pub fn after_logs(logs: Vec<String>, outcome: Option<HandlerOutcome>) -> Option<HandlerOutcome> {
    if logs.is_empty() {
        return outcome;
    }
    let outcome = outcome.unwrap_or(HandlerOutcome {
        changes: vec![],
        tests: vec![],
        logs: vec![],
        error: None,
    });
    Some(HandlerOutcome {
        logs: logs.into_iter().chain(outcome.logs).collect(),
        ..outcome
    })
}

/// The outcome of a handler that did nothing before `error`.
pub fn stopped(error: String) -> HandlerOutcome {
    HandlerOutcome {
        changes: vec![],
        tests: vec![],
        logs: vec![],
        error: Some(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, content_type: &str, body: &str) -> ApiResponse {
        ApiResponse {
            stream: None,
            messages: None,
            status_code: status,
            headers: vec![
                ("content-type".into(), content_type.into()),
                ("X-Token".into(), "abc".into()),
                ("set-cookie".into(), "a=1".into()),
                ("Set-Cookie".into(), "b=2".into()),
            ],
            body: body.into(),
            duration_ms: 1,
            url: "http://h/".into(),
            raw: None,
        }
    }

    fn json(body: &str) -> ApiResponse {
        response(200, "application/json; charset=utf-8", body)
    }

    fn scope(globals: &Variables) -> Scope {
        Scope {
            globals: globals.clone(),
            ..Scope::default()
        }
    }

    fn none() -> Scope {
        Scope::default()
    }

    fn events(body: &str) -> ApiResponse {
        response(200, "text/event-stream", body)
    }

    #[test]
    fn on_each_line_gets_each_line_after_the_script_until_it_unsubscribes() {
        let script = r#"
            let seen = [];
            response.body.onEachLine((line, unsubscribe) => {
              seen.push(line);
              if (line === "stop") unsubscribe();
            });
            seen.push("after-call");
            // Never unsubscribes, so it hears every line, the first's last one included.
            response.body.onEachLine((line) => client.global.set("seen", seen.join("|")));
        "#;
        let out = run(script, &events(": hi\n\ndata: 1\nstop\nlater\n"), &none());
        assert_eq!(out.error, None);
        assert_eq!(
            after(&none().globals, &out)["seen"],
            "after-call|: hi||data: 1|stop"
        );
    }

    #[test]
    fn a_json_stream_gives_parsed_lines_and_tests_in_them_count() {
        let script = r#"
            response.body.onEachLine((line, unsubscribe) => {
              client.test(`line ${line.n}`, () => client.assert(line.n !== 2, "two"));
              if (typeof line === "string") client.global.set("text", line);
            });
        "#;
        let ndjson = response(
            200,
            "application/x-ndjson",
            "{\"n\":1}\n{\"n\":2}\nnot json",
        );
        let out = run(script, &ndjson, &none());
        assert_eq!(out.error, None);
        assert_eq!((out.tests.len(), out.failed()), (3, 1));
        assert_eq!(after(&none().globals, &out)["text"], "not json");
    }

    #[test]
    fn a_body_that_does_not_stream_has_no_on_each_line() {
        let script = "client.global.set('has', String(typeof response.body.onEachLine));";
        let plain = response(200, "text/plain", "a\nb");
        assert_eq!(
            after(&none().globals, &run(script, &plain, &none()))["has"],
            "undefined"
        );
    }

    fn watch(scripts: &[&str], response: &ApiResponse) -> Option<LineWatch> {
        let scripts: Vec<String> = scripts.iter().map(|s| s.to_string()).collect();
        LineWatch::start(&scripts, response, &none())
    }

    #[test]
    fn a_line_watch_ends_once_every_subscriber_has_unsubscribed() {
        let first = "response.body.onEachLine((l, u) => { if (l === 'a') u(); });";
        let second = "response.body.onEachLine((l, u) => { if (l === 'b') u(); });";
        let mut watch = watch(&[first, second], &events("")).expect("subscribed");
        assert!(watch.line("x"));
        assert!(watch.line("a"), "the second still wants lines");
        assert!(!watch.line("b"));
    }

    #[test]
    fn a_line_watch_ends_on_a_handler_that_throws() {
        let throws = "response.body.onEachLine((l) => { throw new Error('no'); });";
        let mut watch = watch(&[throws], &events("")).expect("subscribed");
        assert!(!watch.line("x"));
    }

    #[test]
    fn nothing_to_watch_without_a_stream_or_a_subscriber() {
        let subscribes = "response.body.onEachLine(() => {});";
        assert!(watch(&[subscribes], &json("{}")).is_none(), "not a stream");
        assert!(watch(&["client.log('hi');"], &events("")).is_none());
        assert!(watch(&["throw 1;"], &events("")).is_none());
        // Each runs in its own scope, as each does once the stream has ended.
        let both = [
            "const a = 1;",
            "const a = 2; response.body.onEachLine(() => {});",
        ];
        assert!(watch(&both, &events("")).is_some());
    }

    /// `before` with `out`'s changes made.
    fn after(before: &Variables, out: &HandlerOutcome) -> Variables {
        let mut globals = before.clone();
        apply(&mut globals, &out.changes);
        globals
    }

    /// A WebSocket response that sent `hi`, then received each of `received`.
    fn conversation(received: &[&str]) -> ApiResponse {
        use crate::websocket::Message;
        let sent = Message::new(Direction::Sent, "hi");
        let back = received
            .iter()
            .map(|text| Message::new(Direction::Received, *text));
        ApiResponse {
            messages: Some(std::iter::once(sent).chain(back).collect()),
            ..response(101, "application/json", "> hi")
        }
    }

    #[test]
    fn the_end_comes_after_every_message_whichever_is_registered_first() {
        let script = r#"
            const seen = [];
            response.body.onTerminate(() => seen.push("end"));
            response.body.onEachMessage((message) => seen.push(message));
            response.body.onTerminate(() => client.global.set("seen", seen.join("|")));
            // a closing comment"#;
        let out = run(script, &conversation(&["a", "b"]), &none());
        assert_eq!(out.error, None);
        assert_eq!(
            after(&none().globals, &out),
            Variables::from([("seen".into(), "a|b|end".into())])
        );
    }

    #[test]
    fn on_each_message_sees_the_server_messages_until_it_unsubscribes() {
        let script = r#"
            const seen = [];
            response.body.onEachMessage((message, unsubscribe) => {
                seen.push(message);
                if (JSON.parse(message).last) unsubscribe();
            });
            response.body.onTerminate(() => client.global.set("seen", seen.join("|")));
            client.test("upgraded", () => client.assert(response.status === 101));
        "#;
        let out = run(
            script,
            &conversation(&["{\"n\":1}", "{\"last\":true}", "after"]),
            &none(),
        );
        assert_eq!(out.error, None);
        assert_eq!(out.failed(), 0);
        assert_eq!(
            after(&none().globals, &out),
            Variables::from([("seen".into(), "{\"n\":1}|{\"last\":true}".into())])
        );
    }

    #[test]
    fn on_each_message_cannot_send_into_a_closed_socket() {
        let script = "response.body.onEachMessage((m, u, output) => output('more'));";
        let out = run(script, &conversation(&["one"]), &none());
        assert!(
            out.error
                .as_deref()
                .is_some_and(|e| e.contains("output() can't send")),
            "{:?}",
            out.error
        );
        let silent = run(script, &conversation(&[]), &none());
        assert_eq!(silent.error, None);
    }

    #[test]
    fn an_http_response_body_has_no_message_hooks() {
        let out = run(
            "client.assert(response.body.onEachMessage === undefined);",
            &json("{}"),
            &none(),
        );
        assert_eq!(out.error, None);
    }

    #[test]
    fn a_handler_captures_from_the_body_and_headers_into_globals() {
        let script = r#"
            client.global.set("token", response.body.auth.token);
            client.global.set("id", response.body.items[1].id);
            client.global.set("header", response.headers.valueOf("x-token"));
        "#;
        let out = run(
            script,
            &json(r#"{"auth":{"token":"t-1"},"items":[{"id":1},{"id":2}]}"#),
            &none(),
        );
        assert_eq!(out.error, None);
        assert_eq!(
            after(&none().globals, &out),
            Variables::from([
                ("token".into(), "t-1".into()),
                ("id".into(), "2".into()),
                ("header".into(), "abc".into()),
            ])
        );
    }

    #[test]
    fn globals_set_before_are_kept_read_and_cleared() {
        let before = Variables::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        let script = r#"
            client.global.set("c", client.global.get("a") + "!");
            client.global.clear("b");
            client.log(client.global.get("missing"), client.global.isEmpty());
        "#;
        let out = run(script, &json("{}"), &scope(&before));
        assert_eq!(
            after(&before, &out),
            Variables::from([("a".into(), "1".into()), ("c".into(), "1!".into())])
        );
        assert_eq!(out.logs, ["null false"]);
        let cleared = run(
            "client.global.clearAll(); client.log(client.global.isEmpty())",
            &json("{}"),
            &scope(&before),
        );
        assert!(after(&before, &cleared).is_empty());
        assert_eq!(
            after(&Variables::from([("new".into(), "x".into())]), &cleared),
            Variables::new(),
            "clearAll also clears what others set meanwhile"
        );
        assert_eq!(cleared.logs, ["true"]);
    }

    #[test]
    fn lists_and_objects_keep_their_structure_and_other_values_are_text() {
        let script = r#"
            const ids = [1];
            client.global.set("ids", ids);
            ids.push(2);
            client.global.set("body", response.body);
            client.global.set("n", 5);
            client.global.set("none", null);
            client.global.set("when", new Date(0));
            client.log(client.global.get("ids").length, client.global.get("before")[0].a);
        "#;
        let before = Variables::from([("before".into(), serde_json::json!([{"a": "b"}]))]);
        let out = run(script, &json(r#"{"id":1}"#), &scope(&before));
        let set = after(&Variables::new(), &out);
        assert_eq!(set["ids"], serde_json::json!([1, 2]));
        assert_eq!(set["body"], serde_json::json!({"id": 1}));
        assert_eq!(set["n"], "5");
        assert_eq!(set["none"], "null");
        assert!(set["when"].as_str().unwrap().contains("1970"), "{set:?}");
        assert_eq!(out.logs, ["2 b"]);
    }

    #[test]
    fn a_handler_reads_which_send_of_a_list_it_answers() {
        let script = r#"client.log(JSON.stringify([
            request.iteration(), request.templateValue(0), request.templateValue(1),
            request.templateValue(9), request.variables.get("k"), request.variables.get("x"),
        ]))"#;
        let sent = Sent {
            iteration: Some(1),
            templates: vec![Value::Null, "bob".into()],
            variables: Variables::from([("k".into(), serde_json::json!([7, 8]))]),
        };
        let scope = Scope {
            sent,
            ..Scope::default()
        };
        let handlers = [
            Handler::Script(script.into()),
            Handler::Script(script.into()),
        ];
        let out = run_all(&handlers, &|_| Err(String::new()), &json("{}"), &scope);
        let want = r#"[1,null,"bob",null,[7,8],null]"#;
        assert_eq!(out.logs, [want, want]);
        let none = run(script, &json("{}"), &none());
        assert_eq!(none.logs, ["[null,null,null,null,null,null]"]);
    }

    #[test]
    fn tests_pass_or_fail_with_their_message() {
        let script = r#"
            client.test("status is 200", () => client.assert(response.status === 200, "got " + response.status));
            client.test("has token", function () { client.assert(response.body.token, "no token"); });
            client.test("throws plainly", () => { throw "plain"; });
            client.test("bare assert", () => client.assert(false));
        "#;
        let out = run(script, &json(r#"{"id":1}"#), &none());
        let got: Vec<_> = out
            .tests
            .iter()
            .map(|t| (t.name.as_str(), t.passed, t.message.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("status is 200", true, None),
                ("has token", false, Some("no token")),
                ("throws plainly", false, Some("plain")),
                ("bare assert", false, Some("Assertion failed")),
            ]
        );
        assert_eq!((out.failed(), out.error), (3, None));
    }

    #[test]
    fn a_body_that_is_not_json_is_text_and_headers_read_without_case() {
        let script = r#"
            client.log(typeof response.body, response.body);
            client.log(response.headers.valuesOf("SET-COOKIE").join("|"));
            client.log(response.headers.valueOf("nope"));
            client.log(response.contentType.mimeType, response.contentType.charset);
        "#;
        let out = run(script, &response(500, "text/plain", "oops"), &none());
        assert_eq!(
            out.logs,
            ["string oops", "a=1|b=2", "null", "text/plain null"]
        );
        let broken = run(
            "client.log(typeof response.body)",
            &json("{not json"),
            &none(),
        );
        assert_eq!(broken.logs, ["string"]);
        let typed = run(
            "client.log(response.contentType.charset, typeof response.body)",
            &response(200, "application/problem+json; charset=UTF-8", "{}"),
            &none(),
        );
        assert_eq!(typed.logs, ["UTF-8 object"]);
    }

    #[test]
    fn an_error_stops_the_handler_but_keeps_what_it_did_before() {
        let script = r#"
            client.global.set("early", "yes");
            client.test("ran", () => {});
            response.body.missing.field;
            client.global.set("late", "no");
        "#;
        let out = run(script, &json("{}"), &none());
        let error = out.error.clone().unwrap();
        assert!(error.contains("TypeError"), "{error}");
        assert_eq!(
            after(&none().globals, &out),
            Variables::from([("early".into(), "yes".into())])
        );
        assert_eq!(out.tests.len(), 1);

        let syntax = run("client.global.set(", &json("{}"), &none());
        assert!(syntax.error.unwrap().contains("SyntaxError"));
    }

    #[test]
    fn handlers_run_in_order_and_an_error_stops_the_rest() {
        let handlers = [
            Handler::Script("client.global.set('a', '1')".into()),
            Handler::Script(
                "client.global.set('b', client.global.get('a') + '2'); client.test('t', () => {})"
                    .into(),
            ),
            Handler::File("./check.js".into()),
            Handler::File("./gone.js".into()),
            Handler::Script("client.global.set('never', 'x')".into()),
        ];
        let read = |path: &str| match path {
            "./check.js" => Ok("client.global.set('c', client.global.get('b') + '3')".into()),
            _ => Err("read: No such file".to_string()),
        };
        let out = run_all(&handlers, &read, &json("{}"), &none());
        assert_eq!(
            after(&none().globals, &out),
            Variables::from([
                ("a".into(), "1".into()),
                ("b".into(), "12".into()),
                ("c".into(), "123".into())
            ]),
            "a handler in a file runs in its place, seeing what the ones before set"
        );
        assert_eq!(out.tests.len(), 1);
        assert_eq!(
            out.error.as_deref(),
            Some("handler file \"./gone.js\": read: No such file")
        );
        let clean = run_all(&handlers[..2], &read, &json("{}"), &none());
        assert_eq!((clean.error, clean.tests.len()), (None, 1));
    }

    #[test]
    fn the_status_line_and_pane_report_errors_then_failures_then_passes() {
        let test = |name: &str, passed: bool, message: Option<&str>| TestResult {
            name: name.into(),
            passed,
            message: message.map(Into::into),
        };
        let mut out = HandlerOutcome {
            changes: vec![],
            tests: vec![
                test("ok", true, None),
                test("token", false, Some("no token")),
                test("bare", false, None),
            ],
            logs: vec!["hi".into()],
            error: None,
        };
        assert_eq!(
            summary(&out).unwrap(),
            "❌ 2 of 3 tests failed: token: no token"
        );
        assert_eq!(
            report(&out),
            ["✅ ok", "❌ token: no token", "❌ bare", "📝 hi"]
        );
        out.error = Some("TypeError: x\n    at <main>".into());
        assert_eq!(
            summary(&out).unwrap(),
            "❌ Response handler failed: TypeError: x"
        );
        assert_eq!(report(&out)[3], "❌ Handler error: TypeError: x");
        out.error = None;
        out.tests = vec![test("ok", true, None)];
        assert_eq!(summary(&out).unwrap(), "✅ 1 test passed");
        out.tests.push(test("also", true, None));
        assert_eq!(summary(&out).unwrap(), "✅ 2 tests passed");
        out.tests.clear();
        assert_eq!(summary(&out), None);
        let late = timed_out(10);
        assert_eq!(
            (late.error.as_deref(), late.changes.len()),
            (
                Some("did not finish within 10 s, so nothing it did is used"),
                0
            )
        );
        let first_failed = HandlerOutcome {
            tests: vec![test("only", false, None)],
            ..late
        };
        assert_eq!(
            summary(&HandlerOutcome {
                error: None,
                ..first_failed
            })
            .unwrap(),
            "❌ 1 of 1 tests failed: only"
        );
    }

    /// `script`'s run, or a failure if it runs on: a handler with no limits never ends.
    fn bounded(script: &'static str) -> HandlerOutcome {
        let (done, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(run(script, &json("{}"), &none())));
        let limit = std::time::Duration::from_secs(10);
        outcome.recv_timeout(limit).expect("the handler ran on")
    }

    #[test]
    fn a_runaway_handler_stops_with_an_error() {
        for script in ["while (true) {}", "function f() { return f(); } f();"] {
            let out = bounded(script);
            assert!(out.error.is_some(), "{script}");
        }
        let in_a_test = bounded("client.test('loops', () => { for (;;) {} })");
        // The limit can't be caught by the test's own `try`: the whole handler stops.
        let error = in_a_test.error.unwrap();
        assert!(error.starts_with("RuntimeLimitError"), "{error}");
        assert!(in_a_test.tests.is_empty());
    }

    #[test]
    fn an_outcome_passes_with_no_error_and_no_failed_test() {
        let outcome = |error: Option<&str>, passed: bool| HandlerOutcome {
            changes: vec![],
            tests: vec![TestResult {
                name: "t".into(),
                passed,
                message: None,
            }],
            logs: vec![],
            error: error.map(str::to_string),
        };
        assert_eq!(super::passed(&outcome(None, true)), Ok(()));
        assert_eq!(
            super::passed(&outcome(None, false)),
            Err("❌ 1 of 1 tests failed: t".into())
        );
        assert_eq!(
            super::passed(&outcome(Some("boom"), true)),
            Err("❌ Response handler failed: boom".into())
        );
    }
}
