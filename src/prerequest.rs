//! JetBrains pre-request scripts (`< {% ... %}` above a request line), run with the Boa
//! JavaScript engine before each send.
//!
//! The rule: a request's pre-request scripts run in order, just before it goes out, each
//! seeing the request as written and as filled in so far, the environment, the global
//! variables and the request variables the scripts before it set. What they do comes back
//! as data: the request variables they set (`request.variables.set`), the changes they made
//! to the globals, the lines they logged, and the error that stopped them, if one did. A
//! request variable fills `{{name}}` in its own request only, ahead of a global of that
//! name, which is ahead of the environment's. A script that fails stops its request, so
//! what it set before the error is dropped: a request half-prepared would go out wrong.
//!
//! Supported API, the subset that computing and signing a request needs:
//! - `request.variables.set(name, value)` / `get(name)`; a list or an object keeps its
//!   structure (see [`crate::value_lists`]), any other value is kept as a string.
//! - `request.iteration()`: which send of a list this is, from 0.
//! - `request.environment.get(name)`: the environment's value, `null` when it has none.
//! - `request.method`; `request.url.getRaw()` / `tryGetSubstituted()`;
//!   `request.headers.all()` / `findByName(name)`, each header with `name`,
//!   `getRawValue()` and `tryGetSubstitutedValue()`; `request.body.getRaw()` /
//!   `tryGetSubstituted()` (`null` without a body). "Substituted" is filled with the
//!   globals, request variables of earlier responses and the environment, as far as they go.
//! - `client.global`, `client.assert` and `client.log`, as response handlers have them.
//! - `crypto.md5()`, `sha1()`, `sha256()`, `sha384()`, `sha512()` and
//!   `crypto.hmac.<same>().withTextSecret(s)` / `withHexSecret` / `withBase64Secret`,
//!   each with `updateWithText` / `updateWithHex` / `updateWithBase64` and
//!   `digest().toHex()` / `toBase64(urlSafe)` (see [`crate::digest`]).

use std::collections::BTreeMap;

use boa_engine::{Context, JsNativeError, JsResult, JsString, JsValue, NativeFunction, js_string};
use serde::{Deserialize, Serialize};

use crate::digest::{self, Order};
use crate::handler::{self, CLIENT, GlobalChange};
use crate::models::{ApiRequest, ApiResponse, Environment, Handler};
use crate::parser::TemplateParser;
use crate::value_lists::Variables;
use crate::variables;

/// What a pre-request script sees of its request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Seen {
    method: String,
    url: Text,
    /// `(name, raw value, substituted value)`, by name.
    headers: Vec<(String, String, String)>,
    body: Option<Text>,
    environment: Variables,
    /// Which send of a list this is, from 0.
    iteration: usize,
}

/// A part of the request as written and as filled in so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Text {
    raw: String,
    substituted: String,
}

/// What `request` shows its scripts before its send `iteration` (from 0), with `substitute`
/// filling in what it can, under `env`.
pub fn seen(
    request: &ApiRequest,
    substitute: &dyn Fn(&str) -> String,
    env: Option<&Environment>,
    iteration: usize,
) -> Seen {
    let text = |raw: &str| Text {
        raw: raw.to_string(),
        substituted: substitute(raw),
    };
    let mut headers: Vec<_> = request
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone(), substitute(value)))
        .collect();
    headers.sort();
    let plain = (env.iter().flat_map(|env| &env.variables))
        .filter(|v| v.enabled)
        .map(|v| (v.key.clone(), v.value.clone().into()));
    let structured = (env.iter().flat_map(|env| &env.structured))
        .map(|(name, held)| (name.clone(), held.value.clone()));
    let environment = plain.chain(structured).collect();
    Seen {
        method: format!("{:?}", request.method),
        url: text(&request.url),
        headers,
        body: request.body.content.as_deref().map(text),
        environment,
        iteration,
    }
}

/// `text` filled in for send `at` as far as `names`, request variables of earlier responses
/// (`response_of`) and `env` go: what `tryGetSubstituted` gives. A request variable that
/// can't be read leaves the text as written, as the script may be what makes it readable.
pub fn substitute(
    text: &str,
    names: &Variables,
    at: usize,
    response_of: &dyn Fn(&str) -> Result<ApiResponse, String>,
    env: Option<&Environment>,
) -> String {
    let filled = variables::fill(text, names, at, response_of).unwrap_or_else(|_| text.to_string());
    TemplateParser::new().parse_string(&filled, env)
}

/// What a request's pre-request scripts did.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Outcome {
    /// The request variables set, by name.
    pub variables: Variables,
    /// The changes made to the global variables, in order.
    pub changes: Vec<GlobalChange>,
    pub logs: Vec<String>,
    /// Why the scripts stopped; then `variables` and `changes` are empty.
    #[serde(default)]
    pub error: Option<String>,
}

impl Outcome {
    /// The outcome of a request with no scripts.
    pub fn none() -> Self {
        Outcome {
            variables: BTreeMap::new(),
            changes: vec![],
            logs: vec![],
            error: None,
        }
    }

    /// This outcome, or why its request can't be sent.
    pub fn checked(self) -> Result<Self, String> {
        match self.error {
            // The engine's error goes on with a stack trace; its first line says why.
            Some(error) => Err(format!(
                "pre-request script failed: {}",
                error.lines().next().unwrap_or_default()
            )),
            None => Ok(self),
        }
    }

    /// The outcome of scripts that did nothing before `error`.
    pub fn stopped(error: String) -> Self {
        Outcome {
            error: Some(error),
            ..Outcome::none()
        }
    }

    /// The names that fill the request's `{{name}}`s ahead of the environment: the request
    /// variables the scripts set, over its file's `in_place` variables, over `globals` after
    /// the scripts' changes, over `env`'s lists and objects.
    pub fn names(
        &self,
        globals: &Variables,
        in_place: &crate::in_place::InPlace,
        env: Option<&Environment>,
    ) -> Variables {
        let mut globals = globals.clone();
        handler::apply(&mut globals, &self.changes);
        crate::in_place::names(&globals, in_place, &self.variables, env)
    }
}

/// Defines `request` from `__seen`, which the runner puts before it, recording request
/// variables into `__out`.
const REQUEST: &str = r#"
const request = (() => {
  const header = ([name, raw, substituted]) =>
    ({ name, getRawValue() { return raw; }, tryGetSubstitutedValue() { return substituted; } });
  const body = __seen.body;
  return {
    method: __seen.method,
    iteration() { return __seen.iteration; },
    url: { getRaw() { return __seen.url.raw; }, tryGetSubstituted() { return __seen.url.substituted; } },
    headers: {
      all() { return __seen.headers.map(header); },
      findByName(name) {
        const found = __seen.headers.find(([n]) => n.toLowerCase() === String(name).toLowerCase());
        return found ? header(found) : null;
      },
    },
    body: {
      getRaw() { return body ? body.raw : null; },
      tryGetSubstituted() { return body ? body.substituted : null; },
    },
    environment: {
      get(name) { const value = __seen.environment[String(name)]; return value === undefined ? null : value; },
    },
    variables: {
      set(name, value) { __out.variables[String(name)] = __kept(value); },
      get(name) { const value = __out.variables[String(name)]; return value === undefined ? null : value; },
    },
  };
})();
"#;

/// Defines `crypto` over the native `__digest`, which takes and gives JSON (see
/// [`digest::Order`] and [`digest::Digested`]).
const CRYPTO: &str = r#"
const crypto = (() => {
  const hasher = (algorithm, secret) => {
    const parts = [];
    const self = {
      updateWithText(text) { parts.push(["text", String(text)]); return self; },
      updateWithHex(hex) { parts.push(["hex", String(hex)]); return self; },
      updateWithBase64(base64) { parts.push(["base64", String(base64)]); return self; },
      digest() {
        const done = JSON.parse(__digest(JSON.stringify({ algorithm, parts, secret })));
        return { toHex() { return done.hex; }, toBase64(urlSafe) { return urlSafe ? done.base64url : done.base64; } };
      },
    };
    return self;
  };
  const crypto = { hmac: {} };
  for (const algorithm of ["md5", "sha1", "sha256", "sha384", "sha512"]) {
    crypto[algorithm] = () => hasher(algorithm, null);
    crypto.hmac[algorithm] = () => ({
      withTextSecret(secret) { return hasher(algorithm, ["text", String(secret)]); },
      withHexSecret(secret) { return hasher(algorithm, ["hex", String(secret)]); },
      withBase64Secret(secret) { return hasher(algorithm, ["base64", String(secret)]); },
    });
  }
  return crypto;
})();
"#;

/// Runs `script` for `seen`, with `variables` and `globals` as they are before it.
pub fn run(script: &str, seen: &Seen, variables: &Variables, globals: &Variables) -> Outcome {
    // `client.test` belongs to response handlers: here it would report to nobody.
    let setup = format!(
        "const __globals = {};\nconst __seen = {};\n\
         const __out = {{ variables: {}, changes: [], logs: [] }};\n\
         {CLIENT}delete client.test;\n{REQUEST}{CRYPTO}",
        handler::json(globals),
        handler::json(seen),
        handler::json(variables),
    );
    match handler::evaluate::<Outcome>(&setup, script, add_digest) {
        Ok((outcome, error)) => Outcome { error, ..outcome },
        Err(e) => Outcome::stopped(format!("pre-request script {e}")),
    }
}

/// Adds `__digest` to `context`.
fn add_digest(context: &mut Context) -> JsResult<()> {
    context.register_global_callable(
        js_string!("__digest"),
        1,
        NativeFunction::from_fn_ptr(native_digest),
    )
}

/// `__digest(orderJson)`: the digest as JSON, or a thrown error saying why there is none.
fn native_digest(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let order = args
        .first()
        .cloned()
        .unwrap_or_default()
        .to_string(context)?
        .to_std_string_escaped();
    let order: Order = serde_json::from_str(&order)
        .map_err(|e| JsNativeError::typ().with_message(format!("crypto: {e}")))?;
    let done = digest::digest(&order)
        .map_err(|e| JsNativeError::error().with_message(format!("crypto: {e}")))?;
    Ok(JsValue::from(JsString::from(handler::json(&done).as_str())))
}

/// Runs `scripts` in order, each seeing the request variables and globals the ones before
/// left; a script in a file is the text `read` gives for its path. The first that fails
/// (or whose file can't be read) stops the rest, and its error drops what they all set.
pub fn run_all(
    scripts: &[Handler],
    read: &dyn Fn(&str) -> Result<String, String>,
    seen: &Seen,
    globals: &Variables,
) -> Outcome {
    let mut all = Outcome::none();
    let mut now = globals.clone();
    for script in scripts {
        let next = match script {
            Handler::Script(script) => run(script, seen, &all.variables, &now),
            Handler::File(path) => match read(path) {
                Ok(text) => run(&text, seen, &all.variables, &now),
                Err(why) => Outcome::stopped(format!("pre-request script file {path:?}: {why}")),
            },
        };
        all.logs.extend(next.logs);
        if let Some(error) = next.error {
            return Outcome {
                logs: all.logs,
                ..Outcome::stopped(error)
            };
        }
        handler::apply(&mut now, &next.changes);
        all.changes.extend(next.changes);
        all.variables = next.variables;
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, EnvVariable, HttpMethod, RequestBody};
    use proptest::prelude::*;

    fn request() -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "r".into(),
            name: "sign".into(),
            url: "{{base}}/orders?n={{n}}".into(),
            method: HttpMethod::POST,
            headers: [("X-Key".to_string(), "{{key}}".to_string())].into(),
            body: RequestBody {
                body_type: BodyType::RawJson,
                content: Some("{\"n\": {{n}}}".into()),
            },
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        }
    }

    fn env() -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "e".into(),
            name: "dev".into(),
            variables: [
                ("base", "http://h", true),
                ("secret", "s3", true),
                ("off", "x", false),
            ]
            .map(|(key, value, enabled)| EnvVariable {
                key: key.into(),
                value: value.into(),
                enabled,
                private: false,
            })
            .into(),
            accept_invalid_certs: false,
            auth: Default::default(),
        }
    }

    /// The request as seen with `{{base}}` filled in, as the environment would.
    fn seen_of(request: &ApiRequest) -> Seen {
        seen(
            request,
            &|text| text.replace("{{base}}", "http://h"),
            Some(&env()),
            0,
        )
    }

    fn globals(pairs: &[(&str, &str)]) -> Variables {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), (*v).into()))
            .collect()
    }

    fn ran(script: &str) -> Outcome {
        run(
            script,
            &seen_of(&request()),
            &BTreeMap::new(),
            &globals(&[("g", "1")]),
        )
    }

    /// What `script` logs, or its error.
    fn logged(script: &str) -> Vec<String> {
        let outcome = ran(script);
        assert_eq!(outcome.error, None, "{script}");
        outcome.logs
    }

    #[test]
    fn a_script_reads_the_request_as_written_and_as_filled_in() {
        assert_eq!(
            logged(
                "client.log(request.method, request.url.getRaw(), request.url.tryGetSubstituted());
                 client.log(request.body.getRaw(), request.body.tryGetSubstituted());
                 const h = request.headers.findByName('x-key');
                 client.log(h.name, h.getRawValue(), h.tryGetSubstitutedValue());
                 client.log(request.headers.all().length, request.headers.findByName('nope'));"
            ),
            [
                "POST {{base}}/orders?n={{n}} http://h/orders?n={{n}}",
                "{\"n\": {{n}}} {\"n\": {{n}}}",
                "X-Key {{key}} {{key}}",
                "1 null",
            ]
        );
        let mut bodiless = request();
        bodiless.body.content = None;
        let outcome = run(
            "client.log(request.body.getRaw(), request.body.tryGetSubstituted())",
            &seen_of(&bodiless),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert_eq!(outcome.logs, ["null null"]);
    }

    #[test]
    fn substituting_fills_globals_request_variables_and_the_environment_as_far_as_they_go() {
        let login = ApiResponse {
            stream: None,
            messages: None,
            status_code: 200,
            headers: vec![],
            body: "{\"t\": \"tok\"}".into(),
            duration_ms: 1,
            url: "http://h/login".into(),
            raw: None,
        };
        let response_of = |name: &str| match name {
            "login" => Ok(login.clone()),
            _ => Err("no such request".to_string()),
        };
        let g = globals(&[("n", "7")]);
        assert_eq!(
            substitute(
                "{{base}}/{{n}}/{{login.response.body.$.t}}/{{x}}",
                &g,
                0,
                &response_of,
                Some(&env())
            ),
            "http://h/7/tok/{{x}}"
        );
        assert_eq!(
            substitute(
                "{{base}}/{{n}}/{{other.response.body.*}}",
                &g,
                0,
                &response_of,
                Some(&env())
            ),
            "http://h/{{n}}/{{other.response.body.*}}"
        );
    }

    #[test]
    fn a_script_reads_enabled_environment_values() {
        assert_eq!(
            logged("client.log(request.environment.get('secret'), request.environment.get('off'))"),
            ["s3 null"]
        );
        let none = seen(&request(), &|t| t.to_string(), None, 0);
        assert!(none.environment.is_empty());
    }

    #[test]
    fn request_variables_and_global_changes_come_back_as_data() {
        let outcome = ran(
            "request.variables.set('n', 7);
             client.log(request.variables.get('n'), request.variables.get('m'), client.global.get('g'));
             client.global.set('token', 'abc');
             client.global.clear('g');",
        );
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.variables, globals(&[("n", "7")]));
        assert_eq!(
            outcome.changes,
            [
                GlobalChange::Set {
                    name: "token".into(),
                    value: "abc".into()
                },
                GlobalChange::Clear { name: "g".into() },
            ]
        );
        assert_eq!(outcome.logs, ["7 null 1"]);
    }

    #[test]
    fn a_script_sets_and_reads_lists_and_knows_which_send_it_is_for() {
        let mut env = env();
        let held = crate::models::Structured {
            value: serde_json::json!(["ada"]),
            private: false,
        };
        env.structured.insert("names".into(), held);
        let seen = seen(&request(), &|t| t.to_string(), Some(&env), 2);
        let scripts = [
            "request.variables.set('ids', [1, {a: 2}]);",
            "client.log(request.variables.get('ids')[1].a, request.environment.get('names')[0], request.iteration());",
        ]
        .map(|script| Handler::Script(script.into()));
        let none = Variables::new();
        let outcome = run_all(&scripts, &|_| Err(String::new()), &seen, &none);
        assert_eq!(outcome.logs, ["2 ada 2"]);
        let names = outcome.names(&none, &vec![], Some(&env));
        assert_eq!(names["ids"], serde_json::json!([1, {"a": 2}]));
        assert_eq!(names["names"], serde_json::json!(["ada"]));
        assert_eq!(
            names.len(),
            2,
            "plain values are the engine's to fill: {names:?}"
        );
    }

    #[test]
    fn request_variables_beat_globals_which_the_scripts_changed() {
        let outcome = ran(
            "request.variables.set('a', 'script'); client.global.set('b', 'set'); client.global.set('a', 'global');",
        );
        let before = globals(&[("a", "old"), ("b", "old"), ("c", "kept")]);
        assert_eq!(
            outcome.names(&before, &vec![], None),
            globals(&[("a", "script"), ("b", "set"), ("c", "kept")])
        );
    }

    #[test]
    fn crypto_hashes_and_signs_as_the_digest_module_does() {
        assert_eq!(
            logged(
                "client.log(crypto.sha256().updateWithText('a').updateWithText('bc').digest().toHex());
                 client.log(crypto.hmac.sha256().withTextSecret('Jefe').updateWithText('what do ya want for nothing?').digest().toHex());
                 client.log(crypto.md5().updateWithHex('').digest().toBase64());
                 client.log(crypto.sha1().updateWithBase64('AA==').digest().toBase64(true));
                 client.log(crypto.hmac.sha1().withHexSecret('4a656665').updateWithText('x').digest().toHex()
                   === crypto.hmac.sha1().withBase64Secret('SmVmZQ==').updateWithText('x').digest().toHex());
                 client.log(typeof crypto.sha384, typeof crypto.hmac.sha512, typeof crypto.hmac.md5);"
            ),
            [
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
                "1B2M2Y8AsgTpgAmY7PhCfg==",
                "W6k8nbDP-T9StSHXQg5D9u2ieE8=",
                "true",
                "function function function",
            ]
        );
    }

    #[test]
    fn bad_crypto_input_stops_the_script_saying_why() {
        let error = ran("crypto.md5().updateWithHex('xyz').digest()")
            .error
            .unwrap();
        assert!(error.contains("crypto: \"xyz\" is not hex"), "{error}");
        let error = ran("__digest('not json')").error.unwrap();
        assert!(error.contains("crypto: expected"), "{error}");
        let error = ran("__digest()").error.unwrap();
        assert!(error.contains("crypto: expected"), "{error}");
    }

    #[test]
    fn client_test_is_for_response_handlers_only() {
        let error = ran("client.test('t', () => {})").error.unwrap();
        assert!(error.contains("not a callable function"), "{error}");
    }

    #[test]
    fn scripts_run_in_order_and_a_failure_drops_what_they_set() {
        let scripts = [
            Handler::Script("request.variables.set('a', 1); client.global.set('g', 2); client.log('one')".into()),
            Handler::Script("client.log(request.variables.get('a'), client.global.get('g')); request.variables.set('b', 3)".into()),
        ];
        let seen = seen_of(&request());
        let no_files = |_: &str| Err::<String, _>("no files here".to_string());
        let both = run_all(&scripts, &no_files, &seen, &BTreeMap::new());
        assert_eq!(both.error, None);
        assert_eq!(both.variables, globals(&[("a", "1"), ("b", "3")]));
        assert_eq!(both.logs, ["one", "1 2"]);
        assert_eq!(both.changes.len(), 1);

        let failing = [
            scripts[0].clone(),
            Handler::Script("client.log('two'); throw new Error('no key')".into()),
            Handler::Script("client.log('never')".into()),
        ];
        let failed = run_all(&failing, &no_files, &seen, &BTreeMap::new());
        assert_eq!(failed.logs, ["one", "two"]);
        assert!(failed.error.unwrap().contains("no key"));
        assert!(failed.variables.is_empty() && failed.changes.is_empty());

        let read = |path: &str| match path {
            "./sign.js" => Ok("request.variables.set('s', request.variables.get('a') + 1)".into()),
            _ => Err("read: No such file".to_string()),
        };
        let from_file = run_all(
            &[scripts[0].clone(), Handler::File("./sign.js".into())],
            &read,
            &seen,
            &BTreeMap::new(),
        );
        assert_eq!(from_file.error, None);
        assert_eq!(
            from_file.variables,
            globals(&[("a", "1"), ("s", "11")]),
            "a script in a file runs in its place"
        );
        let file = run_all(
            &[Handler::File("./gone.js".into())],
            &read,
            &seen,
            &BTreeMap::new(),
        );
        assert_eq!(
            file.error.as_deref(),
            Some("pre-request script file \"./gone.js\": read: No such file")
        );
    }

    #[test]
    fn a_runaway_script_stops_with_an_error() {
        // On a thread of its own and bounded: a script with no limit would never end.
        let (done, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(ran("while (true) {}")));
        let limit = std::time::Duration::from_secs(10);
        let outcome = outcome.recv_timeout(limit).expect("the script ran on");
        assert!(outcome.error.is_some());
    }

    proptest! {
        /// Whatever a script sets, `names` gives it, and globals it did not shadow stay.
        #[test]
        fn names_overlay_request_variables_on_globals(
            vars in prop::collection::btree_map("[a-c]", "[a-z]{0,3}", 0..3),
            before in prop::collection::btree_map("[a-e]", "[a-z]{0,3}", 0..5),
        ) {
            let held = |set: BTreeMap<String, String>| -> Variables {
                set.into_iter().map(|(n, v)| (n, v.into())).collect()
            };
            let (vars, before) = (held(vars), held(before));
            let outcome = Outcome { variables: vars.clone(), ..Outcome::stopped(String::new()) };
            let names = outcome.names(&before, &vec![], None);
            for (k, v) in &vars {
                prop_assert_eq!(names.get(k), Some(v));
            }
            for (k, v) in before.iter().filter(|(k, _)| !vars.contains_key(*k)) {
                prop_assert_eq!(names.get(k), Some(v));
            }
            prop_assert_eq!(names.len(), before.keys().chain(vars.keys()).collect::<std::collections::BTreeSet<_>>().len());
        }

        /// A value set from any text reads back the same, in the variables and in a log.
        #[test]
        fn any_text_round_trips_through_a_script(value in "\\PC{0,12}") {
            let literal = handler::json(&value);
            let outcome = ran(&format!("request.variables.set('v', {literal}); client.log(request.variables.get('v'))"));
            prop_assert_eq!(outcome.variables.get("v"), Some(&value.as_str().into()));
            prop_assert_eq!(outcome.logs, vec![value]);
        }
    }
}
