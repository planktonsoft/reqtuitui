//! A URL's query string, read and written as one `name=value` line per parameter.
//!
//! The URL is the one place a request keeps its query; the Params pane only shows it as
//! lines and writes the lines back. A line is decoded so it reads plainly (`q=hello world`)
//! and percent-encoded on its way into the URL (`q=hello%20world`), in the
//! `application/x-www-form-urlencoded` reading servers use: `+` in a URL reads as a space.
//! A `{{variable}}` is never encoded or decoded, so it still fills in when the request is
//! sent. Order and repeated names are kept.

use regex::Regex;
use std::sync::LazyLock;

/// Characters a query keeps as they are: RFC 3986's unreserved ones and the delimiters that
/// mean nothing special inside one parameter. `&`, `=`, `+`, `#` and `%` are left out: they
/// would split a parameter, end the query, or read as a space or an escape.
fn kept(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~!$'()*,/:;?@".contains(c)
}

/// The query's parameters as lines: `name=value`, or `name` for one written without `=`.
pub fn lines(url: &str) -> Vec<String> {
    let Some(query) = parts(url).query else {
        return vec![];
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) => format!("{}={}", decode(name), decode(value)),
            None => decode(pair),
        })
        .collect()
}

/// `url` with its query made from `lines`, its address and `#fragment` kept. Empty lines
/// are left out; with none left, the URL has no `?`.
pub fn with_lines(url: &str, lines: &[String]) -> String {
    let parts = parts(url);
    let pairs: Vec<String> = lines
        .iter()
        .filter(|line| !line.is_empty())
        .map(|line| match line.split_once('=') {
            Some((name, value)) => format!("{}={}", encode(name), encode(value)),
            None => encode(line),
        })
        .collect();
    if pairs.is_empty() {
        format!("{}{}", parts.address, parts.fragment)
    } else {
        format!("{}?{}{}", parts.address, pairs.join("&"), parts.fragment)
    }
}

/// What to bring up to date after one edit, given each side before and after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sync {
    /// The URL changed, so the Params pane shows these lines.
    Params(Vec<String>),
    /// The params changed, so the URL becomes this.
    Url(String),
    None,
}

/// Which side follows which after an edit: a changed URL rewrites the params; otherwise
/// changed params rewrite the URL's query. The URL wins when both changed, as when another
/// request is selected, because it is what is stored. Moving the cursor changes neither, so
/// a URL typed by hand keeps its own encoding until its params are edited.
pub fn sync(url: (&str, &str), params: (&[String], &[String])) -> Sync {
    let (url_before, url_after) = url;
    let (params_before, params_after) = params;
    if url_before != url_after {
        Sync::Params(lines(url_after))
    } else if params_before != params_after {
        Sync::Url(with_lines(url_after, params_after))
    } else {
        Sync::None
    }
}

/// A URL cut at its query: what comes before `?`, the query, and the `#fragment` (with its
/// `#`, or empty).
struct Parts<'u> {
    address: &'u str,
    query: Option<&'u str>,
    fragment: &'u str,
}

/// `url` cut at its query; the `#` is looked for first, as a `?` after it is the fragment's.
fn parts(url: &str) -> Parts<'_> {
    let (rest, fragment) = url.find('#').map_or((url, ""), |at| url.split_at(at));
    match rest.split_once('?') {
        Some((address, query)) => Parts {
            address,
            query: Some(query),
            fragment,
        },
        None => Parts {
            address: rest,
            query: None,
            fragment,
        },
    }
}

/// `text` cut into plain text and `{{variable}}` pieces, the latter `true`. A variable holds
/// none of `{}&=#`, so the query splits around it, never inside it.
fn pieces(text: &str) -> Vec<(&str, bool)> {
    static VARIABLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{\{[^{}&=#]*\}\}").expect("the variable pattern is valid"));
    let mut out = vec![];
    let mut at = 0;
    for found in VARIABLE.find_iter(text) {
        out.push((&text[at..found.start()], false));
        out.push((found.as_str(), true));
        at = found.end();
    }
    out.push((&text[at..], false));
    out
}

/// `text` percent-encoded for a query, its variables kept.
fn encode(text: &str) -> String {
    pieces(text)
        .into_iter()
        .map(|(piece, variable)| {
            if variable {
                piece.to_string()
            } else {
                piece.chars().map(encode_char).collect()
            }
        })
        .collect()
}

/// `c` as a query writes it: kept as it is, or as the `%XX` escapes of its UTF-8 bytes.
fn encode_char(c: char) -> String {
    if kept(c) {
        c.to_string()
    } else {
        c.encode_utf8(&mut [0; 4])
            .bytes()
            .map(|byte| format!("%{byte:02X}"))
            .collect()
    }
}

/// `text` from a query decoded, its variables kept. A piece that does not decode to UTF-8
/// is shown as written, so nothing is lost from view.
fn decode(text: &str) -> String {
    pieces(text)
        .into_iter()
        .map(|(piece, variable)| {
            if variable {
                piece.to_string()
            } else {
                String::from_utf8(decode_bytes(piece)).unwrap_or_else(|_| piece.to_string())
            }
        })
        .collect()
}

/// The bytes `piece` stands for, with `%XX` escapes and `+` read; a bad escape stays as written.
fn decode_bytes(piece: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(piece.len());
    let mut rest = piece.as_bytes();
    // Each step takes at least one byte off `rest`, so the loop always ends.
    while let Some((&first, tail)) = rest.split_first() {
        let (byte, next) = match (first, escaped(rest)) {
            (b'%', Some(byte)) => (byte, &rest[3..]),
            (b'+', _) => (b' ', tail),
            _ => (first, tail),
        };
        out.push(byte);
        rest = next;
    }
    out
}

/// The byte a `%XX` escape at the start of `bytes` stands for; `None` if it isn't one.
fn escaped(bytes: &[u8]) -> Option<u8> {
    let hex = std::str::from_utf8(bytes.get(1..3)?).ok()?;
    u8::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_query_reads_as_decoded_lines_in_order_with_repeats() {
        assert_eq!(
            lines("https://h/p?q=hello%20world&tag=a&tag=b+c&flag&empty=#top"),
            strings(&["q=hello world", "tag=a", "tag=b c", "flag", "empty="])
        );
    }

    #[test]
    fn a_url_without_a_query_has_no_lines() {
        assert!(lines("https://h/p").is_empty());
        assert!(
            lines("https://h/p#a?b=c").is_empty(),
            "a ? after # is the fragment's"
        );
        assert!(lines("https://h/p?").is_empty());
    }

    #[test]
    fn lines_are_encoded_into_the_query_keeping_the_address_and_fragment() {
        let lines = strings(&["q=hello world", "a&b=1+1=2", "", "flag", "path=/x:y"]);
        assert_eq!(
            with_lines("https://h/p?old=1#top", &lines),
            "https://h/p?q=hello%20world&a%26b=1%2B1%3D2&flag&path=/x:y#top"
        );
    }

    #[test]
    fn no_lines_leave_no_question_mark() {
        assert_eq!(
            with_lines("https://h/p?a=1#f", &strings(&["", ""])),
            "https://h/p#f"
        );
    }

    #[test]
    fn variables_are_neither_encoded_nor_decoded() {
        let lines = strings(&["{{name}}={{$random.integer(1, 10)}}", "q=a {{v}}"]);
        let url = with_lines("{{base}}/x", &lines);
        assert_eq!(
            url,
            "{{base}}/x?{{name}}={{$random.integer(1, 10)}}&q=a%20{{v}}"
        );
        assert_eq!(super::lines(&url), lines);
        assert_eq!(super::lines("h?a={{x+y}}"), strings(&["a={{x+y}}"]));
    }

    #[test]
    fn a_bad_escape_or_non_utf8_is_shown_as_written() {
        assert_eq!(
            lines("h?a=%zz&b=%FF&c=%4"),
            strings(&["a=%zz", "b=%FF", "c=%4"])
        );
        assert_eq!(lines("h?a=%C3%A9"), strings(&["a=é"]));
    }

    #[test]
    fn unicode_is_encoded_as_utf8_bytes() {
        assert_eq!(with_lines("h", &strings(&["q=é"])), "h?q=%C3%A9");
    }

    #[test]
    fn an_edit_to_one_side_rewrites_the_other() {
        let before = strings(&["a=1"]);
        let after = strings(&["a=2"]);
        assert_eq!(
            sync(("h?a=1", "h?a=1"), (&before, &after)),
            Sync::Url("h?a=2".into())
        );
        assert_eq!(
            sync(("h?a=1", "h?a=1&b"), (&before, &before)),
            Sync::Params(strings(&["a=1", "b"]))
        );
        assert_eq!(sync(("h?a=%41", "h?a=%41"), (&before, &before)), Sync::None);
        assert_eq!(
            sync(("", "h?a=b+c"), (&strings(&[""]), &before)),
            Sync::Params(strings(&["a=b c"])),
            "the URL wins when both change, and keeps its own encoding"
        );
    }

    /// One line as the Params pane can hold it: any text without a line break.
    fn line() -> impl Strategy<Value = String> {
        "[^\n\r]{1,12}"
    }

    /// Text with variables mixed in, which must come back untouched.
    fn with_variables() -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop_oneof!["[^\n\r]{0,4}", "\\{\\{[a-z$.]{1,5}\\}\\}"],
            1..4,
        )
        .prop_map(|parts| parts.concat())
        .prop_filter("not empty", |text| !text.is_empty())
    }

    proptest! {
        /// Params → URL → params gives back the same lines, empty ones aside.
        #[test]
        fn params_round_trip_through_the_url(
            lines in prop::collection::vec(prop_oneof![line(), with_variables(), Just(String::new())], 0..6),
            address in "https://h/[a-z/]{0,6}",
            fragment in prop_oneof![Just(String::new()), "#[a-z?=&]{0,5}"],
        ) {
            let url = with_lines(&format!("{address}{fragment}"), &lines);
            let kept: Vec<String> = lines.into_iter().filter(|l| !l.is_empty()).collect();
            prop_assert_eq!(super::lines(&url), kept);
            prop_assert!(url.starts_with(&address) && url.ends_with(&fragment));
        }

        /// URL → params → URL gives back the same URL, for any URL the params write.
        #[test]
        fn urls_round_trip_through_the_params(
            lines in prop::collection::vec(prop_oneof![line(), with_variables()], 0..6),
        ) {
            let url = with_lines("https://h/p#f", &lines);
            prop_assert_eq!(with_lines(&url, &super::lines(&url)), url);
        }
    }
}
