//! The network side of a WebSocket request: opens the socket, carries out what
//! [`websocket::step`] decides, and records the conversation. Every decision is the core's;
//! this module only waits on the socket and the clock.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustls::ClientConfig;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{self, Message as Frame};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use tokio::sync::mpsc;

use crate::live_socket::{Command, Ending, Handshake, Happened};
use crate::websocket::{self, Action, Direction, Event, Message, Mode, State, Step};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// What a conversation needs before it starts.
pub struct Opening {
    pub request: tungstenite::handshake::client::Request,
    pub tls: ClientConfig,
    pub connect_timeout: Duration,
    pub steps: Vec<Step>,
    /// How long the whole conversation may last, connecting included.
    pub deadline: Duration,
}

/// A finished conversation: the handshake's answer and every message, in order.
pub struct Conversation {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub messages: Vec<Message>,
}

/// The stage of a request that `failure` stopped at, with its cause.
impl From<Failure> for (crate::engine::RequestStage, BoxError) {
    fn from(failure: Failure) -> Self {
        use crate::engine::RequestStage;
        match failure {
            Failure::Connect(e) => (RequestStage::Connect, e),
            Failure::Converse(e) => (RequestStage::Converse, e),
        }
    }
}

/// Which part of a conversation failed, with its cause.
#[derive(Debug)]
pub enum Failure {
    /// Opening the socket: connecting, TLS or the handshake.
    Connect(BoxError),
    /// Sending, receiving or closing once it was open.
    Converse(BoxError),
}

/// The TLS settings a `wss://` request opens with: the platform's trust store, or none
/// when `accept_invalid_certs`, presenting the client certificate in `identity` (its
/// certificates and key as PEM) when there is one. The same rules as reqwest's clients.
pub fn tls(
    accept_invalid_certs: bool,
    identity: Option<&[u8]>,
) -> Result<ClientConfig, rustls::Error> {
    let builder =
        ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()?;
    let builder = match accept_invalid_certs {
        true => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate::new())),
        false => builder.with_platform_verifier()?,
    };
    match identity {
        None => Ok(builder.with_no_client_auth()),
        Some(pem) => {
            let (certificates, key) = identity_parts(pem)?;
            builder.with_client_auth_cert(certificates, key)
        }
    }
}

/// The certificates and key in `pem`, which [`crate::client_cert::identity`] checked.
fn identity_parts(
    pem: &[u8],
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), rustls::Error> {
    let unreadable = |what: &str, e: &dyn std::fmt::Display| {
        rustls::Error::General(format!("read the client certificate's {what}: {e}"))
    };
    let certificates = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| unreadable("certificates", &e))?;
    let key = PrivateKeyDer::from_pem_slice(pem).map_err(|e| unreadable("key", &e))?;
    Ok((certificates, key))
}

/// The cryptography TLS runs on: aws-lc-rs, named here because rustls deprecates picking one
/// for the whole process.
pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Accepts any server certificate, for an environment with certificate checks off.
/// Signatures are still checked, so the handshake itself stays sound.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl AnyCertificate {
    fn new() -> Self {
        Self(provider())
    }
}

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Opens the socket `opening` asks for and holds its conversation to the end.
pub async fn converse(opening: Opening) -> Result<Conversation, Failure> {
    let deadline = Instant::now() + opening.deadline;
    let connect_by = deadline.min(Instant::now() + opening.connect_timeout);
    let (mut socket, answer) = connect(opening.request, opening.tls, connect_by).await?;
    let mut messages = Vec::new();
    let (mut state, actions) = websocket::start(&opening.steps);
    perform(&mut socket, actions, &mut messages).await?;
    while state != State::Closed {
        let event = next_event(&mut socket, &state, deadline, &mut messages).await?;
        let (next, actions) =
            websocket::step(state, event).map_err(|e| Failure::Converse(e.into()))?;
        state = next;
        perform(&mut socket, actions, &mut messages).await?;
    }
    let Handshake {
        status, headers, ..
    } = handshake(&answer, "");
    Ok(Conversation {
        status,
        headers,
        messages,
    })
}

/// The handshake's `answer` to the request sent to `url`.
fn handshake(answer: &tungstenite::handshake::client::Response, url: &str) -> Handshake {
    let headers = answer.headers().iter().map(|(name, value)| {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        (name.to_string(), value)
    });
    Handshake {
        url: url.to_string(),
        status: answer.status().as_u16(),
        headers: headers.collect(),
    }
}

/// Holds the conversation `opening` asks for as the app holds it ([`Mode::Live`]): the
/// written messages, then open until the user closes it through `commands` (or drops
/// them) or the server closes it. Reports the handshake and each message, with its time
/// since the socket opened, to `seen`, and returns how it ended.
///
/// `opening.deadline` bounds connecting and each wait for the server, not the
/// conversation: an open socket may stay quiet as long as the user likes.
pub async fn live(
    opening: Opening,
    commands: mpsc::Receiver<Command>,
    seen: mpsc::Sender<Happened>,
) -> Result<Ending, Failure> {
    let connect_by = Instant::now() + opening.connect_timeout.min(opening.deadline);
    let url = opening.request.uri().to_string();
    let (mut socket, answer) = connect(opening.request, opening.tls, connect_by).await?;
    let talk = Talk {
        opened: Instant::now(),
        seen,
    };
    talk.tell(Happened::Opened(handshake(&answer, &url))).await;
    let (state, actions) = websocket::begin(&opening.steps, Mode::Live);
    talk.perform(&mut socket, actions).await?;
    hold(socket, state, commands, &talk, opening.deadline).await
}

/// Carries a live conversation in `state` on, from the server's frames and the user's
/// `commands`, until it closes; each wait for the server gives up after `deadline`.
async fn hold(
    mut socket: Socket,
    mut state: State,
    mut commands: mpsc::Receiver<Command>,
    talk: &Talk,
    deadline: Duration,
) -> Result<Ending, Failure> {
    let mut wait_until = waiting(&state, deadline);
    loop {
        let (event, closing) =
            next_live_event(&mut socket, &mut commands, wait_until, talk).await?;
        let asked = event == Event::CloseAsked;
        let got_reply = event == Event::Received;
        let (next, actions) =
            websocket::step(state, event).map_err(|e| Failure::Converse(e.into()))?;
        talk.perform(&mut socket, actions).await?;
        if next == State::Closed {
            return Ok(ending(asked, closing));
        }
        if got_reply {
            wait_until = waiting(&next, deadline);
        }
        state = next;
    }
}

/// What happens next on a live socket: the server's next frame that means something (its
/// text recorded as received; a close with its code and reason), the user's next command
/// (gone, they asked to close), or the wait for the server running out at `wait_until`.
async fn next_live_event(
    socket: &mut Socket,
    commands: &mut mpsc::Receiver<Command>,
    wait_until: Option<Instant>,
    talk: &Talk,
) -> Result<(Event, Option<(u16, String)>), Failure> {
    loop {
        return Ok(tokio::select! {
            frame = socket.next() => match frame.map(meaning).transpose()? {
                None => (Event::ServerClosed, None),
                Some(Heard::Nothing) => continue,
                Some(Heard::Closed(closing)) => (Event::ServerClosed, closing),
                Some(Heard::Text(text)) => {
                    talk.record(Direction::Received, text).await;
                    (Event::Received, None)
                }
            },
            command = commands.recv() => match command {
                Some(Command::Send(text)) => (Event::Typed(text), None),
                Some(Command::Close) | None => (Event::CloseAsked, None),
            },
            () = until(wait_until) => (Event::TimedOut, None),
        });
    }
}

/// How a live conversation that reached [`State::Closed`] ended: by the user if they
/// `asked`, else by the server with its `closing` frame's code and reason.
fn ending(asked: bool, closing: Option<(u16, String)>) -> Ending {
    match (asked, closing) {
        (true, _) => Ending::ByYou,
        (false, closing) => {
            let (code, reason) = closing.map_or((None, String::new()), |(c, r)| (Some(c), r));
            Ending::ByServer { code, reason }
        }
    }
}

/// When a wait for the server in `state` gives up, `timeout` from now; none for any other
/// state, which waits as long as it takes.
fn waiting(state: &State, timeout: Duration) -> Option<Instant> {
    matches!(state, State::AwaitingServer(..)).then(|| Instant::now() + timeout)
}

/// Sleeps until `at`, or for ever without one.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// A live conversation's reporting: when its socket opened, and where news goes.
struct Talk {
    opened: Instant,
    seen: mpsc::Sender<Happened>,
}

impl Talk {
    /// Passes `happened` on. Nobody listening means the app is gone; the conversation ends
    /// with it, as its commands close.
    async fn tell(&self, happened: Happened) {
        self.seen.send(happened).await.ok();
    }

    /// Reports a message in `direction`, timed from the socket's opening.
    async fn record(&self, direction: Direction, text: String) {
        let elapsed = u64::try_from(self.opened.elapsed().as_millis()).unwrap_or(u64::MAX);
        let message = Message {
            elapsed_ms: Some(elapsed),
            ..Message::new(direction, text)
        };
        self.tell(Happened::Message(message)).await;
    }

    /// Carries out `actions` on `socket`, reporting each message sent.
    async fn perform(&self, socket: &mut Socket, actions: Vec<Action>) -> Result<(), Failure> {
        for action in actions {
            match action {
                Action::Send(text) => {
                    send(socket, &text).await?;
                    self.record(Direction::Sent, text).await;
                }
                Action::Close => close(socket).await?,
            }
        }
        Ok(())
    }
}

/// Sends `text` as a text frame.
async fn send(socket: &mut Socket, text: &str) -> Result<(), Failure> {
    socket
        .send(Frame::text(text))
        .await
        .map_err(|e| Failure::Converse(e.into()))
}

/// Opens the socket `request` asks for over `tls`, giving up at `by`.
async fn connect(
    request: tungstenite::handshake::client::Request,
    tls: ClientConfig,
    by: Instant,
) -> Result<(Socket, tungstenite::handshake::client::Response), Failure> {
    let connect = tokio_tungstenite::connect_async_tls_with_config(
        request,
        None,
        true,
        Some(Connector::Rustls(Arc::new(tls))),
    );
    tokio::time::timeout_at(by, connect)
        .await
        .map_err(|_| Failure::Connect("timed out connecting".into()))?
        .map_err(|e| Failure::Connect(e.into()))
}

/// Carries out `actions` on `socket`, recording each message sent.
async fn perform(
    socket: &mut Socket,
    actions: Vec<Action>,
    messages: &mut Vec<Message>,
) -> Result<(), Failure> {
    for action in actions {
        match action {
            Action::Send(text) => {
                send(socket, &text).await?;
                messages.push(Message::new(Direction::Sent, text));
            }
            Action::Close => close(socket).await?,
        }
    }
    Ok(())
}

/// Closes `socket`, as [`closed`] judges the outcome.
async fn close(socket: &mut Socket) -> Result<(), Failure> {
    closed(socket.close(None).await)
}

/// The outcome of closing a socket: a server that already closed it is not a failure, as
/// the conversation was over either way.
fn closed(outcome: Result<(), tungstenite::Error>) -> Result<(), Failure> {
    match outcome {
        Err(e) if !gone(&e) => Err(Failure::Converse(e.into())),
        _ => Ok(()),
    }
}

/// Whether `e` only says the server is gone.
fn gone(e: &tungstenite::Error) -> bool {
    use tungstenite::error::ProtocolError;
    matches!(
        e,
        tungstenite::Error::ConnectionClosed
            | tungstenite::Error::AlreadyClosed
            | tungstenite::Error::Protocol(ProtocolError::ResetWithoutClosingHandshake)
    )
}

/// The next thing that happens on `socket` while in `state`, recording a message received.
/// While draining, a silence of [`websocket::QUIET`] is an event of its own.
async fn next_event(
    socket: &mut Socket,
    state: &State,
    deadline: Instant,
    messages: &mut Vec<Message>,
) -> Result<Event, Failure> {
    let wake = wake(state, Instant::now(), deadline);
    loop {
        let Ok(frame) = tokio::time::timeout_at(wake, socket.next()).await else {
            return Ok(silence(wake, deadline));
        };
        // An ended stream answers at once, every time: ending here keeps the loop from
        // spinning on it, whatever a frame is taken to mean.
        let Some(frame) = frame else {
            return Ok(Event::ServerClosed);
        };
        if let Some(event) = event(meaning(frame)?, messages) {
            return Ok(event);
        }
    }
}

/// When waiting in `state` from `now` stops: at the deadline, or, while draining, after a
/// quiet spell if that comes first.
fn wake(state: &State, now: Instant, deadline: Instant) -> Instant {
    match state {
        State::Draining => deadline.min(now + websocket::QUIET),
        _ => deadline,
    }
}

/// The event `heard` is, with a message received added to `messages`; none for nothing.
fn event(heard: Heard, messages: &mut Vec<Message>) -> Option<Event> {
    match heard {
        Heard::Closed(_) => Some(Event::ServerClosed),
        Heard::Nothing => None,
        Heard::Text(text) => {
            messages.push(Message::new(Direction::Received, text));
            Some(Event::Received)
        }
    }
}

/// What a silence until `wake` means: a quiet spell before `deadline`, or the deadline.
fn silence(wake: Instant, deadline: Instant) -> Event {
    match wake < deadline {
        true => Event::Quiet,
        false => Event::TimedOut,
    }
}

/// What the server did, as far as the conversation goes.
#[derive(Debug, PartialEq)]
enum Heard {
    /// It closed the socket, with its close frame's code and reason if it sent one, or is
    /// gone.
    Closed(Option<(u16, String)>),
    /// It sent a message.
    Text(String),
    /// Nothing the conversation sees: a ping, a pong or a raw frame.
    Nothing,
}

/// What `frame`, the next thing read from the socket, means; an error that isn't only the
/// server going away is a failure.
fn meaning(frame: Result<Frame, tungstenite::Error>) -> Result<Heard, Failure> {
    match frame {
        Ok(Frame::Close(frame)) => {
            Ok(Heard::Closed(frame.map(|frame| {
                (u16::from(frame.code), frame.reason.to_string())
            })))
        }
        Err(e) if gone(&e) => Ok(Heard::Closed(None)),
        Err(e) => Err(Failure::Converse(e.into())),
        Ok(Frame::Text(text)) => Ok(Heard::Text(text.to_string())),
        // A binary message shows as text, as a response body does.
        Ok(Frame::Binary(bytes)) => Ok(Heard::Text(String::from_utf8_lossy(&bytes).into_owned())),
        // tungstenite answers pings itself.
        Ok(_) => Ok(Heard::Nothing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::within;

    /// A local server that echoes each text message, closes with 1000 "done" after one
    /// that says "bye", and answers a close in kind; at `ws://{address}/`.
    async fn echo_server() -> std::net::SocketAddr {
        echo_server_after(Duration::ZERO).await
    }

    /// [`echo_server`], waiting `delay` before each echo.
    async fn echo_server_after(delay: Duration) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(frame)) = socket.next().await {
                        let Frame::Text(text) = frame else { continue };
                        let bye = text.contains("bye");
                        tokio::time::sleep(delay).await;
                        socket.send(Frame::Text(text)).await.unwrap();
                        if bye {
                            let close = tungstenite::protocol::CloseFrame {
                                code: 1000.into(),
                                reason: "done".into(),
                            };
                            socket.close(Some(close)).await.unwrap();
                        }
                    }
                });
            }
        });
        address
    }

    /// A live conversation with `address` that first sends `written`, then carries out
    /// `commands`; what it ended with and the messages it saw.
    async fn live_with(
        address: std::net::SocketAddr,
        written: &[&str],
        commands: Vec<Command>,
    ) -> (Ending, Vec<(Direction, String)>) {
        let steps = (written.iter())
            .map(|text| Step::Send(text.to_string()))
            .collect();
        live_steps(address, steps, Duration::from_secs(5), commands).await
    }

    /// [`live_with`] for written `steps`, each wait for the server giving up after
    /// `deadline`.
    async fn live_steps(
        address: std::net::SocketAddr,
        steps: Vec<Step>,
        deadline: Duration,
        commands: Vec<Command>,
    ) -> (Ending, Vec<(Direction, String)>) {
        use tungstenite::client::IntoClientRequest;
        let written = (steps.iter())
            .filter(|step| matches!(step, Step::Send(_)))
            .count();
        let opening = Opening {
            request: format!("ws://{address}/").into_client_request().unwrap(),
            tls: tls(false, None).unwrap(),
            connect_timeout: Duration::from_secs(5),
            steps,
            deadline,
        };
        let (to_socket, from_user) = mpsc::channel(8);
        let (seen, mut news) = mpsc::channel(32);
        let run = tokio::spawn(live(opening, from_user, seen));
        let Some(Happened::Opened(handshake)) = news.recv().await else {
            panic!("the socket opened first");
        };
        assert_eq!(handshake.status, 101);
        let mut messages = vec![];
        let mut commands = commands.into_iter();
        // Each command waits for the echo of what went before, so the order is known.
        let mut awaited = written;
        if awaited == 0
            && let Some(command) = commands.next()
        {
            awaited += usize::from(matches!(command, Command::Send(_)));
            to_socket.send(command).await.unwrap();
        }
        while let Some(happened) = news.recv().await {
            let Happened::Message(message) = happened else {
                continue;
            };
            // A live message carries its time since the socket opened, for the pane.
            assert!(message.elapsed_ms.is_some(), "{message:?}");
            awaited -= usize::from(message.direction == Direction::Received);
            messages.push((message.direction, message.text));
            if awaited == 0
                && let Some(command) = commands.next()
            {
                awaited += usize::from(matches!(command, Command::Send(_)));
                to_socket.send(command).await.unwrap();
            }
        }
        let ending = run.await.unwrap().map_err(|e| format!("{e:?}")).unwrap();
        (ending, messages)
    }

    #[tokio::test]
    async fn a_live_socket_stays_open_for_typed_messages_until_you_close_it() {
        let address = echo_server().await;
        let commands = vec![Command::Send("typed".into()), Command::Close];
        let (ending, messages) = within(live_with(address, &["hi"], commands)).await;
        assert_eq!(ending, Ending::ByYou);
        let said = |d, t: &str| (d, t.to_string());
        let (sent, received) = (Direction::Sent, Direction::Received);
        assert_eq!(
            messages,
            [
                said(sent, "hi"),
                said(received, "hi"),
                said(sent, "typed"),
                said(received, "typed"),
            ]
        );
    }

    #[tokio::test]
    async fn a_live_socket_the_server_closes_ends_with_its_code_and_reason() {
        let address = echo_server().await;
        let bye = vec![Command::Send("bye".into())];
        let (ending, messages) = within(live_with(address, &[], bye)).await;
        let closed = Ending::ByServer {
            code: Some(1000),
            reason: "done".into(),
        };
        assert_eq!((ending, messages.len()), (closed, 2));
    }

    #[tokio::test]
    async fn each_reply_starts_the_next_wait_for_the_server_afresh() {
        // Two waits of 300 ms each fit a 500 ms limit only if each reply restarts it.
        let address = echo_server_after(Duration::from_millis(300)).await;
        let steps = vec![
            Step::Send("a".into()),
            Step::AwaitServer,
            Step::Send("b".into()),
            Step::AwaitServer,
        ];
        let close = vec![Command::Close];
        let deadline = Duration::from_millis(500);
        let (ending, messages) = within(live_steps(address, steps, deadline, close)).await;
        assert_eq!((ending, messages.len()), (Ending::ByYou, 4));
    }

    #[test]
    fn only_a_wait_for_the_server_has_a_deadline() {
        let before = Instant::now();
        let timeout = Duration::from_secs(10);
        let waiting_for_it = State::AwaitingServer(vec![], websocket::Mode::Live);
        let at = waiting(&waiting_for_it, timeout).expect("a deadline");
        assert!(at >= before + timeout, "{:?} from now", at - before);
        assert_eq!(waiting(&State::Open, timeout), None);
    }

    fn heard(frame: Result<Frame, tungstenite::Error>) -> Result<Heard, String> {
        meaning(frame).map_err(|failure| format!("{failure:?}"))
    }

    #[test]
    fn a_frame_means_a_message_a_close_or_nothing() {
        use tungstenite::error::ProtocolError;
        let text = heard(Ok(Frame::text("hi")));
        assert_eq!(text, Ok(Heard::Text("hi".into())));
        let binary = heard(Ok(Frame::binary(b"b\xffy".to_vec())));
        assert_eq!(binary, Ok(Heard::Text("b\u{fffd}y".into())));
        let ping = heard(Ok(Frame::Ping(vec![1].into())));
        assert_eq!(ping, Ok(Heard::Nothing));
        let pong = heard(Ok(Frame::Pong(vec![].into())));
        assert_eq!(pong, Ok(Heard::Nothing));
        assert_eq!(heard(Ok(Frame::Close(None))), Ok(Heard::Closed(None)));
        let away = tungstenite::protocol::CloseFrame {
            code: tungstenite::protocol::frame::coding::CloseCode::Away,
            reason: "bye".into(),
        };
        let said = Some((1001, "bye".to_string()));
        assert_eq!(heard(Ok(Frame::Close(Some(away)))), Ok(Heard::Closed(said)));
        let reset = ProtocolError::ResetWithoutClosingHandshake;
        for gone in [
            tungstenite::Error::ConnectionClosed,
            tungstenite::Error::AlreadyClosed,
            tungstenite::Error::Protocol(reset),
        ] {
            assert_eq!(heard(Err(gone)), Ok(Heard::Closed(None)));
        }
        let broken = tungstenite::Error::Io(std::io::Error::other("cable cut"));
        let failure = heard(Err(broken)).unwrap_err();
        assert!(
            failure.starts_with("Converse(") && failure.contains("cable cut"),
            "{failure}"
        );
    }

    #[test]
    fn closing_fails_only_when_the_server_is_not_already_gone() {
        assert!(closed(Ok(())).is_ok());
        assert!(closed(Err(tungstenite::Error::AlreadyClosed)).is_ok());
        let broken = tungstenite::Error::Io(std::io::Error::other("cable cut"));
        let failure = format!("{:?}", closed(Err(broken)).unwrap_err());
        assert!(failure.contains("cable cut"), "{failure}");
    }

    #[test]
    fn draining_wakes_after_a_quiet_spell_unless_the_deadline_comes_first() {
        let now = Instant::now();
        let (late, soon) = (now + websocket::TIMEOUT, now + Duration::from_millis(10));
        assert_eq!(wake(&State::Draining, now, late), now + websocket::QUIET);
        assert_eq!(wake(&State::Draining, now, soon), soon);
        assert_eq!(
            wake(
                &State::AwaitingServer(vec![], websocket::Mode::Script),
                now,
                late
            ),
            late
        );
    }

    #[test]
    fn only_a_message_is_recorded_and_nothing_is_no_event() {
        let mut messages = vec![];
        assert_eq!(event(Heard::Nothing, &mut messages), None);
        assert_eq!(
            event(Heard::Closed(None), &mut messages),
            Some(Event::ServerClosed)
        );
        assert_eq!(
            event(Heard::Text("hi".into()), &mut messages),
            Some(Event::Received)
        );
        let received = Message::new(Direction::Received, "hi");
        assert_eq!(messages, [received]);
    }

    #[test]
    fn a_silence_is_quiet_before_the_deadline_and_the_timeout_at_it() {
        let now = Instant::now();
        let deadline = now + websocket::QUIET;
        assert_eq!(silence(now, deadline), Event::Quiet);
        assert_eq!(silence(deadline, deadline), Event::TimedOut);
    }
}
