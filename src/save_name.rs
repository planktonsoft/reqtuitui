//! The file name offered when saving a response.

use reqwest::Url;

/// The extension for each media type, matched on the type without its parameters.
const EXTENSIONS: &[(&str, &str)] = &[
    ("application/json", "json"),
    ("application/xml", "xml"),
    ("text/xml", "xml"),
    ("text/html", "html"),
    ("text/plain", "txt"),
    ("text/csv", "csv"),
    ("text/css", "css"),
    ("text/javascript", "js"),
    ("application/javascript", "js"),
    ("application/pdf", "pdf"),
    ("application/zip", "zip"),
    ("application/gzip", "gz"),
    ("application/octet-stream", "bin"),
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/svg+xml", "svg"),
];

/// The extension for a structured-syntax suffix such as `application/problem+json`.
const SUFFIXES: &[(&str, &str)] = &[("+json", "json"), ("+xml", "xml")];

/// The name to save a response from `url` under: the URL's last path segment (after the one
/// before it when it is only a number, an id such as `posts/1`), else its host, else
/// `response`; followed by the extension `content_type` calls for, unless the name already
/// ends in it. Characters that are unsafe in a file name become `_`.
pub fn suggest(url: &str, content_type: Option<&str>) -> String {
    let stem = Url::parse(url)
        .ok()
        .and_then(|url| from_path(&url).or_else(|| url.host_str().map(String::from)))
        .map_or_else(|| "response".into(), |name| safe(&name));
    match content_type.and_then(extension) {
        Some(ext) if !stem.to_ascii_lowercase().ends_with(&format!(".{ext}")) => {
            format!("{stem}.{ext}")
        }
        _ => stem,
    }
}

/// The name the path gives, if it has a segment.
fn from_path(url: &Url) -> Option<String> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        [.., parent, id] if id.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("{parent}-{id}"))
        }
        [.., last] => Some((*last).into()),
        [] => None,
    }
}

/// The extension for `content_type`, if it names a known type.
fn extension(content_type: &str) -> Option<&'static str> {
    let essence = content_type.split(';').next()?.trim().to_ascii_lowercase();
    EXTENSIONS
        .iter()
        .find(|(media_type, _)| *media_type == essence)
        .or_else(|| {
            SUFFIXES
                .iter()
                .find(|(suffix, _)| essence.ends_with(suffix))
        })
        .map(|(_, ext)| *ext)
}

/// `name` with every character outside letters, digits, `.`, `-` and `_` made `_`, and
/// without leading dots, so it cannot name a hidden file or step out of the folder.
fn safe(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_start_matches('.');
    if name.is_empty() {
        "response".into()
    } else {
        name.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_name_comes_from_the_path_with_the_types_extension() {
        let json = Some("application/json; charset=utf-8");
        assert_eq!(suggest("https://x.io/posts/1", json), "posts-1.json");
        assert_eq!(suggest("https://x.io/api/users?page=2", json), "users.json");
        assert_eq!(suggest("https://x.io/data.json", json), "data.json");
        assert_eq!(suggest("https://x.io/data.JSON", json), "data.JSON");
        assert_eq!(suggest("https://x.io/7", json), "7.json", "a lone id");
        assert_eq!(suggest("https://x.io/", json), "x.io.json", "no path");
        assert_eq!(
            suggest("https://x.io/logo", Some("image/svg+xml")),
            "logo.svg"
        );
        assert_eq!(
            suggest("https://x.io/err", Some("application/problem+json")),
            "err.json"
        );
        assert_eq!(
            suggest("https://x.io/blob", Some("video/x-unknown")),
            "blob"
        );
        assert_eq!(suggest("https://x.io/blob", None), "blob");
        assert_eq!(suggest("not a url", Some("text/plain")), "response.txt");
    }

    #[test]
    fn unsafe_characters_never_reach_the_name() {
        assert_eq!(suggest("https://x.io/a%20b", None), "a_20b");
        assert_eq!(
            suggest("https://x.io/..", None),
            "x.io",
            "dot segments resolve"
        );
        assert_eq!(safe(".env"), "env");
        assert_eq!(safe("..."), "response");
        assert_eq!(safe("a/b\\c:d"), "a_b_c_d");
    }

    proptest! {
        /// Any URL gives a plain file name in the folder: no separators, not hidden, not empty.
        #[test]
        fn the_name_is_a_plain_file_name(
            path in "[a-zA-Z0-9./%:_ -]{0,20}",
            content_type in prop::sample::select(
                EXTENSIONS.iter().map(|(t, _)| Some(*t)).chain([None]).collect::<Vec<_>>()
            ),
        ) {
            let name = suggest(&format!("https://h.io/{path}"), content_type);
            prop_assert!(!name.is_empty());
            prop_assert!(!name.starts_with('.'));
            prop_assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')));
        }
    }
}
