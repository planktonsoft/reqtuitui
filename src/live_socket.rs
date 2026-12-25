//! A WebSocket conversation the app holds open, as its pane shows it while it happens.
//!
//! The rule: a session starts opening when its request is sent, is open once the handshake
//! is answered, and ends once, closed by the user or the server or failed; what happens
//! after it ends is dropped. Its messages are kept in order with their times. A session
//! closed by either side becomes its request's response, as an HTTP response would; one
//! that failed does not, as on the command line.

use std::fmt;

use crate::models::ApiResponse;
use crate::websocket::{self, Message};

/// The handshake's answer: the URL it went to, its status and headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    pub url: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The user closed it.
    ByYou,
    /// The server closed it, with the code and reason of its close frame if it sent one.
    ByServer { code: Option<u16>, reason: String },
    /// It could not open, or broke off; why, as the command line would say it.
    Failed(String),
}

impl fmt::Display for Ending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ByYou => write!(f, "closed by you"),
            Self::ByServer { code: None, .. } => write!(f, "closed by the server"),
            Self::ByServer {
                code: Some(code),
                reason,
            } => write!(
                f,
                "closed by the server: {}",
                format!("{code} {reason}").trim_end()
            ),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

/// Where a session is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Opening,
    Open,
    Ended(Ending),
}

/// What the user asks of an open socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Send(String),
    Close,
}

/// Something the socket's task saw happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Happened {
    Opened(Handshake),
    Message(Message),
    Ended(Ending),
}

/// One send of a WebSocket request: its conversation so far. `serial` tells it from an
/// earlier send of the same request, whose late news is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub serial: u64,
    pub phase: Phase,
    pub handshake: Option<Handshake>,
    pub messages: Vec<Message>,
}

impl Session {
    /// A session just sent, opening.
    pub fn new(serial: u64) -> Self {
        Self {
            serial,
            phase: Phase::Opening,
            handshake: None,
            messages: vec![],
        }
    }

    /// The session after `happened`; an ended session stays as it ended.
    pub fn after(mut self, happened: Happened) -> Self {
        if matches!(self.phase, Phase::Ended(_)) {
            return self;
        }
        match happened {
            Happened::Opened(handshake) => {
                self.phase = Phase::Open;
                self.handshake = Some(handshake);
            }
            Happened::Message(message) => self.messages.push(message),
            Happened::Ended(ending) => self.phase = Phase::Ended(ending),
        }
        self
    }

    /// Whether it is opening or open: not yet ended.
    pub fn is_live(&self) -> bool {
        !matches!(self.phase, Phase::Ended(_))
    }

    /// Whether the user can send a message on it now.
    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// The response it became, for a session closed by either side: the handshake's URL,
    /// status and headers, and as the body its transcript then how it closed, lasting until
    /// its last message.
    pub fn response(&self) -> Option<ApiResponse> {
        let ending = match &self.phase {
            Phase::Ended(ending @ (Ending::ByYou | Ending::ByServer { .. })) => ending,
            _ => return None,
        };
        let handshake = self.handshake.as_ref()?;
        let transcript = websocket::transcript(&self.messages);
        let body = match transcript.is_empty() {
            true => format!("[{ending}]"),
            false => format!("{transcript}\n[{ending}]"),
        };
        Some(ApiResponse {
            stream: None,
            status_code: handshake.status,
            headers: handshake.headers.clone(),
            body,
            duration_ms: (self.messages.last())
                .and_then(|last| last.elapsed_ms)
                .map_or(0, u128::from),
            url: handshake.url.clone(),
            raw: None,
            messages: Some(self.messages.clone()),
        })
    }

    /// One line on where it is, for the pane's title.
    pub fn summary(&self) -> String {
        let count = match self.messages.len() {
            1 => "1 message".to_string(),
            n => format!("{n} messages"),
        };
        match &self.phase {
            Phase::Opening => "opening…".to_string(),
            Phase::Open => format!("open · {count}"),
            Phase::Ended(ending) => format!("{ending} · {count}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::websocket::Direction;
    use proptest::prelude::*;

    fn opened() -> Happened {
        Happened::Opened(Handshake {
            url: "ws://h/".into(),
            status: 101,
            headers: vec![("upgrade".into(), "websocket".into())],
        })
    }

    fn said(direction: Direction, text: &str, ms: u64) -> Happened {
        Happened::Message(Message {
            elapsed_ms: Some(ms),
            ..Message::new(direction, text)
        })
    }

    fn replay(happenings: impl IntoIterator<Item = Happened>) -> Session {
        happenings.into_iter().fold(Session::new(1), Session::after)
    }

    #[test]
    fn a_session_opens_talks_and_becomes_its_response_once_closed() {
        let open = replay([
            opened(),
            said(Direction::Sent, "hi", 3),
            said(Direction::Received, "hello", 1250),
        ]);
        assert!(open.is_open() && open.is_live());
        assert_eq!(open.summary(), "open · 2 messages");
        assert_eq!(open.response(), None);

        let closed = open.after(Happened::Ended(Ending::ByServer {
            code: Some(1001),
            reason: "going away".into(),
        }));
        assert!(!closed.is_open() && !closed.is_live());
        assert_eq!(
            closed.summary(),
            "closed by the server: 1001 going away · 2 messages"
        );
        let response = closed.response().unwrap();
        assert_eq!(response.status_code, 101);
        assert_eq!(
            response.headers,
            vec![("upgrade".into(), "websocket".into())]
        );
        assert_eq!(
            response.body,
            "+0.003s > hi\n+1.250s < hello\n[closed by the server: 1001 going away]"
        );
        assert_eq!(
            (response.url.as_str(), response.duration_ms),
            ("ws://h/", 1250)
        );
        assert_eq!(response.messages.as_ref().map(Vec::len), Some(2));
        assert_eq!(response.raw, None);
    }

    #[test]
    fn a_session_says_where_it_is() {
        let opening = Session::new(4);
        assert_eq!(opening.summary(), "opening…");
        assert!(opening.is_live() && !opening.is_open());
        let one = replay([opened(), said(Direction::Sent, "a", 0)]);
        assert_eq!(one.summary(), "open · 1 message");
        let mine = replay([opened(), Happened::Ended(Ending::ByYou)]);
        assert_eq!(mine.summary(), "closed by you · 0 messages");
        assert_eq!(mine.response().unwrap().body, "[closed by you]");
    }

    #[test]
    fn a_failed_session_is_no_response() {
        let failed = replay([opened(), Happened::Ended(Ending::Failed("broke".into()))]);
        assert_eq!(failed.summary(), "failed: broke · 0 messages");
        assert_eq!(failed.response(), None);
        let never = replay([Happened::Ended(Ending::ByYou)]);
        assert_eq!(never.response(), None, "no handshake, no response");
    }

    #[test]
    fn endings_read_as_a_person_would_say_them() {
        let silent = Ending::ByServer {
            code: None,
            reason: String::new(),
        };
        assert_eq!(silent.to_string(), "closed by the server");
        let normal = Ending::ByServer {
            code: Some(1000),
            reason: String::new(),
        };
        assert_eq!(normal.to_string(), "closed by the server: 1000");
    }

    fn happening() -> impl Strategy<Value = Happened> {
        prop_oneof![
            Just(opened()),
            ("[a-z]{0,4}", any::<u16>()).prop_map(|(text, ms)| said(
                Direction::Received,
                &text,
                ms.into()
            )),
            Just(Happened::Ended(Ending::ByYou)),
            "[a-z]{0,4}".prop_map(|why| Happened::Ended(Ending::Failed(why))),
        ]
    }

    proptest! {
        /// Once ended, a session stays as it ended: later news changes nothing.
        #[test]
        fn nothing_happens_to_an_ended_session(
            before in prop::collection::vec(happening(), 0..6),
            after in prop::collection::vec(happening(), 0..6),
        ) {
            let ended = replay(before).after(Happened::Ended(Ending::ByYou));
            let later = after.into_iter().fold(ended.clone(), Session::after);
            prop_assert_eq!(later, ended);
        }

        /// Every message seen before the end is kept, in order.
        #[test]
        fn messages_are_kept_in_order(all in prop::collection::vec(happening(), 0..10)) {
            let session = replay(all.clone());
            let end = all.iter().position(|h| matches!(h, Happened::Ended(_)));
            let want: Vec<Message> = all[..end.unwrap_or(all.len())]
                .iter()
                .filter_map(|h| match h {
                    Happened::Message(m) => Some(m.clone()),
                    _ => None,
                })
                .collect();
            prop_assert_eq!(session.messages, want);
        }
    }
}
