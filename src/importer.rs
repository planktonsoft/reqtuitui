//! Turns a pasted curl command into the request curl would send.

use std::collections::HashMap;
use std::fmt;
use std::iter::Peekable;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use uuid::Uuid;

use crate::models::{ApiRequest, BodyType, HttpMethod, RequestBody};

/// Why a pasted curl command could not be imported: what went wrong, and the part of the
/// input it went wrong on.
#[derive(Debug, PartialEq)]
pub struct ImportError {
    pub problem: Problem,
    /// The text the problem is about: the pasted input, an option, a header, a method.
    pub subject: String,
}

/// What can go wrong importing a curl command. Each one's message is in [`MESSAGES`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Problem {
    NotCurl,
    UnterminatedSingleQuote,
    UnterminatedDoubleQuote,
    UnknownOption,
    MissingValue,
    ReadsFile,
    MultipartForm,
    UploadsFile,
    Proxy,
    PromptsForPassword,
    UnknownMethod,
    InvalidHeader,
    NoUrl,
    ExtraUrl,
}

/// Each [`Problem`]'s message, in declaration order; the subject is printed after it.
const MESSAGES: [&str; 14] = [
    "no curl command in",
    "unterminated ' quote before",
    "unterminated \" quote before",
    "unknown option",
    "missing a value for option",
    "reading a file is not supported, in option",
    "multipart forms are not supported, in option",
    "file uploads are not supported, in option",
    "proxies are not supported, in option",
    "user:password is needed (curl would prompt for the password), in option",
    "unknown HTTP method",
    "neither ':' nor a closing ';' in header",
    "no URL in",
    "only one URL is supported, also got",
];

impl ImportError {
    fn new(problem: Problem, subject: impl Into<String>) -> Self {
        Self {
            problem,
            subject: subject.into(),
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = MESSAGES[self.problem as usize];
        write!(f, "import curl: {message} {:?}", self.subject)
    }
}

impl std::error::Error for ImportError {}

/// Imports a pasted curl command as the request curl itself would send.
///
/// The command is split into arguments as a POSIX shell would (see
/// [`split_args`]), so text inside a quoted body or URL is never read as an
/// option. Each option then means what it means to curl, per [`OPTIONS`].
/// Readings chosen where curl leaves a choice or this app cannot follow it:
/// - Method: `-X` wins; else `-I` is HEAD; else `-G` is GET; else any data
///   is POST; else GET. `-X` ignores case, so `-X post` is POST.
/// - Data from several data options is joined with `&`, as curl does; with
///   `-G` it is appended to the URL as the query instead of sent as a body.
/// - Body type follows the Content-Type curl would send: a JSON type is
///   RawJson; form-urlencoded, or none (curl's default for data), is
///   FormData; any other type is RawText.
/// - A repeated header becomes one: values joined by `; ` for Cookie and by
///   `, ` otherwise.
/// - Reading a file (`@file`), multipart forms, uploads, proxies and any
///   option not in the table are errors, never silently dropped.
pub fn parse_curl(input: &str) -> Result<ApiRequest, ImportError> {
    parse_args(curl_args(input)?)?.into_request(input)
}

// ---------------------------------------------------------------------------
// Splitting the command into arguments
// ---------------------------------------------------------------------------

type Chars<'a> = Peekable<std::str::Chars<'a>>;

/// The arguments after the first `curl` word. Text before it, such as a
/// shell prompt or a sentence introducing the command, is skipped.
fn curl_args(input: &str) -> Result<Vec<String>, ImportError> {
    let not_curl = || ImportError::new(Problem::NotCurl, input);
    let args_start = input
        .match_indices("curl")
        .find_map(|(i, _)| curl_word_end(input, i))
        .ok_or_else(not_curl)?;
    split_args(&input[args_start..])
}

/// Where the word at `start` ends, if that word is the curl program:
/// `curl` or `curl.exe`, alone or at the end of a path.
fn curl_word_end(input: &str, start: usize) -> Option<usize> {
    let starts_word = input[..start]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '/' | '\\'));
    let after = &input[start + "curl".len()..];
    let rest = after.strip_prefix(".exe").unwrap_or(after);
    let ends_word = rest.chars().next().is_none_or(char::is_whitespace);
    (starts_word && ends_word).then(|| input.len() - rest.len())
}

/// Splits a command into arguments as a POSIX shell would: whitespace
/// separates them; `'…'` is literal; `"…"` honours `\\ \" \$ \``; `$'…'`
/// decodes C escapes; outside quotes a backslash escapes the next character,
/// or joins lines when the next character is a newline.
///
/// Curly quotes, which chat apps and docs substitute for straight ones, act as
/// quotes outside quotes; inside straight quotes they are literal text. A
/// shell operator that starts an argument (`|`, `>`, `;`, `&&`) ends the
/// command: what follows, like `| jq .`, is another program.
pub(crate) fn split_args(command: &str) -> Result<Vec<String>, ImportError> {
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if current.is_none() && ends_command(c, chars.peek()) {
            break;
        }
        // Checked before a word is started, so a continuation between
        // arguments does not create an empty one.
        if c == '\\' && skip_line_break(&mut chars) {
            continue;
        }
        if c.is_whitespace() {
            args.extend(current.take());
        } else {
            read_word_part(c, &mut chars, current.get_or_insert_default())?;
        }
    }
    args.extend(current);
    Ok(args)
}

fn ends_command(c: char, next: Option<&char>) -> bool {
    matches!(c, '|' | '>' | ';') || (c == '&' && next == Some(&'&'))
}

/// Appends to `word` what `c`, and any quoted or escaped text it opens, stands for.
fn read_word_part(c: char, chars: &mut Chars, word: &mut String) -> Result<(), ImportError> {
    match c {
        '\\' => read_escape(chars, word),
        '\'' => return read_single_quoted(chars, word, &['\'']),
        '‘' | '’' => return read_single_quoted(chars, word, &['\'', '‘', '’']),
        '"' => return read_double_quoted(chars, word, &['"']),
        '“' | '”' => return read_double_quoted(chars, word, &['"', '“', '”']),
        '$' if chars.next_if_eq(&'\'').is_some() => return read_ansi_c_quoted(chars, word),
        _ => word.push(c),
    }
    Ok(())
}

/// Consumes a line break (`\n` or `\r\n`) if one comes next.
fn skip_line_break(chars: &mut Chars) -> bool {
    let crlf = chars.next_if_eq(&'\r').is_some();
    chars.next_if_eq(&'\n').is_some() || crlf
}

/// A backslash outside quotes; a line break after it was already consumed.
fn read_escape(chars: &mut Chars, word: &mut String) {
    word.push(chars.next().unwrap_or('\\'));
}

fn unterminated(problem: Problem, word: &str, start: usize) -> ImportError {
    ImportError::new(problem, &word[start..])
}

fn read_single_quoted(
    chars: &mut Chars,
    word: &mut String,
    closers: &[char],
) -> Result<(), ImportError> {
    let start = word.len();
    for c in chars.by_ref() {
        if closers.contains(&c) {
            return Ok(());
        }
        word.push(c);
    }
    Err(unterminated(Problem::UnterminatedSingleQuote, word, start))
}

fn read_double_quoted(
    chars: &mut Chars,
    word: &mut String,
    closers: &[char],
) -> Result<(), ImportError> {
    let start = word.len();
    while let Some(c) = chars.next() {
        if closers.contains(&c) {
            return Ok(());
        }
        if c == '\\' {
            read_double_quoted_escape(chars, word);
        } else {
            word.push(c);
        }
    }
    Err(unterminated(Problem::UnterminatedDoubleQuote, word, start))
}

/// Inside `"…"` a backslash escapes only `\ " $ `` and a newline; before
/// anything else it is a literal backslash.
fn read_double_quoted_escape(chars: &mut Chars, word: &mut String) {
    match chars.peek() {
        Some('\n') => {
            chars.next();
        }
        Some(&c @ ('\\' | '"' | '$' | '`')) => {
            chars.next();
            word.push(c);
        }
        _ => word.push('\\'),
    }
}

fn read_ansi_c_quoted(chars: &mut Chars, word: &mut String) -> Result<(), ImportError> {
    let start = word.len();
    while let Some(c) = chars.next() {
        match c {
            '\'' => return Ok(()),
            '\\' => read_c_escape(chars, word),
            _ => word.push(c),
        }
    }
    Err(unterminated(Problem::UnterminatedSingleQuote, word, start))
}

/// The single-character escapes bash decodes inside `$'…'`.
const C_ESCAPES: &[(char, char)] = &[
    ('n', '\n'),
    ('t', '\t'),
    ('r', '\r'),
    ('a', '\x07'),
    ('b', '\x08'),
    ('e', '\x1b'),
    ('E', '\x1b'),
    ('f', '\x0c'),
    ('v', '\x0b'),
    ('\\', '\\'),
    ('\'', '\''),
    ('"', '"'),
    ('?', '?'),
];

/// Numeric escapes inside `$'…'`: letter, radix, most digits. `\xHH` is read
/// as a code point rather than a raw byte, which only differs above 0x7F.
const C_NUMERIC_ESCAPES: &[(char, u32, usize)] = &[('x', 16, 2), ('u', 16, 4), ('U', 16, 8)];

/// Decodes one `$'…'` escape. As in bash, an unknown escape keeps its backslash.
fn read_c_escape(chars: &mut Chars, word: &mut String) {
    let Some(c) = chars.next() else {
        word.push('\\');
        return;
    };
    if let Some(&(_, decoded)) = C_ESCAPES.iter().find(|(e, _)| *e == c) {
        word.push(decoded);
        return;
    }
    let numeric = C_NUMERIC_ESCAPES
        .iter()
        .find(|(e, ..)| *e == c)
        .map(|&(_, radix, max)| (radix, max, String::new()))
        // An octal escape's first digit is `c` itself: \NNN, up to three digits.
        .or_else(|| c.is_digit(8).then(|| (8, 3, c.to_string())));
    match numeric.and_then(|(radix, max, digits)| read_code_point(chars, radix, max, digits)) {
        Some(decoded) => word.push(decoded),
        None => {
            word.push('\\');
            word.push(c);
        }
    }
}

/// Reads digits up to `max_digits` in total; `None` if there are none at all.
fn read_code_point(
    chars: &mut Chars,
    radix: u32,
    max_digits: usize,
    mut digits: String,
) -> Option<char> {
    while digits.len() < max_digits {
        match chars.next_if(|d| d.is_digit(radix)) {
            Some(d) => digits.push(d),
            None => break,
        }
    }
    let value = u32::from_str_radix(&digits, radix).ok()?;
    Some(char::from_u32(value).unwrap_or(char::REPLACEMENT_CHARACTER))
}

// ---------------------------------------------------------------------------
// What each option means
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Opt {
    Url,
    Method,
    /// `-I` or `-G`: changes the method curl picks, and takes no value.
    Mode(Mode),
    Header(HeaderOpt),
    Data(DataKind),
    /// Changes how curl runs or prints, not the request it sends.
    Ignored {
        takes_value: bool,
    },
    /// A curl option that cannot become part of the request, and why.
    Unsupported(Problem),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Head,
    Get,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum HeaderOpt {
    /// `-H`: a header line as curl reads it.
    Line,
    /// An option that sets one named header to its value.
    Named(&'static str),
    Cookie,
    BasicAuth,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DataKind {
    /// `-d`, `--data-ascii`: `@file` would read a file, with its line breaks taken out.
    Plain,
    /// `--data-binary`: `@file` sends the file as it is, which a `< file` body line does.
    Binary,
    /// `--data-raw`: sent exactly as given, `@` included.
    Raw,
    UrlEncode,
    /// `--json`: plain data that also defaults the JSON headers.
    Json,
}

impl Opt {
    fn takes_value(self) -> bool {
        match self {
            Opt::Mode(_) | Opt::Unsupported(_) => false,
            Opt::Ignored { takes_value } => takes_value,
            _ => true,
        }
    }
}

/// Every curl option the importer understands, by every name curl accepts.
const OPTIONS: &[(&[&str], Opt)] = &[
    (&["--url"], Opt::Url),
    (&["-X", "--request"], Opt::Method),
    (&["-I", "--head"], Opt::Mode(Mode::Head)),
    (&["-G", "--get"], Opt::Mode(Mode::Get)),
    (&["-H", "--header"], Opt::Header(HeaderOpt::Line)),
    (
        &["-A", "--user-agent"],
        Opt::Header(HeaderOpt::Named("User-Agent")),
    ),
    (
        &["-e", "--referer"],
        Opt::Header(HeaderOpt::Named("Referer")),
    ),
    (&["-b", "--cookie"], Opt::Header(HeaderOpt::Cookie)),
    (&["-u", "--user"], Opt::Header(HeaderOpt::BasicAuth)),
    (
        &["-d", "--data", "--data-ascii"],
        Opt::Data(DataKind::Plain),
    ),
    (&["--data-binary"], Opt::Data(DataKind::Binary)),
    (&["--data-raw"], Opt::Data(DataKind::Raw)),
    (&["--data-urlencode"], Opt::Data(DataKind::UrlEncode)),
    (&["--json"], Opt::Data(DataKind::Json)),
    // The engine always accepts invalid certificates, so -k changes nothing.
    (
        &[
            "-s",
            "--silent",
            "-S",
            "--show-error",
            "-v",
            "--verbose",
            "-i",
            "--include",
            "-k",
            "--insecure",
            "-L",
            "--location",
            "--compressed",
            "-f",
            "--fail",
            "-g",
            "--globoff",
            "-N",
            "--no-buffer",
            "-#",
            "--progress-bar",
            "--http1.0",
            "--http1.1",
            "--http2",
            "--http3",
        ],
        Opt::Ignored { takes_value: false },
    ),
    (
        &[
            "-o",
            "--output",
            "-m",
            "--max-time",
            "--connect-timeout",
            "--retry",
            "-w",
            "--write-out",
            // A client certificate belongs to the environment, not the request: reqtuitui's
            // curl copies write it from there.
            "-E",
            "--cert",
            "--key",
        ],
        Opt::Ignored { takes_value: true },
    ),
    (&["-F", "--form"], Opt::Unsupported(Problem::MultipartForm)),
    (
        &["-T", "--upload-file"],
        Opt::Unsupported(Problem::UploadsFile),
    ),
    (&["-x", "--proxy"], Opt::Unsupported(Problem::Proxy)),
];

fn lookup(name: &str) -> Result<Opt, ImportError> {
    OPTIONS
        .iter()
        .find(|(names, _)| names.contains(&name))
        .map(|&(_, opt)| opt)
        .ok_or_else(|| ImportError::new(Problem::UnknownOption, name))
}

fn missing_value(option: &str) -> ImportError {
    ImportError::new(Problem::MissingValue, option)
}

/// What the options of one command add up to, before it becomes a request.
#[derive(Debug, Default)]
struct Command {
    url: Option<String>,
    method: Option<String>,
    head: bool,
    get: bool,
    headers: Vec<(String, String)>,
    data: Vec<String>,
    json: bool,
}

fn parse_args(args: Vec<String>) -> Result<Command, ImportError> {
    let mut command = Command::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        parse_arg(arg, &mut args, &mut command)?;
    }
    Ok(command)
}

/// Applies one argument: a long option, a cluster of short options, or the URL.
fn parse_arg(
    arg: String,
    rest: &mut impl Iterator<Item = String>,
    command: &mut Command,
) -> Result<(), ImportError> {
    if arg.starts_with("--") {
        let opt = lookup(&arg)?;
        let value = option_value(opt, &arg, "", rest)?;
        command.apply(&arg, opt, value)
    } else if arg.len() > 1 && arg.starts_with('-') {
        parse_short_options(&arg, rest, command)
    } else {
        command.set_url(arg)
    }
}

/// The value `opt` takes, if it takes one: the text `attached` to a short option
/// (`POST` in `-XPOST`), or else the next argument.
fn option_value(
    opt: Opt,
    name: &str,
    attached: &str,
    rest: &mut impl Iterator<Item = String>,
) -> Result<Option<String>, ImportError> {
    if !opt.takes_value() {
        return Ok(None);
    }
    match attached {
        "" => rest.next().map(Some).ok_or_else(|| missing_value(name)),
        _ => Ok(Some(attached.to_string())),
    }
}

/// `-sSL` is three options; in `-XPOST` the option `-X` takes the rest,
/// `POST`, as its value. A short option that takes a value uses the rest of
/// the argument, or the next argument when nothing is left.
fn parse_short_options(
    arg: &str,
    rest: &mut impl Iterator<Item = String>,
    command: &mut Command,
) -> Result<(), ImportError> {
    for (i, c) in arg.char_indices().skip(1) {
        let name = format!("-{c}");
        let opt = lookup(&name)?;
        let value = option_value(opt, &name, &arg[i + c.len_utf8()..], rest)?;
        let took_value = value.is_some();
        command.apply(&name, opt, value)?;
        if took_value {
            break;
        }
    }
    Ok(())
}

impl Command {
    fn apply(&mut self, name: &str, opt: Opt, value: Option<String>) -> Result<(), ImportError> {
        let value = value.unwrap_or_default();
        match opt {
            Opt::Url => self.set_url(value),
            Opt::Method => {
                self.method = Some(value);
                Ok(())
            }
            Opt::Mode(mode) => {
                self.set_mode(mode);
                Ok(())
            }
            Opt::Header(kind) => self.add_header(name, kind, value),
            Opt::Data(kind) => self.add_data(name, kind, value),
            Opt::Ignored { .. } => Ok(()),
            Opt::Unsupported(problem) => Err(ImportError::new(problem, name)),
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        match mode {
            Mode::Head => self.head = true,
            Mode::Get => self.get = true,
        }
    }

    fn add_header(
        &mut self,
        name: &str,
        kind: HeaderOpt,
        value: String,
    ) -> Result<(), ImportError> {
        self.headers.extend(header_from(name, kind, value)?);
        Ok(())
    }

    fn add_data(&mut self, name: &str, kind: DataKind, value: String) -> Result<(), ImportError> {
        self.json |= kind == DataKind::Json;
        self.data.push(data_value(name, kind, value)?);
        Ok(())
    }

    fn set_url(&mut self, url: String) -> Result<(), ImportError> {
        match self.url.take() {
            Some(_) => Err(ImportError::new(Problem::ExtraUrl, url)),
            None => {
                self.url = Some(url);
                Ok(())
            }
        }
    }

    /// `-X` wins, as in curl; else `-I` is HEAD, `-G` is GET, data is POST,
    /// and nothing at all is GET.
    fn resolve_method(&self) -> Result<HttpMethod, ImportError> {
        match &self.method {
            Some(method) => parse_method(method),
            None if self.head => Ok(HttpMethod::HEAD),
            None if self.get || self.data.is_empty() => Ok(HttpMethod::GET),
            None => Ok(HttpMethod::POST),
        }
    }

    fn into_request(self, input: &str) -> Result<ApiRequest, ImportError> {
        let method = self.resolve_method()?;
        let mut url = self
            .url
            .ok_or_else(|| ImportError::new(Problem::NoUrl, input))?;
        let headers = merge_headers(self.headers, self.json);
        let data = (!self.data.is_empty()).then(|| self.data.join("&"));
        let body = match data {
            Some(query) if self.get => {
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&query);
                None
            }
            data => data,
        };
        Ok(ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: Uuid::new_v4().to_string(),
            name: "Imported from cURL".to_string(),
            url,
            method,
            body: request_body(body, &headers),
            headers,
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        })
    }
}

const METHODS: &[(&str, HttpMethod)] = &[
    ("GET", HttpMethod::GET),
    ("POST", HttpMethod::POST),
    ("PUT", HttpMethod::PUT),
    ("DELETE", HttpMethod::DELETE),
    ("PATCH", HttpMethod::PATCH),
    ("HEAD", HttpMethod::HEAD),
    ("OPTIONS", HttpMethod::OPTIONS),
];

fn parse_method(method: &str) -> Result<HttpMethod, ImportError> {
    METHODS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(method))
        .map(|(_, m)| m.clone())
        .ok_or_else(|| ImportError::new(Problem::UnknownMethod, method))
}

/// The header an option adds, if any.
fn header_from(
    option: &str,
    kind: HeaderOpt,
    value: String,
) -> Result<Option<(String, String)>, ImportError> {
    let named = |name: &str, value| Ok(Some((name.to_string(), value)));
    match kind {
        HeaderOpt::Line => parse_header(&value),
        HeaderOpt::Named(name) => named(name, value),
        // curl reads a -b value without `=` as a cookie file name.
        HeaderOpt::Cookie if !value.contains('=') => {
            Err(ImportError::new(Problem::ReadsFile, option))
        }
        HeaderOpt::Cookie => named("Cookie", value),
        HeaderOpt::BasicAuth if !value.contains(':') => {
            Err(ImportError::new(Problem::PromptsForPassword, option))
        }
        HeaderOpt::BasicAuth => named("Authorization", format!("Basic {}", BASE64.encode(value))),
    }
}

/// curl's `-H` forms: `Name: value` sends it; `Name;` sends Name with an
/// empty value; `Name:` with nothing after it tells curl not to send Name at
/// all, so it adds no header here.
fn parse_header(line: &str) -> Result<Option<(String, String)>, ImportError> {
    let invalid = || ImportError::new(Problem::InvalidHeader, line);
    let (name, value) = match line.split_once(':') {
        Some((name, value)) => (name.trim(), Some(value.trim())),
        None => (
            line.trim().strip_suffix(';').ok_or_else(invalid)?.trim(),
            None,
        ),
    };
    if name.is_empty() {
        return Err(invalid());
    }
    Ok(match value {
        Some("") => None,
        Some(value) => Some((name.to_string(), value.to_string())),
        None => Some((name.to_string(), String::new())),
    })
}

/// The data an option adds to the body.
fn data_value(option: &str, kind: DataKind, value: String) -> Result<String, ImportError> {
    match kind {
        DataKind::Raw => Ok(value),
        DataKind::UrlEncode => url_encode_data(option, &value),
        // `@-` is standard input, which a request can't name.
        // A bare `@` names no file.
        DataKind::Binary if value.len() > 1 && value.starts_with('@') && value != "@-" => {
            Ok(format!("< {}", &value[1..]))
        }
        DataKind::Plain | DataKind::Json | DataKind::Binary if value.starts_with('@') => {
            Err(ImportError::new(Problem::ReadsFile, option))
        }
        DataKind::Plain | DataKind::Json | DataKind::Binary => Ok(value),
    }
}

/// curl's `--data-urlencode` forms: `content` and `=content` send the content
/// encoded; `name=content` keeps `name=` and encodes the content. With no
/// `=`, an `@` means a file (`@file`, `name@file`), which is not read here.
fn url_encode_data(option: &str, value: &str) -> Result<String, ImportError> {
    match value.split_once('=') {
        Some(("", content)) => Ok(percent_encode(content)),
        Some((name, content)) => Ok(format!("{name}={}", percent_encode(content))),
        None if value.contains('@') => Err(ImportError::new(Problem::ReadsFile, option)),
        None => Ok(percent_encode(value)),
    }
}

/// Percent-encodes each UTF-8 byte except RFC 3986 unreserved characters, as
/// curl does (a space becomes `%20`, not `+`).
fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

const JSON_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "application/json"),
];

/// Folds headers into one map by [`headers::merge`]. `--json` adds its Content-Type and
/// Accept only where none was given, as curl does.
fn merge_headers(headers: Vec<(String, String)>, json: bool) -> HashMap<String, String> {
    let mut merged = crate::headers::merge(headers);
    for &(name, value) in JSON_HEADERS.iter().filter(|_| json) {
        if header_value(&merged, name).is_none() {
            merged.insert(name.to_string(), value.to_string());
        }
    }
    merged
}

fn header_value<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The body type follows the Content-Type curl would send: a JSON type is
/// RawJson; form-urlencoded, or none (curl's default for data), is FormData;
/// any other type is RawText.
fn request_body(content: Option<String>, headers: &HashMap<String, String>) -> RequestBody {
    let Some(content) = content else {
        return RequestBody {
            body_type: BodyType::None,
            content: None,
        };
    };
    let content_type = header_value(headers, "content-type").map(str::to_ascii_lowercase);
    let body_type = match content_type.as_deref() {
        None => BodyType::FormData,
        Some(t) if t.starts_with("application/x-www-form-urlencoded") => BodyType::FormData,
        Some(t) if t.contains("json") => BodyType::RawJson,
        Some(_) => BodyType::RawText,
    };
    RequestBody {
        body_type,
        content: Some(content),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn test_parse_curl_input() {
        let curl_string = r#"curl --request POST \
  --url https://localhost:8080/v1/login \
  --header 'accept: */*' \
  --header 'content-type: application/json' \
  --header 'cookie: token_a=.mock_token_a; token_b=mock_token_b' \
  --cookie 'token_a=.mock_token_a; token_b=mock_token_b' \
  --data '{
  "user_id": "MOCK-USER-ID-1234-5678",
  "customer_id": "MOCK_CUSTOMER_ID",
  "code": "MOCK_CODE"
}'"#;
        let res = parse_curl(curl_string);
        assert!(res.is_ok());
    }

    #[test]
    fn test_parse_user_curl() {
        let curl_string = r#"curl --url 'https://api.example.com/v1/users' \
  -X 'PUT' \
  -H 'accept: application/json' \
  -H 'accept-language: en-US,en;q=0.9' \
  -H 'authorization: Bearer' \
  -H 'content-type: application/json' \
  -b 'access_token=mock_access_token_jwt; refresh_token=mock_refresh_token_jwt; authStore={%22state%22:{%22token%22:%22mockToken%22}%2C%22version%22:0}' \
  -H 'origin: https://api.example.com' \
  -H 'priority: u=1, i' \
  -H 'referer: https://api.example.com/settings' \
  -H 'sec-ch-ua: "Not=A?Brand";v="99", "Google Chrome";v="151", "Chromium";v="151"' \
  -H 'sec-ch-ua-mobile: ?0' \
  -H 'sec-ch-ua-platform: "macOS"' \
  -H 'sec-fetch-dest: empty' \
  -H 'sec-fetch-mode: cors' \
  -H 'sec-fetch-site: same-origin' \
  -H 'user-agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36' \
  -H 'x-refresh-token;' \
  --data-raw '{"email":"[EMAIL_ADDRESS]","full_name":"John Doe","user_id":"MOCK-USER-ID-1234-5678","role":"admin"}' \
  --insecure"#;
        let res = parse_curl(curl_string);
        assert!(res.is_ok(), "parse_curl error: {:?}", res.err());
        let req = res.unwrap();
        assert_eq!(req.method, HttpMethod::PUT);
        assert_eq!(req.url, "https://api.example.com/v1/users");
        assert!(req.headers.contains_key("cookie") || req.headers.contains_key("Cookie"));
        assert!(
            req.headers.contains_key("x-refresh-token")
                || req.headers.contains_key("X-Refresh-Token")
        );
        assert!(req.body.content.is_some());
    }

    #[test]
    fn test_parse_curl_edge_cases() {
        let curl = r#"curl -X "PATCH" 'https://example.com/api' \
            --compressed \
            -s -v \
            --data-binary '{"key":"val"}' \
            -H custom-empty;"#;
        let res = parse_curl(curl);
        assert!(res.is_ok(), "edge case failed: {:?}", res.err());
        let req = res.unwrap();
        assert_eq!(req.method, HttpMethod::PATCH);
        assert!(req.headers.contains_key("custom-empty"));
    }

    #[test]
    fn text_without_curl_is_an_error_naming_the_input() {
        let err = parse_curl("wget https://example.com").unwrap_err();

        assert_eq!(
            err.to_string(),
            r#"import curl: no curl command in "wget https://example.com""#
        );
    }

    // --- Laws ---------------------------------------------------------------

    /// Quotes `arg` for a POSIX shell with single quotes.
    fn single_quoted(arg: &str) -> String {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }

    /// Quotes `arg` for a POSIX shell with double quotes.
    fn double_quoted(arg: &str) -> String {
        let mut quoted = String::from('"');
        for c in arg.chars() {
            if matches!(c, '\\' | '"' | '$' | '`') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }

    /// Text dense in what makes splitting hard: quotes of every kind,
    /// backslashes, `$`, shell operators, option-like dashes and newlines.
    fn tricky_text() -> impl Strategy<Value = String> {
        let tricky = prop::sample::select(vec![
            ' ', '\'', '"', '\\', '$', '`', '‘', '’', '“', '”', '\n', '|', ';', '&', '>', '-', 'b',
            's', 'é',
        ]);
        prop::collection::vec(prop_oneof![tricky, any::<char>()], 0..24)
            .prop_map(|chars| chars.into_iter().collect())
    }

    /// Decodes `%XX` escapes; the inverse of `percent_encode`.
    fn percent_decode(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut decoded = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                decoded.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(decoded).unwrap()
    }

    proptest! {
        #[test]
        fn single_quoted_arguments_split_back_unchanged(
            args in prop::collection::vec(tricky_text(), 0..6),
            separator in prop::sample::select(vec![" ", "\t", " \\\n  ", "\\\r\n ", " \\\n\\\n "]),
        ) {
            // Separators include line continuations, as in multi-line pastes. A
            // continuation alone joins words, as in a shell, so each also has whitespace.
            let command: Vec<String> = args.iter().map(|a| single_quoted(a)).collect();
            prop_assert_eq!(split_args(&command.join(separator)).unwrap(), args);
        }

        #[test]
        fn double_quoted_arguments_split_back_unchanged(args in prop::collection::vec(tricky_text(), 0..6)) {
            let command: Vec<String> = args.iter().map(|a| double_quoted(a)).collect();
            prop_assert_eq!(split_args(&command.join(" ")).unwrap(), args);
        }

        /// The reported bug: flag-like text inside a quoted body (` -s `,
        /// `-b `, `--compressed`) must reach the body untouched.
        #[test]
        fn a_quoted_body_is_imported_exactly(body in tricky_text()) {
            let curl = format!("curl https://example.com/x --data-raw {}", single_quoted(&body));
            let req = parse_curl(&curl).unwrap();
            prop_assert_eq!(req.body.content, Some(body));
            prop_assert_eq!(req.url, "https://example.com/x");
            prop_assert_eq!(req.method, HttpMethod::POST);
        }

        #[test]
        fn a_quoted_url_is_imported_exactly(path in tricky_text()) {
            let url = format!("https://example.com/{path}");
            let req = parse_curl(&format!("curl {}", double_quoted(&url))).unwrap();
            prop_assert_eq!(req.url, url);
        }

        /// Whatever is pasted, import answers with a request or an error, never a panic.
        #[test]
        fn any_pasted_text_imports_or_errors_without_panicking(
            prefix in prop::sample::select(vec!["", "$ ", "pasted: ", "curl"]),
            fragments in prop::collection::vec(prop_oneof![
                prop::sample::select(vec![
                    "-X ", "-H ", "-d ", "-b ", "-u ", "-G ", "-I ", "--json ", "--url ",
                    "--data-urlencode ", "-sSL ", "-XPOST ", "$'", "\\\n", "'", "\"", "‘", "“",
                    "https://e.com ", "| jq ", "; ", "@f ", "x: y ", "a=1 ",
                ]).prop_map(str::to_string),
                "\\PC{0,8}",
            ], 0..12),
        ) {
            let pasted = format!("{prefix} curl {}", fragments.concat());
            let _ = parse_curl(&pasted);
        }

        #[test]
        fn percent_encoding_round_trips_and_uses_only_safe_bytes(text in tricky_text()) {
            let encoded = percent_encode(&text);
            prop_assert!(encoded.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)));
            prop_assert_eq!(percent_decode(&encoded), text);
        }
    }

    // --- The review's findings ----------------------------------------------

    #[test]
    fn capital_i_is_head_not_a_stripped_flag() {
        let req = parse_curl("curl -I https://example.com").unwrap();
        assert_eq!(req.method, HttpMethod::HEAD);
        assert_eq!(req.url, "https://example.com");
    }

    #[test]
    fn capital_v_is_not_mistaken_for_verbose() {
        // curl's -V is --version; it is not a request option.
        let err = parse_curl("curl -V https://example.com").unwrap_err();
        assert_eq!(err, ImportError::new(Problem::UnknownOption, "-V"));
    }

    #[test]
    fn flag_like_text_in_a_body_is_left_alone() {
        let req =
            parse_curl(r#"curl https://e.com -d 'see -s and -b cookies --compressed'"#).unwrap();
        assert_eq!(
            req.body.content.as_deref(),
            Some("see -s and -b cookies --compressed")
        );
        assert!(!req.headers.contains_key("Cookie"));
    }

    #[test]
    fn data_urlencode_encodes_the_content() {
        let req = parse_curl(
            "curl https://e.com --data-urlencode 'q=a b&c' --data-urlencode '=x/y' --data-urlencode 'é'",
        )
        .unwrap();
        assert_eq!(
            req.body.content.as_deref(),
            Some("q=a%20b%26c&x%2Fy&%C3%A9")
        );
        assert_eq!(req.body.body_type, BodyType::FormData);
    }

    #[test]
    fn every_method_imports_as_itself() {
        for (name, method) in METHODS {
            let req = parse_curl(&format!("curl -X {name} https://e.com")).unwrap();
            assert_eq!(&req.method, method, "-X {name}");
        }
        assert_eq!(
            parse_curl("curl -X options https://e.com").unwrap().method,
            HttpMethod::OPTIONS
        );
    }

    #[test]
    fn an_unknown_method_is_an_error_not_get() {
        let err = parse_curl("curl -X PURGE https://e.com").unwrap_err();
        assert_eq!(err, ImportError::new(Problem::UnknownMethod, "PURGE"));
    }

    // --- curl's own rules ---------------------------------------------------

    #[test]
    fn method_defaults_follow_curl() {
        let method = |curl: &str| parse_curl(curl).unwrap().method;
        assert_eq!(method("curl https://e.com"), HttpMethod::GET);
        assert_eq!(method("curl https://e.com -d a=1"), HttpMethod::POST);
        assert_eq!(method("curl -X PUT https://e.com -d a=1"), HttpMethod::PUT);
        assert_eq!(method("curl -G https://e.com -d a=1"), HttpMethod::GET);
    }

    #[test]
    fn get_moves_data_into_the_query() {
        let req = parse_curl("curl -G 'https://e.com/s?x=1' -d q=rust -d page=2").unwrap();
        assert_eq!(req.url, "https://e.com/s?x=1&q=rust&page=2");
        assert_eq!(req.body.body_type, BodyType::None);
        assert_eq!(req.body.content, None);
    }

    #[test]
    fn body_type_follows_content_type() {
        let body_type = |curl: &str| parse_curl(curl).unwrap().body.body_type;
        assert_eq!(body_type("curl https://e.com -d a=1"), BodyType::FormData);
        assert_eq!(
            body_type("curl https://e.com -H 'Content-Type: application/json' -d '{}'"),
            BodyType::RawJson
        );
        assert_eq!(
            body_type("curl https://e.com -H 'content-type: application/xml' -d '<a/>'"),
            BodyType::RawText
        );
        assert_eq!(
            body_type("curl https://e.com --json '{}'"),
            BodyType::RawJson
        );
        assert_eq!(
            body_type(
                "curl https://e.com -H 'Content-Type: application/x-www-form-urlencoded; charset=utf-8' -d a=1"
            ),
            BodyType::FormData
        );
    }

    #[test]
    fn a_following_command_after_and_and_is_not_part_of_curl() {
        let req = parse_curl("curl https://e.com/a && echo done").unwrap();
        assert_eq!(req.url, "https://e.com/a");
        // A single `&` inside a word is text, not an operator.
        assert_eq!(
            parse_curl("curl https://e.com/?a=1&b=2").unwrap().url,
            "https://e.com/?a=1&b=2"
        );
    }

    #[test]
    fn a_line_continuation_inside_double_quotes_joins_the_lines() {
        assert_eq!(split_args("\"ab\\\ncd\""), Ok(vec!["abcd".to_string()]));
    }

    #[test]
    fn a_lone_dash_is_an_argument_not_an_option() {
        // As in curl, `-` alone is not an option; here it is taken as the URL.
        assert_eq!(parse_curl("curl -").unwrap().url, "-");
    }

    #[test]
    fn json_adds_its_headers_unless_given() {
        let req = parse_curl("curl https://e.com --json '{}' -H 'Accept: text/plain'").unwrap();
        assert_eq!(
            req.headers.get("Content-Type").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(
            req.headers.get("Accept").map(String::as_str),
            Some("text/plain")
        );
    }

    #[test]
    fn repeated_headers_are_merged() {
        let req = parse_curl(
            "curl https://e.com -H 'cookie: a=1' -b 'b=2' -H 'X-Tag: one' -H 'x-tag: two'",
        )
        .unwrap();
        assert_eq!(
            req.headers.get("cookie").map(String::as_str),
            Some("a=1; b=2")
        );
        assert_eq!(
            req.headers.get("X-Tag").map(String::as_str),
            Some("one, two")
        );
    }

    #[test]
    fn header_forms_follow_curl() {
        let req = parse_curl("curl https://e.com -H 'X-Empty;' -H 'X-Removed:'").unwrap();
        assert_eq!(req.headers.get("X-Empty").map(String::as_str), Some(""));
        assert!(!req.headers.contains_key("X-Removed"));
        assert_eq!(
            parse_curl("curl https://e.com -H nonsense").unwrap_err(),
            ImportError::new(Problem::InvalidHeader, "nonsense")
        );
    }

    #[test]
    fn user_becomes_basic_auth_and_agent_and_referer_become_headers() {
        let req = parse_curl("curl -u alice:s3cret -A bot/1 -e https://from.example https://e.com")
            .unwrap();
        assert_eq!(
            req.headers.get("Authorization").map(String::as_str),
            Some("Basic YWxpY2U6czNjcmV0")
        );
        assert_eq!(
            req.headers.get("User-Agent").map(String::as_str),
            Some("bot/1")
        );
        assert_eq!(
            req.headers.get("Referer").map(String::as_str),
            Some("https://from.example")
        );
    }

    #[test]
    fn short_options_combine_and_take_attached_values() {
        let req = parse_curl("curl -sSL -XDELETE -HAccept:text/plain https://e.com").unwrap();
        assert_eq!(req.method, HttpMethod::DELETE);
        assert_eq!(
            req.headers.get("Accept").map(String::as_str),
            Some("text/plain")
        );
    }

    #[test]
    fn ansi_c_quotes_from_copy_as_curl_are_decoded() {
        let req = parse_curl(r#"curl https://e.com --data-raw $'{"a":"it\'s\né"}'"#).unwrap();
        assert_eq!(req.body.content.as_deref(), Some("{\"a\":\"it's\né\"}"));
    }

    #[test]
    fn curly_quotes_pasted_from_chat_work_as_quotes() {
        let req = parse_curl("curl ‘https://e.com/a b’ -H “X-A: 1”").unwrap();
        assert_eq!(req.url, "https://e.com/a b");
        assert_eq!(req.headers.get("X-A").map(String::as_str), Some("1"));
    }

    #[test]
    fn prompt_before_and_pipe_after_the_command_are_skipped() {
        let req = parse_curl("$ curl https://e.com/data | jq .").unwrap();
        assert_eq!(req.url, "https://e.com/data");
    }

    #[test]
    fn a_word_containing_curl_is_not_the_command() {
        let req = parse_curl("curly braces aside: curl https://e.com").unwrap();
        assert_eq!(req.url, "https://e.com");
    }

    // --- Errors name their input ------------------------------------------

    #[test]
    fn an_unterminated_quote_is_an_error_naming_what_followed_it() {
        assert_eq!(
            parse_curl("curl 'http://a").unwrap_err().to_string(),
            r#"import curl: unterminated ' quote before "http://a""#
        );
    }

    #[test]
    fn data_binary_from_a_file_is_a_body_naming_that_file() {
        let req = parse_curl("curl https://e.com --data-binary @'my photo.jpg'").unwrap();
        assert_eq!(req.body.content.as_deref(), Some("< my photo.jpg"));
    }

    #[test]
    fn files_forms_and_uploads_are_errors_not_dropped() {
        let cases = [
            ("curl https://e.com -d @body.json", Problem::ReadsFile, "-d"),
            (
                "curl https://e.com --data-binary @-",
                Problem::ReadsFile,
                "--data-binary",
            ),
            (
                "curl https://e.com --data-binary @",
                Problem::ReadsFile,
                "--data-binary",
            ),
            (
                "curl https://e.com --data-urlencode name@file",
                Problem::ReadsFile,
                "--data-urlencode",
            ),
            (
                "curl https://e.com -b cookies.txt",
                Problem::ReadsFile,
                "-b",
            ),
            ("curl https://e.com -F a=1", Problem::MultipartForm, "-F"),
            ("curl https://e.com -T up.bin", Problem::UploadsFile, "-T"),
            ("curl -x http://proxy https://e.com", Problem::Proxy, "-x"),
            (
                "curl -u alice https://e.com",
                Problem::PromptsForPassword,
                "-u",
            ),
        ];
        for (curl, problem, option) in cases {
            assert_eq!(
                parse_curl(curl).unwrap_err(),
                ImportError::new(problem, option),
                "{curl}"
            );
        }
    }

    #[test]
    fn data_raw_sends_an_at_sign_as_text() {
        let req = parse_curl("curl https://e.com --data-raw @handle").unwrap();
        assert_eq!(req.body.content.as_deref(), Some("@handle"));
    }

    #[test]
    fn url_problems_are_errors() {
        assert_eq!(
            parse_curl("curl -s").unwrap_err(),
            ImportError::new(Problem::NoUrl, "curl -s")
        );
        assert_eq!(
            parse_curl("curl https://a https://b").unwrap_err(),
            ImportError::new(Problem::ExtraUrl, "https://b")
        );
        assert_eq!(
            parse_curl("curl https://e.com -H").unwrap_err(),
            ImportError::new(Problem::MissingValue, "-H")
        );
        assert_eq!(
            parse_curl("curl --frobnicate https://e.com").unwrap_err(),
            ImportError::new(Problem::UnknownOption, "--frobnicate")
        );
    }

    #[test]
    fn ansi_c_numeric_escapes_decode_like_bash() {
        let cases = [
            (r"$'\x41\x4a'", "AJ"),
            (r"$'\101'", "A"),
            (r"$'\0101'", "\u{8}1"),
            (r"$'é\U0001F600'", "é😀"),
            (r"$'\uD800'", "\u{FFFD}"),
            (r"$'\xZZ'", r"\xZZ"),
            (r"$'\q'", r"\q"),
            (r"$'\''", "'"),
        ];
        for (quoted, decoded) in cases {
            assert_eq!(
                split_args(quoted),
                Ok(vec![decoded.to_string()]),
                "{quoted}"
            );
        }
    }

    #[test]
    fn a_header_with_no_name_is_invalid() {
        assert_eq!(
            parse_curl("curl https://e.com -H ': value'").unwrap_err(),
            ImportError::new(Problem::InvalidHeader, ": value")
        );
        assert_eq!(
            parse_curl("curl https://e.com -H ';'").unwrap_err(),
            ImportError::new(Problem::InvalidHeader, ";")
        );
    }

    #[test]
    fn every_problem_has_its_own_message() {
        // MESSAGES is indexed by declaration order; the last variant must be its last entry.
        assert_eq!(Problem::ExtraUrl as usize, MESSAGES.len() - 1);
        let unique: std::collections::HashSet<_> = MESSAGES.iter().collect();
        assert_eq!(unique.len(), MESSAGES.len());
        assert_eq!(
            ImportError::new(Problem::UnknownOption, "-V").to_string(),
            r#"import curl: unknown option "-V""#
        );
    }
}
