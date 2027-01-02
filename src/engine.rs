use std::{
    collections::HashMap,
    str::FromStr,
    time::{Duration, Instant},
};

use reqwest::{
    Client, Method, Url,
    header::{CONTENT_TYPE, COOKIE, HeaderMap, HeaderName, HeaderValue},
};

use crate::auth;
use crate::body_files;
use crate::client_cert;
use crate::cookies::{CookieJar, cookie_header, unix_now};
use crate::directives::Directives;
use crate::errors;
use crate::models::{ApiRequest, ApiResponse, BodyType, Environment, HttpMethod, RequestBody};
use crate::oauth::{self, Next, Token, TokenRequest};
use crate::parser::TemplateParser;
use crate::sent_url;
use crate::sign_in_flow::{self, Asker};
use crate::stream;
use crate::websocket;
use crate::websocket_client;
use tokio::sync::mpsc;

pub struct HttpManager {
    /// Checks TLS certificates; used unless the request's environment turned checks off.
    verified: Client,
    /// Accepts any certificate; used only for environments with `accept_invalid_certs`.
    unverified: Client,
    /// Clients for requests whose directives turn redirects off or set their own connect
    /// timeout, built on first use and kept, so `load` reuses their connections.
    custom: std::sync::Mutex<HashMap<ClientSettings, Client>>,
    parser: TemplateParser,
    /// OAuth2 access tokens by the config they were fetched for, kept until the app quits.
    tokens: tokio::sync::Mutex<HashMap<oauth::Config, Token>>,
    /// Held while the user is asked to sign in, so they are asked one thing at a time.
    sign_ins: tokio::sync::Mutex<()>,
    /// Where the files a body names (`< path`) are read from.
    files: Files,
}

/// Where the engine reads the files a body names.
enum Files {
    /// From disk at each send, so an edited file goes out as it now is.
    Disk,
    /// From disk once each, then from memory: a load sends the same bytes every time, and
    /// its rate is not held back by reading.
    Once(std::sync::Mutex<HashMap<String, Vec<u8>>>),
}

impl Files {
    /// The bytes of the file at `path`, or why they can't be read.
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let from_disk = || std::fs::read(path).map_err(|e| format!("read: {e}"));
        let Files::Once(read) = self else {
            return from_disk();
        };
        // A poisoned lock only means another send panicked mid-insert; the map is still
        // a valid cache.
        let mut read = read.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(bytes) = read.get(path) {
            return Ok(bytes.clone());
        }
        let bytes = from_disk()?;
        read.insert(path.to_string(), bytes.clone());
        Ok(bytes)
    }
}

fn map_method(method: HttpMethod) -> Method {
    match method {
        HttpMethod::GRAPHQL => Method::POST,
        // The other variants are named by their method's token (see `HttpMethod`).
        other => Method::from_bytes(format!("{other:?}").as_bytes())
            .expect("a method's name is an HTTP token"),
    }
}

/// The body type `method` sends a body of `body_type` as: a GraphQL request's body goes
/// out as JSON, whatever its text looks like.
fn sent_body_type(method: &HttpMethod, body_type: &BodyType) -> BodyType {
    match method {
        HttpMethod::GRAPHQL => BodyType::RawJson,
        _ => body_type.clone(),
    }
}

/// The `Content-Type` sent for a body of `body_type` when the request sets none.
pub(crate) fn default_content_type(body_type: &BodyType) -> Option<&'static str> {
    match body_type {
        BodyType::RawJson => Some("application/json"),
        BodyType::RawText => Some("text/plain"),
        BodyType::FormData => Some("application/x-www-form-urlencoded"),
        BodyType::None => None,
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A header, after `{{variable}}` substitution, that is not valid HTTP.
#[derive(Debug)]
struct InvalidHeader {
    name: String,
    source: BoxError,
}

/// The request's headers as sent, after `{{variable}}` substitution, plus a Content-Type
/// for its body type when none is given. A header that is not valid HTTP is an error, so a
/// request never silently goes out without one the user wrote.
fn build_headers(
    raw_headers: HashMap<String, String>,
    body_type: &BodyType,
    parser: &TemplateParser,
    active_env: Option<&Environment>,
) -> Result<HeaderMap, InvalidHeader> {
    let mut headers = HeaderMap::new();
    for (k, v) in raw_headers {
        let name = parser.parse_string(&k, active_env);
        // reqwest sets Content-Length from the body it sends; a stale one, e.g. copied in
        // with an imported command, would contradict it.
        if name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        let value = parser.parse_string(&v, active_env);
        let value = auth::sent_header(&name, value);
        let invalid = |source: BoxError| InvalidHeader {
            name: name.clone(),
            source,
        };
        let header_name = HeaderName::from_str(&name).map_err(|e| invalid(e.into()))?;
        let header_value = HeaderValue::from_str(&value).map_err(|e| invalid(e.into()))?;
        // Append, not insert: two spellings of one name (`Accept`, `accept`) both go.
        headers.append(header_name, header_value);
    }
    if !headers.contains_key(CONTENT_TYPE)
        && let Some(content_type) = default_content_type(body_type)
    {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    Ok(headers)
}

/// Every response header, duplicates kept. A value that is not visible ASCII is shown with
/// replacement characters rather than dropped, so the user sees that the header was sent.
fn response_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.to_string(), value)
        })
        .collect()
}

/// Adds the jar's cookies for `url` to the request's own `Cookie` header; on a name clash
/// the request's cookie wins, as it was written for this request.
fn add_jar_cookies(headers: &mut HeaderMap, jar: &CookieJar, url: &Url, now: i64) {
    let explicit = match headers.get(COOKIE).map(HeaderValue::to_str) {
        // A Cookie header that is not visible ASCII is sent as the user wrote it.
        Some(Err(_)) => return,
        Some(Ok(value)) => Some(value),
        None => None,
    };
    if let Some(value) = cookie_header(explicit, &jar.cookies_for(url, now))
        .and_then(|merged| HeaderValue::from_str(&merged).ok())
    {
        headers.insert(COOKIE, value);
    }
}

/// What a failed send looked like, for [`hint`].
struct SendFailure {
    timeout: bool,
    /// It failed while connecting: a timeout then is the connect timeout, not `@timeout`.
    connecting: bool,
    redirect: bool,
    /// The request was HTTPS and set its own `Host` header.
    host_over_https: bool,
    /// The connection was refused: told by the error's kind, as each OS words it its own
    /// way ("Connection refused" on Unix, "actively refused" on Windows).
    refused: bool,
    /// The error and all its causes, as text.
    chain: String,
}

/// Whether a failure is the one a hint explains.
type Matches = fn(&SendFailure) -> bool;

/// Plain-words reasons for well-known send failures, first match wins. reqwest's own
/// flags come first; the rest match the cause chain's text, as hyper and rustls report
/// these only as messages. That text starts with the URL, so each phrase is one a URL
/// would not hold, such as rustls' "invalid peer certificate" rather than "certificate".
const HINTS: &[(Matches, &str)] = &[
    (
        |f| f.timeout && f.connecting,
        "no connection within 30 s (or the request's @connection-timeout); check the host, \
         port and network",
    ),
    (
        // Only `@timeout` limits the whole exchange; without it a slow answer is waited for.
        |f| f.timeout,
        "no complete answer within the request's @timeout",
    ),
    (|f| f.redirect, "the server redirected too many times"),
    (
        // h2 sends the header beside `:authority`; servers reset the stream (xh #493).
        |f| f.host_over_https && f.chain.contains("http2 error"),
        "a Host header over HTTPS breaks HTTP/2 (the server sees two hosts); remove it, \
         the host comes from the URL",
    ),
    (
        |f| f.chain.contains("dns error") || f.chain.contains("failed to lookup address"),
        "the host name could not be found (DNS); check the URL's host",
    ),
    (
        |f| f.refused,
        "nothing is listening at that host and port; is the server running?",
    ),
    (
        |f| f.chain.contains("invalid peer certificate"),
        "the server's TLS certificate is not trusted; for a self-signed or local server, \
         turn certificate checks off in its environment (verifyHostCertificate: false)",
    ),
];

/// Whether `error`, or any of its causes, is a refused connection.
fn refused(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |e| e.source()).any(|e| {
        e.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::ConnectionRefused)
    })
}

/// The plain-words reason for `failure`, if it is a well-known one.
fn hint(failure: &SendFailure) -> Option<&'static str> {
    HINTS
        .iter()
        .find(|(matches, _)| matches(failure))
        .map(|&(_, hint)| hint)
}

/// Whether a request to `url` with `headers` sets its own `Host` over HTTPS, which HTTP/2
/// can't send cleanly (see [`HINTS`]).
fn host_over_https(url: &str, headers: &HeaderMap) -> bool {
    // Schemes ignore case (RFC 3986 §3.1): `HTTPS://` is HTTPS too.
    let https = url
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https:"));
    https && headers.contains_key(reqwest::header::HOST)
}

/// An HTTP client could not be built; names the settings it was for and keeps reqwest's
/// error as the cause.
#[derive(Debug)]
pub struct ClientBuildError {
    settings: ClientSettings,
    source: reqwest::Error,
}

impl std::fmt::Display for ClientBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "build HTTP client ({}): {}",
            self.settings.describe(),
            self.source
        )
    }
}

impl std::error::Error for ClientBuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Which step of running a request failed.
#[derive(Debug)]
pub enum RequestStage {
    /// Building the header `name`. Its value is never printed: it may be a token.
    Header {
        name: String,
    },
    /// Getting the access token of the auth config `id`.
    Token {
        id: String,
    },
    /// Sending, with a plain-words reason for a well-known failure.
    Send {
        hint: Option<&'static str>,
    },
    ReadBody {
        status: u16,
    },
    /// Reading a file the body names.
    Body,
    /// Building the client its directives ask for.
    Client,
    /// Reading the client certificate its environment names.
    Certificate,
    /// Opening its WebSocket: connecting, TLS or the handshake.
    Connect,
    /// Exchanging its WebSocket's messages.
    Converse,
}

/// The error of a WebSocket request to `url` that failed at `stage`.
fn socket_error(url: &str, (stage, source): (RequestStage, BoxError)) -> RequestError {
    RequestError {
        stage,
        method: map_method(HttpMethod::WEBSOCKET),
        url: url.to_string(),
        source,
    }
}

/// Adds the jar's cookies for `url`, `@no-cookie-jar` or not: as in JetBrains HTTP Client,
/// it only keeps the response's cookies out of the jar. A URL that does not parse gets
/// none; sending it fails later with its own error.
fn add_cookies_for(headers: &mut HeaderMap, jar: &CookieJar, url: &str) {
    if let Ok(url) = Url::parse(url) {
        add_jar_cookies(headers, jar, &url, unix_now());
    }
}

/// `builder` with a limit on the whole exchange when `@timeout` set one.
fn with_timeout(
    builder: reqwest::RequestBuilder,
    timeout: Option<Duration>,
) -> reqwest::RequestBuilder {
    match timeout {
        Some(timeout) => builder.timeout(timeout),
        None => builder,
    }
}

/// The send stage for `e`, with a hint at the likely cause.
fn send_stage(e: &reqwest::Error, host_over_https: bool) -> RequestStage {
    let failure = SendFailure {
        timeout: e.is_timeout(),
        connecting: e.is_connect(),
        redirect: e.is_redirect(),
        host_over_https,
        refused: refused(e),
        chain: errors::chain(e),
    };
    RequestStage::Send {
        hint: hint(&failure),
    }
}

/// A request failed; names the step, the method and the URL actually sent
/// (after template substitution), and keeps the underlying error as the cause.
#[derive(Debug)]
pub struct RequestError {
    stage: RequestStage,
    method: Method,
    url: String,
    source: BoxError,
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (method, url, source) = (&self.method, &self.url, &self.source);
        let (before, after) = self.stage.words();
        write!(f, "{before} {method} {url}{after}: {source}")
    }
}

impl RequestStage {
    /// The words a failure at this stage puts before and after the method and URL.
    fn words(&self) -> (String, String) {
        match self {
            RequestStage::Header { name } => (format!("header {name:?} of"), String::new()),
            RequestStage::Token { id } => (format!("auth token {id:?} for"), String::new()),
            RequestStage::Send { hint } => (
                "send".into(),
                hint.as_ref().map(|h| format!(": {h}")).unwrap_or_default(),
            ),
            RequestStage::ReadBody { status } => {
                ("read body of".into(), format!(" (status {status})"))
            }
            plain => (plain.plain().unwrap_or_default().into(), String::new()),
        }
    }

    /// The words before the request for a stage that names nothing more; none for one
    /// that does.
    fn plain(&self) -> Option<&'static str> {
        match self {
            RequestStage::Body => Some("body of"),
            RequestStage::Client => Some("client for"),
            RequestStage::Certificate => Some("client certificate for"),
            RequestStage::Connect => Some("connect"),
            RequestStage::Converse => Some("talk to"),
            _ => None,
        }
    }
}

impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// How long to wait for a connection: without a limit, a host that drops packets leaves
/// the request loading forever with no error. A slow response, once connected, is waited
/// for, as a long download or report is not a failure.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// What a client is built with. reqwest sets redirects, the connect timeout and the
/// client certificate per client, not per request, so each combination a request asks for
/// gets its own client.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientSettings {
    accept_invalid_certs: bool,
    follow_redirects: bool,
    connect_timeout: Duration,
    identity: Option<Identity>,
}

/// A client certificate as presented: its certificate file's path with the PEM it sends.
///
/// The PEM bytes key the client cache, so a renewed file gets a new client.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Identity {
    certificate: String,
    pem: Vec<u8>,
}

impl std::fmt::Debug for Identity {
    /// Names the file only: the PEM holds a private key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Identity({:?})", self.certificate)
    }
}

impl ClientSettings {
    /// The settings a request asks for in `env` with `directives`.
    fn for_request(env: Option<&Environment>, directives: &Directives) -> Self {
        Self {
            accept_invalid_certs: env.is_some_and(|env| env.accept_invalid_certs),
            follow_redirects: !directives.no_redirect,
            connect_timeout: directives.connection_timeout.unwrap_or(CONNECT_TIMEOUT),
            identity: None,
        }
    }

    /// The settings of the client built at start for a certificate setting.
    fn shared(accept_invalid_certs: bool) -> Self {
        Self::for_request(None, &Directives::default()).with_certs(accept_invalid_certs)
    }

    fn with_certs(self, accept_invalid_certs: bool) -> Self {
        Self {
            accept_invalid_certs,
            ..self
        }
    }

    /// The settings in words, naming only what differs from a shared client's.
    fn describe(&self) -> String {
        let checks = match self.accept_invalid_certs {
            true => "certificate checks off",
            false => "certificate checks on",
        };
        let redirects = (!self.follow_redirects).then(|| "redirects not followed".to_string());
        let connect = (self.connect_timeout != CONNECT_TIMEOUT)
            .then(|| format!("connect timeout {:?}", self.connect_timeout));
        let identity = (self.identity.as_ref())
            .map(|identity| format!("client certificate {:?}", identity.certificate));
        std::iter::once(checks.to_string())
            .chain(redirects)
            .chain(connect)
            .chain(identity)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A client built with `settings`; each pools its own connections.
fn build_client(settings: ClientSettings) -> Result<Client, ClientBuildError> {
    let redirects = match settings.follow_redirects {
        true => reqwest::redirect::Policy::default(),
        false => reqwest::redirect::Policy::none(),
    };
    let builder = Client::builder()
        .danger_accept_invalid_certs(settings.accept_invalid_certs)
        .connect_timeout(settings.connect_timeout)
        .redirect(redirects);
    let built = match &settings.identity {
        Some(identity) => reqwest::Identity::from_pem(&identity.pem)
            .and_then(|identity| builder.identity(identity).build()),
        None => builder.build(),
    };
    built.map_err(|source| ClientBuildError { settings, source })
}

impl HttpManager {
    /// Fails instead of falling back to a default client, which would not match the
    /// certificate setting it was built for.
    pub fn new() -> Result<Self, ClientBuildError> {
        Ok(Self {
            verified: build_client(ClientSettings::shared(false))?,
            unverified: build_client(ClientSettings::shared(true))?,
            custom: Default::default(),
            parser: TemplateParser::new(),
            tokens: Default::default(),
            sign_ins: Default::default(),
            files: Files::Disk,
        })
    }

    /// This engine with each body file cached in memory after its first read.
    pub fn reading_files_once(self) -> Self {
        Self {
            files: Files::Once(Default::default()),
            ..self
        }
    }

    /// The client for a request in `env`: certificates are checked unless that environment
    /// turned checks off. A request with no environment is always checked.
    fn client(&self, env: Option<&Environment>) -> &Client {
        match env.is_some_and(|env| env.accept_invalid_certs) {
            true => &self.unverified,
            false => &self.verified,
        }
    }

    /// The client for a request in `env` with `directives`: a shared one unless they ask
    /// for other redirects or connect timeout, then the one built for those, kept.
    fn client_for(
        &self,
        env: Option<&Environment>,
        directives: &Directives,
        identity: Option<Identity>,
    ) -> Result<Client, ClientBuildError> {
        let settings = ClientSettings {
            identity,
            ..ClientSettings::for_request(env, directives)
        };
        if settings == ClientSettings::shared(settings.accept_invalid_certs) {
            return Ok(self.client(env).clone());
        }
        // A panic elsewhere while holding the lock leaves the map whole: keep using it.
        let mut custom = self.custom.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = custom.get(&settings) {
            return Ok(client.clone());
        }
        let client = build_client(settings.clone())?;
        custom.insert(settings, client.clone());
        Ok(client)
    }

    /// The client `directives` ask for, presenting `env`'s client certificate; on failure,
    /// with the stage that failed.
    fn client_presenting(
        &self,
        env: Option<&Environment>,
        directives: &Directives,
    ) -> Result<Client, (RequestStage, BoxError)> {
        let identity = (self.identity(env)).map_err(|e| (RequestStage::Certificate, e))?;
        (self.client_for(env, directives, identity)).map_err(|e| (RequestStage::Client, e.into()))
    }

    /// The client certificate `env` presents, read from its files now; none without one.
    fn identity(&self, env: Option<&Environment>) -> Result<Option<Identity>, BoxError> {
        let Some(cert) = env.and_then(|env| env.client_certificate.as_ref()) else {
            return Ok(None);
        };
        let read = |path: &str| {
            self.files
                .read(path)
                .map_err(|why| format!("{path:?}: {why}"))
        };
        let certificate = read(&cert.certificate)?;
        let key = cert.key.as_deref().map(read).transpose()?;
        let pem = client_cert::identity(
            client_cert::Pem {
                path: &cert.certificate,
                bytes: &certificate,
            },
            cert.key
                .as_deref()
                .zip(key.as_deref())
                .map(|(path, bytes)| client_cert::Pem { path, bytes }),
            cert.passphrase.as_ref(),
        )
        .map_err(|source| client_cert::EnvCertError {
            environment: env.map(|env| env.name.clone()).unwrap_or_default(),
            source,
        })?;
        Ok(Some(Identity {
            certificate: cert.certificate.clone(),
            pem,
        }))
    }

    /// `req` with each `{{$auth.token("id")}}` filled with an access token for the config
    /// `id` of `env`, fetched or reused. One that takes a user at a browser is asked for
    /// through `asker`, or can't be had without one.
    pub async fn with_tokens(
        &self,
        req: ApiRequest,
        env: Option<&Environment>,
        asker: Option<&Asker>,
    ) -> Result<ApiRequest, RequestError> {
        let mut tokens = HashMap::new();
        for id in oauth::token_ids(&req) {
            let token = (self.token_for(&id, env, asker).await).map_err(|why| RequestError {
                stage: RequestStage::Token { id: id.clone() },
                method: map_method(req.method.clone()),
                url: self.sent_url(&req.url, env),
                source: why.into(),
            })?;
            tokens.insert(id, token);
        }
        Ok(oauth::with_tokens(req, &tokens))
    }

    /// `url` with `env` filled in, as it goes out: see [`sent_url`].
    fn sent_url(&self, url: &str, env: Option<&Environment>) -> String {
        sent_url::sent(&sent_url::fill_all(url, |p| {
            self.parser.parse_string(p, env)
        }))
    }

    /// The access token for the auth config `id` of `env`.
    async fn token_for(
        &self,
        id: &str,
        env: Option<&Environment>,
        asker: Option<&Asker>,
    ) -> Result<String, String> {
        let env = env.ok_or("no environment is active, and auth configs live in one")?;
        let fill = |text: &str| self.parser.parse_string(text, Some(env));
        let config = oauth::config(&env.auth, id, &fill)?;
        let asker = asker.filter(|_| config.grant.at_a_browser().is_some());
        let Some(asker) = asker else {
            return self.held_or_fetched(config, env).await;
        };
        // One sign-in at a time, held through it: another request that waits for the same
        // one finds its token here, and one that waits for its own doesn't cover it.
        let _turn = self.sign_ins.lock().await;
        // Err: no token is held, or it won't renew, which signing in again mends.
        if let Ok(token) = self.held_or_fetched(config.clone(), env).await {
            return Ok(token);
        }
        let token = sign_in_flow::token(self, (id, &config), env, asker).await?;
        let access_token = token.access_token.clone();
        self.tokens.lock().await.insert(config, token);
        Ok(access_token)
    }

    /// The access token held for `config` if it can still be sent, else a new one from the
    /// server, which is held from then on.
    async fn held_or_fetched(
        &self,
        config: oauth::Config,
        env: &Environment,
    ) -> Result<String, String> {
        let mut tokens = self.tokens.lock().await;
        let token = match oauth::next(tokens.get(&config), unix_now()) {
            Next::Use(token) => return Ok(token.access_token.clone()),
            Next::Refresh(refresh_token) => {
                self.refreshed_token(&config, refresh_token, env).await?
            }
            Next::Fetch => (self.fetch_token(oauth::token_request(&config)?, env)).await?,
        };
        let access_token = token.access_token.clone();
        tokens.insert(config, token);
        Ok(access_token)
    }

    /// A token of `config` renewed with `refresh_token`, or fetched as the first one was
    /// when that fails. A refresh token runs out too; only trying it tells. When both fail,
    /// the reason has both.
    async fn refreshed_token(
        &self,
        config: &oauth::Config,
        refresh_token: &str,
        env: &Environment,
    ) -> Result<Token, String> {
        let request = oauth::refresh_request(config, refresh_token);
        let refused = match self.fetch_token(request, env).await {
            Ok(token) => return Ok(oauth::renewed(token, refresh_token)),
            Err(refused) => refused,
        };
        let fetched = match oauth::token_request(config) {
            Ok(request) => self.fetch_token(request, env).await,
            Err(why) => Err(why),
        };
        fetched.map_err(|why| format!("{why} (after its refresh failed: {refused})"))
    }

    /// The token the server answers `request` with.
    pub async fn fetch_token(
        &self,
        request: TokenRequest,
        env: &Environment,
    ) -> Result<Token, String> {
        let (status, body) = self.post_form(&request, env).await?;
        oauth::token(status, &body, unix_now())
            .map_err(|why| format!("POST {}: {why}", request.url))
    }

    /// The status and body the server answers `request` with.
    pub async fn post_form(
        &self,
        request: &TokenRequest,
        env: &Environment,
    ) -> Result<(u16, String), String> {
        let failed = |why: String| format!("POST {}: {why}", request.url);
        let headers = request.headers.iter().fold(
            self.client(Some(env)).post(&request.url),
            |builder, (name, value)| builder.header(name, value),
        );
        let response = headers
            .body(request.body.clone())
            .send()
            .await
            .map_err(|e| failed(errors::chain(&e)))?;
        let status = response.status().as_u16();
        let body = response.text().await;
        body.map(|body| (status, body))
            .map_err(|e| failed(errors::chain(&e)))
    }

    /// `builder` with `body`'s content, `{{variables}}` filled from `active_env`, unless its
    /// type is None: switching type keeps the old content, which None must not send. A
    /// body that names files, or is `multipart`, goes out as [`body_files::assembled`]
    /// makes it; or the file that can't be read.
    /// `builder` with the body `method` sends: a GraphQL request's query and variables as
    /// JSON, any other request's body as [`Self::with_body`] sends it.
    fn body_for(
        &self,
        builder: reqwest::RequestBuilder,
        method: &HttpMethod,
        body: RequestBody,
        multipart: bool,
        active_env: Option<&Environment>,
    ) -> Result<reqwest::RequestBuilder, BoxError> {
        match method {
            HttpMethod::GRAPHQL => Ok(self.with_graphql_body(builder, body, active_env)?),
            _ => Ok(self.with_body(builder, body, multipart, active_env)?),
        }
    }

    /// `builder` with `body`, a GraphQL request's text, filled and then sent as
    /// `{"query", "variables"}`: filled first, so a value with quotes in it stays inside
    /// its JSON string.
    fn with_graphql_body(
        &self,
        builder: reqwest::RequestBuilder,
        body: RequestBody,
        active_env: Option<&Environment>,
    ) -> Result<reqwest::RequestBuilder, crate::graphql::GraphqlError> {
        let text = self
            .parser
            .parse_string(body.content.as_deref().unwrap_or_default(), active_env);
        Ok(builder.body(crate::graphql::body(&text)?))
    }

    fn with_body(
        &self,
        builder: reqwest::RequestBuilder,
        body: RequestBody,
        multipart: bool,
        active_env: Option<&Environment>,
    ) -> Result<reqwest::RequestBuilder, body_files::FileError> {
        let (BodyType::RawJson | BodyType::RawText | BodyType::FormData, Some(raw)) =
            (body.body_type, body.content)
        else {
            return Ok(builder);
        };
        let text = self.parser.parse_string(&raw, active_env);
        if !multipart && !body_files::has_files(&text) {
            return Ok(builder.body(text));
        }
        let bytes = body_files::assembled(&text, multipart, |path| self.files.read(path))?;
        Ok(builder.body(bytes))
    }

    /// [`HttpManager::execute_tapped`] with no tap, as most tests want.
    #[cfg(test)]
    pub async fn execute(
        &self,
        req_data: ApiRequest,
        active_env: Option<&Environment>,
        cookie_jar: &CookieJar,
    ) -> Result<ApiResponse, RequestError> {
        self.execute_tapped(req_data, active_env, cookie_jar, Tap::default())
            .await
    }

    /// Sends `req_data` with `{{variables}}` from `active_env`, adding the cookies from
    /// `cookie_jar` that belong to the resolved URL: a WebSocket request as a conversation,
    /// any other as one HTTP exchange, whose streamed response is read as `tap` says.
    pub async fn execute_tapped(
        &self,
        req_data: ApiRequest,
        active_env: Option<&Environment>,
        cookie_jar: &CookieJar,
        tap: Tap,
    ) -> Result<ApiResponse, RequestError> {
        match req_data.method {
            HttpMethod::WEBSOCKET => self.converse(req_data, active_env).await,
            _ => self.exchange(req_data, active_env, cookie_jar, tap).await,
        }
    }

    /// Holds the WebSocket conversation `req` asks for, as [`HttpManager::execute`] says.
    async fn converse(
        &self,
        req: ApiRequest,
        env: Option<&Environment>,
    ) -> Result<ApiResponse, RequestError> {
        let start_time = Instant::now();
        let (opening, url) = self.socket(req, env).await?;
        let talk = websocket_client::converse(opening)
            .await
            .map_err(|failure| socket_error(&url, failure.into()))?;
        Ok(ApiResponse {
            stream: None,
            status_code: talk.status,
            headers: talk.headers,
            body: websocket::transcript(&talk.messages),
            duration_ms: start_time.elapsed().as_millis(),
            url,
            raw: None,
            messages: Some(talk.messages),
        })
    }

    /// Holds the WebSocket conversation `req` asks for as the app holds it
    /// ([`websocket_client::live`]): open until the user, through `commands`, or the server
    /// closes it, telling `seen` what happens. Returns how it ended.
    pub async fn live(
        &self,
        req: ApiRequest,
        env: Option<&Environment>,
        commands: tokio::sync::mpsc::Receiver<crate::live_socket::Command>,
        seen: tokio::sync::mpsc::Sender<crate::live_socket::Happened>,
    ) -> Result<crate::live_socket::Ending, RequestError> {
        let (opening, url) = self.socket(req, env).await?;
        websocket_client::live(opening, commands, seen)
            .await
            .map_err(|failure| socket_error(&url, failure.into()))
    }

    /// What opening `req`'s socket takes, with its tokens and `{{variables}}` filled in, and
    /// the URL it goes to.
    async fn socket(
        &self,
        req: ApiRequest,
        env: Option<&Environment>,
    ) -> Result<(websocket_client::Opening, String), RequestError> {
        let req = self.with_tokens(req, env, None).await?;
        let url = self.sent_url(&req.url, env);
        let opening = self.opening(req, env, &url);
        opening
            .map(|opening| (opening, url.clone()))
            .map_err(|stage_and_cause| socket_error(&url, stage_and_cause))
    }

    /// What opening `req`'s socket at `url` takes: its headers, the environment's TLS
    /// settings, and its messages with `{{variables}}` filled; on failure, with the stage
    /// that failed. The jar's cookies stay off the handshake, as JetBrains HTTP Client
    /// leaves them off.
    fn opening(
        &self,
        req: ApiRequest,
        env: Option<&Environment>,
        url: &str,
    ) -> Result<websocket_client::Opening, (RequestStage, BoxError)> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        // No body type: a type implied by the messages is not the upgrade's to carry.
        let headers = build_headers(req.headers, &BodyType::None, &self.parser, env)
            .map_err(|e| (RequestStage::Header { name: e.name }, e.source))?;
        let mut request =
            (url.into_client_request()).map_err(|e| (RequestStage::Connect, e.into()))?;
        request.headers_mut().extend(headers);
        let identity = (self.identity(env)).map_err(|e| (RequestStage::Certificate, e))?;
        let settings = ClientSettings::for_request(env, &req.directives);
        let pem = identity.as_ref().map(|identity| identity.pem.as_slice());
        let tls = websocket_client::tls(settings.accept_invalid_certs, pem)
            .map_err(|e| (RequestStage::Client, e.into()))?;
        let messages = req.body.content.unwrap_or_default();
        Ok(websocket_client::Opening {
            request,
            tls,
            connect_timeout: settings.connect_timeout,
            steps: websocket::steps(&self.parser.parse_string(&messages, env)),
            deadline: req.directives.timeout.unwrap_or(websocket::TIMEOUT),
        })
    }

    /// Sends `req_data` as one HTTP exchange, as [`HttpManager::execute`] says.
    async fn exchange(
        &self,
        req_data: ApiRequest,
        active_env: Option<&Environment>,
        cookie_jar: &CookieJar,
        tap: Tap,
    ) -> Result<ApiResponse, RequestError> {
        let start_time = Instant::now();
        let req_data = self.with_tokens(req_data, active_env, None).await?;
        let parsed_url = self.sent_url(&req_data.url, active_env);
        let directives = req_data.directives.clone();
        let method = map_method(req_data.method.clone());
        let error = |stage, source: BoxError| RequestError {
            stage,
            method: method.clone(),
            url: parsed_url.clone(),
            source,
        };
        let mut headers = build_headers(
            req_data.headers,
            &sent_body_type(&req_data.method, &req_data.body.body_type),
            &self.parser,
            active_env,
        )
        .map_err(|e| error(RequestStage::Header { name: e.name }, e.source))?;
        add_cookies_for(&mut headers, cookie_jar, &parsed_url);
        let host_over_https = host_over_https(&parsed_url, &headers);
        let multipart = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(body_files::is_multipart);

        let client = self
            .client_presenting(active_env, &directives)
            .map_err(|(stage, e)| error(stage, e))?;
        let request_builder = client.request(method.clone(), &parsed_url).headers(headers);
        let request_builder = with_timeout(request_builder, directives.timeout);
        let request_builder = self
            .body_for(
                request_builder,
                &req_data.method,
                req_data.body,
                multipart,
                active_env,
            )
            .map_err(|e| error(RequestStage::Body, e))?;

        let response = request_builder
            .send()
            .await
            .map_err(|e| error(send_stage(&e, host_over_https), e.into()))?;
        answer(response, start_time, tap)
            .await
            .map_err(|(status, e)| {
                // An unreadable body is an error, not a placeholder body that would look
                // like the server sent it.
                error(RequestStage::ReadBody { status }, e.into())
            })
    }
}

/// The response `response` answers with, its body read whole, or as a stream as `tap`
/// says; else its status and why its body could not be read.
async fn answer(
    response: reqwest::Response,
    sent: Instant,
    tap: Tap,
) -> Result<ApiResponse, (u16, reqwest::Error)> {
    let head = ApiResponse {
        stream: None,
        messages: None,
        status_code: response.status().as_u16(),
        headers: response_headers(response.headers()),
        body: String::new(),
        duration_ms: sent.elapsed().as_millis(),
        url: response.url().to_string(),
        raw: None,
    };
    let content_type = crate::models::content_type(&head.headers);
    let failed = |e| (head.status_code, e);
    let (bytes, stream) = match stream::kind(content_type) {
        Some(_) => {
            let (bytes, record) =
                (read_stream(response, sent, tap, &head).await).map_err(failed)?;
            (bytes, Some(record))
        }
        None => (response.bytes().await.map_err(failed)?.to_vec(), None),
    };
    let (body, raw) = crate::body_text::decode(bytes, content_type);
    // A stream took as long as it was read; any other response, until its start.
    let duration_ms = match stream {
        Some(_) => sent.elapsed().as_millis(),
        None => head.duration_ms,
    };
    Ok(ApiResponse {
        stream,
        body,
        raw,
        duration_ms,
        ..head
    })
}

/// What a caller hears of a streamed response while it is read, and how it ends the
/// reading before the server does. A response that doesn't stream is read whole, as ever.
#[derive(Debug, Default)]
pub struct Tap {
    /// The longest a stream is read, from when its request was sent; none reads it until
    /// the server ends it, `stop` does, or the request's `@timeout` runs out.
    pub limit: Option<Duration>,
    /// Hears the response's start, then each line as it comes.
    pub news: Option<mpsc::UnboundedSender<Streamed>>,
    /// Ends the reading, for the reason it sends.
    pub stop: Option<mpsc::UnboundedReceiver<stream::Ending>>,
}

/// What a [`Tap`] hears of a streamed response.
#[derive(Debug, Clone, PartialEq)]
pub enum Streamed {
    /// Its status and headers, before any line: an [`ApiResponse`] with no body yet.
    Began(Box<ApiResponse>),
    Line(stream::Line),
}

/// Reads `response`'s stream until it ends, as `tap` says: its bytes, and its lines with
/// why the reading ended. A stream is read until it ends, so its time running out ends it
/// as a response, not as a failure, whether `tap`'s limit or the request's `@timeout` did.
async fn read_stream(
    mut response: reqwest::Response,
    sent: Instant,
    tap: Tap,
    head: &ApiResponse,
) -> Result<(Vec<u8>, stream::Record), reqwest::Error> {
    let Tap { limit, news, stop } = tap;
    // Nobody listening any more (the app closing) is no reason to stop reading.
    let tell = |streamed: Streamed| {
        if let Some(news) = &news {
            news.send(streamed).ok();
        }
    };
    tell(Streamed::Began(Box::new(head.clone())));
    let mut stop = stop;
    let deadline = limit.map(|limit| sent + limit);
    let (mut bytes, mut lines, mut splitter) = (vec![], vec![], stream::Splitter::default());
    let heard = |texts: Vec<String>, lines: &mut Vec<stream::Line>| {
        let elapsed_ms = sent.elapsed().as_millis();
        for text in texts {
            let line = stream::Line { text, elapsed_ms };
            tell(Streamed::Line(line.clone()));
            lines.push(line);
        }
    };
    let ending = loop {
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk,
            ending = stopped(&mut stop) => break ending,
            () = until(deadline) => break stream::Ending::TimedOut,
        };
        match chunk {
            Ok(Some(chunk)) => {
                bytes.extend_from_slice(&chunk);
                heard(splitter.push(&chunk), &mut lines);
            }
            Ok(None) => break stream::Ending::Closed,
            Err(e) if e.is_timeout() => break stream::Ending::TimedOut,
            Err(e) => return Err(e),
        }
    };
    heard(splitter.finish().into_iter().collect(), &mut lines);
    Ok((bytes, stream::Record { lines, ending }))
}

/// Sleeps until `at`, or for ever without one.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

/// The reason `stop` sends; never, without one or once nobody can send.
async fn stopped(stop: &mut Option<mpsc::UnboundedReceiver<stream::Ending>>) -> stream::Ending {
    match stop {
        Some(stop) => match stop.recv().await {
            Some(ending) => ending,
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, EnvVariable, HttpMethod, RequestBody};
    use crate::test_support::{trickling, within};
    use reqwest::header::SET_COOKIE;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpSocket};

    #[test]
    fn test_map_method() {
        assert_eq!(map_method(HttpMethod::GET), Method::GET);
        assert_eq!(map_method(HttpMethod::POST), Method::POST);
        assert_eq!(map_method(HttpMethod::PUT), Method::PUT);
        assert_eq!(map_method(HttpMethod::DELETE), Method::DELETE);
        assert_eq!(map_method(HttpMethod::PATCH), Method::PATCH);
        assert_eq!(map_method(HttpMethod::OPTIONS), Method::OPTIONS);
        assert_eq!(map_method(HttpMethod::HEAD), Method::HEAD);
        assert_eq!(map_method(HttpMethod::GRAPHQL), Method::POST);
        assert_eq!(map_method(HttpMethod::WEBSOCKET).as_str(), "WEBSOCKET");
    }

    #[test]
    fn test_default_content_type() {
        assert_eq!(
            default_content_type(&BodyType::RawJson),
            Some("application/json")
        );
        assert_eq!(default_content_type(&BodyType::RawText), Some("text/plain"));
        assert_eq!(
            default_content_type(&BodyType::FormData),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(default_content_type(&BodyType::None), None);
    }

    #[test]
    fn basic_auth_in_plain_words_is_sent_encoded() {
        let raw = HashMap::from([
            ("authorization".to_string(), "Basic {{user}} pw".to_string()),
            ("X-Note".to_string(), "Basic a b".to_string()),
        ]);
        let env = Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "e".into(),
            name: "e".into(),
            variables: vec![crate::models::EnvVariable {
                key: "user".into(),
                value: "ada".into(),
                enabled: true,
                private: false,
            }],
            accept_invalid_certs: false,
            auth: Default::default(),
        };
        let headers =
            build_headers(raw, &BodyType::None, &TemplateParser::new(), Some(&env)).unwrap();
        assert_eq!(headers["authorization"], "Basic YWRhOnB3");
        assert_eq!(
            headers["x-note"], "Basic a b",
            "only Authorization is encoded"
        );
    }

    #[test]
    fn two_spellings_of_one_header_are_both_sent() {
        let raw = HashMap::from([
            ("Accept".to_string(), "a".to_string()),
            ("accept".to_string(), "b".to_string()),
        ]);
        let headers = build_headers(raw, &BodyType::None, &TemplateParser::new(), None).unwrap();
        let mut sent: Vec<_> = headers.get_all("accept").iter().collect();
        sent.sort();
        assert_eq!(sent, ["a", "b"]);
    }

    #[test]
    fn test_build_headers_default_and_custom() {
        let parser = TemplateParser::new();
        let mut raw = HashMap::new();
        raw.insert("Content-Length".to_string(), "100".to_string());
        raw.insert("X-Custom".to_string(), "value".to_string());

        let headers = build_headers(raw, &BodyType::RawJson, &parser, None).unwrap();
        assert!(!headers.contains_key("content-length"));
        assert_eq!(headers.get("x-custom").unwrap(), "value");
        assert_eq!(headers.get("content-type").unwrap(), "application/json");

        // When Content-Type is explicitly provided
        let mut explicit_raw = HashMap::new();
        explicit_raw.insert("content-type".to_string(), "application/xml".to_string());
        let headers_explicit =
            build_headers(explicit_raw, &BodyType::RawJson, &parser, None).unwrap();
        assert_eq!(
            headers_explicit.get("content-type").unwrap(),
            "application/xml"
        );

        // When body type is None
        let headers_none = build_headers(HashMap::new(), &BodyType::None, &parser, None).unwrap();
        assert!(!headers_none.contains_key("content-type"));
    }

    #[test]
    fn an_invalid_header_is_an_error_naming_it_not_dropped() {
        let parser = TemplateParser::new();
        for (name, value) in [("bad name", "v"), ("X-Token", "line\nbreak")] {
            let raw = HashMap::from([(name.to_string(), value.to_string())]);

            let err = build_headers(raw, &BodyType::None, &parser, None).unwrap_err();

            assert_eq!(err.name, name);
        }
    }

    #[tokio::test]
    async fn a_request_with_an_invalid_header_fails_naming_the_header_but_not_its_value() {
        let mut req = get_request("http://127.0.0.1:1/".to_string());
        req.headers
            .insert("Authorization".to_string(), "Bearer s3cret\n".to_string());

        let err = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap_err()
            .to_string();

        assert!(
            err.starts_with(r#"header "Authorization" of GET http://127.0.0.1:1/: "#),
            "{err}"
        );
        assert!(!err.contains("s3cret"), "{err}");
    }

    /// A test server's TLS settings, up to whether it asks for client certificates.
    fn server_tls() -> tokio_rustls::rustls::ConfigBuilder<
        tokio_rustls::rustls::ServerConfig,
        tokio_rustls::rustls::WantsVerifier,
    > {
        tokio_rustls::rustls::ServerConfig::builder_with_provider(websocket_client::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
    }

    /// An HTTPS server on 127.0.0.1 with a freshly generated self-signed certificate, so no
    /// client can verify it. It answers every request with 200 "ok".
    async fn self_signed_https_server() -> std::net::SocketAddr {
        use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

        let issued = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(issued.signing_key.serialize_der()));
        let config = server_tls()
            .with_no_client_auth()
            .with_single_cert(vec![issued.cert.der().clone()], key)
            .unwrap();
        serve_tls(config).await
    }

    /// An HTTPS server like [`self_signed_https_server`] that also asks each client for a
    /// certificate signed by its own CA, and refuses one without; with the PEM of such a
    /// client certificate and of its key.
    async fn client_certificate_server() -> (std::net::SocketAddr, String, String) {
        let (config, cert, key) = client_certificate_config();
        (serve_tls(config).await, cert, key)
    }

    /// The TLS settings of a server that asks for a client certificate from its own fresh
    /// CA, and such a certificate and its key as PEM.
    fn client_certificate_config() -> (tokio_rustls::rustls::ServerConfig, String, String) {
        use rcgen::{
            BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
        };
        use tokio_rustls::rustls::{
            RootCertStore,
            pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
            server::WebPkiClientVerifier,
        };

        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let mut client_params = CertificateParams::new(vec!["client".to_string()]).unwrap();
        client_params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ClientAuth);
        let client_key = KeyPair::generate().unwrap();
        let client = client_params.signed_by(&client_key, &issuer).unwrap();

        let mut roots = RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let verifier = WebPkiClientVerifier::builder_with_provider(
            std::sync::Arc::new(roots),
            websocket_client::provider(),
        )
        .build()
        .unwrap();
        let server = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(server.signing_key.serialize_der()));
        let config = server_tls()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![server.cert.der().clone()], key)
            .unwrap();
        (config, client.pem(), client_key.serialize_pem())
    }

    /// Serves `config` on 127.0.0.1, answering every request with 200 "ok".
    async fn serve_tls(config: tokio_rustls::rustls::ServerConfig) -> std::net::SocketAddr {
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                // A verifying client aborts the handshake, so a failed accept is expected
                // here, not an error in the test.
                let Ok(mut tls) = acceptor.clone().accept(socket).await else {
                    continue;
                };
                let mut request = [0; 1024];
                let request_bytes = tls.read(&mut request).await.unwrap();
                assert!(request_bytes > 0, "client sent no request");
                tls.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                )
                .await
                .unwrap();
            }
        });
        addr
    }

    fn environment(accept_invalid_certs: bool) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            id: "e".into(),
            name: "Dev".into(),
            variables: vec![],
            accept_invalid_certs,
        }
    }

    /// `files` written to a fresh folder, by name; the folder's path.
    fn written(files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("reqtuitui-certs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap();
        }
        dir
    }

    fn presenting(certificate: &std::path::Path, key: Option<&std::path::Path>) -> Environment {
        Environment {
            client_certificate: Some(crate::client_cert::ClientCertificate {
                certificate: certificate.to_string_lossy().into_owned(),
                key: key.map(|key| key.to_string_lossy().into_owned()),
                passphrase: None,
            }),
            ..environment(true)
        }
    }

    /// `key_pem`, a plain PKCS#8 key, encrypted with `passphrase` as openssl writes it.
    fn encrypted(key_pem: &str, passphrase: &str) -> String {
        use pkcs8::pkcs5::pbes2::Parameters;
        let (_, der) = pkcs8::der::Document::from_pem(key_pem).unwrap();
        let params = Parameters::generate_pbkdf2_sha256_aes256cbc(2048, &[7; 16], [9; 16]).unwrap();
        let info = pkcs8::PrivateKeyInfoRef::try_from(der.as_bytes()).unwrap();
        let secret = info.encrypt_with_params(params, passphrase).unwrap();
        secret
            .to_pem("ENCRYPTED PRIVATE KEY", pkcs8::LineEnding::LF)
            .unwrap()
            .to_string()
    }

    /// `cert_pem` and `key_pem` as a PKCS#12 bundle locked with `passphrase`.
    fn bundled(cert_pem: &str, key_pem: &str, passphrase: &str) -> Vec<u8> {
        use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
        let der = |pem: &str| {
            pkcs8::der::Document::from_pem(pem)
                .unwrap()
                .1
                .as_bytes()
                .to_vec()
        };
        let key = PrivateKey::from_der(&der(key_pem)).unwrap();
        let cert = Certificate::from_der(&der(cert_pem)).unwrap();
        let mut store = KeyStore::new();
        let chain = PrivateKeyChain::new(vec![1u8], key, [cert]);
        store.add_entry("me", KeyStoreEntry::PrivateKeyChain(chain));
        store.writer(passphrase).write().unwrap()
    }

    fn locked(
        certificate: &std::path::Path,
        key: Option<&std::path::Path>,
        passphrase: Option<&str>,
    ) -> Environment {
        let mut env = presenting(certificate, key);
        if let Some(cert) = env.client_certificate.as_mut() {
            cert.passphrase = passphrase.map(crate::client_cert::Passphrase::new);
        }
        env
    }

    #[tokio::test]
    async fn a_locked_key_is_presented_once_its_passphrase_is_given() {
        let (addr, cert, key) = client_certificate_server().await;
        let dir = written(&[
            ("me.crt", &cert),
            ("locked.key", &encrypted(&key, "s3cret")),
        ]);
        std::fs::write(dir.join("me.p12"), bundled(&cert, &key, "s3cret")).unwrap();
        let manager = HttpManager::new().unwrap();
        let url = format!("https://{addr}/");
        let send = |env: Environment| {
            let manager = &manager;
            let url = url.clone();
            async move {
                manager
                    .execute(get_request(url), Some(&env), &CookieJar::default())
                    .await
            }
        };
        let (crt, locked_key, p12) = (
            dir.join("me.crt"),
            dir.join("locked.key"),
            dir.join("me.p12"),
        );

        for env in [
            locked(&crt, Some(&locked_key), Some("s3cret")),
            locked(&p12, None, Some("s3cret")),
        ] {
            assert_eq!(send(env).await.unwrap().status_code, 200);
        }
        for (env, wrong) in [
            (locked(&crt, Some(&locked_key), None), false),
            (locked(&p12, None, Some("guess")), true),
        ] {
            let err = send(env).await.unwrap_err().to_string();
            let why = match wrong {
                true => "the passphrase doesn't open the key",
                false => "the key is protected by a passphrase, and none was given",
            };
            assert!(err.ends_with(why), "{err}");
            assert!(err.contains("REQTUITUI_CERT_PASSPHRASE_DEV"), "{err}");
            assert!(!err.contains("s3cret") && !err.contains("guess"), "{err}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_server_that_asks_for_a_client_certificate_gets_the_environments() {
        let (addr, cert, key) = client_certificate_server().await;
        let dir = written(&[
            ("me.crt", &cert),
            ("me.key", &key),
            ("both.pem", &format!("{cert}{key}")),
        ]);
        let manager = HttpManager::new().unwrap();
        let url = format!("https://{addr}/");
        let send = |env: Environment| {
            let manager = &manager;
            let url = url.clone();
            async move {
                manager
                    .execute(get_request(url), Some(&env), &CookieJar::default())
                    .await
            }
        };

        let separate = presenting(&dir.join("me.crt"), Some(&dir.join("me.key")));
        assert_eq!(send(separate).await.unwrap().status_code, 200);
        let together = presenting(&dir.join("both.pem"), None);
        assert_eq!(send(together).await.unwrap().status_code, 200);
        let refused = send(environment(true)).await.unwrap_err();
        assert!(
            refused.to_string().starts_with(&format!("send GET {url}")),
            "{refused}"
        );

        let missing = dir.join("gone.crt");
        let err = send(presenting(&missing, None))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with(&format!(
                "client certificate for GET {url}: {:?}: read: ",
                missing.to_string_lossy()
            )),
            "{err}"
        );
        let key_only = send(presenting(&dir.join("me.key"), None))
            .await
            .unwrap_err();
        assert!(
            key_only
                .to_string()
                .ends_with("no \"BEGIN CERTIFICATE\" block"),
            "{key_only}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_client_certificate_is_named_by_its_file_never_its_key() {
        let identity = Identity {
            certificate: "me.crt".into(),
            pem: b"-----BEGIN PRIVATE KEY-----\nsecret".to_vec(),
        };
        let settings = ClientSettings {
            identity: Some(identity.clone()),
            ..ClientSettings::shared(false)
        };
        assert_eq!(format!("{identity:?}"), "Identity(\"me.crt\")");
        assert!(!format!("{settings:?}").contains("secret"));
        assert_eq!(
            settings.describe(),
            "certificate checks on, client certificate \"me.crt\""
        );
        let err = build_client(settings).unwrap_err().to_string();
        assert!(
            err.starts_with(
                "build HTTP client (certificate checks on, client certificate \"me.crt\"): "
            ),
            "{err}"
        );
        assert!(!err.contains("secret"), "{err}");
    }

    #[tokio::test]
    async fn a_self_signed_server_is_rejected_by_default() {
        let addr = self_signed_https_server().await;
        let manager = HttpManager::new().unwrap();
        let url = format!("https://{addr}/");

        for env in [None, Some(environment(false))] {
            let err = manager
                .execute(
                    get_request(url.clone()),
                    env.as_ref(),
                    &CookieJar::default(),
                )
                .await
                .unwrap_err();
            let message = crate::errors::chain(&err);
            assert!(
                message.starts_with(&format!("send GET {url}: ")),
                "{message}"
            );
            assert!(message.contains("certificate"), "{message}");
            assert!(
                message.contains("TLS certificate is not trusted"),
                "{message}"
            );
        }
    }

    #[tokio::test]
    async fn an_environment_with_checks_off_reaches_a_self_signed_server() {
        let addr = self_signed_https_server().await;
        let manager = HttpManager::new().unwrap();

        let response = manager
            .execute(
                get_request(format!("https://{addr}/")),
                Some(&environment(true)),
                &CookieJar::default(),
            )
            .await
            .unwrap();

        assert_eq!((response.status_code, response.body.as_str()), (200, "ok"));
    }

    #[test]
    fn certificates_are_checked_unless_the_environment_turns_checks_off() {
        let manager = HttpManager::new().unwrap();
        let env = environment;

        assert!(std::ptr::eq(manager.client(None), &manager.verified));
        assert!(std::ptr::eq(
            manager.client(Some(&env(false))),
            &manager.verified
        ));
        assert!(std::ptr::eq(
            manager.client(Some(&env(true))),
            &manager.unverified
        ));
    }

    #[test]
    fn a_client_build_error_says_so_and_keeps_reqwest_as_the_cause() {
        let cause = Client::new().get("not a url").build().unwrap_err();
        let err = ClientBuildError {
            settings: ClientSettings::shared(true),
            source: cause,
        };

        assert!(
            err.to_string()
                .starts_with("build HTTP client (certificate checks off): "),
            "{err}"
        );
        assert!(std::error::Error::source(&err).is_some_and(|s| s.is::<reqwest::Error>()));
        let request_error = RequestError {
            stage: RequestStage::Client,
            method: Method::GET,
            url: "http://h/".into(),
            source: err.into(),
        };
        assert!(
            request_error.to_string().starts_with(
                "client for GET http://h/: build HTTP client (certificate checks off): "
            ),
            "{request_error}"
        );
    }

    #[test]
    fn response_headers_keep_every_value_in_order() {
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, HeaderValue::from_static("a=1"));
        headers.append(SET_COOKIE, HeaderValue::from_static("b=2"));
        headers.append("x-request-id", HeaderValue::from_static("42"));

        assert_eq!(
            response_headers(&headers),
            [
                ("set-cookie".to_string(), "a=1".to_string()),
                ("set-cookie".to_string(), "b=2".to_string()),
                ("x-request-id".to_string(), "42".to_string()),
            ]
        );
    }

    #[test]
    fn a_non_ascii_header_value_is_shown_not_dropped() {
        let mut headers = HeaderMap::new();
        headers.insert("x-name", HeaderValue::from_bytes(b"caf\xe9").unwrap());

        assert_eq!(
            response_headers(&headers),
            [("x-name".to_string(), "caf\u{FFFD}".to_string())]
        );
    }

    fn jar_for(origin: &str, set_cookies: &[&str]) -> CookieJar {
        let set_cookies: Vec<String> = set_cookies.iter().map(|h| h.to_string()).collect();
        CookieJar::default()
            .store_response_cookies(&set_cookies, origin, unix_now())
            .unwrap()
            .0
    }

    #[test]
    fn jar_cookies_join_the_requests_own_for_matching_urls_only() {
        let jar = jar_for("https://api.example.com/", &["a=1", "b=2"]);
        let url = Url::parse("https://api.example.com/x").unwrap();
        let now = unix_now();

        let mut headers = HeaderMap::new();
        add_jar_cookies(&mut headers, &jar, &url, now);
        assert_eq!(headers.get(COOKIE).unwrap(), "a=1; b=2");

        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("a=mine"));
        add_jar_cookies(&mut headers, &jar, &url, now);
        assert_eq!(headers.get(COOKIE).unwrap(), "a=mine; b=2");

        let mut headers = HeaderMap::new();
        let other = Url::parse("https://evil.test/").unwrap();
        add_jar_cookies(&mut headers, &jar, &other, now);
        assert!(headers.get(COOKIE).is_none());

        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_bytes(b"x=\xff").unwrap());
        add_jar_cookies(&mut headers, &jar, &url, now);
        assert_eq!(headers.get(COOKIE).unwrap().as_bytes(), b"x=\xff");
    }

    /// A server that answers one request with its request line's target as the body.
    async fn echo_target() -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = socket.read(&mut buf).await.unwrap();
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            let target = head.split(' ').nth(1).unwrap_or_default().to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{target}",
                target.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        addr
    }

    #[tokio::test]
    async fn the_query_goes_out_with_each_filled_value_encoded_as_ijhttp_sends_it() {
        let addr = echo_target().await;
        // A global filled in before the engine, as the app and `run` do, then the
        // environment, which the engine fills.
        let globals = [("g".to_string(), "a=b&c d".into())].into();
        let written = format!("http://{addr}/me/{{{{e}}}}?g={{{{g}}}}&e={{{{e}}}}&w=a+b");
        let req = crate::variables::fill_request(get_request(written), &globals, 0, &|_| {
            Err("none".into())
        })
        .unwrap();
        let mut env = environment(false);
        env.variables = vec![EnvVariable {
            key: "e".into(),
            value: "x y/z".into(),
            enabled: true,
            private: false,
        }];
        let response = HttpManager::new()
            .unwrap()
            .execute(req, Some(&env), &CookieJar::default())
            .await
            .unwrap();
        assert_eq!(response.body, "/me/x%20y/z?g=a%3Db%26c+d&e=x+y%2Fz&w=a%2Bb");
    }

    #[tokio::test]
    async fn test_http_manager_execute_success() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                // Echo the request's Cookie header back as the body.
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let cookie = request
                    .lines()
                    .find_map(|l| l.strip_prefix("cookie: "))
                    .unwrap_or("none")
                    .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nSet-Cookie: user=bob; Path=/\r\nContent-Length: {}\r\n\r\n{}",
                    cookie.len(),
                    cookie
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });

        let manager = HttpManager::new().unwrap();
        let req = ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "1".to_string(),
            name: "Test".to_string(),
            url: format!("http://{}", addr),
            method: HttpMethod::POST,
            headers: HashMap::new(),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type: BodyType::RawText,
                content: Some("ping".to_string()),
            },
            save_to: None,
            directives: Default::default(),
        };

        let origin = format!("http://{}/", addr);
        let jar = jar_for(&origin, &["sid=1"]).store(
            crate::cookies::parse_set_cookie(
                "other=2",
                &Url::parse("http://other.test/").unwrap(),
                unix_now(),
            )
            .unwrap(),
            unix_now(),
        );

        let result = manager.execute(req, None, &jar).await;
        assert!(result.is_ok());
        let resp = result.unwrap();
        assert_eq!(resp.status_code, 200);
        // Only the cookie this host set is sent.
        assert_eq!(resp.body, "sid=1");
        assert_eq!(resp.url, origin);
        assert!(
            resp.headers
                .contains(&("set-cookie".to_string(), "user=bob; Path=/".to_string()))
        );
    }

    /// A server that answers one request with the body it received, read to its
    /// `Content-Length` (none means empty).
    async fn body_echo_server() -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut buf = [0u8; 1024];
            let head_end = loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "unexpected EOF reading the request head");
                received.extend_from_slice(&buf[..n]);
                if let Some(at) = received.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&received[..head_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .map_or(0, |v| v.trim().parse().unwrap());
            while received.len() < head_end + length {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "unexpected EOF reading the request body");
                received.extend_from_slice(&buf[..n]);
            }
            let body = &received[head_end..head_end + length];
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        });
        addr
    }

    // Switching body type keeps the old content (Ctrl+B), so None must ignore it.
    #[tokio::test]
    async fn only_a_body_type_other_than_none_sends_the_content() {
        for (body_type, sent) in [(BodyType::None, ""), (BodyType::RawText, "leftover")] {
            let addr = body_echo_server().await;
            let mut req = get_request(format!("http://{addr}"));
            req.method = HttpMethod::POST;
            let req_type = format!("{body_type:?}");
            req.body = RequestBody {
                body_type,
                content: Some("leftover".to_string()),
            };
            let manager = HttpManager::new().unwrap();
            let resp = manager
                .execute(req, None, &CookieJar::default())
                .await
                .unwrap();
            assert_eq!(resp.body, sent, "{req_type}");
        }
    }

    /// A file under the system's temp folder holding `bytes`, and its path.
    fn temp_file(bytes: &[u8]) -> String {
        let path = std::env::temp_dir().join(format!("reqtuitui-body-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn posted(addr: std::net::SocketAddr, headers: &[(&str, &str)], body: &str) -> ApiRequest {
        let mut req = get_request(format!("http://{addr}"));
        req.method = HttpMethod::POST;
        req.headers = headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        req.body = RequestBody {
            body_type: BodyType::RawText,
            content: Some(body.to_string()),
        };
        req
    }

    #[tokio::test]
    async fn a_body_file_goes_out_as_its_bytes_inside_crlf_multipart_lines() {
        let photo = temp_file(&[0, 255, b'\n', 7]);
        let body = format!("--X\nContent-Disposition: form-data; name=\"p\"\n\n< {photo}\n--X--");
        let addr = body_echo_server().await;
        let req = posted(
            addr,
            &[("Content-Type", "multipart/form-data; boundary=X")],
            &body,
        );
        let resp = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap();
        assert_eq!(
            resp.raw.unwrap(),
            b"--X\r\nContent-Disposition: form-data; name=\"p\"\r\n\r\n\x00\xff\n\x07\r\n--X--"
        );
    }

    #[tokio::test]
    async fn a_multipart_body_without_files_still_goes_out_with_crlf_lines() {
        let addr = body_echo_server().await;
        let body = "--X\nContent-Disposition: form-data; name=\"a\"\n\nv\n--X--";
        let req = posted(
            addr,
            &[("Content-Type", "multipart/form-data; boundary=X")],
            body,
        );
        let resp = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap();
        assert_eq!(resp.body, body.replace('\n', "\r\n"));
    }

    #[tokio::test]
    async fn a_load_engine_reads_each_body_file_once() {
        let path = temp_file(b"first");
        let manager = HttpManager::new().unwrap().reading_files_once();
        for want in ["first", "first"] {
            let addr = body_echo_server().await;
            let resp = manager
                .execute(
                    posted(addr, &[], &format!("< {path}")),
                    None,
                    &CookieJar::default(),
                )
                .await
                .unwrap();
            assert_eq!(resp.body, want);
            std::fs::write(&path, b"second").unwrap();
        }
        let addr = body_echo_server().await;
        let fresh = HttpManager::new().unwrap();
        let resp = fresh
            .execute(
                posted(addr, &[], &format!("< {path}")),
                None,
                &CookieJar::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.body, "second",
            "an app engine reads the file as it now is"
        );
    }

    #[tokio::test]
    async fn a_body_file_that_cannot_be_read_stops_the_send() {
        let addr = body_echo_server().await;
        let gone = std::env::temp_dir().join("reqtuitui-no-such-body-file");
        let gone = gone.to_str().unwrap();
        let req = posted(addr, &[], &format!("a\n< {gone}"));
        let error = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap_err();
        let text = errors::chain(&error);
        assert!(
            text.starts_with(&format!(
                "body of POST http://{addr}: body file \"{gone}\": "
            )),
            "{text}"
        );
    }

    /// What a test WebSocket server does once a client is connected.
    #[derive(Clone, Copy)]
    enum Peer {
        /// Sends each text message back.
        Echo,
        /// Sends the handshake's `X-Token` and `Cookie` headers as one message, then closes.
        Greet,
        /// Closes at once.
        Close,
        /// Says nothing and waits for the client to go.
        Silent,
    }

    /// Plays `peer` on `stream` once its WebSocket handshake is done.
    #[allow(
        clippy::result_large_err,
        reason = "tungstenite fixes the handshake callback's error type"
    )]
    async fn play<S>(stream: S, peer: Peer)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as Frame;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let mut greeting = String::new();
        let read = |request: &Request, response: Response| {
            let header = |name| {
                let value = request.headers().get(name);
                value
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default()
            };
            greeting = format!("x-token={}; cookie={}", header("x-token"), header("cookie"));
            Ok(response)
        };
        // A client that gives up mid-handshake is not an error in the test.
        let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, read).await else {
            return;
        };
        match peer {
            Peer::Echo => {
                while let Some(Ok(frame)) = socket.next().await {
                    if let Frame::Text(text) = frame {
                        socket.send(Frame::Text(text)).await.unwrap();
                    }
                }
            }
            Peer::Greet => {
                socket.send(Frame::text(greeting)).await.unwrap();
                socket.close(None).await.unwrap();
            }
            Peer::Close => socket.close(None).await.unwrap(),
            Peer::Silent => while let Some(Ok(_)) = socket.next().await {},
        }
    }

    /// A plain WebSocket server on 127.0.0.1 playing `peer` with each client.
    async fn websocket_server(peer: Peer) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(play(socket, peer));
            }
        });
        addr
    }

    /// A WebSocket server over TLS with `config` that echoes.
    async fn secure_websocket_server(
        config: tokio_rustls::rustls::ServerConfig,
    ) -> std::net::SocketAddr {
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                // A verifying client aborts the handshake: expected, not a test failure.
                if let Ok(tls) = acceptor.clone().accept(socket).await {
                    tokio::spawn(play(tls, Peer::Echo));
                }
            }
        });
        addr
    }

    /// The TLS settings of a server with a fresh self-signed certificate for 127.0.0.1.
    fn self_signed() -> tokio_rustls::rustls::ServerConfig {
        use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        let issued = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(issued.signing_key.serialize_der()));
        server_tls()
            .with_no_client_auth()
            .with_single_cert(vec![issued.cert.der().clone()], key)
            .unwrap()
    }

    /// A WebSocket request to `url` sending `messages`, giving up after a few seconds so a
    /// broken conversation fails the test soon.
    fn websocket(url: String, messages: &str) -> ApiRequest {
        let directives = crate::directives::Directives {
            timeout: Some(Duration::from_secs(5)),
            ..Default::default()
        };
        ApiRequest {
            method: HttpMethod::WEBSOCKET,
            directives: Box::new(directives),
            body: RequestBody {
                body_type: BodyType::RawText,
                content: Some(messages.into()),
            },
            ..get_request(url)
        }
    }

    /// `response`'s conversation as `> sent` and `< received` lines.
    fn said(response: &ApiResponse) -> Vec<String> {
        let messages = response.messages.as_deref().unwrap();
        crate::websocket::transcript(messages)
            .lines()
            .map(String::from)
            .collect()
    }

    #[tokio::test]
    async fn a_websocket_request_sends_its_filled_messages_and_reads_the_replies() {
        let addr = websocket_server(Peer::Echo).await;
        let env = Environment {
            variables: vec![crate::models::EnvVariable {
                key: "n".into(),
                value: "2".into(),
                enabled: true,
                private: false,
            }],
            ..environment(false)
        };
        let request = websocket(
            format!("ws://{addr}/chat"),
            "===\none\n=== wait-for-server\ntwo {{n}}",
        );
        let response = HttpManager::new()
            .unwrap()
            .execute(request, Some(&env), &CookieJar::default())
            .await
            .unwrap();
        assert_eq!(response.status_code, 101);
        assert!(
            response
                .headers
                .iter()
                .any(|(name, _)| name == "sec-websocket-accept"),
            "{:?}",
            response.headers
        );
        assert_eq!(said(&response), ["> one", "< one", "> two 2", "< two 2"]);
        assert_eq!(response.body, "> one\n< one\n> two 2\n< two 2");
        assert_eq!(response.url, format!("ws://{addr}/chat"));
    }

    #[tokio::test]
    async fn the_handshake_carries_the_requests_headers_but_not_the_jars_cookies() {
        let addr = websocket_server(Peer::Greet).await;
        let url = format!("ws://{addr}/");
        let (jar, _) = CookieJar::default()
            .store_from_headers(
                &[("Set-Cookie".into(), "s=1".into())],
                &format!("http://{addr}/"),
                unix_now(),
            )
            .unwrap();
        let mut request = websocket(url, "");
        request.headers.insert("X-Token".into(), "t-1".into());
        let response = HttpManager::new()
            .unwrap()
            .execute(request, None, &jar)
            .await
            .unwrap();
        assert_eq!(said(&response), ["< x-token=t-1; cookie="]);
    }

    #[tokio::test]
    async fn a_server_that_closes_or_stays_silent_while_awaited_fails_the_request() {
        let manager = HttpManager::new().unwrap();
        let awaiting = "=== wait-for-server\nnever sent";
        let addr = websocket_server(Peer::Close).await;
        let url = format!("ws://{addr}/");
        let err = manager
            .execute(
                websocket(url.clone(), awaiting),
                None,
                &CookieJar::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "talk to WEBSOCKET {url}: the server closed the connection before its awaited message"
            )
        );

        let addr = websocket_server(Peer::Silent).await;
        let url = format!("ws://{addr}/");
        let mut request = websocket(url.clone(), awaiting);
        request.directives.timeout = Some(Duration::from_millis(200));
        let started = Instant::now();
        let err = manager
            .execute(request, None, &CookieJar::default())
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            err.to_string(),
            format!("talk to WEBSOCKET {url}: no message from the server before the timeout")
        );
    }

    #[tokio::test]
    async fn a_silent_server_after_the_last_message_ends_the_conversation() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message as Frame;
        // A server that says nothing and tells whether the client closed with a Close
        // frame, as against dropping the connection.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let closed = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(frame)) = socket.next().await {
                if let Frame::Close(_) = frame {
                    return true;
                }
            }
            false
        });
        let response = HttpManager::new()
            .unwrap()
            .execute(
                websocket(format!("ws://{addr}/"), "hello"),
                None,
                &CookieJar::default(),
            )
            .await
            .unwrap();
        assert_eq!(said(&response), ["> hello"]);
        assert!(
            closed.await.unwrap(),
            "the client closes with a Close frame"
        );
    }

    #[tokio::test]
    async fn a_websocket_that_cannot_connect_fails_naming_it() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        drop(listener);
        let err = HttpManager::new()
            .unwrap()
            .execute(websocket(url.clone(), "hi"), None, &CookieJar::default())
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .starts_with(&format!("connect WEBSOCKET {url}: ")),
            "{err}"
        );
        let not_a_socket = websocket("http://h/".into(), "hi");
        let err = HttpManager::new()
            .unwrap()
            .execute(not_a_socket, None, &CookieJar::default())
            .await
            .unwrap_err();
        assert!(
            err.to_string().starts_with("connect WEBSOCKET http://h/: "),
            "{err}"
        );
    }

    #[tokio::test]
    async fn wss_checks_the_certificate_unless_the_environment_turns_checks_off() {
        let addr = secure_websocket_server(self_signed()).await;
        let url = format!("wss://{addr}/");
        let manager = HttpManager::new().unwrap();
        let send = |env: Environment| {
            let (manager, url) = (&manager, url.clone());
            async move {
                manager
                    .execute(websocket(url, "hi"), Some(&env), &CookieJar::default())
                    .await
            }
        };
        let refused = send(environment(false)).await.unwrap_err().to_string();
        assert!(
            refused.starts_with(&format!("connect WEBSOCKET {url}: ")),
            "{refused}"
        );
        let response = send(environment(true)).await.unwrap();
        assert_eq!(said(&response), ["> hi", "< hi"]);
    }

    #[tokio::test]
    async fn wss_presents_the_environments_client_certificate() {
        let (config, cert, key) = client_certificate_config();
        let addr = secure_websocket_server(config).await;
        let dir = written(&[("me.crt", &cert), ("me.key", &key)]);
        let url = format!("wss://{addr}/");
        let manager = HttpManager::new().unwrap();
        let send = |env: Environment| {
            let (manager, url) = (&manager, url.clone());
            async move {
                manager
                    .execute(websocket(url, "hi"), Some(&env), &CookieJar::default())
                    .await
            }
        };
        let presented = presenting(&dir.join("me.crt"), Some(&dir.join("me.key")));
        assert_eq!(said(&send(presented).await.unwrap()), ["> hi", "< hi"]);
        let refused = send(environment(true)).await.unwrap_err().to_string();
        assert!(
            refused.starts_with(&format!("connect WEBSOCKET {url}: ")),
            "{refused}"
        );
        let missing = send(presenting(&dir.join("gone.crt"), None))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            missing.starts_with(&format!("client certificate for WEBSOCKET {url}: ")),
            "{missing}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn get_request(url: String) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "1".to_string(),
            name: "Test".to_string(),
            url,
            method: HttpMethod::GET,
            headers: HashMap::new(),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type: BodyType::None,
                content: None,
            },
            save_to: None,
            directives: Default::default(),
        }
    }

    #[tokio::test]
    async fn a_failed_send_names_method_and_url_and_keeps_the_cause() {
        // A port bound but never listened on refuses connections. It stays bound until the
        // test ends, so a test running alongside cannot be handed it. Binding and dropping a
        // listener instead freed the port, and a parallel test's server could take it and
        // answer, which failed this test now and then.
        let closed = TcpSocket::new_v4().unwrap();
        closed.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let url = format!("http://{}/users", closed.local_addr().unwrap());

        let err = HttpManager::new()
            .unwrap()
            .execute(get_request(url.clone()), None, &CookieJar::default())
            .await
            .unwrap_err();

        assert!(err.to_string().starts_with(&format!("send GET {url}: ")));
        let chain = crate::errors::chain(&err);
        assert!(
            chain.contains("refused"),
            "the OS's own words are kept: {chain}"
        );
        assert!(
            err.to_string().starts_with(&format!(
                "send GET {url}: nothing is listening at that host and port"
            )),
            "{err}"
        );
    }

    fn failure(chain: &str) -> SendFailure {
        SendFailure {
            timeout: false,
            connecting: false,
            redirect: false,
            host_over_https: false,
            refused: false,
            chain: chain.to_string(),
        }
    }

    #[test]
    fn only_a_host_header_over_https_counts_as_host_over_https() {
        let with_host = HeaderMap::from_iter([(
            reqwest::header::HOST,
            HeaderValue::from_static("other.test"),
        )]);
        assert!(host_over_https("https://a.test/", &with_host));
        assert!(host_over_https("HTTPS://a.test/", &with_host));
        assert!(!host_over_https("http:", &with_host));
        assert!(!host_over_https("http://a.test/", &with_host));
        assert!(!host_over_https("https://a.test/", &HeaderMap::new()));
    }

    #[test]
    fn well_known_send_failures_get_a_plain_reason() {
        // Cause chains as reqwest, hyper and h2 print them.
        let dns = "error sending request for url (http://nope.invalid/): client error \
                   (Connect): dns error: failed to lookup address information";
        assert!(hint(&failure(dns)).unwrap().contains("(DNS)"));
        for one in [
            "client error (Connect): dns error: no record",
            "failed to lookup address",
        ] {
            assert!(hint(&failure(one)).unwrap().contains("(DNS)"), "{one}");
        }

        let h2 = "error sending request for url (https://a/): client error (SendRequest): \
                  http2 error: stream error received: unspecific protocol error detected";
        assert_eq!(hint(&failure(h2)), None, "no Host header: no Host hint");
        let with_host = SendFailure {
            host_over_https: true,
            ..failure(h2)
        };
        assert!(
            hint(&with_host)
                .unwrap()
                .starts_with("a Host header over HTTPS")
        );

        let timeout = SendFailure {
            timeout: true,
            connecting: true,
            ..failure("operation timed out")
        };
        assert!(
            hint(&timeout)
                .unwrap()
                .starts_with("no connection within 30 s")
        );
        let answer_timeout = SendFailure {
            connecting: false,
            ..timeout
        };
        assert_eq!(
            hint(&answer_timeout),
            Some("no complete answer within the request's @timeout")
        );
        let timeout_at_a_certificate_url = SendFailure {
            timeout: true,
            connecting: true,
            ..failure("error sending request for url (https://a/certificates): timed out")
        };
        assert!(
            hint(&timeout_at_a_certificate_url)
                .unwrap()
                .starts_with("no connection within 30 s"),
            "the URL's words don't decide the hint"
        );
        assert_eq!(
            hint(&failure(
                "error sending request for url (https://a/certificate)"
            )),
            None
        );
        let redirect = SendFailure {
            redirect: true,
            ..failure("too many redirects")
        };
        assert_eq!(
            hint(&redirect),
            Some("the server redirected too many times")
        );
        assert_eq!(hint(&failure("connection reset by peer")), None);
        let refused = SendFailure {
            refused: true,
            ..failure("No connection could be made because the target machine actively refused it.")
        };
        assert!(hint(&refused).unwrap().starts_with("nothing is listening"));
        assert_eq!(
            hint(&failure("tcp connect error: Connection refused")),
            None,
            "the kind decides, not the words"
        );
    }

    #[test]
    fn a_refused_connection_is_found_among_the_causes() {
        /// An error whose cause is `0`, as reqwest's and hyper's wrap the OS's.
        #[derive(Debug)]
        struct Wrapping(std::io::Error);
        impl std::fmt::Display for Wrapping {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("client error (Connect)")
            }
        }
        impl std::error::Error for Wrapping {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let refused = || std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert!(super::refused(&refused()));
        assert!(super::refused(&Wrapping(refused())), "found below the top");
        let reset = Wrapping(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        assert!(!super::refused(&reset));
    }

    #[tokio::test]
    async fn an_unreadable_body_is_an_error_with_the_status() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 1024];
            let request_bytes = socket.read(&mut buf).await.unwrap();
            assert!(request_bytes > 0, "client sent no request");
            // Promise 100 bytes, send 5, then hang up mid-body.
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello")
                .await
                .unwrap();
        });
        let url = format!("http://{}/", addr);

        let err = HttpManager::new()
            .unwrap()
            .execute(get_request(url.clone()), None, &CookieJar::default())
            .await
            .unwrap_err();

        assert!(
            err.to_string()
                .starts_with(&format!("read body of GET {url} (status 200): "))
        );
    }

    /// A server that answers one request with `head` and then `body`'s bytes.
    async fn answering(head: &'static str, body: &'static [u8]) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 1024];
            let request_bytes = socket.read(&mut buf).await.unwrap();
            assert!(request_bytes > 0, "client sent no request");
            let head = format!("{head}\r\nContent-Length: {}\r\n\r\n", body.len());
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        });
        addr
    }

    /// A server that answers one request with its own head as the body.
    async fn head_echo_server() -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = read_request(&mut socket).await;
            let answer = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{head}",
                head.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
        });
        addr
    }

    fn directed(url: String, lines: &[&str]) -> ApiRequest {
        ApiRequest {
            directives: Box::new(crate::directives::read(lines.iter().copied())),
            ..get_request(url)
        }
    }

    #[tokio::test]
    async fn a_graphql_request_is_a_json_post_of_its_filled_query_and_variables() {
        let addr = head_echo_server().await;
        let req = ApiRequest {
            method: HttpMethod::GRAPHQL,
            body: RequestBody {
                body_type: BodyType::RawText,
                content: Some(
                    "query { user(name: \"{{who}}\") { id } }\n\n{\"who\": \"{{who}}\"}".into(),
                ),
            },
            ..get_request(format!("http://{addr}/graphql"))
        };
        let env = Environment {
            variables: vec![crate::models::EnvVariable {
                key: "who".into(),
                value: "o'neil".into(),
                enabled: true,
                private: false,
            }],
            ..environment(false)
        };
        let response = HttpManager::new()
            .unwrap()
            .execute(req, Some(&env), &CookieJar::default())
            .await
            .unwrap();
        let (head, body) = response.body.split_once("\r\n\r\n").unwrap();
        let head = head.to_ascii_lowercase();
        assert!(head.starts_with("post /graphql "), "{head}");
        assert!(head.contains("content-type: application/json"), "{head}");
        let sent: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "query": "query { user(name: \"o'neil\") { id } }",
                "variables": {"who": "o'neil"}
            })
        );
    }

    #[tokio::test]
    async fn a_graphql_request_without_a_query_is_not_sent() {
        let req = ApiRequest {
            method: HttpMethod::GRAPHQL,
            ..get_request("http://127.0.0.1:1/graphql".into())
        };
        let err = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "body of POST http://127.0.0.1:1/graphql: GraphQL request has no query"
        );
    }

    #[tokio::test]
    async fn no_redirect_answers_with_the_redirect_itself() {
        let addr = answering("HTTP/1.1 302 Found\r\nLocation: /elsewhere", b"").await;
        let req = directed(format!("http://{addr}/a"), &["# @no-redirect"]);
        let response = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap();
        assert_eq!(response.status_code, 302);
    }

    #[tokio::test]
    async fn no_cookie_jar_still_sends_the_jars_cookies_as_jetbrains_does() {
        for (lines, sent) in [(&[][..], true), (&["# @no-cookie-jar"][..], true)] {
            let addr = head_echo_server().await;
            let jar = jar_for(&format!("http://{addr}/"), &["sid=1"]);
            let req = directed(format!("http://{addr}/a"), lines);
            let response = HttpManager::new()
                .unwrap()
                .execute(req, None, &jar)
                .await
                .unwrap();
            let body = response.body.to_ascii_lowercase();
            assert_eq!(body.contains("cookie: sid=1"), sent, "{lines:?}: {body}");
        }
    }

    #[tokio::test]
    async fn a_timeout_gives_up_on_a_server_that_never_answers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let req = directed(format!("http://{addr}/slow"), &["# @timeout 100 ms"]);
        let started = Instant::now();
        let err = HttpManager::new()
            .unwrap()
            .execute(req, None, &CookieJar::default())
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(10), "{err}");
        assert!(
            err.to_string()
                .starts_with(&format!("send GET http://{addr}/slow: ")),
            "{err}"
        );
        assert_eq!(
            err_hint(&err),
            Some("no complete answer within the request's @timeout")
        );
    }

    const EVENTS: &[&str] = &[": hi\r\n\nda", "ta: {\"n\": 1}\n", "data: last"];

    /// The texts of `response`'s stream's lines, and why it ended.
    fn streamed(response: &ApiResponse) -> (Vec<&str>, stream::Ending) {
        let record = response.stream.as_ref().expect("a stream");
        let texts = record.lines.iter().map(|line| line.text.as_str()).collect();
        (texts, record.ending)
    }

    async fn tapped(request: ApiRequest, tap: Tap) -> ApiResponse {
        let (manager, jar) = (HttpManager::new().unwrap(), CookieJar::default());
        let sending = manager.execute_tapped(request, None, &jar, tap);
        within(sending).await.unwrap()
    }

    #[tokio::test]
    async fn a_stream_is_read_line_by_line_until_the_server_ends_it() {
        let url = trickling("text/event-stream", EVENTS, Duration::ZERO).await;
        let (news, mut heard) = mpsc::unbounded_channel();
        let tap = Tap {
            news: Some(news),
            ..Tap::default()
        };
        let response = tapped(get_request(url), tap).await;
        let lines = [": hi", "", "data: {\"n\": 1}", "data: last"];
        assert_eq!(
            streamed(&response),
            (lines.to_vec(), stream::Ending::Closed)
        );
        assert_eq!(response.body, EVENTS.concat());
        let elapsed: Vec<u128> = (response.stream.as_ref().unwrap().lines.iter())
            .map(|line| line.elapsed_ms)
            .collect();
        assert!(elapsed.is_sorted() && elapsed[3] >= 100, "{elapsed:?}");
        assert!(response.duration_ms >= elapsed[3], "the time it was read");
        let Some(Streamed::Began(head)) = heard.recv().await else {
            panic!("the start first");
        };
        assert_eq!((head.status_code, head.body.as_str()), (200, ""));
        for line in lines {
            let Some(Streamed::Line(heard)) = heard.recv().await else {
                panic!("then {line:?}");
            };
            assert_eq!(heard.text, line);
        }
    }

    #[tokio::test]
    async fn a_stream_ends_at_its_limit_or_when_stopped_as_a_response() {
        const ENDLESS: Duration = Duration::from_secs(30);
        let url = trickling("application/x-ndjson", &["{}\n", "{}\n"], ENDLESS).await;
        let limited = Tap {
            limit: Some(Duration::from_millis(300)),
            ..Tap::default()
        };
        let response = tapped(get_request(url.clone()), limited).await;
        assert_eq!(
            streamed(&response),
            (vec!["{}", "{}"], stream::Ending::TimedOut)
        );

        let (stop, stopped) = mpsc::unbounded_channel();
        let stoppable = Tap {
            stop: Some(stopped),
            ..Tap::default()
        };
        stop.send(stream::Ending::Unsubscribed).unwrap();
        let response = tapped(get_request(url.clone()), stoppable).await;
        assert_eq!(streamed(&response).1, stream::Ending::Unsubscribed);

        let timed = directed(url, &["# @timeout 300 ms"]);
        let response = tapped(timed, Tap::default()).await;
        assert_eq!(
            streamed(&response),
            (vec!["{}", "{}"], stream::Ending::TimedOut)
        );
    }

    #[tokio::test]
    async fn a_stop_nobody_can_send_never_comes() {
        let url = trickling("application/stream+json", &["1\n"], Duration::ZERO).await;
        let (stop, stopped) = mpsc::unbounded_channel::<stream::Ending>();
        drop(stop);
        let tap = Tap {
            stop: Some(stopped),
            ..Tap::default()
        };
        let response = tapped(get_request(url), tap).await;
        assert_eq!(streamed(&response), (vec!["1"], stream::Ending::Closed));
    }

    #[tokio::test]
    async fn a_stream_the_server_cuts_off_is_an_error_naming_its_status() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio::io::BufReader::new(socket);
            let mut line = String::new();
            while line != "\r\n" {
                line.clear();
                socket.read_line(&mut line).await.unwrap();
            }
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                        transfer-encoding: chunked\r\n\r\n8\r\ndata: 1\n\r\n";
            socket.write_all(head.as_bytes()).await.unwrap();
            // Gone before the last chunk: the body is broken, not ended.
        });
        let (manager, jar) = (HttpManager::new().unwrap(), CookieJar::default());
        let sending = manager.execute_tapped(get_request(url), None, &jar, Tap::default());
        let err = within(sending).await.unwrap_err();
        assert!(
            matches!(err.stage, RequestStage::ReadBody { status: 200 }),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_body_that_does_not_stream_is_read_whole() {
        let url = trickling("application/jsonl", &["{}\n", "{}\n"], Duration::ZERO).await;
        let response = tapped(get_request(url), Tap::default()).await;
        assert_eq!(
            (response.stream, response.body.as_str()),
            (None, "{}\n{}\n")
        );
    }

    /// The hint `err` was sent with, if it failed sending.
    fn err_hint(err: &RequestError) -> Option<&'static str> {
        match err.stage {
            RequestStage::Send { hint } => hint,
            _ => None,
        }
    }

    #[test]
    fn a_request_gets_its_own_client_only_for_redirects_or_a_connect_timeout() {
        let none = Directives::default();
        let checks_off = Some(environment(true));
        assert_eq!(
            ClientSettings::for_request(checks_off.as_ref(), &none),
            ClientSettings::shared(true)
        );
        let asked =
            crate::directives::read(["# @no-redirect", "# @connection-timeout 2", "# @timeout 1"]);
        let settings = ClientSettings::for_request(None, &asked);
        assert_eq!(
            (settings.follow_redirects, settings.connect_timeout),
            (false, Duration::from_secs(2))
        );
        assert_eq!(
            settings.describe(),
            "certificate checks on, redirects not followed, connect timeout 2s"
        );
        assert_eq!(
            ClientSettings::shared(true).describe(),
            "certificate checks off"
        );
        let timeout_only = crate::directives::read(["# @timeout 1"]);
        assert_eq!(
            ClientSettings::for_request(None, &timeout_only),
            ClientSettings::shared(false),
            "a timeout is set per request"
        );
        let manager = HttpManager::new().unwrap();
        manager.client_for(None, &asked, None).unwrap();
        manager.client_for(None, &asked, None).unwrap();
        manager.client_for(None, &timeout_only, None).unwrap();
        assert_eq!(manager.custom.lock().unwrap().len(), 1, "built once, kept");
    }

    #[tokio::test]
    async fn a_binary_body_keeps_its_bytes_and_a_charset_decodes_the_text() {
        let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x00, 0xFF];
        // The head, the body sent, the text shown, and the bytes kept beside it.
        type Case = (
            &'static str,
            &'static [u8],
            &'static str,
            Option<&'static [u8]>,
        );
        let cases: [Case; 3] = [
            (
                "HTTP/1.1 200 OK\r\nContent-Type: image/png",
                png,
                "\u{FFFD}PNG\u{0}\u{FFFD}",
                Some(png),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=iso-8859-1",
                b"caf\xE9",
                "café",
                Some(b"caf\xE9"),
            ),
            ("HTTP/1.1 200 OK", "café".as_bytes(), "café", None),
        ];
        for (head, body, text, raw) in cases {
            let addr = answering(head, body).await;
            let response = HttpManager::new()
                .unwrap()
                .execute(
                    get_request(format!("http://{addr}/")),
                    None,
                    &CookieJar::default(),
                )
                .await
                .unwrap();
            assert_eq!(response.body, text, "{head}");
            assert_eq!(response.raw.as_deref(), raw, "{head}");
            assert_eq!(response.bytes(), body, "{head}");
        }
    }

    /// A server for OAuth2 tests: `POST /token` answers `token_status` with
    /// `{"access_token":"tok-N","expires_in":expires_in}` (N counts fetches) and records
    /// each token request; any other path answers with the `Authorization` it was sent.
    async fn token_server(token_status: u16, expires_in: i64) -> (std::net::SocketAddr, Fetches) {
        answering_tokens(move |_, count| match token_status {
            200 => (
                200,
                format!(r#"{{"access_token":"tok-{count}","expires_in":{expires_in}}}"#),
            ),
            status => (status, r#"{"error":"invalid_client"}"#.to_string()),
        })
        .await
    }

    /// The token requests a server was sent, each as `<Authorization> | <form>`.
    type Fetches = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// As [`token_server`], but `POST /token` answers what `answer` gives for the form sent
    /// and the count of token requests so far.
    async fn answering_tokens(
        answer: impl Fn(&str, usize) -> (u16, String) + Send + 'static,
    ) -> (std::net::SocketAddr, Fetches) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fetches = Fetches::default();
        let seen = fetches.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let request = read_request(&mut socket).await;
                let header = |name: &str| {
                    request
                        .lines()
                        .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                        .unwrap_or("")
                        .to_string()
                };
                let (status, body) = if request.starts_with("POST /token ") {
                    let mut fetches = seen.lock().unwrap();
                    let form = request.split("\r\n\r\n").nth(1).unwrap_or("");
                    fetches.push(format!("{} | {form}", header("authorization")));
                    answer(form, fetches.len())
                } else {
                    (200, header("authorization"))
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (addr, fetches)
    }

    /// One whole HTTP request: headers, then as much body as `Content-Length` says, which
    /// may come in a later packet.
    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut bytes = vec![];
        let mut chunk = [0; 4096];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            bytes.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&bytes).to_string();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                })
                .unwrap_or(0);
            if n == 0 || body.len() >= length {
                return text;
            }
        }
    }

    fn oauth_env(addr: std::net::SocketAddr) -> Environment {
        let config = serde_json::json!({
            "Type": "OAuth2",
            "Grant Type": "Client Credentials",
            "Token URL": "{{idp}}/token",
            "Client ID": "app",
            "Client Secret": "{{secret}}",
        });
        let var = |key: &str, value: String| crate::models::EnvVariable {
            key: key.into(),
            value,
            enabled: true,
            private: false,
        };
        Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "dev".into(),
            name: "dev".into(),
            variables: vec![
                var("idp", format!("http://{addr}")),
                var("secret", "s".into()),
            ],
            accept_invalid_certs: false,
            auth: crate::models::AuthConfigs::from([(
                "api".to_string(),
                config.as_object().unwrap().clone(),
            )]),
        }
    }

    fn with_token(url: String) -> ApiRequest {
        let mut req = get_request(url);
        req.headers.insert(
            "Authorization".into(),
            r#"Bearer {{$auth.token("api")}}"#.into(),
        );
        req
    }

    #[tokio::test]
    async fn an_oauth_token_is_fetched_once_and_reused_until_it_expires() {
        let (addr, fetches) = token_server(200, 3600).await;
        let manager = HttpManager::new().unwrap();
        let env = oauth_env(addr);
        let jar = CookieJar::default();
        for _ in 0..2 {
            let response = manager
                .execute(with_token(format!("http://{addr}/api")), Some(&env), &jar)
                .await
                .unwrap();
            assert_eq!(response.body, "Bearer tok-1");
        }
        assert_eq!(
            *fetches.lock().unwrap(),
            ["Basic YXBwOnM= | grant_type=client_credentials"]
        );

        // A token that expires within the margin is fetched again for each request.
        let (addr, fetches) = token_server(200, oauth::EXPIRY_MARGIN).await;
        let env = oauth_env(addr);
        for want in ["Bearer tok-1", "Bearer tok-2"] {
            let response = manager
                .execute(with_token(format!("http://{addr}/api")), Some(&env), &jar)
                .await
                .unwrap();
            assert_eq!(response.body, want);
        }
        assert_eq!(fetches.lock().unwrap().len(), 2);
    }

    /// [`oauth_env`] signing Ada in by password, as a client without a secret.
    fn password_env(addr: std::net::SocketAddr) -> Environment {
        let mut env = oauth_env(addr);
        let config = env.auth.get_mut("api").unwrap();
        config.remove("Client Secret");
        for (key, value) in [
            ("Grant Type", "Password"),
            ("Username", "ada"),
            ("Password", "{{secret}}"),
        ] {
            config.insert(key.into(), value.into());
        }
        env
    }

    const SIGN_IN: &str = " | grant_type=password&username=ada&password=s&client_id=app";
    const REFRESH: &str = " | grant_type=refresh_token&refresh_token=r-1&client_id=app";

    /// What `sends` requests under [`password_env`] each answer or fail with, when signing
    /// in gives a token that has run out and the refresh token `r-1`, and `refresh` answers
    /// a refresh; with the token requests made.
    async fn signed_in(
        sends: usize,
        refresh: impl Fn(usize) -> (u16, String) + Send + 'static,
    ) -> (Vec<Result<String, String>>, Vec<String>) {
        let (addr, fetches) = answering_tokens(move |form, count| {
            match form.starts_with("grant_type=password") {
                true if count > 3 => (400, r#"{"error":"locked"}"#.to_string()),
                true => (
                    200,
                    format!(
                        r#"{{"access_token":"tok-{count}","expires_in":0,"refresh_token":"r-1"}}"#
                    ),
                ),
                false => refresh(count),
            }
        })
        .await;
        let manager = HttpManager::new().unwrap();
        let mut answers = vec![];
        for _ in 0..sends {
            let sent = with_token(format!("http://{addr}/api"));
            let answer = manager
                .execute(sent, Some(&password_env(addr)), &CookieJar::default())
                .await;
            answers.push(
                answer
                    .map(|response| response.body)
                    .map_err(|e| crate::errors::chain(&e)),
            );
        }
        let fetches = fetches.lock().unwrap().clone();
        (answers, fetches)
    }

    fn bearer(count: usize) -> Result<String, String> {
        Ok(format!("Bearer tok-{count}"))
    }

    #[tokio::test]
    async fn a_token_that_ran_out_is_refreshed_without_the_password() {
        let (answers, fetches) = signed_in(3, |count| {
            let token = format!(r#"{{"access_token":"tok-{count}","expires_in":0}}"#);
            (200, token)
        })
        .await;
        assert_eq!(answers, [bearer(1), bearer(2), bearer(3)]);
        // The refreshes gave no new refresh token, so the first one is used again.
        assert_eq!(fetches, [SIGN_IN, REFRESH, REFRESH]);
    }

    #[tokio::test]
    async fn a_refresh_the_server_refuses_signs_in_again_and_both_failing_says_both() {
        let refuse = |_| (400, r#"{"error":"invalid_grant"}"#.to_string());
        let (answers, fetches) = signed_in(3, refuse).await;
        assert_eq!(fetches, [SIGN_IN, REFRESH, SIGN_IN, REFRESH, SIGN_IN]);
        assert_eq!(answers[..2], [bearer(1), bearer(3)]);
        let why = answers[2].as_ref().unwrap_err();
        assert!(
            why.contains(
                "/token: the token endpoint answered 400: locked (after its refresh failed: POST "
            ) && why.ends_with("answered 400: invalid_grant)"),
            "{why}"
        );
    }

    #[tokio::test]
    async fn a_token_that_cannot_be_had_stops_the_request() {
        let (addr, _) = token_server(401, 0).await;
        let manager = HttpManager::new().unwrap();
        let url = format!("http://{addr}/api");
        let jar = CookieJar::default();
        let err = manager
            .execute(with_token(url.clone()), Some(&oauth_env(addr)), &jar)
            .await
            .unwrap_err();
        assert_eq!(
            crate::errors::chain(&err),
            format!(
                r#"auth token "api" for GET {url}: POST http://{addr}/token: the token endpoint answered 401: invalid_client"#
            )
        );
        let err = manager
            .execute(with_token(url.clone()), None, &jar)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                r#"auth token "api" for GET {url}: no environment is active, and auth configs live in one"#
            )
        );
        let unreachable = manager
            .execute(
                with_token(url.clone()),
                Some(&oauth_env("127.0.0.1:1".parse().unwrap())),
                &jar,
            )
            .await
            .unwrap_err();
        assert!(
            unreachable
                .to_string()
                .starts_with(r#"auth token "api" for GET "#),
            "{unreachable}"
        );
        assert!(
            crate::errors::chain(&unreachable).contains("POST http://127.0.0.1:1/token: "),
            "{unreachable}"
        );
    }
}
