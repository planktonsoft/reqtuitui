use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};

use crate::formatter::format_json_response;
use crate::models::ApiResponse;

pub struct ResponseViewer {
    /// The first wrapped row shown. Key handlers move it freely; `render` clamps it to the
    /// last row that still fills the pane, because only `render` knows the pane's size.
    pub scroll: u16,
    /// The last body shown, kept so frames neither re-highlight nor re-wrap it.
    highlighted: Option<Highlighted>,
}

/// A response body, its syntax-highlighted text, and where each of its lines starts once
/// wrapped to the pane's width.
struct Highlighted {
    body: String,
    text: Text<'static>,
    rows: RowIndex,
}

/// The wrapped row each line of a text starts on, at one width. Wrapping is per line, so
/// these are the row counts of the lines one after another.
struct RowIndex {
    width: u16,
    /// `starts[i]` is the first row of line `i`; the last entry is the total row count.
    starts: Vec<usize>,
}

impl RowIndex {
    fn new(text: &Text<'static>, width: u16) -> Self {
        let mut starts = Vec::with_capacity(text.lines.len() + 1);
        let mut row = 0;
        starts.push(row);
        for line in &text.lines {
            row += wrapped_rows(borrow_line(line), width);
            starts.push(row);
        }
        Self { width, starts }
    }

    fn rows(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    /// The lines that cover rows `from..to`, and how many rows of the first one come before
    /// `from`.
    fn window(&self, from: usize, to: usize) -> (Range<usize>, usize) {
        let lines = self.starts.len() - 1;
        let first = self
            .starts
            .partition_point(|&s| s <= from)
            .saturating_sub(1)
            .min(lines);
        let end = self.starts.partition_point(|&s| s < to).min(lines);
        let skip = from.saturating_sub(self.starts[first]);
        (first..end.max(first), skip)
    }
}

/// The rows `line` takes when wrapped the way the pane wraps it.
fn wrapped_rows(line: Line<'_>, width: u16) -> usize {
    Paragraph::new(line)
        .wrap(Wrap { trim: false })
        .line_count(width)
}

/// `body` highlighted and indexed at `width`, from `cache` when it holds this same body,
/// else freshly with [`format_json_response`]; the index is rebuilt when the width changes.
///
/// The pane is drawn every tick. Highlighting the whole body, then wrapping all of it to
/// count rows and again up to the scroll position, made a frame's cost grow with the body.
/// Benchmark `bench_response_frame` (release, 80 kB JSON body, 120x40 pane, 4-core 2.1 GHz
/// Xeon, 2026-11-29), per frame: 15-21 ms highlighting every frame; with the highlighting
/// cached, 7-9 ms scrolled to the top and 14-16 ms scrolled to the end; with this index and
/// [`window`], 0.17-0.22 ms at either. Comparing the body costs microseconds. The version before both caches is kept in the tests as the spec, and a
/// property test checks frames drawn now equal its frames.
fn highlight_cached<'c>(
    cache: &'c mut Option<Highlighted>,
    body: &str,
    width: u16,
) -> (&'c Text<'static>, &'c RowIndex) {
    if cache.as_ref().is_some_and(|cached| cached.body != body) {
        *cache = None;
    }
    let cached = cache.get_or_insert_with(|| {
        let text = format_json_response(body);
        let rows = RowIndex::new(&text, width);
        Highlighted {
            body: body.to_string(),
            text,
            rows,
        }
    });
    if cached.rows.width != width {
        cached.rows = RowIndex::new(&cached.text, width);
    }
    (&cached.text, &cached.rows)
}

/// A view of `line` that borrows its text, so drawing a frame copies no response text.
/// Built field by field so nothing of the line is lost, alignment included.
fn borrow_line<'a>(line: &'a Line<'static>) -> Line<'a> {
    Line {
        style: line.style,
        alignment: line.alignment,
        spans: line
            .spans
            .iter()
            .map(|span| Span::styled(span.content.as_ref(), span.style))
            .collect(),
    }
}

/// The lines above the body: the state while there is no response; or the status, time and
/// body size, every response header, and a blank line. Each is its own `Line`: a `\n` inside
/// one `Line` does not break it.
fn head_lines(is_loading: bool, response: Option<&ApiResponse>) -> Vec<Line<'static>> {
    match (is_loading, response) {
        (true, _) => vec![Line::raw("Sending request...")],
        (false, None) => vec![Line::raw("Awaiting request...")],
        (false, Some(resp)) => {
            let mut lines = vec![
                Line::from(status_label(resp.status_code)),
                Line::from(format!(
                    "Time: {}ms · Size: {}",
                    resp.duration_ms,
                    size_label(resp.body.len())
                )),
            ];
            lines.extend(
                resp.headers
                    .iter()
                    .map(|(name, value)| header_line(name, value)),
            );
            lines.push(Line::raw(""));
            lines
        }
    }
}

/// "Status: 200 OK": the code and, where HTTP defines one, its reason phrase.
fn status_label(code: u16) -> String {
    let reason = reqwest::StatusCode::from_u16(code)
        .ok()
        .and_then(|status| status.canonical_reason());
    match reason {
        Some(reason) => format!("Status: {code} {reason}"),
        None => format!("Status: {code}"),
    }
}

/// The body's size in bytes of UTF-8 text, in B, KiB or MiB. reqwest has already decoded
/// the body to text, so this is the size of that text, not of the bytes on the wire.
fn size_label(bytes: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * KIB;
    // Precision loss above 2^53 bytes is irrelevant for a display label.
    #[allow(clippy::cast_precision_loss)]
    let scaled = |unit: usize| bytes as f64 / unit as f64;
    match bytes {
        b if b < KIB => format!("{b} B"),
        b if b < MIB => format!("{:.1} KiB", scaled(KIB)),
        _ => format!("{:.1} MiB", scaled(MIB)),
    }
}

/// One response header, its name highlighted so names and values are easy to tell apart.
fn header_line(name: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{name}:"), Style::new().fg(Color::LightBlue)),
        Span::raw(format!(" {value}")),
    ])
}

/// The lines to draw for the rows from `scroll` down `height` rows, and the paragraph
/// scroll that puts row `scroll` at the top. Only lines in view are passed on, so a frame
/// costs the same however long the body is.
fn window<'a>(
    head: Vec<Line<'a>>,
    head_rows: usize,
    body: Option<(&'a Text<'static>, &RowIndex)>,
    scroll: u16,
    height: u16,
) -> (Text<'a>, u16) {
    let Some((text, rows)) = body else {
        return (Text::from(head), scroll);
    };
    let scroll = usize::from(scroll);
    let body_from = scroll.saturating_sub(head_rows);
    let (range, skip) = rows.window(body_from, body_from + usize::from(height));
    let (mut lines, top) = match scroll < head_rows {
        true => (head, scroll),
        false => (Vec::new(), skip),
    };
    lines.extend(text.lines[range].iter().map(borrow_line));
    (Text::from(lines), u16::try_from(top).unwrap_or(u16::MAX))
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
        let block = Block::default()
            .title(" Response (PgUp/PgDn to scroll | Ctrl+C to copy) ")
            .borders(Borders::ALL);
        let inner = block.inner(area);

        let head = head_lines(is_loading, active_response);
        let head_rows: usize = head
            .iter()
            .map(|l| wrapped_rows(l.clone(), inner.width))
            .sum();
        let body = active_response
            .filter(|_| !is_loading)
            .map(|resp| highlight_cached(&mut self.highlighted, &resp.body, inner.width));
        let body_rows = body.map_or(0, |(_, rows)| rows.rows());

        let max = max_scroll(head_rows + body_rows, inner.height);
        self.scroll = self.scroll.min(max);

        let (text, top) = window(head, head_rows, body, self.scroll, inner.height);
        let paragraph = Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((top, 0))
            .block(block);
        f.render_widget(paragraph, area);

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
            headers: Vec::new(),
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
            headers: Vec::new(),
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

    fn index(starts: &[usize]) -> RowIndex {
        RowIndex {
            width: 10,
            starts: starts.to_vec(),
        }
    }

    #[test]
    fn row_window_is_the_lines_that_cover_the_rows_and_no_more() {
        // Lines of 1, 2 and 3 rows: rows 0 | 1 2 | 3 4 5.
        let rows = index(&[0, 1, 3, 6]);
        assert_eq!(rows.window(0, 1), (0..1, 0));
        // Rows 1..3 are exactly line 1; line 2 starts at row 3, outside the window.
        assert_eq!(rows.window(1, 3), (1..2, 0));
        assert_eq!(rows.window(2, 4), (1..3, 1));
        assert_eq!(rows.window(4, 9), (2..3, 1));
    }

    #[test]
    fn window_drops_the_head_once_scrolled_past_it() {
        let text = Text::from(vec![Line::raw("b0"), Line::raw("b1")]);
        let rows = index(&[0, 1, 2]);
        let head = || vec![Line::raw("h0"), Line::raw("h1")];

        // Scrolled exactly past the 2 head rows: only body lines, from the top.
        let (shown, top) = window(head(), 2, Some((&text, &rows)), 2, 5);
        assert_eq!(shown.lines.len(), 2);
        assert_eq!(top, 0);

        // One row into the head: the head is kept, scrolled by one row.
        let (shown, top) = window(head(), 2, Some((&text, &rows)), 1, 5);
        assert_eq!(shown.lines.len(), 4);
        assert_eq!(top, 1);
    }

    #[test]
    fn a_borrowed_line_equals_the_line() {
        let line = Line::from(vec![
            Span::raw("a"),
            Span::styled(
                "b",
                ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::BOLD),
            ),
        ])
        .style(ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::ITALIC))
        .alignment(ratatui::layout::Alignment::Right);

        assert_eq!(borrow_line(&line), line);
    }

    #[test]
    fn status_label_adds_the_reason_where_http_defines_one() {
        assert_eq!(status_label(200), "Status: 200 OK");
        assert_eq!(status_label(404), "Status: 404 Not Found");
        assert_eq!(status_label(599), "Status: 599");
    }

    #[test]
    fn size_label_picks_the_unit() {
        assert_eq!(size_label(0), "0 B");
        assert_eq!(size_label(1023), "1023 B");
        assert_eq!(size_label(1024), "1.0 KiB");
        assert_eq!(size_label(1536), "1.5 KiB");
        assert_eq!(size_label(1024 * 1024 - 1), "1024.0 KiB");
        assert_eq!(size_label(1024 * 1024), "1.0 MiB");
    }

    #[test]
    fn the_pane_shows_every_response_header_in_order_above_the_body() {
        let mut resp = response(r#"{"ok":true}"#);
        resp.headers = vec![
            ("set-cookie".into(), "a=1".into()),
            ("set-cookie".into(), "b=2".into()),
            ("content-type".into(), "application/json".into()),
        ];
        let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
        let mut viewer = ResponseViewer::new();
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..14)
            .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let row_of = |text: &str| rows.iter().position(|r| r.contains(text)).unwrap();

        assert!(rows[1].contains("Status: 200 OK"), "{rows:#?}");
        assert!(rows[2].contains("Time: 1ms · Size: 11 B"), "{rows:#?}");
        assert_eq!(row_of("set-cookie: a=1"), 3);
        assert_eq!(row_of("set-cookie: b=2"), 4);
        assert_eq!(row_of("content-type: application/json"), 5);
        assert!(
            row_of("\"ok\"") > 6,
            "the body comes after a blank line: {rows:#?}"
        );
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
                let cached = highlight_cached(&mut cache, body, 40).0.clone();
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

    /// Benchmark behind the highlight cache and the row index: the time to draw one frame of
    /// the pane showing an 80 kB JSON response, as the event loop does every tick, scrolled
    /// to the top and to the end. Run with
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
        let frames = 50;

        for (place, scroll) in [("top", 0), ("end", u16::MAX)] {
            let mut viewer = ResponseViewer::new();
            viewer.scroll_down(scroll);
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
                "{} bytes, scrolled to the {place}: {:?} per frame",
                body.len(),
                start.elapsed() / frames
            );
        }
    }

    /// The pane as it was before the highlight cache and the row index (commit 8eaf7e1): it
    /// highlights and wraps the whole body every frame. Its `render` is the original word
    /// for word, on a struct holding only the scroll offset, except that the lines above the
    /// body come from `head_lines`, so a change to what the header shows needs no change
    /// here. It is the spec the cached, windowed `render` must draw the same as.
    struct SpecViewer {
        scroll: u16,
    }

    impl SpecViewer {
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
                // Run the body through our syntax highlighter
                let mut text = format_json_response(&resp.body);

                // What goes above the body is `head_lines`' choice, not drawing; only the
                // drawing is under test here, so the spec takes the same lines.
                let meta = head_lines(false, Some(resp));
                text.lines.splice(0..0, meta);

                text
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

    /// Draws one frame of `resp` with `render` in a `width` x `height` terminal and returns
    /// its rows.
    fn frames(
        render: &mut dyn FnMut(&mut Frame, &ApiResponse),
        resp: &ApiResponse,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(f, resp)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    proptest! {
        /// For any body, pane size and scrolling, including a width change between frames
        /// that the row index must notice, the windowed pane draws exactly the spec's frames.
        #[test]
        fn windowed_frames_equal_the_spec(
            lines in prop::collection::vec("[a-z]{0,6}( [a-z]{1,9}){0,6}", 0..40),
            json in any::<bool>(),
            sizes in prop::collection::vec((12u16..50, 5u16..16), 1..4),
            scrolls in prop::collection::vec(-30i32..60, 1..4),
        ) {
            let body = if json {
                serde_json::to_string(&lines).unwrap()
            } else {
                lines.join("\n")
            };
            let resp = response(&body);
            let mut viewer = ResponseViewer::new();
            let mut spec = SpecViewer { scroll: 0 };
            for ((width, height), scroll) in sizes.iter().zip(scrolls.iter().cycle()) {
                let amount = scroll.unsigned_abs() as u16;
                if *scroll < 0 {
                    viewer.scroll_up(amount);
                    spec.scroll = spec.scroll.saturating_sub(amount);
                } else {
                    viewer.scroll_down(amount);
                    spec.scroll = spec.scroll.saturating_add(amount);
                }
                let got = frames(&mut |f, r| viewer.render(f, f.area(), false, Some(r)), &resp, *width, *height);
                let want = frames(&mut |f, r| spec.render(f, f.area(), false, Some(r)), &resp, *width, *height);
                prop_assert_eq!(got, want);
                prop_assert_eq!(viewer.scroll, spec.scroll);
            }
        }
    }
}
