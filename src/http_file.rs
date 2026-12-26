//! `.http` files (JetBrains HTTP Client dialect, see ADR 0001), read and written without
//! losing anything the app does not understand.
//!
//! A file is kept as the text it was read from, cut into blocks at `###` separator lines.
//! [`print`] glues the blocks back, so a file that was not edited prints as the same bytes.
//! [`HttpFile::with_request`] rewrites one block, so editing a request leaves comments,
//! spacing, variables and response handlers in the rest of the file untouched.

use std::fmt;

use crate::models::{Handler, HttpMethod, SaveTo};

/// A `.http` file as blocks of its original text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpFile {
    /// Text before the first `###` line: file-level variables and comments, maybe a request.
    preamble: String,
    /// Each `###` line (with its line ending) and the text up to the next one.
    blocks: Vec<Block>,
}

/// Where a request's text is.
enum Location {
    /// In the text before the first `###`, from byte `start` (its request line) on.
    Preamble { start: usize },
    /// In `blocks[i]`.
    Block(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Block {
    separator: String,
    text: String,
}

/// One request as the app edits it.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpRequest {
    /// The `###` text, else a `# @name` directive; empty when the file gives none.
    pub name: String,
    pub method: HttpMethod,
    pub url: String,
    /// In file order; a name may repeat.
    pub headers: Vec<(String, String)>,
    /// The text between the blank line after the headers and the block's end or its first
    /// response handler, without the trailing line break.
    pub body: Option<String>,
    /// The response handlers after the request, in order.
    pub response_handlers: Vec<Handler>,
    /// The pre-request scripts above the request line, in order.
    pub pre_request: Vec<Handler>,
    /// The first `>>` / `>>!` line after the request.
    pub save_to: Option<SaveTo>,
    /// The `# @` directives above the request line.
    pub directives: crate::directives::Directives,
}

/// A block that does not hold a request the app can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// The request line names a method the app cannot send (e.g. `TRACE`).
    UnsupportedMethod(String),
    /// A header line has no `:`.
    MalformedHeader(String),
    /// The `> {%` handler opened on file line `line` (from 1) has no closing `%}`.
    UnclosedHandler { line: usize },
    /// The `< {%` pre-request script opened on file line `line` (from 1) has no closing
    /// `%}`.
    UnclosedPreRequest { line: usize },
    /// A line in a `run` block that is not a `run` line. JetBrains drops it without a word.
    BesideRun(String),
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedMethod(m) => write!(f, "method {m:?} is not supported"),
            Self::MalformedHeader(line) => write!(f, "header line {line:?} has no ':'"),
            Self::UnclosedHandler { line } => {
                write!(
                    f,
                    "the response handler '> {{%' on line {line} has no closing '%}}'"
                )
            }
            Self::UnclosedPreRequest { line } => write!(
                f,
                "the pre-request script '< {{%' on line {line} has no closing '%}}'"
            ),
            Self::BesideRun(line) => write!(
                f,
                "line {line:?} can't share a block with 'run': give it a '###' block of its own"
            ),
        }
    }
}

impl std::error::Error for RequestError {}

/// Why [`HttpFile::with_request`] left the file as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditRefused {
    /// The file has no request with that index.
    NoSuchRequest(usize),
    /// The request sits under a `< {%` script that never closes, which would take in the
    /// rewritten lines up to the first `%}` among them: the script is fixed by hand first.
    UnclosedScript(RequestError),
}

impl fmt::Display for EditRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchRequest(index) => write!(f, "the file has no request {}", index + 1),
            Self::UnclosedScript(error) => write!(f, "not rewritten: {error}"),
        }
    }
}

impl std::error::Error for EditRefused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoSuchRequest(_) => None,
            Self::UnclosedScript(error) => Some(error),
        }
    }
}

/// The methods a request line may start with, as the model names them.
const METHODS: [(&str, HttpMethod); 9] = [
    ("GET", HttpMethod::GET),
    ("POST", HttpMethod::POST),
    ("PUT", HttpMethod::PUT),
    ("DELETE", HttpMethod::DELETE),
    ("PATCH", HttpMethod::PATCH),
    ("OPTIONS", HttpMethod::OPTIONS),
    ("HEAD", HttpMethod::HEAD),
    ("GRAPHQL", HttpMethod::GRAPHQL),
    ("WEBSOCKET", HttpMethod::WEBSOCKET),
];

/// Methods the spec allows that the app cannot send yet: a line starting with one is a
/// request the app must refuse, not a URL.
const OTHER_METHODS: [&str; 2] = ["TRACE", "CONNECT"];

/// `src` cut into blocks. Never fails: any text is a file, and [`print`] gives it back.
pub fn parse(src: &str) -> HttpFile {
    let mut file = HttpFile {
        preamble: String::new(),
        blocks: Vec::new(),
    };
    for line in src.split_inclusive('\n') {
        if is_separator(line) {
            file.blocks.push(Block {
                separator: line.to_string(),
                text: String::new(),
            });
        } else {
            match file.blocks.last_mut() {
                Some(block) => block.text.push_str(line),
                None => file.preamble.push_str(line),
            }
        }
    }
    file
}

/// The file's text: the same bytes [`parse`] read, plus any rewritten blocks.
pub fn print(file: &HttpFile) -> String {
    let mut out = file.preamble.clone();
    for block in &file.blocks {
        out.push_str(&block.separator);
        out.push_str(&block.text);
    }
    out
}

fn is_separator(line: &str) -> bool {
    line.starts_with("###")
}

impl HttpFile {
    /// The requests in the file, in order. Blocks with no request line (only comments or
    /// variables) are skipped; a block the app cannot read is an error in its place.
    pub fn requests(&self) -> Vec<Result<HttpRequest, RequestError>> {
        let preamble = read_request("", &self.preamble, 1);
        // Each block's text starts on the line after its `###` line.
        let mut line = 1 + lines_in(&self.preamble);
        let blocks = self.blocks.iter().map(|b| {
            line += lines_in(&b.separator);
            let request = read_request(separator_name(&b.separator), &b.text, line);
            line += lines_in(&b.text);
            request
        });
        std::iter::once(preamble).chain(blocks).flatten().collect()
    }

    /// The file's in-place variables: what the `@name = value` lines outside its requests'
    /// bodies set, from the top down. JetBrains applies them to every request in the file.
    pub fn in_place(&self) -> crate::in_place::InPlace {
        crate::in_place::set(vec![], self.heads().flat_map(str::lines))
    }

    /// The paths on the file's `import` lines, as written, in order.
    pub fn imports(&self) -> Vec<String> {
        self.heads()
            .flat_map(str::lines)
            .filter_map(|line| import_path(line.trim()))
            .map(str::to_string)
            .collect()
    }

    /// The text above each block's request: all of a block that has none.
    fn heads(&self) -> impl Iterator<Item = &str> {
        let texts = std::iter::once(&self.preamble).chain(self.blocks.iter().map(|b| &b.text));
        texts.map(|text| match lead(text) {
            Lead::Request { line, .. } => &text[..line],
            Lead::Unclosed { at } => &text[..at],
            Lead::Nothing => text.as_str(),
        })
    }

    /// The file with request number `index` (as [`HttpFile::requests`] counts) replaced by
    /// `request`: its request lines are rewritten, and the comments and directives above
    /// them and the response handlers after them stay. Every other block keeps its text.
    ///
    /// Refused if there is no such request, or if it sits under a `< {%` script that never
    /// closes: written under it, the request's lines would become script text up to the
    /// first `%}` among them, and the request would be lost.
    pub fn with_request(
        &self,
        index: usize,
        request: &HttpRequest,
    ) -> Result<HttpFile, EditRefused> {
        if let Some(Err(error @ RequestError::UnclosedPreRequest { .. })) =
            self.requests().get(index)
        {
            return Err(EditRefused::UnclosedScript(error.clone()));
        }
        let mut file = self.clone();
        match self
            .locate(index)
            .ok_or(EditRefused::NoSuchRequest(index))?
        {
            Location::Preamble { start } => {
                // The preamble has no `###` line to carry a name, so the request moves to a
                // block of its own, with its pre-request scripts; the variables and
                // comments above them stay.
                let block = rewritten("", &self.preamble[start..], request);
                file.preamble.truncate(start);
                file.blocks.insert(0, block);
            }
            Location::Block(i) => {
                let Block { separator, text } = &self.blocks[i];
                file.blocks[i] = rewritten(separator_name(separator), text, request);
            }
        }
        Ok(file)
    }

    /// The file without request number `index` (as [`HttpFile::requests`] counts): its
    /// block goes, with its comments and handlers; every other block keeps its text. `None`
    /// if there is no such request.
    pub fn without_request(&self, index: usize) -> Option<HttpFile> {
        let mut file = self.clone();
        match self.locate(index)? {
            // Variables and comments above the request belong to the whole file, so they stay.
            Location::Preamble { start } => file.preamble.truncate(start),
            Location::Block(i) => {
                file.blocks.remove(i);
            }
        }
        Some(file)
    }

    /// Where request number `index` is.
    fn locate(&self, index: usize) -> Option<Location> {
        let preamble = match lead(&self.preamble) {
            Lead::Request { own, .. } => Some(Location::Preamble { start: own }),
            Lead::Unclosed { at } => Some(Location::Preamble { start: at }),
            Lead::Nothing => None,
        };
        let blocks = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| read_request(separator_name(&b.separator), &b.text, 1).is_some())
            .map(|(i, _)| Location::Block(i));
        preamble.into_iter().chain(blocks).nth(index)
    }

    /// The file with `request` added as a new last block.
    pub fn with_new_request(&self, request: &HttpRequest) -> HttpFile {
        let mut file = self.clone();
        let last = file
            .blocks
            .last_mut()
            .map_or(&mut file.preamble, |b| &mut b.text);
        if !last.is_empty() && !last.ends_with('\n') {
            last.push('\n');
        }
        file.blocks.push(render(request));
        file
    }
}

/// Where the request line starts in `text`, if it has one.
fn request_line_start(text: &str) -> Option<usize> {
    match lead(text) {
        Lead::Request { line, .. } => Some(line),
        Lead::Unclosed { .. } | Lead::Nothing => None,
    }
}

/// What the text of a block holds before its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lead {
    /// A request line at byte `line`; the request's own text (its first pre-request script
    /// line, else its request line) starts at `own`.
    Request { own: usize, line: usize },
    /// A `< {%` pre-request script at byte `at` that never closes: everything after it
    /// would be script, so the request is broken from there.
    Unclosed { at: usize },
    /// Neither: only blank, comment and variable lines.
    Nothing,
}

/// The [`Lead`] of `text`: its request line is the first line that is not blank, a
/// comment, a variable, a script line or inside a `< {% ... %}` pre-request script.
fn lead(text: &str) -> Lead {
    let mut offset = 0;
    let mut open: Option<usize> = None;
    let mut first_script: Option<usize> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if open.is_some() {
            open = open.filter(|_| !trimmed.contains("%}"));
        } else if trimmed.starts_with('<') {
            first_script.get_or_insert(offset);
            open = script_opening(trimmed)
                .filter(|script| !script.contains("%}"))
                .map(|_| offset);
        } else if !is_trivia(trimmed) {
            let own = first_script.unwrap_or(offset);
            return Lead::Request { own, line: offset };
        }
        offset += line.len();
    }
    open.map_or(Lead::Nothing, |at| Lead::Unclosed { at })
}

/// The text after `< {%` on a line that opens a pre-request script.
fn script_opening(line: &str) -> Option<&str> {
    line.strip_prefix('<')?.trim_start().strip_prefix("{%")
}

/// A line that comes before a request line without being one: `<` lines are pre-request
/// scripts, `>` lines response handlers.
fn is_trivia(line: &str) -> bool {
    line.is_empty()
        || is_comment(line)
        || is_variable(line)
        || import_path(line).is_some()
        || line.starts_with(['<', '>'])
}

/// How many line breaks `text` holds: the lines it moves the next text down by.
fn lines_in(text: &str) -> usize {
    text.matches('\n').count()
}

/// The request name on a `###` line.
fn separator_name(separator: &str) -> &str {
    separator.trim_start_matches('#').trim()
}

/// A block's text as written for `request`.
fn render(request: &HttpRequest) -> Block {
    let mut text = format!("{} {}\n", method_name(&request.method), request.url);
    for (name, value) in &request.headers {
        text.push_str(&format!("{name}: {value}\n"));
    }
    if let Some(body) = &request.body {
        // A run block's body is more `run` lines, right under the first.
        if request.method != HttpMethod::RUN {
            text.push('\n');
        }
        text.push_str(body);
        text.push('\n');
    }
    // A blank line before the next `###` keeps hand-written files readable.
    text.push('\n');
    let separator = match request.name.as_str() {
        "" => "###\n".to_string(),
        name => format!("### {name}\n"),
    };
    Block { separator, text }
}

/// A block holding `request`, keeping from the old block's text the comment, directive and
/// variable lines above its request line and the response handlers after it. An `@name`
/// directive goes when the old block had no `title` or the request has no name: the `###`
/// line carries the name now.
/// Beside a title it is what `run #name` calls the request, so it stays.
fn rewritten(title: &str, old: &str, request: &HttpRequest) -> Block {
    let tag_stays = !title.is_empty() && !request.name.trim().is_empty();
    let mut block = render(request);
    // A block whose pre-request script never closes keeps all its text: still broken.
    let start = request_line_start(old).unwrap_or(old.len());
    let leading: String = old[..start]
        .split_inclusive('\n')
        .filter(|line| tag_stays || name_directive(line.trim()).is_none())
        .collect();
    block.text = leading + &block.text + handlers(&old[start..]);
    block
}

/// The response handlers and redirects in a request's text: from its first line starting
/// with `>` to the end, as the reader stops the body there.
fn handlers(text: &str) -> &str {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with('>') {
            return &text[offset..];
        }
        offset += line.len();
    }
    ""
}

fn method_name(method: &HttpMethod) -> &'static str {
    METHODS
        .iter()
        .find(|(_, m)| m == method)
        // The one method that is no request line's: `run` lines are read on their own.
        .map_or(RUN, |(name, _)| *name)
}

/// The request in one block, `None` if the block has no request line.
///
/// JetBrains shape: comment and variable lines, a request line (`METHOD URL [HTTP/x]`, the
/// method defaulting to GET), indented lines continuing the URL, header lines up to a
/// blank line, then the body up to a response handler (`> ...`) or redirect (`>> ...`).
/// The request in `text`, a block's text that starts on file line `first_line`; `None` if
/// it has no request line.
fn read_request(
    separator_name: &str,
    text: &str,
    first_line: usize,
) -> Option<Result<HttpRequest, RequestError>> {
    let start = match lead(text) {
        Lead::Request { line, .. } => line,
        Lead::Unclosed { at } => {
            let line = first_line + lines_in(&text[..at]);
            return Some(Err(RequestError::UnclosedPreRequest { line }));
        }
        Lead::Nothing => return None,
    };
    let (above, rest) = text.split_at(start);
    let directive_name = above
        .lines()
        .filter_map(|line| name_directive(line.trim()))
        .next_back()
        .map(str::to_string);
    let mut lines = rest.lines().peekable();
    let request_line = lines.next().unwrap_or_default().trim();
    if let Some(target) = run_target(request_line) {
        let name = Some(separator_name.to_string())
            .filter(|name| !name.is_empty())
            .or(directive_name.clone())
            // `###`-less run blocks are common, right under the imports.
            .unwrap_or_else(|| request_line.to_string());
        return Some(read_run(name, directive_name, target, above, lines));
    }
    Some(
        parse_request_line(request_line).and_then(|(method, mut url)| {
            while let Some(next) =
                lines.next_if(|l| l.starts_with([' ', '\t']) && !l.trim().is_empty())
            {
                url.push_str(next.trim());
            }
            let headers = read_headers(&mut lines)?;
            let body = read_body(lines);
            let after = handlers(rest);
            let after_line = first_line + lines_in(&text[..text.len() - after.len()]);
            let response_handlers = read_scripts(after, '>', after_line, |line| {
                RequestError::UnclosedHandler { line }
            })?;
            let pre_request = read_scripts(above, '<', first_line, |line| {
                RequestError::UnclosedPreRequest { line }
            })?;
            let save_to = read_save(handlers(rest));
            let directives = crate::directives::Directives {
                tag: directive_name.clone(),
                ..crate::directives::read(above.lines())
            };
            let name = match separator_name {
                "" => directive_name.unwrap_or_default(),
                name => name.to_string(),
            };
            Ok(HttpRequest {
                response_handlers,
                pre_request,
                save_to,
                directives,
                name,
                method,
                url,
                headers,
                body,
            })
        }),
    )
}

/// The `run` block named `name` whose first line runs `target`, with `above` over it and
/// `lines` after it. Only comments and more `run` lines may stand with it.
fn read_run<'a>(
    name: String,
    tag: Option<String>,
    target: &str,
    above: &'a str,
    lines: impl Iterator<Item = &'a str>,
) -> Result<HttpRequest, RequestError> {
    let script = above
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(['<', '>']));
    if let Some(line) = script {
        return Err(RequestError::BesideRun(line.to_string()));
    }
    let more = lines
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_comment(line))
        .map(|line| match run_target(line) {
            Some(_) => Ok(line),
            None => Err(RequestError::BesideRun(line.to_string())),
        })
        .collect::<Result<Vec<&str>, _>>()?;
    Ok(HttpRequest {
        name,
        method: HttpMethod::RUN,
        url: target.to_string(),
        headers: vec![],
        body: (!more.is_empty()).then(|| more.join("\n")),
        response_handlers: vec![],
        pre_request: vec![],
        save_to: None,
        directives: crate::directives::Directives {
            tag,
            ..Default::default()
        },
    })
}

/// The word a line that sends other files' requests starts with.
const RUN: &str = "run";

/// What a `run` line runs, `#login (@user=ada)` or `./login.http`; `None` for any other
/// line.
pub(crate) fn run_target(line: &str) -> Option<&str> {
    after_word(line, RUN)
}

/// The path on an `import` line; `None` for any other line.
fn import_path(line: &str) -> Option<&str> {
    after_word(line, "import")
}

/// What follows `word` and a space on `line`, trimmed, if anything does.
fn after_word<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(word)?;
    (rest.starts_with([' ', '\t']) && !rest.trim().is_empty()).then(|| rest.trim())
}

fn is_comment(line: &str) -> bool {
    line.starts_with('#') || line.starts_with("//")
}

/// An in-place variable, `@name = value`.
fn is_variable(line: &str) -> bool {
    line.starts_with('@') && line.contains('=')
}

/// The name in `# @name login`, `// @name login` or `# @name = login`.
pub(crate) fn name_directive(line: &str) -> Option<&str> {
    let rest = line
        .strip_prefix('#')
        .or_else(|| line.strip_prefix("//"))?
        .trim_start()
        .strip_prefix("@name")?;
    if !rest.starts_with([' ', '\t', '=']) {
        return None; // `@names` is another directive
    }
    Some(rest.trim_start_matches([' ', '\t', '=']).trim())
}

/// The method and URL of a request line; a line without a method is a GET.
fn parse_request_line(line: &str) -> Result<(HttpMethod, String), RequestError> {
    let (first, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
    let (method, target) = match METHODS.iter().find(|(name, _)| *name == first) {
        Some((_, method)) => (method.clone(), rest.trim()),
        None if OTHER_METHODS.contains(&first) => {
            return Err(RequestError::UnsupportedMethod(first.to_string()));
        }
        None => (HttpMethod::GET, line),
    };
    let url = match target.rsplit_once([' ', '\t']) {
        Some((url, version)) if version.starts_with("HTTP/") => url.trim_end(),
        _ => target,
    };
    Ok((method, url.to_string()))
}

fn read_headers<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
) -> Result<Vec<(String, String)>, RequestError> {
    let mut headers = Vec::new();
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if is_comment(trimmed) {
            continue;
        }
        let (name, value) = trimmed
            .split_once(':')
            .ok_or_else(|| RequestError::MalformedHeader(trimmed.to_string()))?;
        headers.push((name.trim().to_string(), value.trim().to_string()));
    }
    Ok(headers)
}

/// The scripts on the `marker` lines of `text`: each `> {% script %}` (on one line or
/// many) and `> file.js` of the part of a request from its first `>` line on, or each
/// `< {% script %}` and `< file.js` above its request line. `>>` lines redirect the
/// response to a file; they are not handlers, and the file keeps them as written.
/// `text` starts on file line `first_line`; a script that never closes is the error
/// `unclosed` makes of the line it opened on.
fn read_scripts(
    text: &str,
    marker: char,
    first_line: usize,
    unclosed: impl Fn(usize) -> RequestError,
) -> Result<Vec<Handler>, RequestError> {
    let doubled = [marker, marker].iter().collect::<String>();
    let mut scripts = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((n, line)) = lines.next() {
        let line = line.trim_start();
        let Some(rest) = line
            .strip_prefix(marker)
            .filter(|_| !line.starts_with(&doubled))
        else {
            continue;
        };
        let rest = rest.trim();
        match rest.strip_prefix("{%") {
            Some(first) => {
                let script = read_script(first, (&mut lines).map(|(_, line)| line));
                scripts.push(Handler::Script(script.ok_or(unclosed(first_line + n))?));
            }
            None if !rest.is_empty() => scripts.push(Handler::File(rest.to_string())),
            None => {}
        }
    }
    Ok(scripts)
}

/// The first `>> path` or `>>! path` line of `text`, the part of a request from its first
/// `>` line on. JetBrains reads one; a line naming no path saves nothing.
fn read_save(text: &str) -> Option<SaveTo> {
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix(">>")?;
        let (overwrite, path) = match rest.strip_prefix('!') {
            Some(path) => (true, path.trim()),
            None => (false, rest.trim()),
        };
        (!path.is_empty()).then(|| SaveTo {
            path: path.to_string(),
            overwrite,
        })
    })
}

/// The script from `first`, the text after `{%`, to the closing `%}`, reading more of
/// `lines` until one holds it; `None` when none does.
fn read_script<'a>(first: &'a str, mut lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut script = String::new();
    let mut line = first;
    loop {
        if let Some(end) = line.find("%}") {
            script.push_str(&line[..end]);
            return Some(script.trim().to_string());
        }
        script.push_str(line);
        script.push('\n');
        line = lines.next()?;
    }
}

/// The body lines up to a response handler or redirect, without trailing blank lines.
fn read_body<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let body: Vec<&str> = lines.take_while(|l| !l.starts_with('>')).collect();
    let end = body.iter().rposition(|l| !l.trim().is_empty())?;
    Some(body[..=end].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn get(url: &str) -> HttpRequest {
        HttpRequest {
            response_handlers: vec![],
            pre_request: vec![],
            name: String::new(),
            method: HttpMethod::GET,
            url: url.to_string(),
            headers: vec![],
            body: None,
            save_to: None,
            directives: Default::default(),
        }
    }

    fn requests(src: &str) -> Vec<HttpRequest> {
        parse(src)
            .requests()
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn a_jetbrains_file_reads_as_its_requests() {
        let src = "\
@host = https://api.example.com

### Get user
// a comment
GET {{host}}/users/1 HTTP/1.1
Accept: application/json

### Create user
# @no-log
POST {{host}}/users
Content-Type: application/json
# a commented-out header

{
  \"name\": \"ann\"
}

> {% client.global.set(\"id\", response.body.id); %}
";
        let got = requests(src);
        assert_eq!(
            got,
            [
                HttpRequest {
                    response_handlers: vec![],
                    pre_request: vec![],
                    name: "Get user".into(),
                    headers: vec![("Accept".into(), "application/json".into())],
                    ..get("{{host}}/users/1")
                },
                HttpRequest {
                    response_handlers: vec![Handler::Script(
                        "client.global.set(\"id\", response.body.id);".into()
                    )],
                    pre_request: vec![],
                    name: "Create user".into(),
                    method: HttpMethod::POST,
                    url: "{{host}}/users".into(),
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: Some("{\n  \"name\": \"ann\"\n}".into()),
                    save_to: None,
                    directives: crate::directives::Directives {
                        no_log: true,
                        ..Default::default()
                    },
                },
            ]
        );
    }

    #[test]
    fn only_a_trailing_http_version_is_cut_from_the_request_line() {
        assert_eq!(requests("GET /a HTTP/2\n"), [get("/a")]);
        assert_eq!(requests("GET /a b\n"), [get("/a b")]);
    }

    #[test]
    fn a_request_line_without_a_method_is_a_get() {
        assert_eq!(
            requests("https://example.com/x\n"),
            [get("https://example.com/x")]
        );
    }

    #[test]
    fn indented_lines_continue_the_url() {
        let src = "GET https://example.com/search\n    ?q=rust\n    &page=2\n";
        assert_eq!(
            requests(src),
            [get("https://example.com/search?q=rust&page=2")]
        );
    }

    #[test]
    fn a_name_directive_names_a_request_without_one_on_its_separator() {
        for src in [
            "# @name login\nGET /a\n",
            "// @name login\nGET /a\n",
            "###\n# @name = login\nGET /a\n",
        ] {
            assert_eq!(requests(src)[0].name, "login", "{src:?}");
        }
        assert_eq!(requests("### Own\n# @name other\nGET /a\n")[0].name, "Own");
        assert_eq!(requests("# @names x\nGET /a\n")[0].name, "");
    }

    #[test]
    fn blocks_with_no_request_line_are_skipped() {
        let src = "@a = 1\n# notes\n###\n// nothing here\n\n### B\nGET /b\n";
        assert_eq!(requests(src).len(), 1);
    }

    #[test]
    fn a_websocket_request_keeps_its_messages_as_written() {
        let src = "### chat\nWEBSOCKET wss://h/chat\nContent-Type: application/json\n\n===\n{\"hello\": 1}\n=== wait-for-server\n{\"bye\": true}\n";
        let got = requests(src);
        assert_eq!(got[0].method, HttpMethod::WEBSOCKET);
        assert_eq!(got[0].url, "wss://h/chat");
        assert_eq!(
            got[0].body.as_deref(),
            Some("===\n{\"hello\": 1}\n=== wait-for-server\n{\"bye\": true}")
        );
        assert_eq!(print(&parse(src)), src);
        let edited = parse(src).with_request(0, &got[0]).unwrap();
        assert_eq!(requests(&print(&edited)), got);
    }

    #[test]
    fn a_block_the_app_cannot_read_is_an_error_in_its_place() {
        let got =
            parse("### A\nTRACE /a\n### B\nGET /b\nno colon here\n### C\nGET /c\n").requests();
        assert_eq!(got[0], Err(RequestError::UnsupportedMethod("TRACE".into())));
        assert_eq!(
            got[1],
            Err(RequestError::MalformedHeader("no colon here".into()))
        );
        assert_eq!(got[2].as_ref().unwrap().url, "/c");
        assert_eq!(
            got[0].as_ref().unwrap_err().to_string(),
            "method \"TRACE\" is not supported"
        );
        assert_eq!(
            got[1].as_ref().unwrap_err().to_string(),
            "header line \"no colon here\" has no ':'"
        );
    }

    #[test]
    fn crlf_files_read_like_lf_files() {
        let src = "### A\r\nPOST /a\r\nX-K: v\r\n\r\nbody\r\n";
        let got = requests(src);
        assert_eq!(got[0].headers, [("X-K".to_string(), "v".to_string())]);
        assert_eq!(got[0].body.as_deref(), Some("body"));
    }

    #[test]
    fn handlers_after_a_request_are_read_in_order() {
        let src = "### Login\nPOST /login\n\n{\"u\": 1}\n\n> {% client.global.set(\"t\", response.body.t); %}\n>> saved.json\n\n> {%\n  client.test(\"ok\", () => {\n    client.assert(response.status === 200);\n  });\n%}\n>\n> ./check.js\n### Next\nGET /next\n";
        let got = requests(src);
        assert_eq!(got[0].body.as_deref(), Some("{\"u\": 1}"));
        assert_eq!(
            got[0].response_handlers,
            [
                Handler::Script("client.global.set(\"t\", response.body.t);".into()),
                Handler::Script(
                    "client.test(\"ok\", () => {\n    client.assert(response.status === 200);\n  });"
                        .into()
                ),
                Handler::File("./check.js".into()),
            ]
        );
        assert!(got[1].response_handlers.is_empty());
    }

    #[test]
    fn the_first_save_line_names_where_the_response_goes() {
        let save = |path: &str, overwrite| {
            Some(SaveTo {
                path: path.into(),
                overwrite,
            })
        };
        let src = "### A\nGET /a\n\n> {% x %}\n>> ./out/a.json\n>>! ./b.json\n### B\nGET /b\n\n>>! {{dir}}/b.json\n### C\nGET /c\n\n>>\n>  ./c.js\n";
        let got = requests(src);
        assert_eq!(got[0].save_to, save("./out/a.json", false));
        assert_eq!(got[1].save_to, save("{{dir}}/b.json", true));
        assert_eq!(got[2].save_to, None, "a line naming no path saves nothing");
        assert_eq!(got[2].response_handlers, [Handler::File("./c.js".into())]);
        let edited = parse(src).with_request(0, &get("/z")).unwrap();
        assert_eq!(
            edited.requests()[0].as_ref().unwrap().save_to,
            save("./out/a.json", false),
            "an edited request keeps its save line"
        );
    }

    #[test]
    fn pre_request_scripts_above_the_request_line_are_read_in_order() {
        let src = "### Signed\n# @name ignored\n< {% request.variables.set(\"a\", \"1\"); %}\n\n< {%\n  const t = 2;\n  GET /not-a-request-line\n%}\n< ./sign.js\n@x = 1\nPOST /orders\nX-A: {{a}}\n\n> {% client.log(1); %}\n### Plain\nGET /next\n";
        let got = requests(src);
        assert_eq!(got[0].name, "Signed");
        assert_eq!(got[0].url, "/orders");
        assert_eq!(
            got[0].pre_request,
            [
                Handler::Script("request.variables.set(\"a\", \"1\");".into()),
                Handler::Script("const t = 2;\n  GET /not-a-request-line".into()),
                Handler::File("./sign.js".into()),
            ]
        );
        assert_eq!(
            got[0].response_handlers,
            [Handler::Script("client.log(1);".into())]
        );
        assert!(got[1].pre_request.is_empty());
    }

    #[test]
    fn an_edited_request_keeps_its_pre_request_scripts() {
        // Above the first `###`, the request moves to a block of its own, scripts and all.
        let file = parse("< {%\n  request.variables.set(\"a\", 1);\n%}\nGET /a\n");
        let edited = file.with_request(0, &get("/b")).unwrap();
        assert_eq!(
            print(&edited),
            "###\n< {%\n  request.variables.set(\"a\", 1);\n%}\nGET /b\n\n"
        );
        assert_eq!(
            edited.requests()[0].as_ref().unwrap().pre_request,
            [Handler::Script("request.variables.set(\"a\", 1);".into())]
        );
        let block = parse("@v = 1\n### A\n< {% x %}\nGET /a\n");
        assert_eq!(
            print(&block.with_request(0, &get("/b")).unwrap()),
            "@v = 1\n###\n< {% x %}\nGET /b\n\n"
        );
        let top = parse("@v = 1\n< {% x %}\nGET /a\n");
        assert_eq!(print(&top.without_request(0).unwrap()), "@v = 1\n");
    }

    #[test]
    fn a_pre_request_script_without_its_closing_marker_is_an_error() {
        let file = parse("< {% client.log(1)\nGET /a\n");
        let unclosed = RequestError::UnclosedPreRequest { line: 1 };
        assert_eq!(file.requests(), [Err(unclosed.clone())]);
        assert_eq!(
            unclosed.to_string(),
            "the pre-request script '< {%' on line 1 has no closing '%}'"
        );
        // The line counts from the top of the file, past the blocks above.
        let file = parse("GET /a\n\n### b\n# c\n< {% x\nGET /b\n");
        let unclosed = RequestError::UnclosedPreRequest { line: 5 };
        assert_eq!(file.requests()[1], Err(unclosed));
        let file = parse("GET /a\n### b\nGET /b\n\n### c\n< {% x\n");
        let unclosed = RequestError::UnclosedPreRequest { line: 6 };
        assert_eq!(file.requests()[2], Err(unclosed));
    }

    #[test]
    fn a_request_under_a_script_that_never_closes_is_not_rewritten() {
        // Issue 172: the edit's `%}` header would close the old script, taking in the
        // request line before it, and the request would be gone.
        let file = parse("< {% \n");
        let mut edit = get("/a");
        edit.headers = vec![("A".into(), "%}".into())];
        let unclosed = RequestError::UnclosedPreRequest { line: 1 };
        let refused = file.with_request(0, &edit);
        assert_eq!(refused, Err(EditRefused::UnclosedScript(unclosed.clone())));
        let refused = refused.unwrap_err();
        assert_eq!(
            refused.to_string(),
            "not rewritten: the pre-request script '< {%' on line 1 has no closing '%}'"
        );
        // The script's own error stays the cause.
        let cause = std::error::Error::source(&refused).map(ToString::to_string);
        assert_eq!(cause, Some(unclosed.to_string()));
        let missing = std::error::Error::source(&EditRefused::NoSuchRequest(3));
        assert!(missing.is_none());
        // Other unreadable requests are rewritten into readable ones, as before.
        let trace = parse("TRACE /a\n");
        let edited = trace.with_request(0, &edit).unwrap();
        assert_eq!(edited.requests(), [Ok(edit)]);
    }

    #[test]
    fn a_handler_without_its_closing_marker_is_an_error() {
        let file = parse("GET /a\n\n> {% client.log(1)\n");
        let unclosed = RequestError::UnclosedHandler { line: 3 };
        assert_eq!(file.requests(), [Err(unclosed.clone())]);
        assert_eq!(
            unclosed.to_string(),
            "the response handler '> {%' on line 3 has no closing '%}'"
        );
        let file = parse("@v = 1\n### a\nGET /a\n\n> {% ok %}\n> {% x\n");
        let unclosed = RequestError::UnclosedHandler { line: 6 };
        assert_eq!(file.requests(), [Err(unclosed)]);
    }

    #[test]
    fn editing_a_request_keeps_its_comments_and_handlers_and_every_other_block() {
        let src = "@host = x\n# top request\nGET /zero\n\n### One\n// keep me\nGET /one\n\n> {% handler %}\n### Two\nGET /two\n";
        let file = parse(src);
        let edited = HttpRequest {
            response_handlers: vec![],
            pre_request: vec![],
            name: "One".into(),
            ..get("/uno")
        };

        let out = print(&file.with_request(1, &edited).unwrap());

        assert_eq!(
            out,
            "@host = x\n# top request\nGET /zero\n\n### One\n// keep me\nGET /uno\n\n> {% handler %}\n### Two\nGET /two\n"
        );
        let refused = file.with_request(3, &edited);
        assert_eq!(refused, Err(EditRefused::NoSuchRequest(3)));
        assert_eq!(
            refused.unwrap_err().to_string(),
            "the file has no request 4"
        );
    }

    #[test]
    fn a_renamed_request_drops_its_old_name_directive() {
        let file = parse("###\n# @name old\n# @no-log\nGET /a\n");
        let out = print(&file.with_request(0, &get("/a")).unwrap());
        assert_eq!(out, "###\n# @no-log\nGET /a\n\n");
        let kept = HttpRequest {
            directives: crate::directives::read(["# @no-log"]),
            ..get("/a")
        };
        assert_eq!(parse(&out).requests(), [Ok(kept)]);
    }

    #[test]
    fn directives_are_read_from_above_the_request_line_only() {
        let got = requests(
            "### a\n# @no-redirect\n// @timeout 5\n# @what\nGET /a\n# @no-log\n\n{}\n\n### b\nGET /b\n",
        );
        assert!(got[0].directives.no_redirect);
        assert_eq!(
            got[0].directives.timeout,
            Some(std::time::Duration::from_secs(5))
        );
        assert_eq!(got[0].directives.unused, ["# @what"]);
        assert!(
            !got[0].directives.no_log,
            "a header-like line below it is not one"
        );
        assert_eq!(got[1].directives, Default::default());
    }

    #[test]
    fn removing_a_request_takes_its_block_and_keeps_the_rest() {
        let file = parse("@v = 1\nGET /zero\n### One\n// mine\nGET /one\n### Two\nGET /two\n");
        assert_eq!(
            print(&file.without_request(1).unwrap()),
            "@v = 1\nGET /zero\n### Two\nGET /two\n"
        );
        assert_eq!(
            print(&file.without_request(0).unwrap()),
            "@v = 1\n### One\n// mine\nGET /one\n### Two\nGET /two\n"
        );
        assert!(file.without_request(3).is_none());
    }

    #[test]
    fn editing_a_request_in_the_preamble_gives_it_a_separator() {
        let file = parse("@v = 1\n# @name zero\nGET /zero\n> {% h %}\n### One\nGET /one\n");
        let out = print(
            &file
                .with_request(
                    0,
                    &HttpRequest {
                        response_handlers: vec![],
                        pre_request: vec![],
                        name: "Zero".into(),
                        ..get("/0")
                    },
                )
                .unwrap(),
        );
        assert_eq!(
            out,
            "@v = 1\n# @name zero\n### Zero\nGET /0\n\n> {% h %}\n### One\nGET /one\n"
        );
    }

    #[test]
    fn a_new_request_goes_last_on_a_line_of_its_own() {
        let file = parse("### A\nGET /a");
        let out = print(&file.with_new_request(&HttpRequest {
            response_handlers: vec![],
            pre_request: vec![],
            name: "B".into(),
            ..get("/b")
        }));
        assert_eq!(out, "### A\nGET /a\n### B\nGET /b\n\n");
        assert_eq!(
            print(&parse("").with_new_request(&get("/x"))),
            "###\nGET /x\n\n"
        );
    }

    /// Lines from the pieces `.http` files are made of, so the round trip is tested on text
    /// that looks like a file, not only on noise.
    fn file_text() -> impl Strategy<Value = String> {
        let line = prop_oneof![
            Just("###".to_string()),
            "### [a-z ]{0,8}",
            "(GET|POST|TRACE) /[a-z]{0,5}( HTTP/1.1)?",
            "[A-Za-z-]{1,6}: [a-z ]{0,6}",
            "(#|//) ?@?[a-z =]{0,8}",
            "@[a-z]{1,3} ?= ?[a-z]{0,3}",
            "> \\{% [a-z]{0,4} %\\}",
            "< \\{% [a-z]{0,4}( %\\})?",
            "%\\}",
            "(run|import) (#[a-z]{1,3}|\\./[a-z]\\.http)",
            "# @name [a-z]{1,3}",
            "[ \t]{0,2}[a-z{}?&=]{0,8}",
            ".{0,10}",
        ];
        let ending = prop_oneof![Just("\n"), Just("\r\n")];
        (prop::collection::vec((line, ending), 0..12), any::<bool>()).prop_map(
            |(lines, ends_with_newline)| {
                let mut text: String = lines.into_iter().map(|(l, e)| l + e).collect();
                if !ends_with_newline {
                    text.pop();
                }
                text
            },
        )
    }

    /// Requests the writer can hold: one-line names and URLs, header names without `:`,
    /// and bodies whose lines don't start a block or a handler.
    fn request() -> impl Strategy<Value = HttpRequest> {
        let method = prop::sample::select(METHODS.map(|(_, m)| m).to_vec());
        let headers = prop::collection::vec(("[A-Za-z][A-Za-z-]{0,8}", "[ -~]{0,10}"), 0..4)
            .prop_map(|hs| {
                hs.into_iter()
                    .map(|(n, v): (String, String)| (n, v.trim().to_string()))
                    .collect()
            });
        let body_line = "[a-z{}\":, ]{0,10}";
        let body = prop::option::of(prop::collection::vec(body_line, 1..4).prop_filter_map(
            "body ends in text",
            |lines| {
                let body = lines.join("\n");
                (!body.trim().is_empty() && !body.ends_with(char::is_whitespace)).then_some(body)
            },
        ));
        (
            "[A-Za-z0-9 ]{0,10}",
            method,
            "/[a-z0-9/?=&{}]{0,12}",
            headers,
            body,
        )
            .prop_map(|(name, method, url, headers, body)| HttpRequest {
                response_handlers: vec![],
                pre_request: vec![],
                name: name.trim().to_string(),
                method,
                url,
                headers,
                body,
                save_to: None,
                directives: Default::default(),
            })
    }

    fn in_place_of(src: &str) -> Vec<(String, String)> {
        parse(src).in_place()
    }

    fn vars(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_variable_lines_outside_bodies_set_the_files_variables() {
        let src = "\
@host = a
GET {{host}}/0

### one
@n = 1
GET /1

@inside = body
### variables only
@host = b

### two
< {% request.variables.set('x', 1) %}
GET /2
";
        assert_eq!(in_place_of(src), vars(&[("host", "b"), ("n", "1")]));
    }

    #[test]
    fn a_broken_request_still_sets_its_variables() {
        let src = "@a = 1\n### bad\nTRACE /x\n### open\n@b = 2\n< {% never closed\n@c = 3\n";
        let file = parse(src);
        assert!(file.requests().iter().all(Result::is_err));
        assert_eq!(in_place_of(src), vars(&[("a", "1"), ("b", "2")]));
    }

    /// `requests` with the lines their errors name set aside: an edit or a removal above
    /// moves them.
    fn lineless(
        requests: Vec<Result<HttpRequest, RequestError>>,
    ) -> Vec<Result<HttpRequest, RequestError>> {
        let lineless = |error| match error {
            RequestError::UnclosedHandler { .. } => RequestError::UnclosedHandler { line: 0 },
            RequestError::UnclosedPreRequest { .. } => RequestError::UnclosedPreRequest { line: 0 },
            other => other,
        };
        requests.into_iter().map(|r| r.map_err(lineless)).collect()
    }

    proptest! {
        /// Adding a request leaves the file's in-place variables as they were.
        #[test]
        fn a_new_request_keeps_the_files_variables(src in file_text(), r in request()) {
            let file = parse(&src);
            prop_assert_eq!(file.with_new_request(&r).in_place(), file.in_place());
        }

        /// Lossless: any text prints back as the same bytes.
        #[test]
        fn printing_a_parsed_file_gives_back_its_text(src in file_text()) {
            prop_assert_eq!(print(&parse(&src)), src);
        }

        /// What the writer writes, the reader reads back as the same request.
        #[test]
        fn a_written_request_reads_back_the_same(r in request()) {
            let file = parse("").with_new_request(&r);
            prop_assert_eq!(file.requests(), vec![Ok(r)]);
        }

        /// Removing request `i` leaves the others, in order.
        #[test]
        fn removing_a_request_leaves_the_others_as_they_were(
            src in file_text(),
            pick in any::<prop::sample::Index>(),
        ) {
            let file = parse(&src);
            let before = file.requests();
            prop_assume!(!before.is_empty());
            let i = pick.index(before.len());
            let expected: Vec<_> = before
                .into_iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, r)| r)
                .collect();

            let after = file.without_request(i).unwrap().requests();
            prop_assert_eq!(lineless(after), lineless(expected));
        }

        /// Editing request `i` changes only request `i`, though an error further down may
        /// name another line.
        #[test]
        fn editing_a_request_leaves_the_others_as_they_were(
            src in file_text(),
            r in request(),
            pick in any::<prop::sample::Index>(),
        ) {
            let file = parse(&src);
            let before = file.requests();
            prop_assume!(!before.is_empty());
            let i = pick.index(before.len());

            let after = match file.with_request(i, &r) {
                Ok(edited) => edited.requests(),
                Err(refused) => {
                    // Only a request under a script that never closes is refused.
                    let unclosed = matches!(before[i], Err(RequestError::UnclosedPreRequest { .. }));
                    prop_assert!(unclosed, "{refused:?}");
                    let error = before[i].clone().unwrap_err();
                    prop_assert_eq!(refused, EditRefused::UnclosedScript(error));
                    return Ok(());
                }
            };

            prop_assert_eq!(after.len(), before.len());
            for (j, (a, b)) in after.iter().zip(&before).enumerate() {
                if j == i {
                    // The edit keeps the old script, `# @` and `>>` text, so its scripts (or
                    // an unclosed one's error), directives and saving stay; the rest reads
                    // back as written.
                    match a {
                        Ok(a) => {
                            prop_assert_eq!(
                                HttpRequest {
                                    response_handlers: vec![],
                                    pre_request: vec![],
                                    directives: Default::default(),
                                    save_to: None,
                                    ..a.clone()
                                },
                                r.clone()
                            );
                            if let Ok(b) = b {
                                prop_assert_eq!(&a.save_to, &b.save_to);
                            }
                        }
                        Err(e) => {
                            let handler = matches!(e, RequestError::UnclosedHandler { .. });
                            prop_assert!(handler, "{e:?}");
                        }
                    }
                } else {
                    prop_assert_eq!(lineless(vec![a.clone()]), lineless(vec![b.clone()]));
                }
            }
        }
    }

    #[test]
    fn a_run_block_reads_as_a_request_whose_url_is_what_it_runs() {
        let src = "\
import ./b.http
import\tc d.http
run  #one

### two
# note
import e.http
@a = 1
run #two (@x=1)

// between
run ./f.http

### three
# @name last
run #three
### four
GET /4

import body.http
";
        let file = parse(src);
        assert_eq!(file.imports(), ["./b.http", "c d.http", "e.http"]);
        assert_eq!(file.in_place(), vars(&[("a", "1")]));
        let run = |name: &str, url: &str, more: Option<&str>, tag: Option<&str>| HttpRequest {
            name: name.into(),
            method: HttpMethod::RUN,
            body: more.map(str::to_string),
            directives: crate::directives::Directives {
                tag: tag.map(str::to_string),
                ..Default::default()
            },
            ..get(url)
        };
        let got = requests(src);
        assert_eq!(
            got[..3],
            [
                run("run  #one", "#one", None, None),
                run("two", "#two (@x=1)", Some("run ./f.http"), None),
                run("three", "#three", None, Some("last")),
            ]
        );
        assert_eq!(got[3].body.as_deref(), Some("import body.http"));
    }

    #[test]
    fn a_line_beside_run_that_jetbrains_would_drop_is_an_error() {
        for (src, line) in [
            ("run #a\nGET /\n", "GET /"),
            ("run #a\nAccept: x\n", "Accept: x"),
            ("run #a\n\n> {% 1 %}\n", "> {% 1 %}"),
            ("< {% 1 %}\nrun #a\n", "< {% 1 %}"),
        ] {
            let error = parse(src).requests().remove(0).unwrap_err();
            assert_eq!(error, RequestError::BesideRun(line.into()), "{src:?}");
            assert_eq!(
                error.to_string(),
                format!(
                    "line {line:?} can't share a block with 'run': give it a '###' block of its own"
                )
            );
        }
        assert_eq!(run_target("run"), None);
        assert_eq!(run_target("run "), None);
        assert_eq!(run_target("running /x"), None);
    }

    #[test]
    fn an_edited_run_block_keeps_its_file_as_a_run_file() {
        let src = "import ./b.http\n\n### go\n# note\n@a = 1\nrun #one\n### next\nGET /\n";
        let file = parse(src);
        let mut request = file.requests()[0].clone().unwrap();
        request.url = "#two (@a=2)".into();
        request.body = Some("run ./c.http".into());
        let after = file.with_request(0, &request).unwrap();
        assert_eq!(
            print(&after),
            "import ./b.http\n\n### go\n# note\n@a = 1\nrun #two (@a=2)\nrun ./c.http\n\n### next\nGET /\n"
        );
        assert_eq!(after.requests()[0], Ok(request));
        assert_eq!(after.imports(), file.imports());
    }

    #[test]
    fn an_edit_keeps_a_name_tag_beside_a_title_and_moves_a_lone_one_to_the_title() {
        let edited = |src: &str| {
            let file = parse(src);
            let request = file.requests()[0].clone().unwrap();
            let changed = HttpRequest {
                url: "/new".into(),
                ..request
            };
            print(&file.with_request(0, &changed).unwrap())
        };
        assert_eq!(
            edited("### Title\n# @name tag\nGET /\n"),
            "### Title\n# @name tag\nGET /new\n\n"
        );
        assert_eq!(edited("###\n# @name tag\nGET /\n"), "### tag\nGET /new\n\n");
    }
}
