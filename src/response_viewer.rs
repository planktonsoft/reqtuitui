use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};

use crate::formatter::format_json_response;
use crate::models::ApiResponse;

pub struct ResponseViewer {
    /// The first wrapped row shown. Key handlers move it freely; `render` clamps it to the
    /// last row that still fills the pane, because only `render` knows the pane's size.
    pub scroll: u16,
    /// The last body highlighted, kept so a frame re-highlights only when the body changes.
    highlighted: Option<Highlighted>,
}

/// A response body and its syntax-highlighted text.
struct Highlighted {
    body: String,
    text: Text<'static>,
}

/// `body` highlighted, from `cache` when it holds this same body, else freshly with
/// [`format_json_response`] and stored in `cache`.
///
/// The pane is drawn every tick, and highlighting was half of each frame: benchmark
/// `bench_response_frame` (release, 80 kB JSON body, 120x40 pane, 4-core 2.1 GHz Xeon,
/// 2026-11-29) measured 15-21 ms per frame highlighting every frame and 7.7-9 ms with this
/// cache; the rest is word wrapping. Comparing the body costs microseconds.
/// `format_json_response` is the spec; a property test checks the cached text always
/// equals it.
fn highlight_cached<'c>(cache: &'c mut Option<Highlighted>, body: &str) -> &'c Text<'static> {
    if cache.as_ref().is_some_and(|cached| cached.body != body) {
        *cache = None;
    }
    &cache
        .get_or_insert_with(|| Highlighted {
            body: body.to_string(),
            text: format_json_response(body),
        })
        .text
}

/// A view of `line` that borrows its text, so drawing a frame copies no response text.
fn borrow_line<'a>(line: &'a Line<'static>) -> Line<'a> {
    let spans: Vec<Span<'a>> = line
        .spans
        .iter()
        .map(|span| Span::styled(span.content.as_ref(), span.style))
        .collect();
    Line::from(spans).style(line.style)
}

/// The largest useful scroll offset: the one that shows the last row at the bottom of a
/// viewport `viewport_rows` tall. Zero when everything fits.
fn max_scroll(rows: usize, viewport_rows: u16) -> u16 {
    u16::try_from(rows.saturating_sub(usize::from(viewport_rows))).unwrap_or(u16::MAX)
}

impl ResponseViewer {
    pub fn new() -> Self {
        Self {
            scroll: 0,
            highlighted: None,
        }
    }

    pub fn scroll_up(&mut self, amount: u16) {
        self.scroll = self.scroll.saturating_sub(amount);
    }

    pub fn scroll_down(&mut self, amount: u16) {
        self.scroll = self.scroll.saturating_add(amount);
    }

    pub fn reset_scroll(&mut self) {
        self.scroll = 0;
    }

    pub fn render(
        &mut self,
        f: &mut Frame,
        area: Rect,
        is_loading: bool,
        active_response: Option<&ApiResponse>,
    ) {
        let response_content = if is_loading {
            Text::raw("Sending request...")
        } else if let Some(resp) = active_response {
            // Status and time above the body, then a blank line. Each is its own `Line`: a
            // `\n` inside one `Line` does not break it.
            let mut lines = vec![
                Line::from(format!("Status: {}", resp.status_code)),
                Line::from(format!("Time: {}ms", resp.duration_ms)),
                Line::raw(""),
            ];
            let body = highlight_cached(&mut self.highlighted, &resp.body);
            lines.extend(body.lines.iter().map(borrow_line));
            Text::from(lines)
        } else {
            Text::raw("Awaiting request...")
        };

        let block = Block::default()
            .title(" Response (PgUp/PgDn to scroll | Ctrl+C to copy) ")
            .borders(Borders::ALL);
        let inner = block.inner(area);
        let paragraph = Paragraph::new(response_content).wrap(Wrap { trim: false });

        // Measured without the block: `line_count` adds a block's borders to the height but
        // wraps at the full width it is given, so the inner width is passed instead.
        let max = max_scroll(paragraph.line_count(inner.width), inner.height);
        self.scroll = self.scroll.min(max);

        f.render_widget(paragraph.block(block).scroll((self.scroll, 0)), area);

        // One scrollbar position per scroll offset, so the thumb reaches the end exactly when
        // the last row is shown.
        let mut scrollbar_state = ScrollbarState::new(usize::from(max) + 1)
            .viewport_content_length(usize::from(inner.height))
            .position(usize::from(self.scroll));

        f.render_stateful_widget(
            Scrollbar::default()
                .orientation(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("▲"))
                .end_symbol(Some("▼")),
            area,
            &mut scrollbar_state,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::collections::HashMap;

    #[test]
    fn test_new() {
        let viewer = ResponseViewer::new();
        assert_eq!(viewer.scroll, 0);
    }

    #[test]
    fn test_scroll() {
        let mut viewer = ResponseViewer::new();
        viewer.scroll_down(5);
        assert_eq!(viewer.scroll, 5);
        viewer.scroll_up(2);
        assert_eq!(viewer.scroll, 3);
        viewer.scroll_up(10);
        assert_eq!(viewer.scroll, 0);

        viewer.scroll_down(10);
        viewer.reset_scroll();
        assert_eq!(viewer.scroll, 0);
    }

    #[test]
    fn test_render_loading() {
        let backend = TestBackend::new(50, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut viewer = ResponseViewer::new();

        terminal
            .draw(|f| {
                viewer.render(f, f.area(), true, None);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let mut found = false;
        for y in 0..buffer.area.height {
            let mut line = String::new();
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                line.push_str(cell.symbol());
            }
            if line.contains("Sending request...") {
                found = true;
                break;
            }
        }
        assert!(
            found,
            "Could not find 'Sending request...' in the render output"
        );
    }

    #[test]
    fn test_render_awaiting() {
        let backend = TestBackend::new(50, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut viewer = ResponseViewer::new();

        terminal
            .draw(|f| {
                viewer.render(f, f.area(), false, None);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let mut found = false;
        for y in 0..buffer.area.height {
            let mut line = String::new();
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                line.push_str(cell.symbol());
            }
            if line.contains("Awaiting request...") {
                found = true;
                break;
            }
        }
        assert!(
            found,
            "Could not find 'Awaiting request...' in the render output"
        );
    }

    #[test]
    fn test_render_response() {
        let backend = TestBackend::new(80, 15);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut viewer = ResponseViewer::new();

        let response = ApiResponse {
            status_code: 200,
            headers: HashMap::new(),
            body: r#"{"foo": "bar"}"#.to_string(),
            duration_ms: 42,
            new_cookies: HashMap::new(),
        };

        terminal
            .draw(|f| {
                viewer.render(f, f.area(), false, Some(&response));
            })
            .unwrap();

        let buffer = terminal.backend().buffer();

        let mut lines = Vec::new();
        for y in 0..buffer.area.height {
            let mut line = String::new();
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                line.push_str(cell.symbol());
            }
            lines.push(line);
        }

        // Status and time are on rows of their own, in that order.
        let row_of = |text: &str| lines.iter().position(|l| l.contains(text));
        let status_row = row_of("Status: 200").expect("status row");
        assert_eq!(row_of("Time: 42ms"), Some(status_row + 1));
        assert!(!lines[status_row].contains("Time"));

        // Verify JSON body content is rendered
        let has_foo = lines.iter().any(|l| l.contains("foo"));
        let has_bar = lines.iter().any(|l| l.contains("bar"));
        assert!(has_foo, "Could not find 'foo' in the render output");
        assert!(has_bar, "Could not find 'bar' in the render output");
    }

    fn response(body: &str) -> ApiResponse {
        ApiResponse {
            status_code: 200,
            headers: HashMap::new(),
            body: body.to_string(),
            duration_ms: 1,
            new_cookies: HashMap::new(),
        }
    }

    /// Renders `viewer` showing `body` in a `width` x `height` terminal; returns its rows.
    fn draw(viewer: &mut ResponseViewer, body: &str, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let resp = response(body);
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn max_scroll_is_zero_when_everything_fits() {
        assert_eq!(max_scroll(3, 10), 0);
        assert_eq!(max_scroll(10, 10), 0);
        assert_eq!(max_scroll(13, 10), 3);
        assert_eq!(max_scroll(usize::MAX, 0), u16::MAX);
    }

    #[test]
    fn scrolling_stops_at_the_last_wrapped_row() {
        // One 200-character line: in an 18-column pane it wraps to many rows, though it is a
        // single `Line`. Counting unwrapped lines (4 here) would stop scrolling far too early.
        let body = format!("{} END", "word ".repeat(40));
        let mut viewer = ResponseViewer::new();
        viewer.scroll_down(1000);

        let rows = draw(&mut viewer, &body, 20, 8);

        assert!(viewer.scroll > 4, "scrolled only to {}", viewer.scroll);
        assert!(
            rows[6].contains("END"),
            "last row not at the bottom: {rows:#?}"
        );
        // Another frame at the clamp does not move it.
        let clamped = viewer.scroll;
        draw(&mut viewer, &body, 20, 8);
        assert_eq!(viewer.scroll, clamped);
    }

    #[test]
    fn scrolling_up_after_overscroll_moves_at_once() {
        let body = "line\n".repeat(30);
        let mut viewer = ResponseViewer::new();
        viewer.scroll_down(u16::MAX);
        draw(&mut viewer, &body, 30, 10);
        let bottom = viewer.scroll;

        viewer.scroll_up(1);

        assert_eq!(viewer.scroll, bottom - 1);
    }

    #[test]
    fn scrollbar_thumb_reaches_each_end() {
        let body = "line\n".repeat(30);
        let mut viewer = ResponseViewer::new();
        let thumb = |rows: &[String], y: usize| rows[y].ends_with('█');

        let top = draw(&mut viewer, &body, 30, 10);
        assert!(thumb(&top, 1), "thumb not under ▲ at the top: {top:#?}");

        viewer.scroll_down(u16::MAX);
        let bottom = draw(&mut viewer, &body, 30, 10);
        assert!(
            thumb(&bottom, 8),
            "thumb not above ▼ at the end: {bottom:#?}"
        );
    }

    proptest! {
        /// Whatever the body and pane size, scrolling all the way down shows the body's last
        /// word, and scrolling all the way up shows the start of the status line.
        #[test]
        fn the_ends_of_any_response_can_be_reached(
            words in prop::collection::vec("[a-z]{1,12}", 0..80),
            line_breaks in prop::collection::vec(any::<bool>(), 80),
            width in 12u16..60,
            height in 5u16..20,
        ) {
            let mut body = String::new();
            for (word, newline) in words.iter().zip(&line_breaks) {
                body.push_str(word);
                body.push(if *newline { '\n' } else { ' ' });
            }
            body.push_str("END");
            let mut viewer = ResponseViewer::new();

            viewer.scroll_down(u16::MAX);
            let bottom = draw(&mut viewer, &body, width, height);
            prop_assert!(bottom.iter().any(|r| r.contains("END")), "{:#?}", bottom);

            viewer.scroll_up(u16::MAX);
            let top = draw(&mut viewer, &body, width, height);
            // In the narrowest panes "Status: 200" itself wraps, so look for its start.
            prop_assert!(top[1].contains("Status:"), "{:#?}", top);
        }
    }

    proptest! {
        /// Over any sequence of response bodies, repeats included, the cached text is
        /// always exactly what highlighting that body afresh gives.
        #[test]
        fn cached_highlighting_equals_the_spec(
            bodies in prop::collection::vec(
                prop_oneof![
                    Just(r#"{"a":1}"#.to_string()),
                    Just("plain text".to_string()),
                    "\\PC{0,40}",
                ],
                1..12,
            ),
        ) {
            let mut cache = None;
            for body in &bodies {
                let cached = highlight_cached(&mut cache, body).clone();
                prop_assert_eq!(cached, format_json_response(body));
            }
        }
    }

    #[test]
    fn a_frame_shows_the_cached_text_borrowed_unchanged() {
        let body = r#"{"name":"a","n":1,"ok":true}"#;
        let mut viewer = ResponseViewer::new();
        let first = draw(&mut viewer, body, 40, 12);
        // The second frame is drawn from the cache.
        assert_eq!(draw(&mut viewer, body, 40, 12), first);
        // A fresh viewer formats afresh; the frames must match.
        assert_eq!(draw(&mut ResponseViewer::new(), body, 40, 12), first);
    }

    /// Benchmark for highlighting once per response instead of once per frame: the time to
    /// draw one frame of the pane showing an 80 kB JSON response, as the event loop does
    /// every tick. Run with
    /// `cargo test --release bench_response_frame -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark: run explicitly in release mode"]
    fn bench_response_frame() {
        use std::time::Instant;

        let body = serde_json::to_string(
            &(0..2_000)
                .map(|i| serde_json::json!({"id": i, "name": format!("item {i}"), "ok": true}))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let resp = response(&body);
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let mut viewer = ResponseViewer::new();
        let frames = 50;

        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp)))
            .unwrap(); // warm up
        let start = Instant::now();
        for _ in 0..frames {
            terminal
                .draw(|f| viewer.render(f, f.area(), false, Some(&resp)))
                .unwrap();
        }
        eprintln!(
            "{} bytes: {:?} per frame",
            body.len(),
            start.elapsed() / frames
        );
    }
}
