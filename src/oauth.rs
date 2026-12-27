//! OAuth 2.0 tokens (RFC 6749), configured as JetBrains does it: an auth config under
//! `Security.Auth` in the env files, used in a request as `{{$auth.token("id")}}`.
//!
//! The rule: a request that uses `{{$auth.token("id")}}` is sent with the access token of the
//! active environment's config `id`. The token is fetched from the config's token URL as
//! its grant says, and reused for every request that names the same config until it is
//! within [`EXPIRY_MARGIN`] of expiring; a token without `expires_in` is reused until the
//! app quits. One that has run out is renewed with its refresh token, if it came with one,
//! else (or when the server won't renew it) fetched as the first was. This module decides;
//! the engine fetches and keeps the tokens.

use std::collections::HashMap;
use std::sync::OnceLock;

use base64::Engine;
use regex::Regex;
use serde_json::{Map, Value};

use crate::models::{ApiRequest, AuthConfigs, BodyType};
use crate::variables;

/// A token this close to expiring is fetched again, so it can't expire on the way.
pub const EXPIRY_MARGIN: i64 = 30;

/// The grants this app fetches tokens for, spelled as JetBrains does.
const CLIENT_CREDENTIALS: &str = "Client Credentials";
const PASSWORD: &str = "Password";

/// An auth config with the environment's variables filled in: everything a token depends
/// on, so it also keys the token cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Config {
    pub token_url: String,
    pub client_id: String,
    /// None for a public client, which has no secret to keep.
    pub client_secret: Option<String>,
    pub scope: Option<String>,
    /// Send the id and secret in the form body, not as a Basic `Authorization` header.
    pub in_body: bool,
    pub grant: Grant,
}

/// Who a token is for, with what proves it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Grant {
    /// The app itself (RFC 6749 §4.4).
    ClientCredentials,
    /// A user, by name and password (RFC 6749 §4.3).
    Password { username: String, password: String },
}

/// An access token and the Unix time it expires at, if the server said.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub access_token: String,
    pub expires_at: Option<i64>,
    /// What gets the next token without signing in again, if the server gave one.
    pub refresh_token: Option<String>,
}

/// How to come by a token to send.
#[derive(Debug, PartialEq)]
pub enum Next<'a> {
    Use(&'a Token),
    /// Ask for the next one with this refresh token.
    Refresh(&'a str),
    Fetch,
}

/// The token request: a form POST to `url`.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// The config id in a placeholder's text `$auth.token("id")`, if it is one.
pub fn token_id(placeholder: &str) -> Option<&str> {
    placeholder
        .trim()
        .strip_prefix("$auth.token(")?
        .strip_suffix(')')?
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')
}

/// The config `id` of `configs`, with `fill` applied to each value (it fills the
/// environment's `{{variables}}`); or why it can't be used.
pub fn config(
    configs: &AuthConfigs,
    id: &str,
    fill: &dyn Fn(&str) -> String,
) -> Result<Config, String> {
    let config = configs.get(id).ok_or_else(|| {
        format!("no auth config {id:?} under Security.Auth in the active environment")
    })?;
    let field = |key: &str| text(config, key).map(|value| fill(&value));
    let given = |key: &str| field(key).filter(|value| !value.is_empty());
    let required =
        |key: &str| given(key).ok_or_else(|| format!("auth config {id:?} has no {key:?}"));
    supported_type(id, &field("Type").unwrap_or_default())?;
    let grant = grant(id, &field("Grant Type").unwrap_or_default(), &required)?;
    Ok(Config {
        token_url: required("Token URL")?,
        client_id: required("Client ID")?,
        client_secret: client_secret(&grant, required("Client Secret"))?,
        scope: given("Scope"),
        in_body: field("Client Credentials")
            .is_some_and(|place| place.eq_ignore_ascii_case("in body")),
        grant,
    })
}

/// Fails unless `kind`, the type of the config `id`, is the one this app reads.
fn supported_type(id: &str, kind: &str) -> Result<(), String> {
    match kind.eq_ignore_ascii_case("OAuth2") {
        true => Ok(()),
        false => Err(format!(
            "auth config {id:?} has Type {kind:?}; only \"OAuth2\" is supported"
        )),
    }
}

/// The grant called `name` of the config `id`, with the fields only it has from `required`.
fn grant(
    id: &str,
    name: &str,
    required: &dyn Fn(&str) -> Result<String, String>,
) -> Result<Grant, String> {
    match name {
        name if name.eq_ignore_ascii_case(CLIENT_CREDENTIALS) => Ok(Grant::ClientCredentials),
        name if name.eq_ignore_ascii_case(PASSWORD) => Ok(Grant::Password {
            username: required("Username")?,
            password: required("Password")?,
        }),
        name => Err(format!(
            "auth config {id:?} has Grant Type {name:?}; only {CLIENT_CREDENTIALS:?} and {PASSWORD:?} are supported"
        )),
    }
}

/// The client secret for `grant`, `given` in the config or missing for the reason there.
/// Only client credentials must have one: it is all that proves who asks.
fn client_secret(grant: &Grant, given: Result<String, String>) -> Result<Option<String>, String> {
    match grant {
        Grant::ClientCredentials => given.map(Some),
        Grant::Password { .. } => Ok(given.ok()),
    }
}

/// A config value as text: strings as they are, numbers printed.
fn text(config: &Map<String, Value>, key: &str) -> Option<String> {
    match config.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The request that fetches a token for `config` as its grant says.
pub fn token_request(config: &Config) -> TokenRequest {
    let mut form = match &config.grant {
        Grant::ClientCredentials => vec![("grant_type", "client_credentials")],
        Grant::Password { username, password } => vec![
            ("grant_type", "password"),
            ("username", username),
            ("password", password),
        ],
    };
    form.extend(config.scope.as_deref().map(|scope| ("scope", scope)));
    posted(config, form)
}

/// The request that renews a token of `config` with `refresh_token` (RFC 6749 §6). It names
/// no scope, which asks for the one first granted.
pub fn refresh_request(config: &Config, refresh_token: &str) -> TokenRequest {
    posted(
        config,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
    )
}

/// `form` as a POST to `config`'s token URL that says which client asks.
fn posted<'a>(config: &'a Config, mut form: Vec<(&'a str, &'a str)>) -> TokenRequest {
    let mut headers = vec![
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    match config.client_secret.as_deref() {
        // RFC 6749 §2.3.1: the id and secret are form-encoded before Basic encoding.
        Some(secret) if !config.in_body => {
            let pair = format!("{}:{}", form_encode(&config.client_id), form_encode(secret));
            let basic = base64::engine::general_purpose::STANDARD.encode(pair);
            headers.push(("Authorization".to_string(), format!("Basic {basic}")));
        }
        // A client without a secret names itself in the body (RFC 6749 §3.2.1).
        secret => {
            form.push(("client_id", &config.client_id));
            form.extend(secret.map(|secret| ("client_secret", secret)));
        }
    }
    let body = form
        .iter()
        .map(|(key, value)| format!("{key}={}", form_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    TokenRequest {
        url: config.token_url.clone(),
        headers,
        body,
    }
}

/// `text` as `application/x-www-form-urlencoded`.
fn form_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// The token in the token endpoint's response, fetched at Unix time `now`; or why there
/// is none. The server's own `error` and `error_description` are kept in the reason.
pub fn token(status: u16, body: &str, now: i64) -> Result<Token, String> {
    let json: Option<Value> = serde_json::from_str(body).ok();
    let field = |key: &str| json.as_ref()?.get(key).and_then(Value::as_str);
    if !(200..300).contains(&status) {
        let reason = [field("error"), field("error_description")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(": ");
        return Err(match reason.is_empty() {
            true => format!("the token endpoint answered {status}"),
            false => format!("the token endpoint answered {status}: {reason}"),
        });
    }
    let access_token = field("access_token")
        .filter(|token| !token.is_empty())
        .ok_or("the token endpoint's response has no access_token")?;
    let expires_in = json
        .as_ref()
        .and_then(|json| json.get("expires_in"))
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
    Ok(Token {
        access_token: access_token.to_string(),
        expires_at: expires_in.map(|seconds| now.saturating_add(seconds)),
        refresh_token: field("refresh_token")
            .filter(|token| !token.is_empty())
            .map(str::to_string),
    })
}

/// How to come by a token to send at Unix time `now`, given the one `held`.
pub fn next(held: Option<&Token>, now: i64) -> Next<'_> {
    match held {
        Some(token) if usable(token, now) => Next::Use(token),
        Some(Token {
            refresh_token: Some(refresh_token),
            ..
        }) => Next::Refresh(refresh_token),
        _ => Next::Fetch,
    }
}

/// `token`, got with `refresh_token`, as it is kept: a server that sends no new refresh
/// token means the old one to be used again (RFC 6749 §6).
pub fn renewed(token: Token, refresh_token: &str) -> Token {
    Token {
        refresh_token: token
            .refresh_token
            .or_else(|| Some(refresh_token.to_string())),
        ..token
    }
}

/// Whether `token` can still be sent at Unix time `now`.
fn usable(token: &Token, now: i64) -> bool {
    token
        .expires_at
        .is_none_or(|expires_at| now < expires_at.saturating_sub(EXPIRY_MARGIN))
}

/// The config ids `request` uses as `{{$auth.token("id")}}` in its URL, headers or body,
/// each once; headers come in no fixed order.
pub fn token_ids(request: &ApiRequest) -> Vec<String> {
    let mut ids: Vec<String> = vec![];
    for text in texts(request) {
        for id in variables::placeholders(text).filter_map(token_id) {
            if !ids.iter().any(|seen| seen == id) {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

/// `request` with each `{{$auth.token("id")}}` replaced by `tokens[id]`; a placeholder whose
/// id has no token stays as written.
pub fn with_tokens(mut request: ApiRequest, tokens: &HashMap<String, String>) -> ApiRequest {
    let fill = |text: &str| -> String {
        placeholder()
            .replace_all(text, |caps: &regex::Captures| {
                token_id(&caps[1])
                    .and_then(|id| tokens.get(id))
                    .cloned()
                    .unwrap_or_else(|| caps[0].to_string())
            })
            .into_owned()
    };
    request.url = crate::sent_url::fill_all(&request.url, fill);
    request.headers = request
        .headers
        .iter()
        .map(|(name, value)| (fill(name), fill(value)))
        .collect();
    request.body.content = request.body.content.as_deref().map(fill);
    request
}

/// Every text of `request` that is sent and a placeholder can stand in: a None body is not
/// sent, whatever content switching type left in it.
fn texts(request: &ApiRequest) -> impl Iterator<Item = &str> {
    let body = match request.body.body_type {
        BodyType::None => None,
        _ => request.body.content.as_deref(),
    };
    std::iter::once(request.url.as_str())
        .chain(
            request
                .headers
                .iter()
                .flat_map(|(name, value)| [name.as_str(), value.as_str()]),
        )
        .chain(body)
}

/// `{{ ... }}`, as the environment's substitution reads it.
fn placeholder() -> &'static Regex {
    static PLACEHOLDER: OnceLock<Regex> = OnceLock::new();
    PLACEHOLDER.get_or_init(|| Regex::new(r"\{\{(.+?)\}\}").expect("a valid regex"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, HttpMethod, RequestBody};
    use proptest::prelude::*;
    use serde_json::json;

    fn configs(config: Value) -> AuthConfigs {
        AuthConfigs::from([("api".to_string(), config.as_object().unwrap().clone())])
    }

    fn full() -> Value {
        json!({
            "Type": "OAuth2",
            "Grant Type": "Client Credentials",
            "Token URL": "{{idp}}/token",
            "Client ID": "my app",
            "Client Secret": "{{secret}}",
            "Scope": "read write",
        })
    }

    fn fill(text: &str) -> String {
        text.replace("{{idp}}", "https://idp")
            .replace("{{secret}}", "s3:c&r")
    }

    fn credentials(in_body: bool) -> Config {
        Config {
            token_url: "https://idp/token".into(),
            client_id: "my app".into(),
            client_secret: Some("s3:c&r".into()),
            scope: Some("read write".into()),
            in_body,
            grant: Grant::ClientCredentials,
        }
    }

    /// The credentials as Ada's, by password.
    fn ada() -> Config {
        Config {
            grant: Grant::Password {
                username: "ada".into(),
                password: "p&w d".into(),
            },
            ..credentials(false)
        }
    }

    fn a_token(expires_at: Option<i64>, refresh_token: Option<&str>) -> Token {
        Token {
            access_token: "t".into(),
            expires_at,
            refresh_token: refresh_token.map(str::to_string),
        }
    }

    fn with_basic(request: &TokenRequest) -> bool {
        request.headers.iter().any(|(n, _)| n == "Authorization")
    }

    #[test]
    fn token_id_reads_the_jetbrains_placeholder() {
        for (text, want) in [
            (r#"$auth.token("api")"#, Some("api")),
            (r#" $auth.token( "my-api" ) "#, Some("my-api")),
            (r#"$auth.token("")"#, Some("")),
            (r#"$auth.idToken("api")"#, None),
            (r#"$auth.token(api)"#, None),
            (r#"$auth.token("api""#, None),
            ("token", None),
        ] {
            assert_eq!(token_id(text), want, "{text}");
        }
    }

    #[test]
    fn a_config_is_read_with_variables_filled() {
        assert_eq!(
            config(&configs(full()), "api", &fill),
            Ok(credentials(false))
        );
        let mut in_body = full();
        in_body["Client Credentials"] = json!("in body");
        in_body["Scope"] = json!("");
        in_body["Type"] = json!("oauth2");
        in_body["Grant Type"] = json!("client credentials");
        let want = Config {
            scope: None,
            ..credentials(true)
        };
        assert_eq!(config(&configs(in_body), "api", &fill), Ok(want));
        let mut number = full();
        number["Client ID"] = json!(42);
        assert_eq!(
            config(&configs(number), "api", &fill).unwrap().client_id,
            "42"
        );
    }

    #[test]
    fn a_config_that_cannot_be_used_says_why() {
        let without = |key: &str| {
            let mut config = full();
            config.as_object_mut().unwrap().remove(key);
            configs(config)
        };
        let with = |key: &str, value: Value| {
            let mut config = full();
            config[key] = value;
            configs(config)
        };
        let cases = [
            (
                configs(full()),
                "other",
                r#"no auth config "other" under Security.Auth in the active environment"#,
            ),
            (
                without("Token URL"),
                "api",
                r#"auth config "api" has no "Token URL""#,
            ),
            (
                with("Client ID", json!("")),
                "api",
                r#"auth config "api" has no "Client ID""#,
            ),
            (
                with("Client Secret", json!(null)),
                "api",
                r#"auth config "api" has no "Client Secret""#,
            ),
            (
                without("Type"),
                "api",
                r#"auth config "api" has Type ""; only "OAuth2" is supported"#,
            ),
            (
                with("Grant Type", json!("Authorization Code")),
                "api",
                r#"auth config "api" has Grant Type "Authorization Code"; only "Client Credentials" and "Password" are supported"#,
            ),
        ];
        for (configs, id, why) in cases {
            assert_eq!(config(&configs, id, &fill), Err(why.to_string()));
        }
    }

    #[test]
    fn the_token_request_sends_the_secret_as_basic_or_in_the_body() {
        let basic = token_request(&credentials(false));
        assert_eq!(basic.url, "https://idp/token");
        assert_eq!(basic.body, "grant_type=client_credentials&scope=read+write");
        let auth = &basic
            .headers
            .iter()
            .find(|(n, _)| n == "Authorization")
            .unwrap()
            .1;
        let pair = base64::engine::general_purpose::STANDARD
            .decode(auth.strip_prefix("Basic ").unwrap())
            .unwrap();
        assert_eq!(String::from_utf8(pair).unwrap(), "my+app:s3%3Ac%26r");
        assert!(basic.headers.contains(&(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into()
        )));

        let body = token_request(&Config {
            scope: None,
            ..credentials(true)
        });
        assert_eq!(
            body.body,
            "grant_type=client_credentials&client_id=my+app&client_secret=s3%3Ac%26r"
        );
        assert!(body.headers.iter().all(|(n, _)| n != "Authorization"));
    }

    #[test]
    fn a_password_config_needs_the_user_and_password_but_no_client_secret() {
        let mut config = full();
        config["Grant Type"] = json!("password");
        config["Username"] = json!("ada");
        config["Password"] = json!("p&w d");
        let read = |config: &Value| super::config(&configs(config.clone()), "api", &fill);
        assert_eq!(read(&config), Ok(ada()));
        let mut public = config.clone();
        public["Client Secret"] = json!("");
        assert_eq!(read(&public).unwrap().client_secret, None);
        for key in ["Username", "Password"] {
            let mut missing = config.clone();
            missing[key] = json!("");
            let why = format!("auth config \"api\" has no {key:?}");
            assert_eq!(read(&missing), Err(why));
        }
    }

    #[test]
    fn the_password_request_sends_the_user_and_says_which_client_asks() {
        let basic = token_request(&ada());
        let user = "grant_type=password&username=ada&password=p%26w+d&scope=read+write";
        assert_eq!(basic.body, user);
        assert!(with_basic(&basic));
        let in_body = token_request(&Config {
            in_body: true,
            ..ada()
        });
        let client = "client_id=my+app&client_secret=s3%3Ac%26r";
        assert_eq!(in_body.body, format!("{user}&{client}"));
        assert!(!with_basic(&in_body));
        for in_body in [false, true] {
            let public = token_request(&Config {
                client_secret: None,
                in_body,
                ..ada()
            });
            assert_eq!(public.body, format!("{user}&client_id=my+app"));
            assert!(!with_basic(&public));
        }
    }

    #[test]
    fn the_refresh_request_sends_the_refresh_token_and_client_but_not_the_password() {
        let request = refresh_request(&ada(), "r/1");
        assert_eq!(request.url, "https://idp/token");
        assert_eq!(request.body, "grant_type=refresh_token&refresh_token=r%2F1");
        assert!(with_basic(&request));
    }

    #[test]
    fn a_token_is_used_then_refreshed_then_fetched() {
        let good = a_token(Some(1000), Some("r"));
        assert_eq!(next(Some(&good), 0), Next::Use(&good));
        assert_eq!(next(Some(&good), 1000), Next::Refresh("r"));
        assert_eq!(next(Some(&a_token(Some(1000), None)), 1000), Next::Fetch);
        assert_eq!(next(None, 0), Next::Fetch);
    }

    #[test]
    fn a_refresh_token_is_kept_until_the_server_sends_another() {
        let refresh = |sent| renewed(a_token(None, sent), "old").refresh_token.unwrap();
        assert_eq!(refresh(None), "old");
        assert_eq!(refresh(Some("new")), "new");
        let read = |body| token(200, body, 0).unwrap().refresh_token;
        let sent = read(r#"{"access_token":"t","refresh_token":"r"}"#);
        assert_eq!(sent.as_deref(), Some("r"));
        assert_eq!(read(r#"{"access_token":"t","refresh_token":""}"#), None);
    }

    #[test]
    fn a_token_response_gives_the_token_and_when_it_expires() {
        assert_eq!(
            token(200, r#"{"access_token":"t","expires_in":3600}"#, 100),
            Ok(Token {
                access_token: "t".into(),
                expires_at: Some(3700),
                refresh_token: None,
            })
        );
        assert_eq!(
            token(201, r#"{"access_token":"t","expires_in":"60"}"#, 100)
                .unwrap()
                .expires_at,
            Some(160)
        );
        assert_eq!(
            token(200, r#"{"access_token":"t"}"#, 100)
                .unwrap()
                .expires_at,
            None
        );
    }

    #[test]
    fn a_failed_token_response_says_why() {
        let cases = [
            (
                400,
                r#"{"error":"invalid_client","error_description":"bad secret"}"#,
                "the token endpoint answered 400: invalid_client: bad secret",
            ),
            (
                401,
                r#"{"error":"invalid_client"}"#,
                "the token endpoint answered 401: invalid_client",
            ),
            (500, "oops", "the token endpoint answered 500"),
            (199, "{}", "the token endpoint answered 199"),
            (300, "{}", "the token endpoint answered 300"),
            (
                200,
                r#"{"access_token":""}"#,
                "the token endpoint's response has no access_token",
            ),
            (
                200,
                "not json",
                "the token endpoint's response has no access_token",
            ),
        ];
        for (status, body, why) in cases {
            assert_eq!(
                token(status, body, 0),
                Err(why.to_string()),
                "{status} {body}"
            );
        }
    }

    #[test]
    fn a_token_is_used_until_the_margin_before_it_expires() {
        let expiring = |at| a_token(Some(at), None);
        assert!(usable(&expiring(1000), 1000 - EXPIRY_MARGIN - 1));
        assert!(!usable(&expiring(1000), 1000 - EXPIRY_MARGIN));
        assert!(!usable(&expiring(1000), 2000));
        assert!(usable(&a_token(None, None), i64::MAX));
    }

    #[test]
    fn an_extreme_expires_in_does_not_overflow() {
        let far = token(
            200,
            r#"{"access_token": "t", "expires_in": 9223372036854775807}"#,
            10,
        );
        assert_eq!(far.unwrap().expires_at, Some(i64::MAX));
        let past = token(
            200,
            r#"{"access_token": "t", "expires_in": -9223372036854775808}"#,
            -10,
        );
        let past = past.unwrap();
        assert_eq!(past.expires_at, Some(i64::MIN));
        assert!(!usable(&past, i64::MIN));
    }

    fn request(url: &str, headers: &[(&str, &str)], body: Option<&str>) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "r".into(),
            name: "R".into(),
            url: url.into(),
            method: HttpMethod::POST,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type: BodyType::RawJson,
                content: body.map(str::to_string),
            },
            save_to: None,
            directives: Default::default(),
        }
    }

    #[test]
    fn token_placeholders_are_found_once_and_filled() {
        let req = request(
            r#"http://h/{{$auth.token("b")}}"#,
            &[("Authorization", r#"Bearer {{ $auth.token("a") }}"#)],
            Some(r#"{"t": "{{$auth.token("a")}}", "u": "{{$uuid}}", "v": "{{$auth.token("c")}}"}"#),
        );
        let mut ids = token_ids(&req);
        ids.sort();
        assert_eq!(ids, ["a", "b", "c"]);
        let tokens = HashMap::from([("a".into(), "TA".into()), ("b".into(), "TB".into())]);
        let filled = with_tokens(req, &tokens);
        assert_eq!(crate::sent_url::sent(&filled.url), "http://h/TB");
        assert_eq!(filled.headers["Authorization"], "Bearer TA");
        assert_eq!(
            filled.body.content.as_deref(),
            Some(r#"{"t": "TA", "u": "{{$uuid}}", "v": "{{$auth.token("c")}}"}"#)
        );
        assert!(token_ids(&request("http://h", &[], None)).is_empty());
    }

    // Switching body type keeps the old content; a None body is never sent, so it must
    // not make the request fetch (or fail on) a token.
    #[test]
    fn a_body_that_is_not_sent_asks_for_no_token() {
        let mut req = request("http://h", &[], Some(r#"{{$auth.token("gone")}}"#));
        req.body.body_type = BodyType::None;
        assert!(token_ids(&req).is_empty());
    }

    proptest! {
        /// Any id written in a placeholder is found and filled.
        #[test]
        fn any_id_round_trips(id in "[A-Za-z0-9 _.-]{0,12}", token in "[A-Za-z0-9._~+/=-]{1,20}") {
            let header = format!("Bearer {{{{$auth.token(\"{id}\")}}}}");
            let req = request("http://h", &[("Authorization", &header)], None);
            prop_assert_eq!(token_ids(&req), vec![id.clone()]);
            let filled = with_tokens(req, &HashMap::from([(id.clone(), token.clone())]));
            prop_assert_eq!(&filled.headers["Authorization"], &format!("Bearer {token}"));
        }
    }
}
