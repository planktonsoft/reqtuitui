//! `Authorization` header values: what the app sends for the ones written in a `.http` file.
//!
//! The rule: `Basic user password` (JetBrains) and `Basic user:password` (REST Client) are
//! sent as `Basic` and the base64 of `user:password`, so credentials can be written, and
//! filled from variables, without encoding them by hand. A Basic value that is already
//! base64 (one word without `:`, as base64 has none) and every other scheme go as written.

use std::collections::HashMap;

use base64::Engine;

/// The header the auth helpers write.
pub const HEADER: &str = "Authorization";

/// The auth a request sends, as the auth popup edits it. Each case is one way to write the
/// `Authorization` header, so a request's files stay plain JetBrains `.http`.
#[derive(Debug, Clone, PartialEq)]
pub enum Auth {
    None,
    Bearer {
        token: String,
    },
    Basic {
        user: String,
        password: String,
    },
    /// The access token of the active environment's auth config `config`.
    OAuth2 {
        config: String,
    },
}

/// The kinds of [`Auth`], in the order the popup steps through them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    None,
    Bearer,
    Basic,
    OAuth2,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::None, Kind::Bearer, Kind::Basic, Kind::OAuth2];

    /// The kind `step` places after this one in [`Kind::ALL`], wrapping around.
    pub fn stepped(self, step: isize) -> Kind {
        let at = Kind::ALL.iter().position(|k| *k == self).unwrap_or(0) as isize;
        Kind::ALL[(at + step).rem_euclid(Kind::ALL.len() as isize) as usize]
    }

    /// The kind's name, as the popup shows it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::None => "None",
            Kind::Bearer => "Bearer token",
            Kind::Basic => "Basic",
            Kind::OAuth2 => "OAuth2 client credentials",
        }
    }

    /// The labels of the fields the popup asks for, in order.
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Kind::None => &[],
            Kind::Bearer => &["Token"],
            Kind::Basic => &["User", "Password"],
            Kind::OAuth2 => &["Auth config id"],
        }
    }

    /// The auth of this kind with `values` as its fields, in [`Kind::fields`] order; a
    /// missing value is empty.
    pub fn auth(self, values: &[String]) -> Auth {
        let value = |i: usize| values.get(i).cloned().unwrap_or_default();
        match self {
            Kind::None => Auth::None,
            Kind::Bearer => Auth::Bearer { token: value(0) },
            Kind::Basic => Auth::Basic {
                user: value(0),
                password: value(1),
            },
            Kind::OAuth2 => Auth::OAuth2 { config: value(0) },
        }
    }
}

impl Auth {
    pub fn kind(&self) -> Kind {
        match self {
            Auth::None => Kind::None,
            Auth::Bearer { .. } => Kind::Bearer,
            Auth::Basic { .. } => Kind::Basic,
            Auth::OAuth2 { .. } => Kind::OAuth2,
        }
    }

    /// The fields' values, in [`Kind::fields`] order.
    pub fn values(&self) -> Vec<String> {
        match self {
            Auth::None => vec![],
            Auth::Bearer { token } => vec![token.clone()],
            Auth::Basic { user, password } => vec![user.clone(), password.clone()],
            Auth::OAuth2 { config } => vec![config.clone()],
        }
    }

    /// The `Authorization` value that sends this auth; none for [`Auth::None`]. Basic is
    /// written in JetBrains' plain form and encoded when sent (see [`sent`]).
    pub fn header(&self) -> Option<String> {
        match self {
            Auth::None => None,
            Auth::Bearer { token } => Some(format!("Bearer {token}")),
            // `Basic user ` would trim to one word, which reads as already encoded.
            Auth::Basic { user, password } if password.is_empty() => Some(format!("Basic {user}:")),
            Auth::Basic { user, password } => Some(format!("Basic {user} {password}")),
            Auth::OAuth2 { config } => Some(format!("Bearer {{{{$auth.token(\"{config}\")}}}}")),
        }
    }

    /// The auth an `Authorization` header written as `value` sends, as one of the popup's
    /// kinds: [`Auth::None`] for no header, `None` for a value no kind can show (another
    /// scheme, or Basic that isn't a user and password), so the popup can say so rather
    /// than drop it.
    pub fn read(value: Option<&str>) -> Option<Auth> {
        let Some(value) = value.map(str::trim) else {
            return Some(Auth::None);
        };
        let (scheme, rest) = value.split_once(char::is_whitespace)?;
        let rest = rest.trim();
        match scheme.to_ascii_lowercase().as_str() {
            "bearer" => Some(oauth_config(rest).map_or_else(
                || Auth::Bearer {
                    token: rest.to_string(),
                },
                |config| Auth::OAuth2 {
                    config: config.to_string(),
                },
            )),
            "basic" => basic_pair(rest).map(|(user, password)| Auth::Basic { user, password }),
            _ => None,
        }
    }
}

/// The config id of a value that is exactly `{{$auth.token("id")}}`.
fn oauth_config(value: &str) -> Option<&str> {
    let inner = value.strip_prefix("{{")?.strip_suffix("}}")?;
    crate::oauth::token_id(inner)
}

/// A Basic value's user and password, from plain words or decoded from base64.
fn basic_pair(rest: &str) -> Option<(String, String)> {
    let pair = basic_credentials(&format!("Basic {rest}")).or_else(|| {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(rest)
            .ok()?;
        String::from_utf8(bytes).ok()
    })?;
    let (user, password) = pair.split_once(':')?;
    Some((user.to_string(), password.to_string()))
}

/// `headers` with every spelling of `Authorization` replaced by one `value`, or removed
/// for none.
pub fn set_header(headers: &mut HashMap<String, String>, value: Option<String>) {
    headers.retain(|name, _| !name.eq_ignore_ascii_case(HEADER));
    if let Some(value) = value {
        headers.insert(HEADER.to_string(), value);
    }
}

/// The `Authorization` value of `headers`, under any spelling.
pub fn header_of(headers: &HashMap<String, String>) -> Option<&str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(HEADER))
        .map(|(_, value)| value.as_str())
}

/// The headers editor's `lines` with every `Authorization:` line replaced by one with
/// `value`, where the first one stood (else at the end), or removed for none. Other lines,
/// comments included, stay as written.
pub fn with_header_line(lines: &[String], value: Option<&str>) -> Vec<String> {
    let is_auth = |line: &str| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case(HEADER))
    };
    let first = lines.iter().position(|line| is_auth(line));
    let mut out: Vec<String> = lines.iter().filter(|l| !is_auth(l)).cloned().collect();
    // Trailing blank lines stay last; the new line goes before them.
    let end = out
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);
    if let Some(value) = value {
        out.insert(
            first.unwrap_or(end).min(out.len()),
            format!("{HEADER}: {value}"),
        );
    }
    out
}

/// The `Authorization` value every one of `values` has, if they agree and there is one;
/// a folder's auth is the one all its requests share.
pub fn shared<'a>(mut values: impl Iterator<Item = Option<&'a str>>) -> Option<String> {
    let first = values.next()??;
    values
        .all(|value| value == Some(first))
        .then(|| first.to_string())
}

/// The value sent for the header `name` written as `value`: an `Authorization` value per
/// [`sent`], any other header as written.
pub fn sent_header(name: &str, value: String) -> String {
    match name.eq_ignore_ascii_case(HEADER) {
        true => sent(&value),
        false => value,
    }
}

/// The value sent for an `Authorization` header written as `value`.
pub fn sent(value: &str) -> String {
    match basic_credentials(value) {
        Some(pair) => format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(pair)
        ),
        None => value.to_string(),
    }
}

/// `user:password` for a Basic value given in plain words; `None` when it isn't Basic or is
/// already encoded.
fn basic_credentials(value: &str) -> Option<String> {
    let (scheme, rest) = value.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let rest = rest.trim();
    // A user name can't hold `:` (RFC 7617), so a first word with one is `user:password`,
    // spaces in the password included.
    let first = rest.split(char::is_whitespace).next().unwrap_or_default();
    match rest.split_once(char::is_whitespace) {
        _ if first.contains(':') => Some(rest.to_string()),
        Some((user, password)) => Some(format!("{user}:{}", password.trim_start())),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn decoded(value: &str) -> String {
        let encoded = value.strip_prefix("Basic ").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn basic_in_plain_words_is_encoded() {
        for (written, pair) in [
            ("Basic ada s3cret", "ada:s3cret"),
            ("basic ada:s3cret", "ada:s3cret"),
            ("  BASIC   ada   pass word  ", "ada:pass word"),
            ("Basic ada:", "ada:"),
            ("Basic ada:pass word", "ada:pass word"),
        ] {
            assert_eq!(decoded(&sent(written)), pair, "{written:?}");
        }
    }

    #[test]
    fn encoded_basic_and_other_schemes_go_as_written() {
        for written in [
            "Basic YWRhOnMzY3JldA==",
            "Bearer abc def",
            "Digest user pass",
            "Basic",
            "Basic ",
            "",
            "Basicada pass",
        ] {
            assert_eq!(sent(written), written, "{written:?}");
        }
    }

    #[test]
    fn a_header_reads_back_as_the_popups_kinds() {
        let basic = |user: &str, password: &str| Auth::Basic {
            user: user.into(),
            password: password.into(),
        };
        for (value, want) in [
            (None, Some(Auth::None)),
            (
                Some("Bearer abc"),
                Some(Auth::Bearer {
                    token: "abc".into(),
                }),
            ),
            (
                Some("bearer {{token}}"),
                Some(Auth::Bearer {
                    token: "{{token}}".into(),
                }),
            ),
            (
                Some(r#"Bearer {{$auth.token("api")}}"#),
                Some(Auth::OAuth2 {
                    config: "api".into(),
                }),
            ),
            (
                Some(r#"Bearer x {{$auth.token("api")}}"#),
                Some(Auth::Bearer {
                    token: r#"x {{$auth.token("api")}}"#.into(),
                }),
            ),
            (Some("Basic ada s3"), Some(basic("ada", "s3"))),
            (Some("Basic ada:s3"), Some(basic("ada", "s3"))),
            (Some("Basic YWRhOnMz"), Some(basic("ada", "s3"))),
            (Some("Basic bm9jb2xvbg=="), None),
            (Some("Basic !!"), None),
            (Some("Digest a b"), None),
            (Some("Bearer"), None),
        ] {
            assert_eq!(Auth::read(value), want, "{value:?}");
        }
    }

    #[test]
    fn kinds_step_around_and_build_their_auth() {
        assert_eq!(Kind::None.stepped(1), Kind::Bearer);
        assert_eq!(Kind::None.stepped(-1), Kind::OAuth2);
        assert_eq!(Kind::OAuth2.stepped(1), Kind::None);
        assert_eq!(Kind::Basic.stepped(-2), Kind::None);
        for kind in Kind::ALL {
            let values: Vec<String> = kind.fields().iter().map(|f| f.to_string()).collect();
            let auth = kind.auth(&values);
            assert_eq!((auth.kind(), auth.values()), (kind, values));
            assert_eq!(kind.auth(&[]).values().len(), kind.fields().len());
            assert!(!kind.name().is_empty());
        }
    }

    #[test]
    fn the_editor_keeps_one_authorization_line_where_the_first_stood() {
        let lines = |text: &[&str]| text.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        let editor = lines(&[
            "Accept: */*",
            "authorization: old",
            "# note",
            "AUTHORIZATION : x",
            "",
        ]);
        assert_eq!(
            with_header_line(&editor, Some("Bearer t")),
            lines(&["Accept: */*", "Authorization: Bearer t", "# note", ""])
        );
        assert_eq!(
            with_header_line(&editor, None),
            lines(&["Accept: */*", "# note", ""])
        );
        assert_eq!(
            with_header_line(&lines(&["Accept: */*", "", ""]), Some("Bearer t")),
            lines(&["Accept: */*", "Authorization: Bearer t", "", ""])
        );
        assert_eq!(
            with_header_line(&[], Some("Bearer t")),
            lines(&["Authorization: Bearer t"])
        );
    }

    #[test]
    fn set_header_replaces_every_spelling() {
        let mut headers = HashMap::from([
            ("authorization".to_string(), "a".to_string()),
            ("AUTHORIZATION".to_string(), "b".to_string()),
            ("Accept".to_string(), "*/*".to_string()),
        ]);
        assert!(header_of(&headers).is_some());
        set_header(&mut headers, Some("Bearer t".into()));
        assert_eq!(
            headers,
            HashMap::from([
                ("Authorization".to_string(), "Bearer t".to_string()),
                ("Accept".to_string(), "*/*".to_string()),
            ])
        );
        assert_eq!(header_of(&headers), Some("Bearer t"));
        set_header(&mut headers, None);
        assert_eq!(header_of(&headers), None);
        assert_eq!(headers.len(), 1);
    }

    #[test]
    fn a_folders_auth_is_the_one_all_its_requests_share() {
        assert_eq!(shared([Some("a"), Some("a")].into_iter()), Some("a".into()));
        assert_eq!(shared([Some("a"), Some("b")].into_iter()), None);
        assert_eq!(shared([Some("a"), None].into_iter()), None);
        assert_eq!(shared([None, None].into_iter()), None);
        assert_eq!(shared(std::iter::empty()), None);
    }

    fn auth_strategy() -> impl Strategy<Value = Auth> {
        prop_oneof![
            Just(Auth::None),
            "[!-z|~]([ -z|~]{0,10}[!-z|~])?".prop_map(|token| Auth::Bearer { token }),
            // An empty password is allowed (RFC 7617), as some APIs take a key as the user.
            ("[A-Za-z0-9._@-]{1,10}", "([!-~]([ -~]{0,10}[!-~])?)?")
                .prop_map(|(user, password)| Auth::Basic { user, password }),
            "[A-Za-z0-9 _.-]{0,10}".prop_map(|config| Auth::OAuth2 { config }),
        ]
    }

    #[test]
    fn a_basic_auth_with_no_password_is_written_with_a_colon_and_sent_encoded() {
        let auth = Auth::Basic {
            user: "sk_live".into(),
            password: String::new(),
        };
        let header = auth.header().unwrap();
        assert_eq!(header, "Basic sk_live:");
        assert_eq!(decoded(&sent(&header)), "sk_live:");
    }

    proptest! {
        /// What the popup writes, it reads back the same.
        #[test]
        fn a_written_auth_reads_back(auth in auth_strategy()) {
            prop_assert_eq!(Auth::read(auth.header().as_deref()), Some(auth));
        }

        /// Any user (no space or colon) and password round-trip through the encoding.
        #[test]
        fn user_and_password_survive_encoding(
            user in "[A-Za-z0-9._@-]{1,12}",
            password in "[!-~]([ -~]{0,12}[!-~])?",
        ) {
            prop_assert_eq!(decoded(&sent(&format!("Basic {user} {password}"))), format!("{user}:{password}"));
            prop_assert_eq!(decoded(&sent(&format!("Basic {user}:{password}"))), format!("{user}:{password}"));
        }
    }
}
