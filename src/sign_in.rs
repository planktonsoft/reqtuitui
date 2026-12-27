//! Signing in to OAuth 2.0 at a browser: what the two grants that take a user there add to
//! [`crate::oauth`].
//!
//! With the Authorization Code grant (RFC 6749 §4.1) the user signs in on the server's page,
//! which sends their browser to the config's Redirect URL with a code in its query. The app
//! listens there when that address is this machine's own; the user can always paste the
//! address instead, which is the only way for any other one. Only an address with this
//! sign-in's `state` counts, so no other page can hand the app a code. With the Device
//! Authorization grant (RFC 8628) the user types a code on the server's page, and the app
//! asks for the token until they have.
//!
//! Everything here is pure; [`crate::sign_in_flow`] listens, asks and waits.

use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::oauth::{self, Challenge, Config, Page, Token, TokenRequest};

/// What the user is asked to do to sign in.
#[derive(Debug, Clone, PartialEq)]
pub enum Prompt {
    /// Sign in on the page at `url`, then come back: `after` says how the app hears of it.
    Page { url: String, after: String },
    /// Type `code` on the page at `url`.
    Device { url: String, code: String },
}

impl Prompt {
    /// The page to open.
    pub fn url(&self) -> &str {
        match self {
            Prompt::Page { url, .. } | Prompt::Device { url, .. } => url,
        }
    }
}

/// A sign-in the user is asked for.
pub struct Ask {
    /// The id of the request that waits for it.
    pub request: String,
    /// The id of the auth config it is for.
    pub config: String,
    pub prompt: Prompt,
    /// Where the address the user pastes goes. Dropping it calls the sign-in off.
    pub pasted: tokio::sync::mpsc::UnboundedSender<String>,
}

/// News of a sign-in, for the app to show.
pub enum News {
    Asked(Ask),
    /// Why it isn't done yet, after something came back.
    Note(String),
    /// It is over, one way or the other.
    Done,
}

/// One sign-in on a page: what it sent there, to tell its own answer by.
#[derive(Debug, Clone, PartialEq)]
pub struct Visit {
    /// Where the browser goes.
    pub url: String,
    redirect_url: Option<String>,
    state: String,
    verifier: Option<String>,
}

/// What an address the browser landed on says.
#[derive(Debug, Clone, PartialEq)]
pub enum Landing {
    /// The user signed in: the code to get the token with.
    Code(String),
    /// The server said no, for this reason.
    Refused(String),
    /// It isn't this sign-in's answer, for this reason.
    NotOurs(String),
}

impl Visit {
    /// The sign-in on `page` for `config`. `state` and `verifier` are random text, new for
    /// each sign-in; the config's own verifier wins.
    pub fn new(config: &Config, page: &Page, state: String, verifier: String) -> Self {
        let pkce = page.pkce.as_ref();
        let verifier = pkce.map(|pkce| pkce.verifier.clone().unwrap_or(verifier));
        let challenge = pkce
            .zip(verifier.as_deref())
            .map(|(pkce, verifier)| challenge(pkce.method, verifier));
        let (challenge, method) = challenge.unzip();
        let query = [
            ("response_type", Some("code")),
            ("client_id", Some(&config.client_id)),
            ("redirect_uri", page.redirect_url.as_deref()),
            ("scope", config.scope.as_deref()),
            ("state", Some(&state)),
            ("code_challenge", challenge.as_deref()),
            ("code_challenge_method", method),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", oauth::form_encode(value?))))
        .collect::<Vec<_>>()
        .join("&");
        let joint = if page.auth_url.contains('?') {
            '&'
        } else {
            '?'
        };
        Self {
            url: format!("{}{joint}{query}", page.auth_url),
            redirect_url: page.redirect_url.clone(),
            state,
            verifier,
        }
    }

    /// What `address`, where the browser landed, says of this sign-in.
    pub fn landing(&self, address: &str) -> Landing {
        let query = query(address);
        let value = |name: &str| {
            query
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .filter(|value| !value.is_empty())
        };
        let error = value("error").map(|error| match value("error_description") {
            Some(more) => format!("{error}: {more}"),
            None => error.to_string(),
        });
        let ours = value("state") == Some(&self.state);
        match (ours, error, value("code")) {
            (true, Some(error), _) => Landing::Refused(error),
            (true, None, Some(code)) => Landing::Code(code.to_string()),
            (true, None, None) => Landing::NotOurs("that address has no code in it".into()),
            (false, Some(error), _) => Landing::NotOurs(format!("the server answered {error}")),
            (false, None, Some(_)) => {
                Landing::NotOurs("that address is from another sign-in".into())
            }
            (false, None, None) => {
                Landing::NotOurs("that isn't the address the sign-in ended on".into())
            }
        }
    }

    /// The request that swaps `code` for a token of `config`.
    pub fn token_request(&self, config: &Config, code: &str) -> TokenRequest {
        let form = [
            ("grant_type", Some("authorization_code")),
            ("code", Some(code)),
            ("redirect_uri", self.redirect_url.as_deref()),
            ("code_verifier", self.verifier.as_deref()),
        ];
        let form = form
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)));
        oauth::posted(config, form.collect())
    }
}

/// What `verifier` is shown as before it is used, and the method's name (RFC 7636 §4.2).
fn challenge(method: Challenge, verifier: &str) -> (String, &'static str) {
    match method {
        Challenge::Plain => (verifier.to_string(), "plain"),
        Challenge::Sha256 => {
            let hash = Sha256::digest(verifier.as_bytes());
            let shown = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash);
            (shown, "S256")
        }
    }
}

/// The parameters in `address`'s query, decoded.
fn query(address: &str) -> Vec<(String, String)> {
    reqwest::Url::parse(address.trim())
        .map(|url| url.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

/// An address on this machine to listen at for the browser.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    /// The addresses its host has, the likeliest first.
    pub hosts: Vec<std::net::IpAddr>,
    pub port: u16,
    pub path: String,
}

/// Where to listen for a browser sent to `redirect_url`; none unless it is a plain `http`
/// address of this machine, as the app has no certificate for an `https` one.
pub fn place(redirect_url: &str) -> Option<Place> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let url = reqwest::Url::parse(redirect_url).ok()?;
    let (v4, v6) = (Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into());
    let hosts = match (url.scheme(), url.host_str()?) {
        ("http", "localhost") => vec![v4, v6],
        ("http", "127.0.0.1") => vec![v4],
        ("http", "[::1]") => vec![v6],
        _ => return None,
    };
    Some(Place {
        hosts,
        port: url.port_or_known_default()?,
        path: url.path().to_string(),
    })
}

impl Place {
    /// The address asked for by the request whose first bytes are `head`, if it is for this
    /// place: browsers ask for others too, such as `/favicon.ico`.
    pub fn address(&self, head: &str) -> Option<String> {
        let target = head.strip_prefix("GET ")?.split(' ').next()?;
        let path = target.split('?').next()?;
        (path == self.path).then(|| format!("http://localhost{target}"))
    }
}

/// The HTTP response a browser that landed here is shown, for what `landing` says; none is
/// for another address.
pub fn page(landing: Option<&Landing>) -> String {
    let (status, text) = match landing {
        Some(Landing::Code(_)) => ("200 OK", "Signed in. Go back to reqtuitui."),
        Some(Landing::Refused(_)) => (
            "200 OK",
            "The sign-in was refused. reqtuitui says why in its status line.",
        ),
        Some(Landing::NotOurs(_)) => (
            "400 Bad Request",
            "This isn't the sign-in reqtuitui is waiting for.",
        ),
        None => ("404 Not Found", "Nothing here."),
    };
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>reqtuitui</title><p>{text} You can close this tab.</p>"
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// How long to wait between asks for a device's token when the server doesn't say
/// (RFC 8628 §3.2), and how much longer after each `slow_down` (§3.5).
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// How long a device's code can be used when the server doesn't say, though it must.
const CODE_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// A code for the user to type, and how to ask whether they have.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    device_code: String,
    pub prompt: Prompt,
    pub interval: Duration,
    pub lifetime: Duration,
}

/// The request to `device_url` for a code to sign in to `config` with. It always names the
/// client in the form: some servers read it only there.
pub fn device_request(config: &Config, device_url: &str) -> TokenRequest {
    let mut form: Vec<_> = config
        .scope
        .iter()
        .map(|scope| ("scope", scope.as_str()))
        .collect();
    if config.client_secret.is_some() && !config.in_body {
        form.push(("client_id", &config.client_id));
    }
    TokenRequest {
        url: device_url.to_string(),
        ..oauth::posted(config, form)
    }
}

/// The code in the device endpoint's response; or why there is none.
pub fn device(status: u16, body: &str) -> Result<Device, String> {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    let field = |key: &str| json.get(key).and_then(Value::as_str);
    let seconds = |key: &str| {
        json.get(key)
            .and_then(Value::as_u64)
            .map(Duration::from_secs)
    };
    if let Some(error) = oauth::refusal(status, &json) {
        return Err(format!("the device endpoint answered {error}"));
    }
    let missing = |key: &str| format!("the device endpoint's response has no {key}");
    // Google's older name for it.
    let url = field("verification_uri").or(field("verification_url"));
    Ok(Device {
        device_code: field("device_code")
            .ok_or(missing("device_code"))?
            .to_string(),
        prompt: Prompt::Device {
            url: url.ok_or(missing("verification_uri"))?.to_string(),
            code: field("user_code").ok_or(missing("user_code"))?.to_string(),
        },
        // At least a second, so a server that says 0 isn't asked without a pause.
        interval: (seconds("interval").unwrap_or(POLL_INTERVAL)).max(Duration::from_secs(1)),
        lifetime: seconds("expires_in").unwrap_or(CODE_LIFETIME),
    })
}

/// What the server says of a device's sign-in so far.
#[derive(Debug, PartialEq)]
pub enum Polled {
    Done(Token),
    /// Not signed in yet: ask again after this long.
    Pending(Duration),
    Failed(String),
}

impl Device {
    /// The request that asks for the token of `config` once the user has typed the code.
    pub fn token_request(&self, config: &Config) -> TokenRequest {
        let grant = "urn:ietf:params:oauth:grant-type:device_code";
        oauth::posted(
            config,
            vec![("grant_type", grant), ("device_code", &self.device_code)],
        )
    }
}

/// What the token endpoint's response at Unix time `now` says of a device's sign-in, asked
/// about every `interval` so far.
pub fn polled(status: u16, body: &str, now: i64, interval: Duration) -> Polled {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    match json.get("error").and_then(Value::as_str) {
        Some("authorization_pending") => Polled::Pending(interval),
        Some("slow_down") => Polled::Pending(interval + POLL_INTERVAL),
        _ => oauth::token(status, body, now).map_or_else(Polled::Failed, Polled::Done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::{Grant, Pkce};
    use proptest::prelude::*;

    fn page_at(auth_url: &str, redirect_url: Option<&str>, pkce: Option<Pkce>) -> Page {
        Page {
            auth_url: auth_url.into(),
            redirect_url: redirect_url.map(str::to_string),
            pkce,
        }
    }

    fn config(page: &Page) -> Config {
        Config {
            token_url: "https://idp/token".into(),
            client_id: "my app".into(),
            client_secret: None,
            scope: Some("read write".into()),
            in_body: false,
            grant: Grant::AuthorizationCode(page.clone()),
        }
    }

    fn visit(page: &Page) -> Visit {
        Visit::new(&config(page), page, "st".into(), "random".into())
    }

    fn sha256(verifier: Option<&str>) -> Option<Pkce> {
        Some(Pkce {
            method: Challenge::Sha256,
            verifier: verifier.map(str::to_string),
        })
    }

    #[test]
    fn the_page_is_asked_for_a_code_that_comes_back_to_the_redirect_url() {
        let page = page_at("https://idp/auth", Some("http://localhost:1/cb"), None);
        assert_eq!(
            visit(&page).url,
            "https://idp/auth?response_type=code&client_id=my+app&redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcb&scope=read+write&state=st"
        );
        assert_eq!(
            visit(&page).token_request(&config(&page), "c/1").body,
            "grant_type=authorization_code&code=c%2F1&redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcb&client_id=my+app"
        );
        let bare = visit(&page_at("https://idp/auth?tenant=t", None, None));
        assert!(
            bare.url
                .starts_with("https://idp/auth?tenant=t&response_type=code&")
        );
        assert!(!bare.url.contains("redirect_uri"));
    }

    #[test]
    fn a_proof_key_is_shown_hashed_then_used() {
        // The example of RFC 7636, appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let page = page_at("https://idp/auth", None, sha256(Some(verifier)));
        let hashed = visit(&page);
        let shown = "&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        assert!(hashed.url.ends_with(shown), "{}", hashed.url);
        let request = hashed.token_request(&config(&page), "c").body;
        assert!(request.contains(&format!("&code_verifier={verifier}&")));

        let fresh = visit(&page_at("https://idp/auth", None, sha256(None)));
        assert_eq!(fresh.verifier.as_deref(), Some("random"));
        let plain = Pkce {
            method: Challenge::Plain,
            verifier: None,
        };
        let plain = visit(&page_at("https://idp/auth", None, Some(plain)));
        assert!(
            plain
                .url
                .ends_with("&code_challenge=random&code_challenge_method=plain")
        );
        let none = visit(&page_at("https://idp/auth", None, None));
        assert_eq!(none.verifier, None);
    }

    #[test]
    fn only_an_address_with_this_sign_ins_state_counts() {
        let visit = visit(&page_at("https://idp/auth", None, None));
        let not_ours = |why: &str| Landing::NotOurs(why.into());
        for (query, want) in [
            ("?code=c%2F1&state=st", Landing::Code("c/1".into())),
            (
                "?state=st&error=access_denied&error_description=not+you",
                Landing::Refused("access_denied: not you".into()),
            ),
            (
                "?state=st&error=access_denied&code=c",
                Landing::Refused("access_denied".into()),
            ),
            (
                "?state=st&code=",
                not_ours("that address has no code in it"),
            ),
            (
                "?code=c&state=other",
                not_ours("that address is from another sign-in"),
            ),
            ("?code=c", not_ours("that address is from another sign-in")),
            (
                "?error=invalid_scope",
                not_ours("the server answered invalid_scope"),
            ),
            ("", not_ours("that isn't the address the sign-in ended on")),
        ] {
            let address = format!(" https://app.example/cb{query} ");
            assert_eq!(visit.landing(&address), want, "{query}");
        }
        let words = visit.landing("code=c&state=st");
        assert_eq!(
            words,
            not_ours("that isn't the address the sign-in ended on")
        );
    }

    #[test]
    fn it_listens_only_at_this_machines_plain_http_addresses() {
        let at = |url: &str| place(url).map(|p| (p.hosts.len(), p.port, p.path));
        assert_eq!(
            at("http://localhost:12345/foo/bar"),
            Some((2, 12345, "/foo/bar".into()))
        );
        assert!(place("http://localhost:1").unwrap().hosts[0].is_ipv4());
        assert_eq!(at("http://127.0.0.1"), Some((1, 80, "/".into())));
        assert!(place("http://127.0.0.1").unwrap().hosts[0].is_ipv4());
        assert!(place("http://[::1]:1").unwrap().hosts[0].is_ipv6());
        for elsewhere in [
            "https://localhost:1/cb",
            "https://127.0.0.1:1",
            "http://app.example/cb",
            "http://localhost.example/cb",
            "myapp:/cb",
            "cb",
        ] {
            assert_eq!(place(elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn a_browsers_request_gives_the_address_it_landed_on() {
        let place = place("http://localhost:1/cb").unwrap();
        let address = |head: &str| place.address(head);
        assert_eq!(
            address("GET /cb?code=c HTTP/1.1\r\nHost: x"),
            Some("http://localhost/cb?code=c".into())
        );
        assert_eq!(
            address("GET /cb HTTP/1.1\r\n"),
            Some("http://localhost/cb".into())
        );
        for other in [
            "GET /favicon.ico HTTP/1.1",
            "POST /cb HTTP/1.1",
            "GET /cbx",
            "",
        ] {
            assert_eq!(address(other), None, "{other}");
        }
    }

    #[test]
    fn the_browser_is_shown_how_it_went_but_nothing_from_the_address() {
        let evil = "<script>".to_string();
        for (landing, status, says) in [
            (Some(Landing::Code(evil.clone())), "200 OK", "Signed in."),
            (Some(Landing::Refused(evil.clone())), "200 OK", "refused"),
            (Some(Landing::NotOurs(evil)), "400 Bad Request", "isn't"),
            (None, "404 Not Found", "Nothing here."),
        ] {
            let page = page(landing.as_ref());
            assert!(page.starts_with(&format!("HTTP/1.1 {status}\r\n")));
            let (head, body) = page.split_once("\r\n\r\n").unwrap();
            assert!(body.contains(says) && !body.contains("<script>"), "{body}");
            assert!(head.contains(&format!("Content-Length: {}\r\n", body.len())));
        }
    }

    #[test]
    fn a_device_code_is_asked_for_and_read() {
        let page = page_at("", None, None);
        let secret = Config {
            client_secret: Some("s".into()),
            ..config(&page)
        };
        let has_basic =
            |request: &TokenRequest| request.headers.iter().any(|(n, _)| n == "Authorization");
        let basic = device_request(&secret, "https://idp/device");
        assert_eq!(basic.url, "https://idp/device");
        assert_eq!(basic.body, "scope=read+write&client_id=my+app");
        assert!(has_basic(&basic));
        let in_body = Config {
            in_body: true,
            ..secret
        };
        let in_body = device_request(&in_body, "https://idp/device");
        assert_eq!(
            in_body.body,
            "scope=read+write&client_id=my+app&client_secret=s"
        );
        assert!(!has_basic(&in_body));
        assert!(!has_basic(&device_request(&config(&page), "x")));

        let body = r#"{"device_code":"dc","user_code":"AB-12","verification_uri":"https://idp/d","expires_in":60,"interval":2}"#;
        let read = device(200, body).unwrap();
        let prompt = Prompt::Device {
            url: "https://idp/d".into(),
            code: "AB-12".into(),
        };
        assert_eq!(read.prompt.url(), "https://idp/d");
        assert_eq!(read.prompt, prompt);
        assert_eq!((read.interval.as_secs(), read.lifetime.as_secs()), (2, 60));
        assert_eq!(
            read.token_request(&config(&page)).body,
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=dc&client_id=my+app"
        );
        let least = r#"{"device_code":"dc","user_code":"u","verification_url":"https://g/d"}"#;
        let least = device(200, least).unwrap();
        assert_eq!(
            (least.interval.as_secs(), least.lifetime.as_secs()),
            (5, 900)
        );
        let eager = body.replace("\"interval\":2", "\"interval\":0");
        assert_eq!(device(200, &eager).unwrap().interval.as_secs(), 1);
    }

    #[test]
    fn a_device_response_without_a_code_says_why() {
        for (status, body, why) in [
            (
                400,
                r#"{"error":"unauthorized_client"}"#,
                "the device endpoint answered 400: unauthorized_client",
            ),
            (404, "gone", "the device endpoint answered 404"),
            (
                200,
                "{}",
                "the device endpoint's response has no device_code",
            ),
            (
                200,
                r#"{"device_code":"d"}"#,
                "the device endpoint's response has no verification_uri",
            ),
            (
                200,
                r#"{"device_code":"d","verification_uri":"u"}"#,
                "the device endpoint's response has no user_code",
            ),
        ] {
            assert_eq!(device(status, body), Err(why.to_string()));
        }
    }

    #[test]
    fn a_device_is_asked_about_until_the_server_says_yes_or_no() {
        let every = Duration::from_secs(2);
        let error = |error: &str| polled(400, &format!(r#"{{"error":"{error}"}}"#), 0, every);
        assert_eq!(error("authorization_pending"), Polled::Pending(every));
        let slower = Duration::from_secs(7);
        assert_eq!(error("slow_down"), Polled::Pending(slower));
        assert_eq!(
            error("access_denied"),
            Polled::Failed("the token endpoint answered 400: access_denied".into())
        );
        let Polled::Done(token) = polled(200, r#"{"access_token":"t","expires_in":9}"#, 1, every)
        else {
            panic!("expected the token");
        };
        assert_eq!(
            (token.access_token.as_str(), token.expires_at),
            ("t", Some(10))
        );
    }

    proptest! {
        /// Whatever the code and state are, the address that carries both gives the code,
        /// and one with any other state doesn't.
        #[test]
        fn a_code_comes_back_whole_and_only_with_its_state(
            code in "\\PC{1,20}", state in "\\PC{1,20}", other in "\\PC{0,20}",
        ) {
            prop_assume!(other != state);
            let page = page_at("https://idp/auth", None, None);
            let visit = Visit::new(&config(&page), &page, state.clone(), String::new());
            let landed = |state: &str| {
                let (code, state) = (oauth::form_encode(&code), oauth::form_encode(state));
                visit.landing(&format!("http://localhost/cb?code={code}&state={state}"))
            };
            prop_assert_eq!(landed(&state), Landing::Code(code.clone()));
            prop_assert!(matches!(landed(&other), Landing::NotOurs(_)));
        }
    }
}
