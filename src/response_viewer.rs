use std::ops::Range;
use std::rc::Rc;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};

use tui_input::Input;

use crate::formatter::format_json_response;
use crate::json_filter::{Filter, FilterError};
use crate::json_tree::JsonTree;
use crate::models::ApiResponse;
use crate::theme::Theme;

pub struct ResponseViewer {
    /// The first wrapped row shown. Key handlers move it freely; `render` clamps it to the
    /// last row that still fills the pane, because only `render` knows the pane's size.
    pub scroll: u16,
    /// The last body shown, kept so frames neither re-highlight nor re-wrap it.
    highlighted: Option<Highlighted>,
    /// How the body is shown: the user's choice, kept from one response to the next.
    view: View,
    /// The last body looked at for the tree view, and its tree if it is JSON.
    tree: Option<Parsed>,
    /// Set when the selection moves, so the next frame scrolls the selected line into view.
    follow_selection: bool,
    /// The JSONPath filter: kept from one response to the next until the user clears it.
    filter: Option<Filter>,
    /// The filter's matches in the last body filtered, kept so frames do not query again.
    filtered: Option<Filtered>,
    /// The filter line at the bottom of the pane, while the user types a filter.
    filter_line: Option<Input>,
    /// What the response handlers reported for the response shown, one row each.
    handler_report: Vec<String>,
    /// The colours it is drawn in.
    theme: Theme,
}

/// A filter's matches in one body; `matches` is `None` if the body is not JSON.
struct Filtered {
    body: String,
    query: String,
    matches: Option<Matches>,
}

/// A filter's matches as the JSON array text the pane shows in place of the body. Shared,
/// so each frame takes it without copying the text.
#[derive(Clone)]
struct Matches {
    text: Rc<str>,
    count: usize,
}

impl Matches {
    fn of(value: &serde_json::Value) -> Self {
        Self {
            text: value.to_string().into(),
            count: value.as_array().map_or(0, Vec::len),
        }
    }
}

/// What the filter line did, for the status line.
#[derive(Debug, PartialEq)]
pub enum FilterChange {
    /// A filter is on; the text is the query.
    Applied(String),
    Cleared,
    /// The line closed and the filter, if any, stayed as it was.
    Kept,
}

/// How the response body is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    /// Syntax-highlighted text, scrolled by row.
    Raw,
    /// A JSON tree whose objects and arrays fold, with a selected line.
    Tree,
}

/// What switching the view did, for the status line.
#[derive(Debug, PartialEq)]
pub enum ViewSwitch {
    ToTree,
    ToRaw,
    /// The body is not JSON, so it stays raw text.
    NotJson,
}

/// A body looked at for the tree view, and its tree, or `None` if it is not JSON. A body
/// that is not JSON is remembered too, so it is parsed once, not again on every frame.
struct Parsed {
    body: String,
    tree: Option<TreeBody>,
}

/// A JSON body's tree: the tree, its lines, and their row index at the last width drawn.
/// The lines and index are rebuilt when a fold changes them.
struct TreeBody {
    tree: JsonTree,
    text: Text<'static>,
    rows: Option<RowIndex>,
}

impl TreeBody {
    /// `body` as a tree, or `None` if it is not JSON.
    fn parse(body: &str, theme: &Theme) -> Option<Self> {
        let value = serde_json::from_str(body).ok()?;
        let tree = JsonTree::new(value);
        Some(Self {
            text: Text::from(tree.lines(theme)),
            tree,
            rows: None,
        })
    }

    fn refold(&mut self, theme: &Theme) {
        self.text = Text::from(self.tree.lines(theme));
        self.rows = None;
    }

    /// The lines and their row index at `width`, building the index if it is stale.
    fn at_width(&mut self, width: u16) -> (&Text<'static>, &RowIndex) {
        if self.rows.as_ref().is_some_and(|rows| rows.width != width) {
            self.rows = None;
        }
        let rows = self
            .rows
            .get_or_insert_with(|| RowIndex::new(&self.text, width));
        (&self.text, rows)
    }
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
    theme: &Theme,
) -> (&'c Text<'static>, &'c RowIndex) {
    if cache.as_ref().is_some_and(|cached| cached.body != body) {
        *cache = None;
    }
    let cached = cache.get_or_insert_with(|| {
        let text = format_json_response(body, theme);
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
/// body size, the response handlers' `report`, every response header, and a blank line. Each is its own `Line`: a `\n` inside
/// one `Line` does not break it.
fn head_lines(
    is_loading: bool,
    response: Option<&ApiResponse>,
    report: &[String],
    theme: &Theme,
) -> Vec<Line<'static>> {
    match (is_loading, response) {
        (true, _) => vec![Line::raw("Sending request...")],
        (false, None) => vec![Line::raw("Awaiting request...")],
        (false, Some(resp)) => {
            let mut lines = vec![
                Line::from(status_label(resp.status_code)),
                Line::from(format!(
                    "Time: {}ms · Size: {}",
                    resp.duration_ms,
                    size_label(resp.bytes().len())
                )),
            ];
            lines.extend(report.iter().map(|row| Line::raw(row.clone())));
            lines.extend(
                resp.headers
                    .iter()
                    .map(|(name, value)| header_line(name, value, theme)),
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

/// The body's size in B, KiB or MiB: the bytes received, which a binary body or another
/// charset makes differ from the length of the text shown.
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
fn header_line(name: &str, value: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{name}:"), theme.fg(theme.json_key)),
        Span::raw(format!(" {value}")),
    ])
}

/// The lines to draw for the rows from `scroll` down `height` rows, and the paragraph
/// scroll that puts row `scroll` at the top. Only lines in view are passed on, so a frame
/// costs the same however long the body is. The body line `selected`, if any, is drawn
/// reversed.
fn window<'a>(
    head: Vec<Line<'a>>,
    head_rows: usize,
    body: Option<(&'a Text<'static>, &RowIndex)>,
    selected: Option<usize>,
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
    lines.extend(range.map(|i| {
        let line = borrow_line(&text.lines[i]);
        match Some(i) == selected {
            true => line.patch_style(Style::new().add_modifier(Modifier::REVERSED)),
            false => line,
        }
    }));
    (Text::from(lines), u16::try_from(top).unwrap_or(u16::MAX))
}

/// The largest useful scroll offset: the one that shows the last row at the bottom of a
/// viewport `viewport_rows` tall. Zero when everything fits.
fn max_scroll(rows: usize, viewport_rows: u16) -> u16 {
    u16::try_from(rows.saturating_sub(usize::from(viewport_rows))).unwrap_or(u16::MAX)
}

/// The scroll offset nearest `scroll` that shows rows `top..bottom` in a viewport `height`
/// rows tall: unchanged if they are already in view. If they do not fit, their top is shown.
fn scroll_to_show(scroll: u16, top: usize, bottom: usize, height: u16) -> u16 {
    // The lowest offset that shows the rows puts their bottom at the viewport's bottom, or
    // their top at its top if they are taller than the viewport; the highest puts their top
    // at the viewport's top.
    let lowest = top.min(bottom.saturating_sub(usize::from(height)));
    let shown = usize::from(scroll).clamp(lowest, top);
    u16::try_from(shown).unwrap_or(u16::MAX)
}

/// The scroll offset that keeps the selected body `line` in view, given where the body's lines
/// start (`rows`) below `head_rows` of head. Unchanged when nothing is selected.
fn follow(
    scroll: u16,
    line: Option<usize>,
    rows: Option<&RowIndex>,
    head_rows: usize,
    height: u16,
) -> u16 {
    let (Some(line), Some(rows)) = (line, rows) else {
        return scroll;
    };
    let top = head_rows + rows.starts[line];
    let bottom = head_rows + rows.starts[line + 1];
    scroll_to_show(scroll, top, bottom, height)
}

/// The focus style for the pane that takes keys, as for the other panes.
fn border_style(focused: bool, theme: &Theme) -> Style {
    match focused {
        true => theme.focused(),
        false => Style::default(),
    }
}

/// The pane's title: which view, the filter if one is on, and the keys that work there. The
/// filter comes before the keys so a narrow pane still shows it.
fn title(view: View, focused: bool, filter: Option<String>) -> String {
    let (name, keys) = title_parts(view, focused);
    format!(" {name} {}{keys} ", filter.unwrap_or_default())
}

/// The title's view name and its keys.
fn title_parts(view: View, focused: bool) -> (&'static str, &'static str) {
    match (focused, view) {
        (false, View::Raw) => ("Response", "(PgUp/PgDn to scroll | Ctrl+K to copy)"),
        (false, View::Tree) => (
            "Response tree",
            "(Tab here to move and fold | Ctrl+K to copy)",
        ),
        (true, View::Raw) => (
            "Response",
            "(j/k scroll | t tree | / filter | c copy | ? keys)",
        ),
        (true, View::Tree) => (
            "Response tree",
            "(j/k move | Enter fold | t raw | / filter | ? keys)",
        ),
    }
}

/// The matches of `filter` in `body`, from `cache` when it holds this same body and query.
fn filter_cached(cache: &mut Option<Filtered>, filter: &Filter, body: &str) -> Option<Matches> {
    if cache
        .as_ref()
        .is_some_and(|cached| cached.body != body || cached.query != filter.text())
    {
        *cache = None;
    }
    cache
        .get_or_insert_with(|| Filtered {
            body: body.to_string(),
            query: filter.text().to_string(),
            matches: filter.apply(body).as_ref().map(Matches::of),
        })
        .matches
        .clone()
}

/// The title's note on the filter `query`: how many matches it has in the response shown, or
/// that the body is not JSON and so is shown unfiltered; just the query with no response.
fn filter_note(query: &str, response: Option<&ApiResponse>, matches: Option<&Matches>) -> String {
    match (response, matches.map(|matches| matches.count)) {
        (None, _) => format!("[{query}] "),
        (Some(_), Some(1)) => format!("[{query}: 1 match] "),
        (Some(_), Some(n)) => format!("[{query}: {n} matches] "),
        (Some(_), None) => format!("[{query}: not JSON, unfiltered] "),
    }
}

/// A one-line field's text and where its cursor goes, scrolled so the cursor stays in
/// `width` columns: `prompt`, then what is typed.
pub fn line_view(prompt: char, input: &Input, width: u16) -> (String, u16) {
    // One column for the prompt and one for the cursor after the last character.
    let room = usize::from(width.saturating_sub(2));
    // `visual_scroll` counts columns and `skip` counts characters; they agree for the
    // one-column characters JSONPath is written in.
    let scroll = input.visual_scroll(room);
    let text = format!(
        "{prompt}{}",
        input.value().chars().skip(scroll).collect::<String>()
    );
    let cursor = 1 + input.visual_cursor().saturating_sub(scroll);
    (text, u16::try_from(cursor).unwrap_or(u16::MAX))
}

impl ResponseViewer {
    pub fn new() -> Self {
        Self {
            scroll: 0,
            highlighted: None,
            view: View::Raw,
            tree: None,
            follow_selection: false,
            filter: None,
            filtered: None,
            filter_line: None,
            handler_report: vec![],
            theme: Theme::default(),
        }
    }

    /// Draws from now on in `theme`'s colours, dropping what was coloured in the old ones.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.highlighted = None;
        self.tree = None;
    }

    /// Shows `rows`, the response handlers' report, under the response's time line, until
    /// the next call.
    pub fn show_handler_report(&mut self, rows: Vec<String>) {
        self.handler_report = rows;
    }

    /// Switches between raw text and the JSON tree of the response `body`, or of the filter's
    /// matches in it. A body that is not JSON stays raw text.
    pub fn toggle_view(&mut self, body: &str) -> ViewSwitch {
        if self.view == View::Tree {
            self.view = View::Raw;
            return ViewSwitch::ToRaw;
        }
        let shown = self.matches_in(body).map(|matches| matches.text);
        if self.tree_for(shown.as_deref().unwrap_or(body)).is_none() {
            return ViewSwitch::NotJson;
        }
        self.view = View::Tree;
        self.follow_selection = true;
        ViewSwitch::ToTree
    }

    /// Moves the tree's selection by `delta` lines; in raw text, scrolls by `delta` rows.
    pub fn move_selection(&mut self, delta: isize) {
        match (self.view, self.parsed_tree()) {
            (View::Tree, Some(tree)) => {
                tree.tree.move_selection(delta);
                self.follow_selection = true;
            }
            _ => self.scroll_by(delta),
        }
    }

    /// Folds or unfolds the selected container in the tree; returns whether anything changed.
    pub fn toggle_fold(&mut self) -> bool {
        let in_tree_view = self.view == View::Tree;
        let theme = self.theme.clone();
        let Some(tree) = self.parsed_tree().filter(|_| in_tree_view) else {
            return false;
        };
        let changed = tree.tree.toggle_fold();
        if changed {
            tree.refold(&theme);
            self.follow_selection = true;
        }
        changed
    }

    /// Starts at the top when the pane switches from a body it has drawn to another, such as
    /// a different request's response picked in the sidebar: the old scroll offset belonged
    /// to the other body. The first body drawn keeps its offset. Checked before the caches
    /// take the new body in.
    fn start_at_top_if_new(&mut self, body: Option<&str>) {
        let Some(body) = body else {
            return;
        };
        let raw = self.highlighted.as_ref().map(|h| h.body.as_str());
        let tree = self.tree.as_ref().map(|parsed| parsed.body.as_str());
        let drawn_before = raw.or(tree).is_some();
        if drawn_before && raw != Some(body) && tree != Some(body) {
            self.scroll = 0;
            self.follow_selection = true;
        }
    }

    /// Whether this frame draws `body` as a tree: in tree view, if it is JSON. A body that
    /// is not JSON is drawn as raw text, and the title says raw.
    fn shows_tree(&mut self, body: Option<&str>) -> bool {
        self.view == View::Tree && body.is_some_and(|body| self.tree_for(body).is_some())
    }

    /// Opens the filter line, holding the filter that is on so it can be edited.
    pub fn open_filter_line(&mut self) {
        let text = self.filter.as_ref().map_or("", |filter| filter.text());
        self.filter_line = Some(Input::new(text.to_string()));
    }

    /// Whether the filter line is open, taking the keys.
    pub fn is_filtering(&self) -> bool {
        self.filter_line.is_some()
    }

    /// The filter line, while it is open.
    pub fn filter_line(&mut self) -> Option<&mut Input> {
        self.filter_line.as_mut()
    }

    /// Applies the query on the filter line and closes it; an empty line clears the filter.
    /// A query that is not valid JSONPath leaves the line open with its text, and the filter
    /// as it was.
    pub fn apply_filter_line(&mut self) -> Result<FilterChange, FilterError> {
        let query = self.filter_line.as_ref().map_or("", Input::value).trim();
        let filter = match query {
            "" => None,
            query => Some(Filter::parse(query)?),
        };
        self.filter_line = None;
        let change = match &filter {
            Some(filter) => FilterChange::Applied(filter.text().to_string()),
            None => FilterChange::Cleared,
        };
        self.filter = filter;
        Ok(change)
    }

    /// Closes the filter line without applying it; an empty line clears the filter.
    pub fn cancel_filter_line(&mut self) -> FilterChange {
        let line = self.filter_line.take();
        match line.is_some_and(|line| line.value().trim().is_empty()) {
            true if self.filter.take().is_some() => FilterChange::Cleared,
            _ => FilterChange::Kept,
        }
    }

    /// The filter's matches in the response `body`, or `None` when no filter is on or the
    /// body is not JSON: then the pane shows the body itself.
    fn matches_in(&mut self, body: &str) -> Option<Matches> {
        let filter = self.filter.as_ref()?;
        filter_cached(&mut self.filtered, filter, body)
    }

    /// Scrolls raw text by `delta` rows, up when negative. `render` clamps the result.
    fn scroll_by(&mut self, delta: isize) {
        // Clamped into i16 first, so the cast cannot truncate.
        let delta = delta.clamp(isize::from(i16::MIN), isize::from(i16::MAX)) as i16;
        self.scroll = self.scroll.saturating_add_signed(delta);
    }

    /// The tree of `body`, kept if it is the body already shown as a tree, or `None` if the
    /// body is not JSON. A new body starts with fresh folds and the first line selected.
    fn tree_for(&mut self, body: &str) -> Option<&mut TreeBody> {
        if self.tree.as_ref().is_none_or(|parsed| parsed.body != body) {
            self.tree = Some(Parsed {
                body: body.to_string(),
                tree: TreeBody::parse(body, &self.theme),
            });
        }
        self.parsed_tree()
    }

    /// The tree of the body last looked at, if it was JSON.
    fn parsed_tree(&mut self) -> Option<&mut TreeBody> {
        self.tree.as_mut().and_then(|parsed| parsed.tree.as_mut())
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

    /// Draws the filter line, while it is open, on the bottom row of `inner`, with the cursor
    /// in it when the pane is focused; returns the rows left above it for the body.
    fn render_filter_line(&self, f: &mut Frame, inner: Rect, focused: bool) -> Rect {
        let Some(input) = self.filter_line.as_ref().filter(|_| inner.height > 0) else {
            return inner;
        };
        let [body, line] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
        let (text, cursor) = line_view('/', input, line.width);
        f.render_widget(Paragraph::new(text), line);
        if focused {
            f.set_cursor_position((line.x + cursor, line.y));
        }
        body
    }

    /// Draws the pane. `focused` marks it as the pane that takes keys: a yellow border and a
    /// title naming the keys that work there.
    pub fn render(
        &mut self,
        f: &mut Frame,
        area: Rect,
        is_loading: bool,
        active_response: Option<&ApiResponse>,
        focused: bool,
    ) {
        let response = active_response.filter(|_| !is_loading);
        let matches = response.and_then(|resp| self.matches_in(&resp.body));
        let body = matches
            .as_ref()
            .map(|matches| &*matches.text)
            .or(response.map(|resp| resp.body.as_str()));
        self.start_at_top_if_new(body);
        let as_tree = self.shows_tree(body);
        let view = if as_tree { View::Tree } else { View::Raw };
        let note = self
            .filter
            .as_ref()
            .map(|filter| filter_note(filter.text(), response, matches.as_ref()));
        let block = Block::default()
            .title(title(view, focused, note))
            .borders(Borders::ALL)
            .border_style(border_style(focused, &self.theme));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let inner = self.render_filter_line(f, inner, focused);

        let head = head_lines(
            is_loading,
            active_response,
            &self.handler_report,
            &self.theme,
        );
        let head_rows: usize = head
            .iter()
            .map(|l| wrapped_rows(l.clone(), inner.width))
            .sum();
        let tree = self.tree.as_mut().and_then(|parsed| parsed.tree.as_mut());
        let (body, selected) = match (as_tree, tree, body) {
            (true, Some(tree), _) => {
                let selected = tree.tree.selected();
                (Some(tree.at_width(inner.width)), Some(selected))
            }
            (_, _, Some(body)) => (
                Some(highlight_cached(
                    &mut self.highlighted,
                    body,
                    inner.width,
                    &self.theme,
                )),
                None,
            ),
            _ => (None, None),
        };
        let body_rows = body.map_or(0, |(_, rows)| rows.rows());

        if std::mem::take(&mut self.follow_selection) {
            let rows = body.map(|(_, rows)| rows);
            self.scroll = follow(self.scroll, selected, rows, head_rows, inner.height);
        }
        let max = max_scroll(head_rows + body_rows, inner.height);
        self.scroll = self.scroll.min(max);

        let (text, top) = window(head, head_rows, body, selected, self.scroll, inner.height);
        let paragraph = Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((top, 0));
        f.render_widget(paragraph, inner);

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
    use ratatui::style::Color;

    #[test]
    fn the_handlers_report_follows_the_time_line() {
        let resp = ApiResponse {
            stream: None,
            messages: None,
            status_code: 200,
            headers: vec![("A".into(), "1".into())],
            body: String::new(),
            duration_ms: 3,
            url: String::new(),
            raw: None,
        };
        let rows = |report: &[String]| -> Vec<String> {
            head_lines(false, Some(&resp), report, &Theme::default())
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(
            rows(&["✅ ok".into(), "❌ bad".into()]),
            [
                "Status: 200 OK",
                "Time: 3ms · Size: 0 B",
                "✅ ok",
                "❌ bad",
                "A: 1",
                ""
            ]
        );
        assert_eq!(rows(&[]).len(), 4);
        let mut viewer = ResponseViewer::new();
        viewer.show_handler_report(vec!["✅ ok".into()]);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("✅") && screen.contains(" ok"), "{screen}");
    }
    use ratatui::{Terminal, backend::TestBackend};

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
                viewer.render(f, f.area(), true, None, false);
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
                viewer.render(f, f.area(), false, None, false);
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
            stream: None,
            messages: None,
            status_code: 200,
            headers: Vec::new(),
            body: r#"{"foo": "bar"}"#.to_string(),
            duration_ms: 42,
            url: "http://localhost/".to_string(),
            raw: None,
        };

        terminal
            .draw(|f| {
                viewer.render(f, f.area(), false, Some(&response), false);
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
            stream: None,
            messages: None,
            status_code: 200,
            headers: Vec::new(),
            body: body.to_string(),
            duration_ms: 1,
            url: "http://localhost/".to_string(),
            raw: None,
        }
    }

    /// Renders `viewer` showing `body` in a `width` x `height` terminal; returns its rows.
    fn draw(viewer: &mut ResponseViewer, body: &str, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let resp = response(body);
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    /// A frame drawn with the pane focused or not: its rows, and the style of each row's first
    /// body cell (column 1, inside the border).
    fn draw_focused(
        viewer: &mut ResponseViewer,
        body: &str,
        focused: bool,
        size: (u16, u16),
    ) -> (Vec<String>, Vec<Style>) {
        let (width, height) = size;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let resp = response(body);
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp), focused))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let styles = (0..height).map(|y| buffer[(1, y)].style()).collect();
        (rows, styles)
    }

    #[test]
    fn a_new_theme_recolours_what_was_already_drawn() {
        let mut viewer = ResponseViewer::new();
        let keys = |viewer: &mut ResponseViewer| {
            let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
            let resp = response(r#"{"k":1}"#);
            terminal
                .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
                .unwrap();
            let buf = terminal.backend().buffer();
            buf.content()
                .iter()
                .filter(|cell| cell.symbol() == "k")
                .map(|cell| cell.fg)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&mut viewer), [Theme::default().json_key]);
        let light = crate::theme::parse(crate::theme::built_in("light").unwrap()).unwrap();
        viewer.set_theme(light.clone());
        assert_eq!(keys(&mut viewer), [light.json_key]);
    }

    const NESTED: &str = r#"{"a":{"b":{"c":1}},"list":[1,2,3],"s":"x"}"#;

    const PEOPLE: &str = r#"{"items":[{"name":"Ann"},{"name":"Bo"}]}"#;

    /// Types `query` on the filter line and presses Enter.
    fn filter(viewer: &mut ResponseViewer, query: &str) -> Result<FilterChange, FilterError> {
        viewer.open_filter_line();
        *viewer.filter_line().unwrap() = Input::new(query.to_string());
        viewer.apply_filter_line()
    }

    #[test]
    fn a_filter_shows_its_matches_as_one_array_and_counts_them_in_the_title() {
        let mut viewer = ResponseViewer::new();
        assert_eq!(
            filter(&mut viewer, " $.items[*].name ").unwrap(),
            FilterChange::Applied("$.items[*].name".to_string())
        );

        let rows = draw(&mut viewer, PEOPLE, 60, 12);
        assert!(
            rows[0].contains("[$.items[*].name: 2 matches]"),
            "{rows:#?}"
        );
        // Head (status, time, blank) is rows 1-3; the pretty-printed array starts at row 4.
        let body: Vec<&str> = rows[4..8]
            .iter()
            .map(|r| r.trim_matches(|c: char| c.is_whitespace() || "│█║".contains(c)))
            .collect();
        assert_eq!(body, ["[", "\"Ann\",", "\"Bo\"", "]"], "{rows:#?}");
        assert!(!rows.iter().any(|r| r.contains("items\":")), "{rows:#?}");
    }

    #[test]
    fn the_tree_view_shows_the_matches_too() {
        let mut viewer = ResponseViewer::new();
        filter(&mut viewer, "$.items[*].name").unwrap();
        assert_eq!(viewer.toggle_view(PEOPLE), ViewSwitch::ToTree);

        let (rows, styles) = draw_focused(&mut viewer, PEOPLE, true, (70, 12));
        assert!(
            rows[0].contains("Response tree [$.items[*].name: 2 matches] (j/k move"),
            "{rows:#?}"
        );
        // The tree of the matches, its first line selected.
        assert_eq!(rows[4].split_whitespace().next(), Some("│["), "{rows:#?}");
        assert!(styles[4].add_modifier.contains(Modifier::REVERSED));
        assert!(rows[5].contains("\"Ann\""), "{rows:#?}");
    }

    #[test]
    fn a_filter_stays_on_for_the_next_response_and_skips_a_body_that_is_not_json() {
        let mut viewer = ResponseViewer::new();
        filter(&mut viewer, "$.a").unwrap();
        let rows = draw(&mut viewer, r#"{"a":7}"#, 60, 10);
        assert!(rows[0].contains("[$.a: 1 match]"), "{rows:#?}");
        assert!(rows[4].contains('['), "{rows:#?}");

        let rows = draw(&mut viewer, "<html>", 60, 10);
        assert!(rows[0].contains("[$.a: not JSON, unfiltered]"), "{rows:#?}");
        assert!(rows[4].contains("<html>"), "{rows:#?}");
    }

    #[test]
    fn the_filter_note_names_the_query_and_its_matches() {
        let resp = response("{}");
        let count = |count| Matches {
            text: "[]".into(),
            count,
        };
        assert_eq!(filter_note("$.a", None, Some(&count(3))), "[$.a] ");
        assert_eq!(
            filter_note("$.a", Some(&resp), Some(&count(0))),
            "[$.a: 0 matches] "
        );
        assert_eq!(
            filter_note("$.a", Some(&resp), Some(&count(1))),
            "[$.a: 1 match] "
        );
        assert_eq!(
            filter_note("$.a", Some(&resp), Some(&count(2))),
            "[$.a: 2 matches] "
        );
        assert_eq!(
            filter_note("$.a", Some(&resp), None),
            "[$.a: not JSON, unfiltered] "
        );
        assert_eq!(
            title(View::Raw, false, Some("[$.a] ".to_string())),
            " Response [$.a] (PgUp/PgDn to scroll | Ctrl+K to copy) "
        );
    }

    #[test]
    fn an_invalid_query_keeps_the_line_and_the_filter_that_was_on() {
        let mut viewer = ResponseViewer::new();
        filter(&mut viewer, "$.a").unwrap();
        let err = filter(&mut viewer, "$.items[").unwrap_err();

        assert!(
            err.to_string().starts_with(r#"JSONPath "$.items[""#),
            "{err}"
        );
        assert_eq!(viewer.filter_line().unwrap().value(), "$.items[");
        assert_eq!(viewer.filter.as_ref().unwrap().text(), "$.a");
    }

    #[test]
    fn the_line_opens_with_the_filter_that_is_on() {
        let mut viewer = ResponseViewer::new();
        viewer.open_filter_line();
        assert_eq!(viewer.filter_line().unwrap().value(), "");
        assert_eq!(viewer.cancel_filter_line(), FilterChange::Kept);

        filter(&mut viewer, "$.a").unwrap();
        viewer.open_filter_line();
        assert_eq!(viewer.filter_line().unwrap().value(), "$.a");
    }

    #[test]
    fn an_empty_line_clears_the_filter_on_enter_or_esc() {
        let mut viewer = ResponseViewer::new();
        filter(&mut viewer, "$.a").unwrap();
        assert_eq!(filter(&mut viewer, "  ").unwrap(), FilterChange::Cleared);
        assert!(viewer.filter.is_none());
        assert!(viewer.filter_line().is_none());

        filter(&mut viewer, "$.a").unwrap();
        viewer.open_filter_line();
        *viewer.filter_line().unwrap() = Input::default();
        assert_eq!(viewer.cancel_filter_line(), FilterChange::Cleared);
        assert!(viewer.filter.is_none());
    }

    #[test]
    fn esc_with_text_closes_the_line_and_keeps_the_filter() {
        let mut viewer = ResponseViewer::new();
        filter(&mut viewer, "$.a").unwrap();
        viewer.open_filter_line();
        *viewer.filter_line().unwrap() = Input::new("$.b".to_string());

        assert_eq!(viewer.cancel_filter_line(), FilterChange::Kept);
        assert!(viewer.filter_line().is_none());
        assert_eq!(viewer.filter.as_ref().unwrap().text(), "$.a");
        assert_eq!(viewer.cancel_filter_line(), FilterChange::Kept);
    }

    #[test]
    fn matches_are_queried_once_per_body_and_filter() {
        let mut viewer = ResponseViewer::new();
        filter(&mut viewer, "$.a").unwrap();
        let first = viewer.matches_in(r#"{"a":1}"#).unwrap();
        let again = viewer.matches_in(r#"{"a":1}"#).unwrap();
        assert!(Rc::ptr_eq(&first.text, &again.text));

        let other_body = viewer.matches_in(r#"{"a":2}"#).unwrap();
        assert_eq!(&*other_body.text, "[2]");
        filter(&mut viewer, "$.b").unwrap();
        assert_eq!(&*viewer.matches_in(r#"{"a":2}"#).unwrap().text, "[]");
    }

    /// Draws `viewer` focused or not; returns its rows and where the cursor is after the
    /// frame. A frame that puts no cursor leaves it where it started, at (0, 0).
    fn draw_with_cursor(
        viewer: &mut ResponseViewer,
        body: &str,
        focused: bool,
        size: (u16, u16),
    ) -> (Vec<String>, (u16, u16)) {
        let (width, height) = size;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let resp = response(body);
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp), focused))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        let cursor = (cursor.x, cursor.y);
        let buffer = terminal.backend().buffer();
        let rows = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        (rows, cursor)
    }

    #[test]
    fn the_open_filter_line_is_the_bottom_row_with_the_cursor_after_the_text() {
        let mut viewer = ResponseViewer::new();
        viewer.open_filter_line();
        *viewer.filter_line().unwrap() = Input::new("$.it".to_string());
        let long = (0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");

        let (rows, cursor) = draw_with_cursor(&mut viewer, &long, true, (30, 8));
        assert_eq!(
            rows[6][..rows[6].len() - "║".len()],
            *"│/$.it                       ",
            "{rows:#?}"
        );
        assert_eq!(cursor, (6, 6));
        // The body fills the rows above the line: head rows 1-3, then lines 0 and 1.
        assert!(rows[5].contains("line 1"), "{rows:#?}");

        let (_, cursor) = draw_with_cursor(&mut viewer, &long, false, (30, 8));
        assert_eq!(cursor, (0, 0));

        // A pane with no inner rows draws no line.
        let (rows, cursor) = draw_with_cursor(&mut viewer, &long, true, (30, 2));
        assert!(!rows.iter().any(|r| r.contains("/$")), "{rows:#?}");
        assert_eq!(cursor, (0, 0));
    }

    #[test]
    fn the_filter_line_scrolls_to_keep_the_cursor_in_view() {
        let input = Input::new("$.abcdefgh".to_string());
        assert_eq!(line_view('/', &input, 20), ("/$.abcdefgh".to_string(), 11));
        assert_eq!(line_view('/', &input, 6), ("/efgh".to_string(), 5));
        let input = input.with_cursor(3);
        assert_eq!(line_view('/', &input, 6), ("/$.abcdefgh".to_string(), 4));
    }

    #[test]
    fn t_switches_a_json_body_to_a_folded_tree_and_back() {
        let mut viewer = ResponseViewer::new();
        assert_eq!(viewer.toggle_view(NESTED), ViewSwitch::ToTree);

        let (rows, _) = draw_focused(&mut viewer, NESTED, true, (50, 16));
        assert!(rows[0].contains("Response tree (j/k move"), "{rows:#?}");
        // Head (status, time, blank) is rows 1-3; the tree starts at row 4.
        assert_eq!(rows[4].split_whitespace().next(), Some("│{"), "{rows:#?}");
        assert!(rows[6].contains("\"b\": {… 1 key}"), "{rows:#?}");

        assert_eq!(viewer.toggle_view(NESTED), ViewSwitch::ToRaw);
        let (rows, _) = draw_focused(&mut viewer, NESTED, true, (50, 16));
        assert!(
            rows[0].contains("Response (j/k scroll | t tree"),
            "{rows:#?}"
        );
    }

    #[test]
    fn a_body_that_is_not_json_stays_raw() {
        let mut viewer = ResponseViewer::new();
        assert_eq!(viewer.toggle_view("<html>"), ViewSwitch::NotJson);
        assert_eq!(viewer.view, View::Raw);
    }

    #[test]
    fn the_selected_line_is_drawn_reversed_and_moves_with_j() {
        let mut viewer = ResponseViewer::new();
        viewer.toggle_view(NESTED);
        let reversed =
            |styles: &[Style], row: usize| styles[row].add_modifier.contains(Modifier::REVERSED);

        let (_, styles) = draw_focused(&mut viewer, NESTED, true, (50, 16));
        assert!(reversed(&styles, 4) && !reversed(&styles, 5));

        viewer.move_selection(1);
        let (_, styles) = draw_focused(&mut viewer, NESTED, true, (50, 16));
        assert!(!reversed(&styles, 4) && reversed(&styles, 5));
    }

    #[test]
    fn enter_folds_the_selected_container() {
        let mut viewer = ResponseViewer::new();
        viewer.toggle_view(NESTED);
        viewer.move_selection(1); // "a": {
        assert!(viewer.toggle_fold());

        let (rows, _) = draw_focused(&mut viewer, NESTED, true, (50, 16));
        assert!(rows[5].contains("\"a\": {… 1 key},"), "{rows:#?}");
        assert!(rows[6].contains("\"list\": ["), "{rows:#?}");
    }

    #[test]
    fn the_pane_scrolls_to_keep_the_selection_in_view() {
        let body = serde_json::to_string(&(0..40).collect::<Vec<_>>()).unwrap();
        let mut viewer = ResponseViewer::new();
        viewer.toggle_view(&body);
        draw_focused(&mut viewer, &body, true, (30, 12));

        viewer.move_selection(30); // the line "  29,"
        let (rows, styles) = draw_focused(&mut viewer, &body, true, (30, 12));
        let shown = (0..12).find(|&y| styles[y].add_modifier.contains(Modifier::REVERSED));
        let shown = shown.expect("the selected line is on screen");
        assert!(rows[shown].contains("29,"), "{rows:#?}");
    }

    #[test]
    fn a_new_response_gets_a_fresh_tree_and_non_json_falls_back_to_raw() {
        let mut viewer = ResponseViewer::new();
        viewer.toggle_view(NESTED);
        viewer.move_selection(3);
        draw_focused(&mut viewer, NESTED, true, (50, 16));

        let (_, styles) = draw_focused(&mut viewer, "[1,2]", true, (50, 16));
        assert!(
            styles[4].add_modifier.contains(Modifier::REVERSED),
            "first line selected"
        );

        let (rows, _) = draw_focused(&mut viewer, "plain text", true, (50, 16));
        assert!(rows[0].contains("Response (j/k scroll"), "{rows:#?}");
        assert!(rows[4].contains("plain text"), "{rows:#?}");
    }

    #[test]
    fn a_body_that_is_not_json_is_parsed_once_not_every_frame() {
        let mut viewer = ResponseViewer::new();
        viewer.toggle_view(NESTED);
        draw_focused(&mut viewer, "plain text", true, (50, 16));
        let parsed = viewer.tree.as_ref().expect("the attempt is remembered");
        assert_eq!(parsed.body, "plain text");
        assert!(parsed.tree.is_none());
        // A re-parse would store a freshly allocated copy of the body; it is still the
        // first one.
        let first = parsed.body.as_ptr();

        draw_focused(&mut viewer, "plain text", true, (50, 16));
        assert_eq!(viewer.tree.as_ref().unwrap().body.as_ptr(), first);

        let (rows, _) = draw_focused(&mut viewer, NESTED, true, (50, 16));
        assert!(
            rows[0].contains("Response tree"),
            "a JSON body is a tree again"
        );
    }

    #[test]
    fn another_response_starts_at_the_top_in_either_view() {
        let long = serde_json::to_string(&(0..60).collect::<Vec<_>>()).unwrap();
        // Long too, so the usual clamp to the last row cannot bring the scroll back to 0.
        let other = serde_json::to_string(&(100..160).collect::<Vec<_>>()).unwrap();
        let other = other.as_str();
        for tree_view in [false, true] {
            let mut viewer = ResponseViewer::new();
            if tree_view {
                viewer.toggle_view(&long);
            }
            draw_focused(&mut viewer, &long, true, (40, 12));
            viewer.scroll_down(30);
            draw_focused(&mut viewer, &long, true, (40, 12));
            assert!(viewer.scroll > 0, "scrolled down first");

            let (rows, _) = draw_focused(&mut viewer, other, true, (40, 12));
            assert_eq!(viewer.scroll, 0, "tree view: {tree_view}");
            assert!(rows[1].contains("Status: 200"), "{rows:#?}");
        }
    }

    #[test]
    fn the_same_response_keeps_its_scroll() {
        let long = serde_json::to_string(&(0..60).collect::<Vec<_>>()).unwrap();
        let mut viewer = ResponseViewer::new();
        draw_focused(&mut viewer, &long, true, (40, 12));
        viewer.scroll_down(10);
        draw_focused(&mut viewer, &long, true, (40, 12));
        assert_eq!(viewer.scroll, 10);
    }

    #[test]
    fn a_focused_pane_has_a_yellow_border() {
        let mut viewer = ResponseViewer::new();
        let (_, focused) = draw_focused(&mut viewer, "{}", true, (30, 8));
        let (_, unfocused) = draw_focused(&mut viewer, "{}", false, (30, 8));
        let border = |styles: &[Style]| styles[0].fg; // row 0, column 1: the top border
        assert_eq!(border(&focused), Some(Color::Yellow));
        assert_ne!(border(&unfocused), Some(Color::Yellow));
    }

    #[test]
    fn j_and_k_scroll_raw_text_by_a_row() {
        let mut viewer = ResponseViewer::new();
        viewer.move_selection(3);
        assert_eq!(viewer.scroll, 3);
        viewer.move_selection(-5);
        assert_eq!(viewer.scroll, 0);
        assert!(!viewer.toggle_fold(), "nothing folds in raw text");
    }

    #[test]
    fn follow_puts_the_selected_line_inside_the_viewport_below_the_head() {
        // Ten one-row lines below a 3-row head, in a 5-row viewport.
        let rows = index(&(0..=10).collect::<Vec<_>>());
        // Line 8 is screen row 11: scrolled so it is the bottom row of the viewport.
        assert_eq!(follow(0, Some(8), Some(&rows), 3, 5), 7);
        // Line 1 is screen row 4: scrolled back up to it.
        assert_eq!(follow(9, Some(1), Some(&rows), 3, 5), 4);
        assert_eq!(follow(6, None, Some(&rows), 3, 5), 6, "nothing selected");
    }

    #[test]
    fn the_tree_rewraps_when_the_pane_gets_narrower() {
        let body = format!(r#"{{"k":"{}"}}"#, "word ".repeat(30));
        let mut viewer = ResponseViewer::new();
        viewer.toggle_view(&body);
        draw_focused(&mut viewer, &body, true, (80, 10));

        viewer.scroll_down(u16::MAX);
        let (rows, _) = draw_focused(&mut viewer, &body, true, (20, 10));
        // The closing `}` is the tree's last line; scrolled to the end it is on screen.
        assert!(
            rows.iter()
                .any(|r| r.split_whitespace().next() == Some("│}")),
            "{rows:#?}"
        );
    }

    #[test]
    fn scroll_to_show_moves_only_as_far_as_needed() {
        assert_eq!(scroll_to_show(5, 6, 7, 10), 5, "already in view");
        assert_eq!(scroll_to_show(5, 2, 3, 10), 2, "above: its top at the top");
        assert_eq!(
            scroll_to_show(5, 20, 21, 10),
            11,
            "below: its bottom at the bottom"
        );
        assert_eq!(scroll_to_show(0, 20, 40, 10), 20, "too tall: its top");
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
        let (shown, top) = window(head(), 2, Some((&text, &rows)), None, 2, 5);
        assert_eq!(shown.lines.len(), 2);
        assert_eq!(top, 0);

        // One row into the head: the head is kept, scrolled by one row.
        let (shown, top) = window(head(), 2, Some((&text, &rows)), None, 1, 5);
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
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..14)
            .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let row_of = |text: &str| rows.iter().position(|r| r.contains(text)).unwrap();

        assert!(rows[1].contains("Status: 200 OK"), "{rows:#?}");
        assert!(rows[2].contains("Time: 1ms · Size: 11 B"), "{rows:#?}");

        resp.body = "\u{FFFD}PNG".into();
        resp.raw = Some(vec![0x89, b'P', b'N', b'G']);
        terminal
            .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
            .unwrap();
        let size_row: String = (0..60)
            .map(|x| terminal.backend().buffer()[(x, 2)].symbol().to_string())
            .collect();
        assert!(
            size_row.contains("Size: 4 B"),
            "the bytes, not the text: {size_row}"
        );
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
                let cached = highlight_cached(&mut cache, body, 40, &Theme::default()).0.clone();
                prop_assert_eq!(cached, format_json_response(body, &Theme::default()));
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
                .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
                .unwrap(); // warm up
            let start = Instant::now();
            for _ in 0..frames {
                terminal
                    .draw(|f| viewer.render(f, f.area(), false, Some(&resp), false))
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
                let mut text = format_json_response(&resp.body, &Theme::default());

                // What goes above the body is `head_lines`' choice, not drawing; only the
                // drawing is under test here, so the spec takes the same lines.
                let meta = head_lines(false, Some(resp), &[], &Theme::default());
                text.lines.splice(0..0, meta);

                text
            } else {
                Text::raw("Awaiting request...")
            };

            let block = Block::default()
                .title(" Response (PgUp/PgDn to scroll | Ctrl+K to copy) ")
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
                let got = frames(&mut |f, r| viewer.render(f, f.area(), false, Some(r), false), &resp, *width, *height);
                let want = frames(&mut |f, r| spec.render(f, f.area(), false, Some(r)), &resp, *width, *height);
                prop_assert_eq!(got, want);
                prop_assert_eq!(viewer.scroll, spec.scroll);
            }
        }
    }
}
