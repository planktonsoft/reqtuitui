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

use crate::websocket::{self, Action, Direction, Event, Message, State, Step};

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
    let builder = ClientConfig::builder();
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

/// Accepts any server certificate, for an environment with certificate checks off.
/// Signatures are still checked, so the handshake itself stays sound.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl AnyCertificate {
    fn new() -> Self {
        Self(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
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
    let headers = answer.headers().iter().map(|(name, value)| {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        (name.to_string(), value)
    });
    Ok(Conversation {
        status: answer.status().as_u16(),
        headers: headers.collect(),
        messages,
    })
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
                socket
                    .send(Frame::text(text.clone()))
                    .await
                    .map_err(|e| Failure::Converse(e.into()))?;
                messages.push(Message {
                    direction: Direction::Sent,
                    text,
                });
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
        Heard::Closed => Some(Event::ServerClosed),
        Heard::Nothing => None,
        Heard::Text(text) => {
            messages.push(Message {
                direction: Direction::Received,
                text,
            });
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
    /// It closed the socket, or is gone.
    Closed,
    /// It sent a message.
    Text(String),
    /// Nothing the conversation sees: a ping, a pong or a raw frame.
    Nothing,
}

/// What `frame`, the next thing read from the socket, means; an error that isn't only the
/// server going away is a failure.
fn meaning(frame: Result<Frame, tungstenite::Error>) -> Result<Heard, Failure> {
    match frame {
        Ok(Frame::Close(_)) => Ok(Heard::Closed),
        Err(e) if gone(&e) => Ok(Heard::Closed),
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
        assert_eq!(heard(Ok(Frame::Close(None))), Ok(Heard::Closed));
        let reset = ProtocolError::ResetWithoutClosingHandshake;
        for gone in [
            tungstenite::Error::ConnectionClosed,
            tungstenite::Error::AlreadyClosed,
            tungstenite::Error::Protocol(reset),
        ] {
            assert_eq!(heard(Err(gone)), Ok(Heard::Closed));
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
        assert_eq!(wake(&State::AwaitingServer(vec![]), now, late), late);
    }

    #[test]
    fn only_a_message_is_recorded_and_nothing_is_no_event() {
        let mut messages = vec![];
        assert_eq!(event(Heard::Nothing, &mut messages), None);
        assert_eq!(
            event(Heard::Closed, &mut messages),
            Some(Event::ServerClosed)
        );
        assert_eq!(
            event(Heard::Text("hi".into()), &mut messages),
            Some(Event::Received)
        );
        let received = Message {
            direction: Direction::Received,
            text: "hi".into(),
        };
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
