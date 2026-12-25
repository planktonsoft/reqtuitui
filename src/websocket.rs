//! WebSocket requests, as JetBrains HTTP Client writes them.
//!
//! The rule: a `WEBSOCKET` request's body is the messages to send, in order. A `===` line
//! starts a message; a `=== wait-for-server` line also waits for a message from the server
//! before the next one is sent. Text before the first `===` line is a message too. Once the
//! last message is sent, the conversation goes on until the server falls quiet for
//! [`QUIET`] or closes; a deadline (`@timeout`, else [`TIMEOUT`]) bounds the whole of it.
//!
//! In the app ([`Mode::Live`]) the socket instead stays open once the written messages are
//! sent, until the user or the server closes it, and the user may send messages of their
//! own at any time; only a wait for the server is bounded by the deadline.
//!
//! The conversation is a state machine: [`start`] (or [`begin`] in a mode) gives its first
//! state and what to do, [`step`] the next ones for each [`Event`] the shell sees.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How long the server may stay silent after the last message before the socket closes.
pub const QUIET: Duration = Duration::from_secs(1);

/// The longest a conversation lasts when its request sets no `@timeout`.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// One step of a request's body: a message to send, or a wait for one from the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Send(String),
    AwaitServer,
}

/// A line that ends one message, and whether it also waits for the server.
fn separator(line: &str) -> Option<bool> {
    match line.trim() {
        "===" => Some(false),
        "=== wait-for-server" => Some(true),
        _ => None,
    }
}

/// The steps `body` asks for, in order. A message is the text between two separator lines
/// without its surrounding blank lines; one that is blank is not sent.
pub fn steps(body: &str) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut message: Vec<&str> = Vec::new();
    for line in body.lines() {
        match separator(line) {
            None => message.push(line),
            Some(waits) => {
                steps.extend(sent(&message));
                message.clear();
                if waits {
                    steps.push(Step::AwaitServer);
                }
            }
        }
    }
    steps.extend(sent(&message));
    steps
}

/// `lines` as a message to send, unless they are blank.
fn sent(lines: &[&str]) -> Option<Step> {
    let text = lines.join("\n");
    let text = text.trim_matches(['\n', '\r']);
    (!text.trim().is_empty()).then(|| Step::Send(text.to_string()))
}

/// How a conversation goes on once its written messages are sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// As `send` and `run` hold it: until the server falls quiet.
    Script,
    /// As the app holds it: open until the user or the server closes it.
    Live,
}

/// Where a conversation is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Waiting for a message from the server; the steps after the wait come next, then the
    /// conversation goes on as the mode says.
    AwaitingServer(Vec<Step>, Mode),
    /// Every message is sent: reading what the server still says until it falls quiet.
    Draining,
    /// Every written message is sent, in the app: open until someone closes it.
    Open,
    /// The socket is closed.
    Closed,
}

/// What the shell saw happen on the socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A message from the server.
    Received,
    /// The server said nothing for [`QUIET`].
    Quiet,
    /// The deadline passed.
    TimedOut,
    /// The server closed the socket.
    ServerClosed,
    /// The user typed a message to send (in the app).
    Typed(String),
    /// The user asked to close the socket (in the app).
    CloseAsked,
}

/// What the shell does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send(String),
    Close,
}

/// Why a conversation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The deadline passed while waiting for the server.
    NoReply,
    /// The server closed the socket while a message was awaited.
    ClosedEarly,
    /// An event the state has no move for: a bug in the shell, not in the request.
    Unexpected { state: State, event: Event },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoReply => write!(f, "no message from the server before the timeout"),
            Self::ClosedEarly => {
                write!(
                    f,
                    "the server closed the connection before its awaited message"
                )
            }
            Self::Unexpected { state, event } => {
                write!(f, "unexpected {event:?} while {state:?}")
            }
        }
    }
}

impl std::error::Error for Problem {}

/// The first state of a conversation over `steps` as `send` and `run` hold it, and what to
/// send before it.
pub fn start(steps: &[Step]) -> (State, Vec<Action>) {
    begin(steps, Mode::Script)
}

/// The first state of a conversation over `steps` held in `mode`, and what to send before it.
pub fn begin(steps: &[Step], mode: Mode) -> (State, Vec<Action>) {
    let (now, state) = match steps.iter().position(|step| *step == Step::AwaitServer) {
        Some(wait) => (
            &steps[..wait],
            State::AwaitingServer(steps[wait + 1..].to_vec(), mode),
        ),
        None => (steps, after_the_written(mode)),
    };
    let actions = now.iter().filter_map(|step| match step {
        Step::Send(text) => Some(Action::Send(text.clone())),
        Step::AwaitServer => None,
    });
    (state, actions.collect())
}

/// Where a conversation in `mode` is once every written message is sent.
fn after_the_written(mode: Mode) -> State {
    match mode {
        Mode::Script => State::Draining,
        Mode::Live => State::Open,
    }
}

/// The transition table: the next state after `event` in `state`, and what to do.
///
/// The user's own moves (a typed message, a close) are open to them in any state but
/// [`State::Closed`]; the shell offers them only in the app.
pub fn step(state: State, event: Event) -> Result<(State, Vec<Action>), Problem> {
    match (state, event) {
        (State::Closed, event) => Err(Problem::Unexpected {
            state: State::Closed,
            event,
        }),
        (state, Event::Typed(text)) => Ok((state, vec![Action::Send(text)])),
        (_, Event::CloseAsked) => Ok((State::Closed, vec![Action::Close])),
        (State::AwaitingServer(rest, mode), event) => awaiting(rest, mode, event),
        (State::Draining, event) => draining(event),
        (State::Open, event) => open(event),
    }
}

/// The table's rows for a conversation waiting on the server, `rest` still to go.
fn awaiting(rest: Vec<Step>, mode: Mode, event: Event) -> Result<(State, Vec<Action>), Problem> {
    match event {
        Event::Received => Ok(begin(&rest, mode)),
        Event::TimedOut => Err(Problem::NoReply),
        Event::ServerClosed => Err(Problem::ClosedEarly),
        event => Err(Problem::Unexpected {
            state: State::AwaitingServer(rest, mode),
            event,
        }),
    }
}

/// The table's rows for a script reading until the server is quiet.
fn draining(event: Event) -> Result<(State, Vec<Action>), Problem> {
    match event {
        Event::Received => Ok((State::Draining, vec![])),
        Event::Quiet | Event::TimedOut => Ok((State::Closed, vec![Action::Close])),
        Event::ServerClosed => Ok((State::Closed, vec![])),
        event => Err(Problem::Unexpected {
            state: State::Draining,
            event,
        }),
    }
}

/// The table's rows for a live socket held open until either side closes it.
fn open(event: Event) -> Result<(State, Vec<Action>), Problem> {
    match event {
        Event::Received => Ok((State::Open, vec![])),
        Event::ServerClosed => Ok((State::Closed, vec![])),
        event => Err(Problem::Unexpected {
            state: State::Open,
            event,
        }),
    }
}

/// Who sent a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Sent,
    Received,
}

/// One message of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub direction: Direction,
    pub text: String,
    /// When it went or came, in milliseconds since the socket opened; the app keeps it,
    /// `send` and `run` leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
}

impl Message {
    /// A message in `direction` with no time.
    pub fn new(direction: Direction, text: impl Into<String>) -> Self {
        Self {
            direction,
            text: text.into(),
            elapsed_ms: None,
        }
    }
}

/// `messages` as text, one per line in order: `> ` before a sent one, `< ` before a
/// received one, with a message's own line breaks kept under it. A message with a time
/// starts with it, in seconds since the socket opened: `+0.412s > hello`.
pub fn transcript(messages: &[Message]) -> String {
    let line = |message: &Message| {
        let arrow = match message.direction {
            Direction::Sent => ">",
            Direction::Received => "<",
        };
        let time = message.elapsed_ms.map_or(String::new(), |ms| {
            format!("+{}.{:03}s ", ms / 1000, ms % 1000)
        });
        format!("{time}{arrow} {}", message.text)
    };
    messages.iter().map(line).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn send(text: &str) -> Step {
        Step::Send(text.into())
    }

    #[test]
    fn the_body_is_messages_between_separator_lines() {
        let body = "first\n===\n{\"hello\": \"server\"}\n\n=== wait-for-server\n  {\"bye\": true}\n  two lines\n===\n\n";
        assert_eq!(
            steps(body),
            vec![
                send("first"),
                send("{\"hello\": \"server\"}"),
                Step::AwaitServer,
                send("  {\"bye\": true}\n  two lines"),
            ]
        );
        assert_eq!(steps(""), vec![]);
        assert_eq!(
            steps("=== wait-for-server\n=== wait-for-server\nlast"),
            vec![Step::AwaitServer, Step::AwaitServer, send("last")]
        );
        assert_eq!(steps("a\r\n===\r\nb\r\n"), vec![send("a"), send("b")]);
        assert_eq!(steps("====\n=== later"), vec![send("====\n=== later")]);
    }

    #[test]
    fn messages_go_out_until_a_wait_then_after_each_reply() {
        let all = [
            send("a"),
            Step::AwaitServer,
            send("b"),
            send("c"),
            Step::AwaitServer,
        ];
        let (state, actions) = start(&all);
        assert_eq!(actions, vec![Action::Send("a".into())]);
        let (state, actions) = step(state, Event::Received).unwrap();
        assert_eq!(
            actions,
            vec![Action::Send("b".into()), Action::Send("c".into())]
        );
        assert_eq!(state, State::AwaitingServer(vec![], Mode::Script));
        let (state, actions) = step(state, Event::Received).unwrap();
        assert_eq!((&state, actions), (&State::Draining, vec![]));
        let (state, actions) = step(state, Event::Received).unwrap();
        assert_eq!((&state, actions), (&State::Draining, vec![]));
        assert_eq!(
            step(state, Event::Quiet).unwrap(),
            (State::Closed, vec![Action::Close])
        );
    }

    /// A state, an event, and what `step` must give for them.
    type Case = (State, Event, Result<(State, Vec<Action>), Problem>);

    /// The table, written out as the rule allows it; every other pair is an error.
    #[test]
    fn the_transition_table_holds_the_allowed_moves_only() {
        let waiting = |mode| State::AwaitingServer(vec![send("x")], mode);
        let (close, none) = (|| vec![Action::Close], Vec::new);
        let typed = || Event::Typed("t".into());
        let sends_typed = |state| Ok((state, vec![Action::Send("t".into())]));
        let unexpected = |state, event| Err(Problem::Unexpected { state, event });
        let mut cases: Vec<Case> = vec![];
        for mode in [Mode::Script, Mode::Live] {
            let after = match mode {
                Mode::Script => State::Draining,
                Mode::Live => State::Open,
            };
            cases.extend([
                (
                    waiting(mode),
                    Event::Received,
                    Ok((after, vec![Action::Send("x".into())])),
                ),
                (
                    waiting(mode),
                    Event::Quiet,
                    unexpected(waiting(mode), Event::Quiet),
                ),
                (waiting(mode), Event::TimedOut, Err(Problem::NoReply)),
                (
                    waiting(mode),
                    Event::ServerClosed,
                    Err(Problem::ClosedEarly),
                ),
                (waiting(mode), typed(), sends_typed(waiting(mode))),
                (
                    waiting(mode),
                    Event::CloseAsked,
                    Ok((State::Closed, close())),
                ),
            ]);
        }
        cases.extend([
            (
                State::Draining,
                Event::Received,
                Ok((State::Draining, none())),
            ),
            (State::Draining, Event::Quiet, Ok((State::Closed, close()))),
            (
                State::Draining,
                Event::TimedOut,
                Ok((State::Closed, close())),
            ),
            (
                State::Draining,
                Event::ServerClosed,
                Ok((State::Closed, none())),
            ),
            (State::Draining, typed(), sends_typed(State::Draining)),
            (
                State::Draining,
                Event::CloseAsked,
                Ok((State::Closed, close())),
            ),
            (State::Open, Event::Received, Ok((State::Open, none()))),
            (
                State::Open,
                Event::Quiet,
                unexpected(State::Open, Event::Quiet),
            ),
            (
                State::Open,
                Event::TimedOut,
                unexpected(State::Open, Event::TimedOut),
            ),
            (
                State::Open,
                Event::ServerClosed,
                Ok((State::Closed, none())),
            ),
            (State::Open, typed(), sends_typed(State::Open)),
            (State::Open, Event::CloseAsked, Ok((State::Closed, close()))),
        ]);
        let events = [
            Event::Received,
            Event::Quiet,
            Event::TimedOut,
            Event::ServerClosed,
            typed(),
            Event::CloseAsked,
        ];
        for event in events {
            cases.push((
                State::Closed,
                event.clone(),
                unexpected(State::Closed, event),
            ));
        }
        assert_eq!(cases.len(), 2 * 6 + 3 * 6);
        for (state, event, want) in cases {
            assert_eq!(
                step(state.clone(), event.clone()),
                want,
                "{state:?} {event:?}"
            );
        }
    }

    #[test]
    fn live_the_socket_stays_open_after_the_written_messages() {
        let (state, actions) = begin(&[send("a"), Step::AwaitServer, send("b")], Mode::Live);
        assert_eq!(actions, vec![Action::Send("a".into())]);
        assert_eq!(state, State::AwaitingServer(vec![send("b")], Mode::Live));
        let (state, actions) = step(state, Event::Received).unwrap();
        assert_eq!(
            (&state, actions),
            (&State::Open, vec![Action::Send("b".into())])
        );
        assert_eq!(begin(&[], Mode::Live), (State::Open, vec![]));
        assert_eq!(start(&[]), (State::Draining, vec![]));
    }

    #[test]
    fn problems_say_what_went_wrong() {
        assert_eq!(
            Problem::NoReply.to_string(),
            "no message from the server before the timeout"
        );
        assert_eq!(
            Problem::ClosedEarly.to_string(),
            "the server closed the connection before its awaited message"
        );
        let unexpected = Problem::Unexpected {
            state: State::Closed,
            event: Event::Quiet,
        };
        assert_eq!(unexpected.to_string(), "unexpected Quiet while Closed");
    }

    #[test]
    fn a_transcript_marks_each_message_with_its_direction() {
        let messages = [
            Message::new(Direction::Sent, "hi"),
            Message::new(Direction::Received, "a\nb"),
        ];
        assert_eq!(transcript(&messages), "> hi\n< a\nb");
        let timed = [
            Message {
                elapsed_ms: Some(412),
                ..messages[0].clone()
            },
            Message {
                elapsed_ms: Some(61_005),
                ..messages[1].clone()
            },
        ];
        assert_eq!(transcript(&timed), "+0.412s > hi\n+61.005s < a\nb");
        assert_eq!(
            serde_json::to_string(&timed[0]).unwrap(),
            r#"{"direction":"sent","text":"hi","elapsed_ms":412}"#
        );
        assert_eq!(transcript(&[]), "");
        assert_eq!(
            serde_json::to_string(&messages[0]).unwrap(),
            r#"{"direction":"sent","text":"hi"}"#
        );
    }

    fn step_strategy() -> impl Strategy<Value = Step> {
        prop_oneof![
            "[a-z{}\" ]{1,8}".prop_map(Step::Send),
            Just(Step::AwaitServer)
        ]
    }

    /// Writes `steps` back as a body, the way a user would.
    fn body(steps: &[Step]) -> String {
        steps
            .iter()
            .map(|step| match step {
                Step::Send(text) => format!("===\n{text}\n"),
                Step::AwaitServer => "=== wait-for-server\n".to_string(),
            })
            .collect()
    }

    fn trimmed(steps: Vec<Step>) -> Vec<Step> {
        steps
            .into_iter()
            .filter_map(|step| match step {
                Step::Send(text) if text.trim().is_empty() => None,
                Step::Send(text) => Some(Step::Send(text)),
                Step::AwaitServer => Some(Step::AwaitServer),
            })
            .collect()
    }

    proptest! {
        /// Steps written as a body read back as the same steps.
        #[test]
        fn a_written_body_reads_back(all in prop::collection::vec(step_strategy(), 0..8)) {
            prop_assert_eq!(steps(&body(&all)), trimmed(all));
        }

        /// Answering every wait with a reply sends every message, in order, and leaves the
        /// conversation draining: nothing is lost or sent twice.
        #[test]
        fn replies_send_every_message_once_in_order(all in prop::collection::vec(step_strategy(), 0..8)) {
            let (mut state, mut sent) = start(&all);
            let waits = all.iter().filter(|s| **s == Step::AwaitServer).count();
            for _ in 0..waits {
                let (next, actions) = step(state, Event::Received).unwrap();
                state = next;
                sent.extend(actions);
            }
            prop_assert_eq!(state, State::Draining);
            let want: Vec<Action> = all.iter().filter_map(|s| match s {
                Step::Send(text) => Some(Action::Send(text.clone())),
                Step::AwaitServer => None,
            }).collect();
            prop_assert_eq!(sent, want);
        }
    }
}
