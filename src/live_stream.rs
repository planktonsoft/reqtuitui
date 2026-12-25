//! A streamed response the app is reading, as its pane shows it while it comes.
//!
//! The rule: a reading starts with the response's first news and gathers its lines in
//! order, with their times, until the response is complete; news of an earlier send of the
//! same request, which `serial` tells apart, is dropped once a later one has begun.

use crate::engine::Streamed;
use crate::stream::Line;

/// One send's stream so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub serial: u64,
    pub status: Option<u16>,
    pub lines: Vec<Line>,
}

impl Reading {
    /// The reading of send `serial`, nothing heard yet.
    pub fn new(serial: u64) -> Self {
        Self {
            serial,
            status: None,
            lines: vec![],
        }
    }

    /// The reading after `streamed`.
    pub fn after(mut self, streamed: Streamed) -> Self {
        match streamed {
            Streamed::Began(head) => self.status = Some(head.status_code),
            Streamed::Line(line) => self.lines.push(line),
        }
        self
    }

    /// One line on where it is, for the pane's title.
    pub fn summary(&self) -> String {
        let status = self.status.map(|s| format!("{s} · ")).unwrap_or_default();
        let count = match self.lines.len() {
            1 => "1 line".to_string(),
            n => format!("{n} lines"),
        };
        format!("{status}reading · {count}")
    }

    /// Its last `rows` lines, each after its time since the request went out.
    pub fn latest(&self, rows: usize) -> Vec<String> {
        let first = self.lines.len().saturating_sub(rows);
        (self.lines[first..].iter())
            .map(|line| format!("+{} {}", seconds(line.elapsed_ms), line.text))
            .collect()
    }
}

/// `ms` as seconds to the millisecond, as the socket pane times its messages.
fn seconds(ms: u128) -> String {
    format!("{}.{:03}s", ms / 1000, ms % 1000)
}

/// Request `id`'s reading after `streamed` of its send `serial`: a later send starts
/// afresh, and an earlier one's news is dropped.
pub fn heard(reading: Option<Reading>, serial: u64, streamed: Streamed) -> Option<Reading> {
    match reading {
        Some(reading) if reading.serial > serial => Some(reading),
        Some(reading) if reading.serial == serial => Some(reading.after(streamed)),
        _ => Some(Reading::new(serial).after(streamed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ApiResponse;
    use proptest::prelude::*;

    fn began(status: u16) -> Streamed {
        Streamed::Began(Box::new(ApiResponse {
            status_code: status,
            headers: vec![],
            body: String::new(),
            duration_ms: 0,
            url: "http://h/".into(),
            raw: None,
            messages: None,
            stream: None,
        }))
    }

    fn line(text: &str, elapsed_ms: u128) -> Streamed {
        Streamed::Line(Line {
            text: text.into(),
            elapsed_ms,
        })
    }

    #[test]
    fn a_reading_gathers_its_lines_with_their_times() {
        let reading = [began(200), line("data: 1", 412), line("", 1250)]
            .into_iter()
            .fold(Reading::new(1), Reading::after);
        assert_eq!(reading.summary(), "200 · reading · 2 lines");
        assert_eq!(reading.latest(5), ["+0.412s data: 1", "+1.250s "]);
        assert_eq!(reading.latest(1), ["+1.250s "]);
        let one = Reading::new(1).after(line("a", 0));
        assert_eq!(one.summary(), "reading · 1 line");
    }

    #[test]
    fn a_later_send_starts_afresh_and_an_earlier_ones_news_is_dropped() {
        let first = heard(None, 1, line("old", 1)).unwrap();
        assert_eq!(first.lines.len(), 1);
        let second = heard(Some(first.clone()), 2, began(200)).unwrap();
        assert_eq!((second.serial, second.lines.len()), (2, 0));
        let late = heard(Some(second.clone()), 1, line("old", 2));
        assert_eq!(late, Some(second));
        let same = heard(Some(first), 1, line("next", 3)).unwrap();
        assert_eq!(same.lines.len(), 2);
    }

    proptest! {
        /// However news of sends interleaves, the reading is the latest send's, with all
        /// its lines in order.
        #[test]
        fn the_latest_send_keeps_all_its_lines(news in proptest::collection::vec((1u64..4, 0u128..100), 0..30)) {
            let reading = news.iter().fold(None, |reading, (serial, ms)| {
                heard(reading, *serial, line(&format!("{serial}"), *ms))
            });
            let latest = news.iter().map(|(serial, _)| *serial).max();
            prop_assert_eq!(reading.as_ref().map(|r| r.serial), latest);
            if let Some(reading) = reading {
                let first = news.iter().position(|(s, _)| *s == reading.serial).unwrap();
                let kept = news[first..].iter().filter(|(s, _)| *s == reading.serial);
                let kept: Vec<u128> = kept.map(|(_, ms)| *ms).collect();
                let lines: Vec<u128> = reading.lines.iter().map(|l| l.elapsed_ms).collect();
                prop_assert_eq!(lines, kept);
            }
        }
    }
}
