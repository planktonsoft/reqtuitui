//! OAuth 2.0 client credentials (RFC 6749 §4.4), configured as JetBrains does it: an auth
//! config under `Security.Auth` in the env files, used in a request as
//! `{{$auth.token("id")}}`.
//!
//! The rule: a request that uses `{{$auth.token("id")}}` is sent with the access token of the
//! active environment's config `id`. The token is fetched from the config's token URL with
//! the client's id and secret, and reused for every request that names the same config
//! until it is within [`EXPIRY_MARGIN`] of expiring; a token without `expires_in` is reused
//! until the app quits. This module decides; the engine fetches and keeps the tokens.

use std::collections::HashMap;
use std::sync::OnceLock;

use base64::Engine;
use regex::Regex;
use serde_json::{Map, Value};

use crate::models::{ApiRequest, AuthConfigs, BodyType};
use crate::variables;

/// A token this close to expiring is fetched again, so it can't expire on the way.
pub const EXPIRY_MARGIN: i64 = 30;

/// The only grant this app fetches tokens for; JetBrains spells it this way.
const CLIENT_CREDENTIALS: &str = "Client Credentials";

/// A client-credentials config with the environment's variables filled in: everything a
/// token depends on, so it also keys the token cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClientCredentials {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub scope: Option<String>,
    /// Send the id and secret in the form body, not as a Basic `Authorization` header.
    pub in_body: bool,
}

/// An access token and the Unix time it expires at, if the server said.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub access_token: String,
    pub expires_at: Option<i64>,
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

/// The config `id` of `configs` as client credentials, with `fill` applied to each value
/// (it fills the environment's `{{variables}}`); or why it can't be used.
pub fn config(
    configs: &AuthConfigs,
    id: &str,
    fill: &dyn Fn(&str) -> String,
) -> Result<ClientCredentials, String> {
    let config = configs.get(id).ok_or_else(|| {
        format!("no auth config {id:?} under Security.Auth in the active environment")
    })?;
    let field = |key: &str| text(config, key).map(|value| fill(&value));
    let required = |key: &str| {
        field(key)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("auth config {id:?} has no {key:?}"))
    };
    let kind = field("Type").unwrap_or_default();
    if !kind.eq_ignore_ascii_case("OAuth2") {
        return Err(format!(
            "auth config {id:?} has Type {kind:?}; only \"OAuth2\" is supported"
        ));
    }
    let grant = field("Grant Type").unwrap_or_default();
    if !grant.eq_ignore_ascii_case(CLIENT_CREDENTIALS) {
        return Err(format!(
            "auth config {id:?} has Grant Type {grant:?}; only {CLIENT_CREDENTIALS:?} is supported"
        ));
    }
    Ok(ClientCredentials {
        token_url: required("Token URL")?,
        client_id: required("Client ID")?,
        client_secret: required("Client Secret")?,
        scope: field("Scope").filter(|scope| !scope.is_empty()),
        in_body: field("Client Credentials")
            .is_some_and(|place| place.eq_ignore_ascii_case("in body")),
    })
}

/// A config value as text: strings as they are, numbers printed.
fn text(config: &Map<String, Value>, key: &str) -> Option<String> {
    match config.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The request that fetches a token for `config`.
pub fn token_request(config: &ClientCredentials) -> TokenRequest {
    let mut form = vec![("grant_type", "client_credentials")];
    form.extend(config.scope.as_deref().map(|scope| ("scope", scope)));
    let mut headers = vec![
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    match config.in_body {
        true => form.extend([
            ("client_id", config.client_id.as_str()),
            ("client_secret", config.client_secret.as_str()),
        ]),
        // RFC 6749 §2.3.1: the id and secret are form-encoded before Basic encoding.
        false => {
            let pair = format!(
                "{}:{}",
                form_encode(&config.client_id),
                form_encode(&config.client_secret)
            );
            let basic = base64::engine::general_purpose::STANDARD.encode(pair);
            headers.push(("Authorization".to_string(), format!("Basic {basic}")));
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
    })
}

/// Whether `token` can still be sent at Unix time `now`.
pub fn usable(token: &Token, now: i64) -> bool {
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

    fn credentials(in_body: bool) -> ClientCredentials {
        ClientCredentials {
            token_url: "https://idp/token".into(),
            client_id: "my app".into(),
            client_secret: "s3:c&r".into(),
            scope: Some("read write".into()),
            in_body,
        }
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
        let want = ClientCredentials {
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
                r#"auth config "api" has Grant Type "Authorization Code"; only "Client Credentials" is supported"#,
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

        let body = token_request(&ClientCredentials {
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
    fn a_token_response_gives_the_token_and_when_it_expires() {
        assert_eq!(
            token(200, r#"{"access_token":"t","expires_in":3600}"#, 100),
            Ok(Token {
                access_token: "t".into(),
                expires_at: Some(3700)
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
        let expiring = |at| Token {
            access_token: "t".into(),
            expires_at: Some(at),
        };
        assert!(usable(&expiring(1000), 1000 - EXPIRY_MARGIN - 1));
        assert!(!usable(&expiring(1000), 1000 - EXPIRY_MARGIN));
        assert!(!usable(&expiring(1000), 2000));
        let forever = Token {
            access_token: "t".into(),
            expires_at: None,
        };
        assert!(usable(&forever, i64::MAX));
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
