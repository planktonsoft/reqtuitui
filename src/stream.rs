//! Streamed responses: bodies a server sends a line at a time, for as long as it likes.
//!
//! The rule, as JetBrains' `ijhttp` keeps it: a response whose type is
//! `text/event-stream`, `application/x-ndjson` or `application/stream+json` is a stream.
//! Each of its lines goes to a handler's `response.body.onEachLine(fn)` as it arrives: a
//! line of an event stream as its text, unparsed (`data: {"n": 1}`, `: a comment`, the
//! blank line between events); a line of a JSON stream parsed when it is JSON, else its
//! text. A line ends at `\n`, a `\r` before it dropped; the text after the last `\n` is a
//! line too, once the stream has ended.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// What a stream's lines are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Server-Sent Events: each line goes to handlers as its text.
    Events,
    /// A JSON value per line: each goes to handlers parsed.
    Json,
}

/// The content types that stream, and what their lines are. `application/jsonl` and
/// `text/plain` are not here: `ijhttp` reads them whole, as any other body.
const KINDS: [(&str, Kind); 3] = [
    ("text/event-stream", Kind::Events),
    ("application/x-ndjson", Kind::Json),
    ("application/stream+json", Kind::Json),
];

/// What `content_type` streams, if it does; its parameters (`; charset=utf-8`) and case
/// play no part.
pub fn kind(content_type: Option<&str>) -> Option<Kind> {
    let mime = content_type?.split(';').next()?.trim();
    (KINDS.iter())
        .find(|(name, _)| name.eq_ignore_ascii_case(mime))
        .map(|(_, kind)| *kind)
}

/// What a handler's `onEachLine` gets for `line` of a `kind` stream.
pub fn value(kind: Kind, line: &str) -> serde_json::Value {
    let text = || serde_json::Value::String(line.to_string());
    match kind {
        Kind::Events => text(),
        Kind::Json => serde_json::from_str(line).unwrap_or_else(|_| text()),
    }
}

/// The lines of a whole stream's `body`, as [`Splitter`] gives them one piece at a time.
pub fn lines(body: &str) -> Vec<&str> {
    body.split_inclusive('\n').map(trimmed).collect()
}

/// `line` without the `\n` that ends it, nor a `\r` before that.
fn trimmed(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The longest the command line reads a stream whose request sets no `@timeout`, as it
/// reads a WebSocket conversation. `ijhttp` reads until the server ends it, and so never
/// ends one that streams for ever; the app reads until you stop it.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// How long the command line reads a stream whose request's `@timeout` is `timeout`.
pub fn limit(timeout: Option<Duration>) -> Duration {
    timeout.unwrap_or(TIMEOUT)
}

/// Cuts a stream into lines as its bytes arrive, in pieces that may end anywhere, even
/// inside a character.
#[derive(Debug, Default)]
pub struct Splitter {
    pending: Vec<u8>,
}

impl Splitter {
    /// The lines `bytes` ends, keeping what follows the last `\n` for the next piece.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(bytes);
        let Some(end) = self.pending.iter().rposition(|b| *b == b'\n') else {
            return vec![];
        };
        let rest = self.pending.split_off(end + 1);
        let done = std::mem::replace(&mut self.pending, rest);
        lines(&String::from_utf8_lossy(&done))
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// The last line, once the stream has ended without a `\n` after it.
    pub fn finish(self) -> Option<String> {
        let text = String::from_utf8_lossy(&self.pending);
        (!text.is_empty()).then(|| trimmed(&text).to_string())
    }
}

/// A line of a stream, with when it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub text: String,
    /// Milliseconds from when the request was sent to this line.
    pub elapsed_ms: u128,
}

/// What a streamed response held: its lines as they came, and why its reading ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub lines: Vec<Line>,
    pub ending: Ending,
}

/// Why a stream stopped being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// The server ended the body.
    Closed,
    /// You stopped it.
    Stopped,
    /// Every handler that subscribed with `onEachLine` unsubscribed.
    Unsubscribed,
    /// Its time ran out: the request's `@timeout`, or [`TIMEOUT`] without one.
    TimedOut,
}

impl fmt::Display for Ending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "ended by the server",
            Self::Stopped => "stopped by you",
            Self::Unsubscribed => "ended by its handler",
            Self::TimedOut => "stopped at its time limit",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn only_the_streaming_types_stream_whatever_their_parameters() {
        assert_eq!(kind(Some("text/event-stream")), Some(Kind::Events));
        let with_charset = Some("Text/Event-Stream; charset=utf-8");
        assert_eq!(kind(with_charset), Some(Kind::Events));
        assert_eq!(kind(Some("application/x-ndjson")), Some(Kind::Json));
        assert_eq!(kind(Some("application/stream+json")), Some(Kind::Json));
        for whole in ["application/jsonl", "text/plain", "application/json", ""] {
            assert_eq!(kind(Some(whole)), None, "{whole}");
        }
        assert_eq!(kind(None), None);
    }

    #[test]
    fn event_lines_stay_text_and_json_lines_are_parsed_when_they_parse() {
        let data = r#"data: {"n": 1}"#;
        assert_eq!(value(Kind::Events, data), json!(data));
        assert_eq!(value(Kind::Events, "1"), json!("1"));
        assert_eq!(value(Kind::Json, r#"{"n": 1}"#), json!({"n": 1}));
        assert_eq!(value(Kind::Json, "not json"), json!("not json"));
    }

    #[test]
    fn a_line_ends_at_a_newline_with_any_carriage_return_before_it() {
        assert_eq!(lines("a\r\n\nb\nc"), ["a", "", "b", "c"]);
        assert_eq!(lines("a\n"), ["a"]);
        assert!(lines("").is_empty());
    }

    #[test]
    fn a_splitter_keeps_a_line_until_its_newline_comes() {
        let mut splitter = Splitter::default();
        assert!(splitter.push(b"da").is_empty());
        assert_eq!(splitter.push(b"ta: 1\r\n\nda"), ["data: 1", ""]);
        assert_eq!(splitter.finish(), Some("da".to_string()));
        assert_eq!(Splitter::default().finish(), None);
    }

    #[test]
    fn the_command_line_reads_a_stream_for_its_timeout_or_thirty_seconds() {
        let second = Duration::from_secs(1);
        assert_eq!(limit(Some(second)), second);
        assert_eq!(limit(None), Duration::from_secs(30));
    }

    #[test]
    fn each_ending_says_why() {
        let said = [
            Ending::Closed,
            Ending::Stopped,
            Ending::Unsubscribed,
            Ending::TimedOut,
        ]
        .map(|ending| ending.to_string());
        assert_eq!(
            said,
            [
                "ended by the server",
                "stopped by you",
                "ended by its handler",
                "stopped at its time limit",
            ]
        );
    }

    proptest! {
        /// However the bytes are cut, the splitter gives the lines of the whole.
        #[test]
        fn pieces_split_like_the_whole(
            body in "[a-z\u{e9}\r\n]{0,40}",
            cuts in proptest::collection::vec(0usize..60, 0..6),
        ) {
            let bytes = body.as_bytes();
            let mut cuts: Vec<usize> = cuts.into_iter().map(|c| c.min(bytes.len())).collect();
            cuts.sort_unstable();
            let mut splitter = Splitter::default();
            let mut got = vec![];
            let mut start = 0;
            for cut in cuts.into_iter().chain([bytes.len()]) {
                got.extend(splitter.push(&bytes[start..cut]));
                start = cut;
            }
            got.extend(splitter.finish());
            prop_assert_eq!(got, lines(&body));
        }
    }
}
