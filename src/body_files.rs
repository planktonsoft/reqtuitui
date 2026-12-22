//! Request bodies that name files, as JetBrains HTTP Client and VS Code REST Client write
//! them.
//!
//! The rule: a body line `< path` stands for the bytes of that file, sent exactly as they
//! are; a line `<@ path` stands for the text of that file, with `{{variables}}` filled in
//! like the rest of the body. A relative path is relative to the folder of the request's
//! `.http` file. A multipart body's lines end in CRLF, as RFC 2046 asks, whatever line ends
//! the file was written with; any other body keeps its own.

use std::fmt;

use crate::models::ApiRequest;

/// What a body line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line<'a> {
    /// Text, sent as written.
    Text(&'a str),
    /// `< path`: the file's bytes, as they are.
    Raw(&'a str),
    /// `<@ path`: the file's text, filled in like the body.
    Filled(&'a str),
}

/// The markers that make a line name a file, and whether its text is filled in; longest
/// first, so `<@` is not read as `<`.
const MARKERS: [(&str, bool); 2] = [("<@ ", true), ("< ", false)];

/// What the body line `text` is. A marker with no path after it is text.
pub fn line(text: &str) -> Line<'_> {
    MARKERS
        .iter()
        .find_map(|(marker, filled)| {
            let path = text.strip_prefix(marker)?.trim();
            match (path.is_empty(), filled) {
                (true, _) => None,
                (false, true) => Some(Line::Filled(path)),
                (false, false) => Some(Line::Raw(path)),
            }
        })
        .unwrap_or(Line::Text(text))
}

/// The lines of `body`, without their `\n`.
fn lines(body: &str) -> impl Iterator<Item = &str> {
    body.split('\n')
}

/// Whether a line of `body` names a file.
pub fn has_files(body: &str) -> bool {
    lines(body).any(|l| line(l) != Line::Text(l))
}

/// Whether a line of `body` names a file to fill in (`<@`).
pub fn has_filled(body: &str) -> bool {
    lines(body).any(|l| matches!(line(l), Line::Filled(_)))
}

/// The folder a request's relative file paths start from: the folder of the file in its id
/// (`file#place`), under `root`; `root` itself for a request read from no file.
pub fn dir_of(id: &str, root: &str) -> String {
    let dir = id
        .rsplit_once('#')
        .and_then(|(file, _)| file.rfind(['/', '\\']).map(|end| &file[..end]))
        .unwrap_or("");
    join(root, dir)
}

/// `path` under `dir`, joined with `/` (which Windows reads too); `path` as is when it is
/// absolute or `dir` is empty. A leading `./` goes, so the path reads as a person writes it.
fn join(dir: &str, path: &str) -> String {
    let path = path.strip_prefix("./").unwrap_or(path);
    let absolute = path.starts_with(['/', '\\']) || std::path::Path::new(path).is_absolute();
    match (path.is_empty(), dir.is_empty() || absolute) {
        (true, _) => dir.to_string(),
        (false, true) => path.to_string(),
        (false, false) => format!("{}/{path}", dir.trim_end_matches(['/', '\\'])),
    }
}

/// `body` with each relative file path made relative to the working directory instead of
/// to `dir`, its file's folder, so whatever reads it later (the engine, a pasted curl
/// command) finds the same file. Text lines are untouched.
pub fn rebased(body: &str, dir: &str) -> String {
    lines(body)
        .map(|text| match line(text) {
            Line::Text(_) => text.to_string(),
            Line::Raw(path) => format!("< {}", join(dir, path)),
            Line::Filled(path) => format!("<@ {}", join(dir, path)),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `request` with its body's relative file paths made relative to the working directory,
/// from the folder of its own file under `root` (see [`dir_of`] and [`rebased`]).
pub fn rebase_request(mut request: ApiRequest, root: &str) -> ApiRequest {
    let dir = dir_of(&request.id, root);
    request.body.content = request.body.content.map(|body| rebased(&body, &dir));
    request
}

/// A file a body names could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    pub path: String,
    pub why: String,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "body file \"{}\": {}", self.path, self.why)
    }
}

impl std::error::Error for FileError {}

/// `body` with each `<@ path` line replaced by the text `read` gives for `path`, so the
/// variables in it are filled in with the rest of the body; or the first file `read`
/// fails on. `< path` lines stay: their bytes go out unfilled.
pub fn inlined(
    body: &str,
    mut read: impl FnMut(&str) -> Result<String, String>,
) -> Result<String, FileError> {
    let mut out = Vec::new();
    for text in lines(body) {
        out.push(match line(text) {
            Line::Filled(path) => read(path).map_err(|why| failed(path, why))?,
            _ => text.to_string(),
        });
    }
    Ok(out.join("\n"))
}

fn failed(path: &str, why: String) -> FileError {
    FileError {
        path: path.to_string(),
        why,
    }
}

/// Whether a `Content-Type` value is a multipart one, whose lines must end in CRLF.
pub fn is_multipart(content_type: &str) -> bool {
    content_type
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("multipart/")
}

/// The bytes sent for `body`: its lines, each file line replaced by the bytes `read` gives
/// for its path, joined by CRLF when the body is `multipart` and by `\n` otherwise; or the
/// first file `read` fails on.
pub fn assembled(
    body: &str,
    multipart: bool,
    mut read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, FileError> {
    let separator: &[u8] = if multipart { b"\r\n" } else { b"\n" };
    let mut out = Vec::new();
    for (i, text) in lines(body).enumerate() {
        if i > 0 {
            out.extend_from_slice(separator);
        }
        match line(text) {
            Line::Text(_) if multipart => {
                out.extend_from_slice(text.strip_suffix('\r').unwrap_or(text).as_bytes())
            }
            Line::Text(_) => out.extend_from_slice(text.as_bytes()),
            Line::Raw(path) | Line::Filled(path) => {
                out.extend(read(path).map_err(|why| failed(path, why))?)
            }
        }
    }
    Ok(out)
}

/// The path of the file a body is, when its only line (trailing blank lines aside) is a
/// `< path` line: such a body goes out as that file, so a command can just name it.
pub fn single_file(body: &str) -> Option<&str> {
    let mut written = lines(body.trim_end());
    match (written.next().map(line), written.next()) {
        (Some(Line::Raw(path)), None) => Some(path),
        _ => None,
    }
}

// -----------------------------------------
// Multipart fields, for commands that build the body themselves
// -----------------------------------------

/// A field of a `multipart/form-data` body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    /// A field whose value is text.
    Text { name: String, value: String },
    /// A field whose value is a file, with the file name and type it is sent under.
    File {
        name: String,
        path: String,
        filename: Option<String>,
        content_type: Option<String>,
    },
}

/// The fields of the multipart body `body` sent with `content_type`, when each part is a
/// `form-data` part holding text or one `< path` line; none for any other body, which a
/// command then sends as written.
pub fn form_fields(body: &str, content_type: &str) -> Option<Vec<Field>> {
    let boundary = parameter(content_type, "boundary")?;
    let delimiter = format!("--{boundary}");
    let mut parts = vec![];
    let mut current: Option<Vec<&str>> = None;
    for text in lines(body).map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if text.trim_end() == delimiter || text.trim_end() == format!("{delimiter}--") {
            parts.extend(current.take());
            current = (text.trim_end() == delimiter).then(Vec::new);
        } else if let Some(part) = current.as_mut() {
            part.push(text);
        }
    }
    let fields: Option<Vec<Field>> = parts.iter().map(|p| field(p)).collect();
    fields.filter(|f| !f.is_empty())
}

/// The field one part's lines (`headers`, a blank line, the value) hold.
fn field(part: &[&str]) -> Option<Field> {
    let blank = part.iter().position(|l| l.is_empty())?;
    let (headers, value) = (&part[..blank], &part[blank + 1..]);
    let header = |name: &str| {
        headers.iter().find_map(|h| {
            let (n, v) = h.split_once(':')?;
            n.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    };
    let disposition = header("content-disposition")?;
    let name = parameter(disposition, "name")?;
    let filename = parameter(disposition, "filename");
    let content_type = header("content-type").map(str::to_string);
    match value.iter().map(|l| line(l)).collect::<Vec<_>>().as_slice() {
        [Line::Raw(path)] => Some(Field::File {
            name,
            path: path.to_string(),
            filename,
            content_type,
        }),
        lines if lines.iter().all(|l| matches!(l, Line::Text(_))) => {
            (filename.is_none() && content_type.is_none()).then(|| Field::Text {
                name,
                value: value.join("\n"),
            })
        }
        _ => None,
    }
}

/// The value of the parameter `name` in a header value such as
/// `form-data; name="photo"`, without its quotes.
fn parameter(header: &str, name: &str) -> Option<String> {
    header.split(';').skip(1).find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().trim_matches('"').to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashMap;

    fn files(pairs: &[(&str, &[u8])]) -> HashMap<String, Vec<u8>> {
        pairs
            .iter()
            .map(|(p, b)| (p.to_string(), b.to_vec()))
            .collect()
    }

    fn reader(files: &HashMap<String, Vec<u8>>) -> impl FnMut(&str) -> Result<Vec<u8>, String> {
        move |path| files.get(path).cloned().ok_or_else(|| "not found".into())
    }

    #[test]
    fn a_line_names_a_file_with_its_marker_and_a_path() {
        let cases = [
            ("< ./a.json", Line::Raw("./a.json")),
            ("<@ ./a.json ", Line::Filled("./a.json")),
            ("<  b.bin\r", Line::Raw("b.bin")),
            ("< ", Line::Text("< ")),
            ("<@", Line::Text("<@")),
            ("<a", Line::Text("<a")),
            (" < a", Line::Text(" < a")),
            ("{\"a\": 1}", Line::Text("{\"a\": 1}")),
        ];
        for (text, want) in cases {
            assert_eq!(line(text), want, "{text:?}");
        }
        assert!(has_files("a\n< x") && !has_files("a\n<x"));
        assert!(has_filled("<@ x") && !has_filled("< x"));
    }

    #[test]
    fn paths_start_from_the_folder_of_the_requests_file() {
        assert_eq!(dir_of("api/users.http#2", "http"), "http/api");
        assert_eq!(dir_of("users.http#0", "http"), "http");
        assert_eq!(dir_of("api\\users.http#0", ""), "api");
        assert_eq!(dir_of("a/b/c.http#1", ""), "a/b");
        assert_eq!(dir_of("new-request-7", "http"), "http");
        let body = "{\n< ./photo.jpg\n<@ order.json\n< /abs/x\n}";
        assert_eq!(
            rebased(body, "http/api"),
            "{\n< http/api/photo.jpg\n<@ http/api/order.json\n< /abs/x\n}"
        );
        assert_eq!(rebased("< ./x", ""), "< x");
        // A path from the root of a drive, as Windows writes it, is not under the folder.
        assert_eq!(rebased("< \\share\\x", "d"), "< \\share\\x");
    }

    #[test]
    fn filled_files_are_inlined_and_raw_ones_kept() {
        let body = "a\n<@ t.json\n< b.bin\nz";
        let read = |p: &str| match p {
            "t.json" => Ok("{\"u\": \"{{user}}\"}".to_string()),
            _ => Err("no".to_string()),
        };
        assert_eq!(
            inlined(body, read).unwrap(),
            "a\n{\"u\": \"{{user}}\"}\n< b.bin\nz"
        );
        let error = inlined("<@ gone.json", |_| Err("No such file".into())).unwrap_err();
        assert_eq!(error.to_string(), "body file \"gone.json\": No such file");
    }

    #[test]
    fn file_bytes_go_out_as_they_are_and_multipart_lines_end_in_crlf() {
        let files = files(&[("p.bin", &[0, 255, b'\n', 1])]);
        let body = "--X\r\nContent-Disposition: form-data; name=\"p\"\n\n< p.bin\n--X--";
        assert_eq!(
            assembled(body, true, reader(&files)).unwrap(),
            b"--X\r\nContent-Disposition: form-data; name=\"p\"\r\n\r\n\x00\xff\n\x01\r\n--X--"
        );
        assert_eq!(
            assembled("a\r\n< p.bin", false, reader(&files)).unwrap(),
            b"a\r\n\x00\xff\n\x01"
        );
        let error = assembled("< gone", false, reader(&files)).unwrap_err();
        assert_eq!(error.path, "gone");
    }

    #[test]
    fn a_body_that_is_one_file_line_is_that_file() {
        assert_eq!(single_file("< ./b.json\n\n"), Some("./b.json"));
        assert_eq!(single_file("< a\n< b"), None);
        assert_eq!(single_file("<@ a"), None);
        assert_eq!(single_file("x\n< a"), None);
    }

    const UPLOAD: &str = "--X\nContent-Disposition: form-data; name=\"title\"\n\nHoliday\nby the sea\n--X\nContent-Disposition: form-data; name=\"photo\"; filename=\"beach.jpg\"\nContent-Type: image/jpeg\n\n< ./beach.jpg\n--X--\n";

    #[test]
    fn a_multipart_body_reads_as_its_fields() {
        let fields = form_fields(UPLOAD, "multipart/form-data; boundary=\"X\"").unwrap();
        assert_eq!(
            fields,
            [
                Field::Text {
                    name: "title".into(),
                    value: "Holiday\nby the sea".into()
                },
                Field::File {
                    name: "photo".into(),
                    path: "./beach.jpg".into(),
                    filename: Some("beach.jpg".into()),
                    content_type: Some("image/jpeg".into()),
                },
            ]
        );
    }

    #[test]
    fn a_multipart_body_no_command_can_build_has_no_fields() {
        let ct = "multipart/form-data; boundary=X";
        let cases = [
            ("no boundary", UPLOAD, "multipart/form-data"),
            ("no parts", "--X--", ct),
            (
                "no blank line",
                "--X\nContent-Disposition: form-data; name=a\n--X--",
                ct,
            ),
            (
                "no disposition",
                "--X\nContent-Type: text/plain\n\nv\n--X--",
                ct,
            ),
            (
                "no name",
                "--X\nContent-Disposition: form-data\n\nv\n--X--",
                ct,
            ),
            (
                "text and a file",
                "--X\nContent-Disposition: form-data; name=a\n\nv\n< f\n--X--",
                ct,
            ),
            (
                "text with a type",
                "--X\nContent-Disposition: form-data; name=a\nContent-Type: text/csv\n\nv\n--X--",
                ct,
            ),
        ];
        for (label, body, content_type) in cases {
            assert_eq!(form_fields(body, content_type), None, "{label}");
        }
        assert!(is_multipart(" Multipart/mixed; boundary=b") && !is_multipart("text/plain"));
    }

    proptest! {
        /// A body without file lines goes out byte for byte, unless multipart, which only
        /// changes its line ends.
        #[test]
        fn a_body_without_files_is_sent_as_written(body in "[a-z<@ \r\n]{0,40}") {
            prop_assume!(!has_files(&body));
            let plain = assembled(&body, false, |_| Err("no".into())).unwrap();
            prop_assert_eq!(&plain, body.as_bytes());
            let multipart = assembled(&body, true, |_| Err("no".into())).unwrap();
            let crlf: Vec<&str> = body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
            prop_assert_eq!(multipart, crlf.join("\r\n").into_bytes());
        }

        /// Rebasing only changes file lines, and rebasing onto no folder only drops `./`.
        #[test]
        fn rebasing_keeps_the_text_lines(body in "([a-z ]{0,6}|< (\\./)?[a-z]{1,4}|<@ [a-z]{1,4})(\n([a-z ]{0,6}|< (\\./)?[a-z]{1,4}))*") {
            let moved = rebased(&body, "d");
            prop_assert_eq!(moved.lines().count(), body.lines().count());
            for (before, after) in body.split('\n').zip(moved.split('\n')) {
                match line(before) {
                    Line::Text(_) => prop_assert_eq!(before, after),
                    Line::Raw(p) | Line::Filled(p) => {
                        let want = format!("d/{}", p.trim_start_matches("./"));
                        prop_assert!(after.ends_with(&want), "{} {}", after, want);
                    }
                }
            }
            prop_assert!(!rebased(&body, "").contains("./"));
        }
    }
}
