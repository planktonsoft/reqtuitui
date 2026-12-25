//! How a URL goes out once its `{{variables}}` are filled: as JetBrains' ijhttp sends it.
//!
//! The rule: the path goes out filled, as written. The query is split into `name=value`
//! pairs as written, on `&` and then at the first `=`; each name and value is filled, any
//! `%XX` in it is decoded, and it is form-encoded as Java's `URLEncoder` does: letters,
//! digits and `. - * _` stay, a space becomes `+`, and every other byte becomes `%XX`. A
//! query that is one `{{variable}}` and nothing else is filled first and split after. An
//! empty pair (`&&`) is dropped, and a pair with an empty value goes out as its name alone.
//!
//! So a value can't break the query apart: `?q={{q}}` with `q` = `a=b&c d` sends
//! `?q=a%3Db%26c+d`. The rule holds for a query with no variables too, so a written `+`
//! goes out as `%2B`, as ijhttp sends it.
//!
//! Each step that fills a URL (request variables and globals, dynamic variables, tokens,
//! the environment) wraps what it puts in between two private-use marks ([`fill_each`]),
//! so that [`sent`], run once as the request goes out, can tell what was written from
//! what was filled, whatever the filled value holds. A step fills only some names, and a
//! filled value can hold a `{{name}}` that a later step fills: the marks nest.

use std::borrow::Cow;

use crate::variables::placeholder;

/// Opens what a step filled into a URL.
const OPEN: char = '\u{E000}';
/// Closes what a step filled into a URL.
const CLOSE: char = '\u{E001}';

/// `url` with each `{{placeholder}}` that `fill` changes replaced by what it gives, marked
/// as filled; a placeholder `fill` gives back as it is stays as written. `fill` gets one
/// placeholder, braces and all.
pub fn fill_each<E>(
    url: &str,
    mut fill: impl FnMut(&str) -> Result<String, E>,
) -> Result<String, E> {
    let mut out = String::with_capacity(url.len());
    let mut written = 0;
    for found in placeholder().find_iter(url) {
        out.push_str(&url[written..found.start()]);
        let filled = fill(found.as_str())?;
        match filled == found.as_str() {
            true => out.push_str(&filled),
            false => out.extend([OPEN].into_iter().chain(filled.chars()).chain([CLOSE])),
        }
        written = found.end();
    }
    out.push_str(&url[written..]);
    Ok(out)
}

/// [`fill_each`] for a step that can't fail.
pub fn fill_all(url: &str, mut fill: impl FnMut(&str) -> String) -> String {
    match fill_each(url, |p| Ok::<_, std::convert::Infallible>(fill(p))) {
        Ok(url) => url,
        Err(never) => match never {},
    }
}

/// `url` without the marks [`fill_each`] put in, encoded no further: for a message about
/// a request that won't go out as it stands.
pub fn unmarked(url: &str) -> String {
    url.chars().filter(|&c| c != OPEN && c != CLOSE).collect()
}

/// `url`, filled and marked by [`fill_each`], as it goes out: by the rule in this module's
/// doc, with the marks gone.
pub fn sent(url: &str) -> String {
    let chars = marked(url);
    match chars.iter().position(|&(c, run)| c == '?' && run.is_none()) {
        None => text(&chars),
        Some(at) => {
            let query = as_written(&chars[at + 1..]);
            format!("{}?{}", text(&chars[..at]), encoded_query(&query))
        }
    }
}

/// Which filled value a character came from, counting the outermost ones; `None` for a
/// written one.
type Run = Option<usize>;

/// The characters of `url` without its marks, each with the filled value it came from.
fn marked(url: &str) -> Vec<(char, Run)> {
    let (mut depth, mut runs) = (0usize, 0usize);
    let mut out = Vec::with_capacity(url.len());
    for c in url.chars() {
        match c {
            OPEN => {
                runs += usize::from(depth == 0);
                depth += 1;
            }
            CLOSE => depth = depth.saturating_sub(1),
            c => out.push((c, (depth > 0).then_some(runs))),
        }
    }
    out
}

/// The query to split: a query that is one filled value and nothing else is split as if
/// that value had been written.
fn as_written(query: &[(char, Run)]) -> Cow<'_, [(char, Run)]> {
    let first = query.first().and_then(|&(_, run)| run);
    match first.filter(|&run| query.iter().all(|&(_, r)| r == Some(run))) {
        Some(_) => Cow::Owned(query.iter().map(|&(c, _)| (c, None)).collect()),
        None => Cow::Borrowed(query),
    }
}

/// `query` split on its written `&`, each pair encoded, empty pairs dropped.
fn encoded_query(query: &[(char, Run)]) -> String {
    let pairs = query.split(|&(c, run)| c == '&' && run.is_none());
    let encoded: Vec<String> = pairs
        .filter(|pair| !pair.is_empty())
        .map(encoded_pair)
        .collect();
    encoded.join("&")
}

/// One pair split at its first written `=`, its name and value encoded; with no value, its
/// name alone.
fn encoded_pair(pair: &[(char, Run)]) -> String {
    let at = pair.iter().position(|&(c, run)| c == '=' && run.is_none());
    match at.map(|at| (&pair[..at], &pair[at + 1..])) {
        Some((name, value)) if !value.is_empty() => format!("{}={}", form(name), form(value)),
        Some((name, _)) => form(name),
        None => form(pair),
    }
}

/// The text of `chars`, marks dropped.
fn text(chars: &[(char, Run)]) -> String {
    chars.iter().map(|&(c, _)| c).collect()
}

/// `chars` decoded and form-encoded.
fn form(chars: &[(char, Run)]) -> String {
    form_encoded(&percent_decoded(&text(chars)))
}

/// The bytes of `text` with each `%XX` decoded; a `%` without two hex digits after it is
/// kept as it is, where ijhttp refuses the request.
pub fn percent_decoded(text: &str) -> Vec<u8> {
    let mut rest = text.as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    // Each turn takes at least one byte off `rest`, so the loop ends.
    while let Some((&first, after)) = rest.split_first() {
        match hex_byte(after).filter(|_| first == b'%') {
            Some(byte) => {
                out.push(byte);
                rest = &after[2..];
            }
            None => {
                out.push(first);
                rest = after;
            }
        }
    }
    out
}

/// The byte the two hex digits at the start of `bytes` stand for, if they are two.
fn hex_byte(bytes: &[u8]) -> Option<u8> {
    let hex = bytes
        .get(..2)
        .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))?;
    let digit = |d: u8| char::from(d).to_digit(16).map(|d| d as u8);
    Some(digit(hex[0])? * 16 + digit(hex[1])?)
}

/// `bytes` as Java's `URLEncoder` writes them: letters, digits and `. - * _` as they are, a
/// space as `+`, every other byte as `%XX`.
pub fn form_encoded(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'*' | b'_' => {
                out.push(char::from(byte))
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashMap;

    /// `url` filled from `values` by one step, then sent.
    fn filled(url: &str, values: &[(&str, &str)]) -> String {
        let values: HashMap<_, _> = values.iter().copied().collect();
        let fill = |p: &str| -> Result<String, ()> {
            let name = p.trim_start_matches("{{").trim_end_matches("}}").trim();
            Ok(values.get(name).map_or(p.to_string(), |v| v.to_string()))
        };
        sent(&fill_each(url, fill).unwrap())
    }

    const EQ: (&str, &str) = ("eq", "a=b&c d");
    const WHOLE: (&str, &str) = ("whole", "k=v&k2=v 2");
    const PRE: (&str, &str) = ("pre", "x%20y");
    const ODD: (&str, &str) = ("odd", "p/q?r#s");

    /// Each case's request line and what ijhttp sent, from its runs in CI's compare job. The
    /// URL parser then reads `/me/p/q?r#s/end?n=4` as ijhttp's `/me/p/q?r`, and sends the
    /// path's space as `%20`.
    #[test]
    fn a_filled_url_goes_out_as_ijhttp_sent_it() {
        let values = [EQ, WHOLE, PRE, ODD, ("plus", "1+2;3,4:5@6$7!8'9(0)*~_.-")];
        let values = [
            &values[..],
            &[("uni", "é ü"), ("pct", "50%off&%zz"), ("k", "key")],
        ]
        .concat();
        let cases = [
            ("/me?n=1&v={{eq}}", "/me?n=1&v=a%3Db%26c+d"),
            ("/me?n=2&{{whole}}", "/me?n=2&k%3Dv%26k2%3Dv+2"),
            ("/me?{{whole}}", "/me?k=v&k2=v+2"),
            ("/me/{{odd}}/end?n=4", "/me/p/q?r#s/end?n=4"),
            ("/me?n=5&v={{pre}}", "/me?n=5&v=x+y"),
            (
                "/me?n=6&v={{plus}}",
                "/me?n=6&v=1%2B2%3B3%2C4%3A5%406%247%218%279%280%29*%7E_.-",
            ),
            ("/me?n=7&v={{uni}}", "/me?n=7&v=%C3%A9+%C3%BC"),
            (
                "/me?n=11&v=x%20y&w=a+b&u=é",
                "/me?n=11&v=x+y&w=a%2Bb&u=%C3%A9",
            ),
            ("/me?n=12&v={{odd}}", "/me?n=12&v=p%2Fq%3Fr%23s"),
            ("/me?n=13&v={{tw}}", "/me?n=13&v=%7B%7Btw%7D%7D"),
            ("/me{{pre}}?n=14", "/mex%20y?n=14"),
            ("/me?{{whole}}&n=15", "/me?k%3Dv%26k2%3Dv+2&n=15"),
            ("/me?n=16&{{whole}}&m=1", "/me?n=16&k%3Dv%26k2%3Dv+2&m=1"),
            ("/me?{{eq}}", "/me?a=b&c+d"),
            ("/me?p{{whole}}", "/me?pk%3Dv%26k2%3Dv+2"),
            ("/me?{{whole}}=1&n=18", "/me?k%3Dv%26k2%3Dv+2=1&n=18"),
            ("/me?n=21&v={{eq}}{{pre}}", "/me?n=21&v=a%3Db%26c+dx+y"),
            ("/me?n=23&{{k}}={{eq}}", "/me?n=23&key=a%3Db%26c+d"),
            ("/me/{{eq}}?n=24", "/me/a=b&c d?n=24"),
            ("/me?n=25&v=1#frag", "/me?n=25&v=1%23frag"),
            ("/me?n=26&v=a=b", "/me?n=26&v=a%3Db"),
            ("/me?n=28&v=a b&w=x%20y", "/me?n=28&v=a+b&w=x+y"),
        ];
        for (url, ijhttp) in cases {
            assert_eq!(filled(url, &values), ijhttp, "{url}");
        }
    }

    #[test]
    fn empty_pairs_are_dropped_and_an_empty_value_leaves_the_name_alone() {
        // ijhttp sent `/me?n=22&v&w` here, and the pair after `&&` as the body.
        assert_eq!(filled("/me?n=22&v=&w&&x=1", &[]), "/me?n=22&v&w&x=1");
        assert_eq!(filled("/me?v={{e}}", &[("e", "")]), "/me?v");
        assert_eq!(filled("/me?", &[]), "/me?");
    }

    #[test]
    fn a_bare_percent_is_sent_encoded() {
        assert_eq!(
            filled("/me?v={{pct}}", &[("pct", "50%off&%zz")]),
            "/me?v=50%25off%26%25zz"
        );
        assert_eq!(filled("/me?v=%4", &[]), "/me?v=%254");
        assert_eq!(filled("/me?v=%41", &[]), "/me?v=A");
    }

    #[test]
    fn a_url_without_a_query_goes_out_as_filled() {
        assert_eq!(
            filled("http://h:1/a b/{{eq}}#f", &[EQ]),
            "http://h:1/a b/a=b&c d#f"
        );
        assert_eq!(
            filled("http://{{host}}/x?a={{eq}}", &[("host", "h:1"), EQ]),
            "http://h:1/x?a=a%3Db%26c+d"
        );
    }

    #[test]
    fn a_value_filled_by_a_later_step_inside_an_earlier_one_counts_as_one_value() {
        let first = fill_each("/me?{{q}}", |_| Ok::<_, ()>("a={{x}}&b".into())).unwrap();
        let second = fill_each(&first, |_| Ok::<_, ()>("1 2".into())).unwrap();
        assert_eq!(sent(&second), "/me?a=1+2&b");
        let first = fill_each("/me?v={{q}}", |_| Ok::<_, ()>("a={{x}}&b".into())).unwrap();
        let second = fill_each(&first, |_| Ok::<_, ()>("1 2".into())).unwrap();
        assert_eq!(sent(&second), "/me?v=a%3D1+2%26b");
    }

    /// Only a query that is one value is split: two values side by side are one name.
    #[test]
    fn a_query_of_two_filled_values_is_not_split() {
        let both = filled("/me?{{whole}}{{eq}}", &[WHOLE, EQ]);
        assert_eq!(both, "/me?k%3Dv%26k2%3Dv+2a%3Db%26c+d");
    }

    #[test]
    fn a_step_that_changes_nothing_marks_nothing_and_its_error_stops_the_fill() {
        assert_eq!(
            fill_each("/a?b={{c}}", |p| Ok::<_, ()>(p.into())),
            Ok("/a?b={{c}}".into())
        );
        assert_eq!(
            fill_each("/a?b={{c}}&d={{e}}", |p| Err(p.to_string())),
            Err("{{c}}".into())
        );
        assert_eq!(sent("/a?b={{c}}"), "/a?b=%7B%7Bc%7D%7D");
    }

    #[test]
    fn decoding_keeps_a_percent_without_two_hex_digits() {
        assert_eq!(percent_decoded("%41%4a%zz%4%"), b"AJ%zz%4%");
        assert_eq!(percent_decoded("%C3%A9"), "é".as_bytes());
        assert_eq!(percent_decoded("%é"), "%é".as_bytes());
        // A sign is no hex digit, though a number parser would take it.
        assert_eq!(percent_decoded("%+1%-1%1"), b"%+1%-1%1");
        assert_eq!(percent_decoded("%ff%FF%00"), b"\xff\xff\x00");
    }

    #[test]
    fn form_encoding_keeps_only_letters_digits_and_four_marks() {
        assert_eq!(
            form_encoded(b"aZ09.-*_ ~+%/\xff"),
            "aZ09.-*_+%7E%2B%25%2F%FF"
        );
    }

    /// A value with no `%`: what decoding keeps as it is.
    fn value() -> impl Strategy<Value = String> {
        "[^%\u{E000}\u{E001}]{0,12}"
    }

    proptest! {
        /// Whatever the values hold, a query built of `name={{value}}` pairs comes back as
        /// those pairs when read as a form, as a server reads it.
        #[test]
        fn filled_values_come_back_as_the_pairs_they_were(
            pairs in proptest::collection::vec(("[a-z]{1,6}", value()), 1..5),
        ) {
            let url = pairs.iter().enumerate()
                .map(|(i, (name, _))| format!("{name}={{{{v{i}}}}}"))
                .collect::<Vec<_>>()
                .join("&");
            let names: Vec<String> = (0..pairs.len()).map(|i| format!("v{i}")).collect();
            let values: Vec<(&str, &str)> =
                names.iter().zip(&pairs).map(|(n, (_, v))| (n.as_str(), v.as_str())).collect();
            let out = filled(&format!("http://h/p?{url}"), &values);
            let read: Vec<(String, String)> = reqwest::Url::parse(&out)
                .unwrap()
                .query_pairs()
                .map(|(n, v)| (n.into_owned(), v.into_owned()))
                .collect();
            prop_assert_eq!(read, pairs);
        }

        /// What goes out in the query is only letters, digits and `. - * _ + % & =`.
        #[test]
        fn the_query_sent_holds_only_safe_characters(path in "[^?]{0,10}", query in "[ -~é]{0,20}") {
            let out = sent(&format!("{path}?{query}"));
            let (_, query) = out.split_once('?').unwrap();
            prop_assert!(
                query.chars().all(|c| c.is_ascii_alphanumeric() || ".-*_+%&=".contains(c)),
                "{out}"
            );
        }

        /// A URL with no query and no marks goes out as it is.
        #[test]
        fn a_url_without_a_query_is_unchanged(url in "[^?\u{E000}\u{E001}]{0,30}") {
            prop_assert_eq!(sent(&url), url);
        }
    }
}
