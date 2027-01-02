//! Carries out a sign-in at a browser ([`crate::sign_in`] makes its decisions): asks the
//! user through the app, listens for their browser, and gets the token once they are done.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinSet;

use crate::app::UiMessage;
use crate::cookies::unix_now;
use crate::engine::HttpManager;
use crate::models::Environment;
use crate::oauth::{Config, Grant, Page, Token};
use crate::sign_in::{self, Ask, Landing, News, Place, Polled, Prompt, Visit};

/// How long a browser may take to send its request. One often opens a spare connection and
/// sends nothing on it.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest request head read: an address of any length a browser takes fits.
const LONGEST_HEAD: u64 = 64 * 1024;

const CANCELLED: &str = "the sign-in was cancelled";

/// Asks the user of the app to sign in, for one request.
#[derive(Clone)]
pub struct Asker {
    pub ui: mpsc::Sender<UiMessage>,
    /// The id of the request that waits.
    pub request: String,
}

impl Asker {
    /// Err means the app is gone, and the sign-in with it.
    async fn tell(&self, news: News) {
        self.ui.send(UiMessage::SignIn(news)).await.ok();
    }

    /// Shows `prompt` for the auth config `config`; what the user pastes comes on the
    /// receiver, which ends when they cancel.
    async fn ask(&self, config: &str, prompt: Prompt) -> UnboundedReceiver<String> {
        let (pasted, answers) = mpsc::unbounded_channel();
        let ask = Ask {
            request: self.request.clone(),
            config: config.to_string(),
            prompt,
            pasted,
        };
        self.tell(News::Asked(ask)).await;
        answers
    }
}

/// The token of the auth config `id`, read as `config`, once the user `asker` asks has
/// signed in; or why there is none.
pub async fn token(
    http: &HttpManager,
    (id, config): (&str, &Config),
    env: &Environment,
    asker: &Asker,
) -> Result<Token, String> {
    let token = match &config.grant {
        Grant::AuthorizationCode(page) => on_page(http, (id, config), page, env, asker).await,
        Grant::DeviceAuthorization { device_url } => {
            with_code(http, (id, config), device_url, env, asker).await
        }
        Grant::ClientCredentials | Grant::Password { .. } => {
            let request = crate::oauth::token_request(config)?;
            http.fetch_token(request, env).await
        }
    };
    asker.tell(News::Done).await;
    token
}

/// Has the user sign in on `page`, taking the address it ends on from their browser or
/// from what they paste, whichever comes first.
async fn on_page(
    http: &HttpManager,
    (id, config): (&str, &Config),
    page: &Page,
    env: &Environment,
    asker: &Asker,
) -> Result<Token, String> {
    let visit = Arc::new(Visit::new(config, page, secret(), secret()));
    let (mut landings, after) = listening(page.redirect_url.as_deref(), &visit).await;
    let url = visit.url.clone();
    let mut pasted = asker.ask(id, Prompt::Page { url, after }).await;
    let code = loop {
        let address = tokio::select! {
            address = pasted.recv() => address.ok_or(CANCELLED)?,
            Some(landed) = landings.addresses.recv() => match landed {
                Ok(address) => address,
                Err(why) => {
                    asker.tell(News::Note(why)).await;
                    continue;
                }
            },
        };
        match visit.landing(&address) {
            Landing::Code(code) => break code,
            Landing::Refused(why) => return Err(format!("the sign-in was refused: {why}")),
            Landing::NotOurs(why) => asker.tell(News::Note(why)).await,
        }
    };
    let swap = http.fetch_token(visit.token_request(config, &code), env);
    unless_cancelled(swap, &mut pasted).await
}

/// Has the user type a code from `device_url` on the server's page, asking the server for
/// the token until they have.
async fn with_code(
    http: &HttpManager,
    (id, config): (&str, &Config),
    device_url: &str,
    env: &Environment,
    asker: &Asker,
) -> Result<Token, String> {
    let request = sign_in::device_request(config, device_url);
    let (status, body) = http.post_form(&request, env).await?;
    let device =
        sign_in::device(status, &body).map_err(|why| format!("POST {device_url}: {why}"))?;
    let mut answers = asker.ask(id, device.prompt.clone()).await;
    let polling = async {
        let mut interval = device.interval;
        loop {
            tokio::time::sleep(interval).await;
            let request = device.token_request(config);
            let (status, body) = http.post_form(&request, env).await?;
            match sign_in::polled(status, &body, unix_now(), interval) {
                Polled::Done(token) => return Ok(token),
                Polled::Pending(next) => interval = next,
                Polled::Failed(why) => return Err(format!("POST {}: {why}", request.url)),
            }
        }
    };
    let polling = tokio::time::timeout(device.lifetime, polling);
    let polled = async {
        polling
            .await
            .unwrap_or_else(|_| Err("the code ran out before anyone signed in with it".into()))
    };
    unless_cancelled(polled, &mut answers).await
}

/// What `work` comes to, unless the user cancels first.
async fn unless_cancelled(
    work: impl Future<Output = Result<Token, String>>,
    answers: &mut UnboundedReceiver<String>,
) -> Result<Token, String> {
    let cancelled = async { while answers.recv().await.is_some() {} };
    tokio::select! {
        done = work => done,
        () = cancelled => Err(CANCELLED.into()),
    }
}

/// Text nobody can guess, from the characters a verifier may have (RFC 7636 §4.1): two v4
/// UUIDs are 244 bits from the OS's random source.
fn secret() -> String {
    let half = || uuid::Uuid::new_v4().simple().to_string();
    half() + &half()
}

/// An address a browser landed on; or why no more will come.
type Landed = Result<String, String>;

/// The addresses browsers land on here, while this is held.
struct Landings {
    addresses: UnboundedReceiver<Landed>,
    /// Keeps the channel open when nothing listens, so waiting on it waits.
    _open: UnboundedSender<Landed>,
    _listeners: JoinSet<()>,
}

/// Listens where `redirect_url` sends the browser, if it is on this machine; with what the
/// user is told of how their sign-in gets back to the app.
async fn listening(redirect_url: Option<&str>, visit: &Arc<Visit>) -> (Landings, String) {
    let (sender, addresses) = mpsc::unbounded_channel();
    let mut listeners = JoinSet::new();
    let paste = "paste the address your browser ends on here";
    let after = match redirect_url.map(|url| (url, sign_in::place(url))) {
        Some((url, Some(place))) => match bound(&place).await {
            Ok(bound) => {
                for listener in bound {
                    let (place, visit) = (place.clone(), Arc::clone(visit));
                    listeners.spawn(accept(listener, place, visit, sender.clone()));
                }
                format!("Waiting for your browser at {url}. If it can't get there, {paste}.")
            }
            Err(why) => format!("Can't listen at {url} ({why}), so {paste}."),
        },
        Some((url, None)) => format!("When it reaches {url}, {paste}."),
        None => format!("When you have signed in, {paste}."),
    };
    let landings = Landings {
        addresses,
        _open: sender,
        _listeners: listeners,
    };
    (landings, after)
}

/// Listeners on `place`'s addresses. The first must work; the others are for browsers that
/// try them first, and not every machine has them.
async fn bound(place: &Place) -> std::io::Result<Vec<TcpListener>> {
    let mut listeners = vec![];
    for host in &place.hosts {
        match TcpListener::bind((*host, place.port)).await {
            Ok(listener) => listeners.push(listener),
            Err(e) if listeners.is_empty() => return Err(e),
            Err(_) => {}
        }
    }
    Ok(listeners)
}

/// Answers each browser that connects, sending on the addresses that are for `place`.
async fn accept(
    listener: TcpListener,
    place: Place,
    visit: Arc<Visit>,
    landed: UnboundedSender<Landed>,
) {
    let mut answering = JoinSet::new();
    loop {
        let browser = match listener.accept().await {
            Ok((browser, _)) => browser,
            Err(e) => {
                let why =
                    format!("can't wait for your browser any more ({e}), so paste the address");
                landed.send(Err(why)).ok();
                break;
            }
        };
        let (place, visit, landed) = (place.clone(), Arc::clone(&visit), landed.clone());
        answering.spawn(async move {
            // Err is a browser that never asked for a page.
            if let Ok(Some(address)) = answered(browser, &place, &visit).await {
                landed.send(Ok(address)).ok();
            }
        });
        while answering.try_join_next().is_some() {}
    }
}

/// Shows `browser` how its landing went; the address it asked for, if it is `place`'s.
/// Err means it sent no request in time.
async fn answered(
    mut browser: TcpStream,
    place: &Place,
    visit: &Visit,
) -> std::io::Result<Option<String>> {
    let head = tokio::time::timeout(READ_TIMEOUT, head(&mut browser)).await??;
    let address = place.address(&head);
    let landing = address.as_deref().map(|address| visit.landing(address));
    let page = sign_in::page(landing.as_ref());
    // A tab closed before it is shown the page has signed the user in all the same.
    browser.write_all(page.as_bytes()).await.ok();
    browser.shutdown().await.ok();
    Ok(address)
}

/// The head of the request `browser` sends, up to its blank line.
async fn head(browser: &mut TcpStream) -> std::io::Result<String> {
    let mut browser = browser.take(LONGEST_HEAD);
    let mut read = vec![];
    let mut chunk = [0; 4096];
    while !read.windows(4).any(|w| w == b"\r\n\r\n") {
        match browser.read(&mut chunk).await? {
            0 => break,
            n => read.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(String::from_utf8_lossy(&read).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ApiRequest, AuthConfigs};
    use serde_json::{Value, json};
    use std::sync::Mutex;

    type Forms = Arc<Mutex<Vec<String>>>;

    /// A server that answers each POST with what `answer` gives for its path, form and the
    /// count of POSTs so far, and keeps the forms.
    async fn server(
        answer: impl Fn(&str, &str, usize) -> (u16, Value) + Send + 'static,
    ) -> (String, Forms) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let forms = Forms::default();
        let kept = Arc::clone(&forms);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (path, form) = posted(&mut socket).await;
                let count = {
                    let mut kept = kept.lock().unwrap();
                    kept.push(form.clone());
                    kept.len()
                };
                let (status, body) = answer(&path, &form, count);
                let body = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, forms)
    }

    /// The path and whole body of the POST on `socket`.
    async fn posted(socket: &mut TcpStream) -> (String, String) {
        let mut text = String::new();
        let mut chunk = [0; 4096];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            text.push_str(&String::from_utf8_lossy(&chunk[..n]));
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head.to_lowercase();
            let length = length.split("content-length: ").nth(1).unwrap();
            let length: usize = length.lines().next().unwrap().parse().unwrap();
            if body.len() >= length {
                let path = head.split(' ').nth(1).unwrap().to_string();
                return (path, body.to_string());
            }
        }
    }

    fn token_reply(count: usize) -> (u16, Value) {
        (
            200,
            json!({"access_token": format!("tok-{count}"), "expires_in": 3600}),
        )
    }

    /// An environment whose auth config `api` is `config` and what every one here has.
    fn env(server: &str, config: Value) -> Environment {
        let mut all =
            json!({"Type": "OAuth2", "Client ID": "app", "Token URL": format!("{server}/token")});
        let all = all.as_object_mut().unwrap();
        all.extend(config.as_object().unwrap().clone());
        Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "dev".into(),
            name: "dev".into(),
            variables: vec![],
            accept_invalid_certs: false,
            auth: AuthConfigs::from([("api".to_string(), all.clone())]),
        }
    }

    fn page_env(server: &str, redirect_url: &str) -> Environment {
        let config = json!({
            "Grant Type": "Authorization Code", "Auth URL": "https://idp/auth",
            "Redirect URL": redirect_url, "PKCE": true,
        });
        env(server, config)
    }

    fn device_env(server: &str) -> Environment {
        let config = json!({
            "Grant Type": "Device Authorization", "Device Auth URL": format!("{server}/device"),
        });
        env(server, config)
    }

    /// The `Authorization` a request with the `api` token goes out with, or why it doesn't.
    async fn authorized(
        http: &HttpManager,
        env: &Environment,
        asker: Option<&Asker>,
    ) -> Result<String, String> {
        let text = "GET http://h\nAuthorization: Bearer {{$auth.token(\"api\")}}\n";
        let request: ApiRequest = crate::run::requests("a.http", text)[0].1.clone().unwrap();
        // A sign-in nobody answers would hang the test instead of failing it.
        let sent = http.with_tokens(request, Some(env), asker);
        let sent = tokio::time::timeout(Duration::from_secs(20), sent).await;
        sent.expect("the request to go out or fail within 20 s")
            .map(|request| request.headers["Authorization"].clone())
            .map_err(|e| crate::errors::chain(&e))
    }

    fn asker() -> (Asker, mpsc::Receiver<UiMessage>) {
        let (ui, heard) = mpsc::channel(16);
        let request = "r1".to_string();
        (Asker { ui, request }, heard)
    }

    /// The next news, which must come soon: a test left waiting would
    /// hang instead of failing.
    async fn news(heard: &mut mpsc::Receiver<UiMessage>) -> News {
        let next = tokio::time::timeout(Duration::from_secs(10), heard.recv());
        match next.await.expect("news of the sign-in within 10 s") {
            Some(UiMessage::SignIn(news)) => news,
            _ => panic!("expected news of the sign-in"),
        }
    }

    async fn asked(heard: &mut mpsc::Receiver<UiMessage>) -> Ask {
        match news(heard).await {
            News::Asked(ask) => ask,
            _ => panic!("expected to be asked to sign in"),
        }
    }

    async fn note(heard: &mut mpsc::Receiver<UiMessage>) -> String {
        match news(heard).await {
            News::Note(note) => note,
            _ => panic!("expected a note"),
        }
    }

    async fn done(heard: &mut mpsc::Receiver<UiMessage>) {
        assert!(matches!(news(heard).await, News::Done));
    }

    fn after(ask: &Ask) -> &str {
        match &ask.prompt {
            Prompt::Page { after, .. } => after,
            Prompt::Device { .. } => panic!("expected a page"),
        }
    }

    /// The value of `name` in `text`'s query or form.
    fn value(text: &str, name: &str) -> String {
        let pairs = text.split(['?', '&']);
        let mut found = pairs.filter_map(|pair| pair.strip_prefix(&format!("{name}=")));
        found.next().unwrap_or_default().to_string()
    }

    /// A port nothing listens on.
    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    /// What a browser is shown at `target` on this machine's `port`.
    async fn browse(port: u16, target: &str) -> String {
        let mut browser = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        // In two parts, as a long request may come.
        let request = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let (start, rest) = request.split_at(request.len() - 3);
        browser.write_all(start.as_bytes()).await.unwrap();
        browser.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        browser.write_all(rest.as_bytes()).await.unwrap();
        let mut shown = String::new();
        let read = browser.read_to_string(&mut shown);
        let read = tokio::time::timeout(Duration::from_secs(5), read).await;
        read.expect("a page within 5 s").unwrap();
        shown
    }

    #[tokio::test]
    async fn a_browser_sent_back_here_signs_in_once_for_every_request_that_waits() {
        let (url, forms) = server(|_, _, count| token_reply(count)).await;
        let port = free_port();
        let env = page_env(&url, &format!("http://localhost:{port}/cb"));
        let http = HttpManager::new().unwrap();
        let (asker, mut heard) = asker();
        let code = "c".repeat(6000);
        let user = async {
            let ask = asked(&mut heard).await;
            assert_eq!((ask.request.as_str(), ask.config.as_str()), ("r1", "api"));
            assert!(after(&ask).starts_with("Waiting for your browser at http://localhost:"));
            let state = value(ask.prompt.url(), "state");
            assert_eq!(state.len(), 64);
            // A spare connection that sends nothing holds nobody up.
            let _spare = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            assert!(browse(port, "/favicon.ico").await.contains("404 Not Found"));
            assert!(browse(port, "/cb?code=c&state=x").await.contains("400 Bad"));
            assert_eq!(
                note(&mut heard).await,
                "that address is from another sign-in"
            );
            let shown = browse(port, &format!("/cb?code={code}&state={state}")).await;
            assert!(shown.contains("Signed in."), "{shown}");
            done(&mut heard).await;
            assert!(
                TcpStream::connect(("127.0.0.1", port)).await.is_err(),
                "it stops listening"
            );
            value(ask.prompt.url(), "code_challenge")
        };
        let (first, second, challenge) = tokio::join!(
            authorized(&http, &env, Some(&asker)),
            authorized(&http, &env, Some(&asker)),
            user,
        );
        assert_eq!(first.as_deref(), Ok("Bearer tok-1"));
        assert_eq!(second, first);
        assert_eq!(
            authorized(&http, &env, None).await,
            first,
            "commands may use it"
        );
        assert!(heard.try_recv().is_err(), "asked once");
        let forms = forms.lock().unwrap();
        assert_eq!(forms.len(), 1);
        assert_eq!(value(&forms[0], "code"), code);
        assert_eq!(challenge.len(), 43);
        assert_eq!(value(&forms[0], "code_verifier").len(), 64);
    }

    #[tokio::test]
    async fn an_address_pasted_signs_in_when_the_browser_ends_elsewhere() {
        let (url, _) = server(|_, _, count| token_reply(count)).await;
        let env = page_env(&url, "https://app.example/cb");
        let http = HttpManager::new().unwrap();
        let (asker, mut heard) = asker();
        let user = async {
            let ask = asked(&mut heard).await;
            assert_eq!(
                after(&ask),
                "When it reaches https://app.example/cb, paste the address your browser ends on here."
            );
            ask.pasted.send("https://app.example/".into()).unwrap();
            assert_eq!(
                note(&mut heard).await,
                "that isn't the address the sign-in ended on"
            );
            let state = value(ask.prompt.url(), "state");
            let landed = format!("https://app.example/cb?code=c&state={state}");
            ask.pasted.send(landed).unwrap();
            done(&mut heard).await;
        };
        let (sent, ()) = tokio::join!(authorized(&http, &env, Some(&asker)), user);
        assert_eq!(sent.as_deref(), Ok("Bearer tok-1"));
    }

    #[tokio::test]
    async fn only_the_first_address_must_be_there_to_listen_at() {
        // The second is kept for documentation (RFC 5737), so no machine has it.
        let hosts = ["127.0.0.1", "192.0.2.1"].map(|host| host.parse().unwrap());
        let listening = |hosts: Vec<std::net::IpAddr>| async move {
            let path = "/cb".to_string();
            let place = Place {
                hosts,
                port: 0,
                path,
            };
            bound(&place).await.map(|listeners| listeners.len()).ok()
        };
        assert_eq!(listening(hosts.to_vec()).await, Some(1));
        assert_eq!(listening(vec![hosts[1], hosts[0]]).await, None);
        assert_eq!(listening(vec![hosts[0], hosts[0]]).await, Some(2));
    }

    #[tokio::test]
    async fn a_port_in_use_leaves_pasting() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let env = page_env("http://h", &format!("http://localhost:{port}/cb"));
        let http = HttpManager::new().unwrap();
        let (asker, mut heard) = asker();
        let user = async {
            let ask = asked(&mut heard).await;
            assert!(
                after(&ask).starts_with(&format!("Can't listen at http://localhost:{port}/cb ("))
            );
            assert!(after(&ask).ends_with("so paste the address your browser ends on here."));
        };
        let (sent, ()) = tokio::join!(authorized(&http, &env, Some(&asker)), user);
        assert!(sent.unwrap_err().ends_with(": the sign-in was cancelled"));
    }

    #[tokio::test]
    async fn a_sign_in_refused_or_cancelled_fails_the_request_and_the_next_asks_again() {
        let env = page_env("http://127.0.0.1:1", "https://app.example/cb");
        let http = HttpManager::new().unwrap();
        for (query, why) in [
            (
                Some("error=access_denied"),
                "the sign-in was refused: access_denied",
            ),
            (None, "the sign-in was cancelled"),
            (Some("code=c"), "POST http://127.0.0.1:1/token: "),
        ] {
            let (asker, mut heard) = asker();
            let user = async {
                let ask = asked(&mut heard).await;
                if let Some(query) = query {
                    let state = value(ask.prompt.url(), "state");
                    let landed = format!("https://app.example/cb?{query}&state={state}");
                    ask.pasted.send(landed).unwrap();
                    done(&mut heard).await;
                }
            };
            let (sent, ()) = tokio::join!(authorized(&http, &env, Some(&asker)), user);
            let sent = sent.unwrap_err();
            assert!(
                sent.starts_with("auth token \"api\" for GET http://h"),
                "{sent}"
            );
            assert!(sent.contains(why), "{sent}");
        }
    }

    #[tokio::test]
    async fn a_code_typed_on_another_device_signs_in() {
        let (url, forms) = server(|path, _, count| match (path, count) {
            ("/device", _) => (
                200,
                json!({"device_code": "dc", "user_code": "AB-1", "verification_uri": "https://idp/d", "interval": 1}),
            ),
            (_, 2) => (400, json!({"error": "authorization_pending"})),
            _ => token_reply(count),
        })
        .await;
        let env = device_env(&url);
        let http = HttpManager::new().unwrap();
        let (asker, mut heard) = asker();
        let user = async {
            let ask = asked(&mut heard).await;
            let prompt = Prompt::Device {
                url: "https://idp/d".into(),
                code: "AB-1".into(),
            };
            assert_eq!(ask.prompt, prompt);
            done(&mut heard).await;
        };
        let (sent, ()) = tokio::join!(authorized(&http, &env, Some(&asker)), user);
        assert_eq!(sent.as_deref(), Ok("Bearer tok-3"));
        let forms = forms.lock().unwrap();
        assert_eq!(forms.len(), 3);
        assert_eq!(value(&forms[2], "device_code"), "dc");
    }

    #[tokio::test]
    async fn a_device_code_refused_run_out_or_cancelled_fails_the_request() {
        for (lifetime, cancel, why) in [
            (
                60,
                false,
                "/token: the token endpoint answered 400: access_denied",
            ),
            (0, false, "the code ran out before anyone signed in with it"),
            (60, true, "the sign-in was cancelled"),
        ] {
            let (url, _) = server(move |path, _, _| match path {
                "/device" => (
                    200,
                    json!({"device_code": "dc", "user_code": "u", "verification_uri": "v", "interval": 1, "expires_in": lifetime}),
                ),
                _ => (400, json!({"error": "access_denied"})),
            })
            .await;
            let http = HttpManager::new().unwrap();
            let (asker, mut heard) = asker();
            let env = device_env(&url);
            let user = async {
                let ask = asked(&mut heard).await;
                match cancel {
                    true => drop(ask),
                    false => done(&mut heard).await,
                }
            };
            let (sent, ()) = tokio::join!(authorized(&http, &env, Some(&asker)), user);
            let sent = sent.unwrap_err();
            assert!(sent.ends_with(why), "{sent}");
        }
        let (url, _) = server(|_, _, _| (404, json!({}))).await;
        let (asker, _heard) = asker();
        let http = HttpManager::new().unwrap();
        let sent = authorized(&http, &device_env(&url), Some(&asker)).await;
        let why = format!("POST {url}/device: the device endpoint answered 404");
        assert!(sent.unwrap_err().ends_with(&why));
    }

    #[tokio::test]
    async fn a_token_that_will_not_renew_is_asked_for_again() {
        let (url, forms) = server(|_, form, count| match form.contains("refresh_token=") {
            true => (400, json!({"error": "invalid_grant"})),
            false => (
                200,
                json!({"access_token": format!("tok-{count}"), "expires_in": 0, "refresh_token": "r"}),
            ),
        })
        .await;
        let env = page_env(&url, "https://app.example/cb");
        let http = HttpManager::new().unwrap();
        for want in ["Bearer tok-1", "Bearer tok-3"] {
            let (asker, mut heard) = asker();
            let user = async {
                let ask = asked(&mut heard).await;
                let state = value(ask.prompt.url(), "state");
                ask.pasted
                    .send(format!("https://x/?code=c&state={state}"))
                    .unwrap();
                done(&mut heard).await;
            };
            let (sent, ()) = tokio::join!(authorized(&http, &env, Some(&asker)), user);
            assert_eq!(sent.as_deref(), Ok(want));
        }
        assert_eq!(forms.lock().unwrap().len(), 3);
        let why = authorized(&http, &env, None).await.unwrap_err();
        assert!(why.contains("send the request from the app"), "{why}");
        assert!(why.contains("(after its refresh failed: POST "), "{why}");
    }

    #[tokio::test]
    async fn a_command_never_asks() {
        let http = HttpManager::new().unwrap();
        let why = authorized(&http, &device_env("http://h"), None).await;
        assert_eq!(
            why.unwrap_err(),
            "auth token \"api\" for GET http://h: its grant is \"Device Authorization\", which needs you at a browser: send the request from the app to sign in"
        );
    }

    #[tokio::test]
    async fn a_grant_without_a_browser_asks_nobody() {
        let (url, _) = server(|_, _, count| token_reply(count)).await;
        let config = json!({"Grant Type": "Client Credentials", "Client Secret": "s"});
        let (asker, mut heard) = asker();
        let http = HttpManager::new().unwrap();
        let sent = authorized(&http, &env(&url, config), Some(&asker)).await;
        assert_eq!(sent.as_deref(), Ok("Bearer tok-1"));
        assert!(heard.try_recv().is_err());
    }
}
