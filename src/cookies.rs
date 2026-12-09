//! Cookie jar following RFC 6265: a cookie is sent only to the host (or
//! domain) and path it was set for, only over HTTPS when it is Secure, and
//! only until it expires.
//!
//! Everything here is pure: callers pass the current time as `now`, in Unix
//! seconds (UTC). [`unix_now`] is the one clock read, for shell code to call.

use std::{
    error::Error,
    fmt,
    net::IpAddr,
    time::{SystemTime, UNIX_EPOCH},
};

use cookie::{Cookie, time::OffsetDateTime};
use reqwest::Url;
use serde::{Deserialize, Serialize};

/// Latest expiry we store (9999-12-31T23:59:59Z). Larger values come from huge
/// `Max-Age`s and could not be written back as an `Expires` date.
const MAX_EXPIRES: i64 = 253_402_300_799;

/// One stored cookie (RFC 6265 §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    /// Lower-case host or domain, without a leading dot.
    pub domain: String,
    /// True when the server sent no `Domain`: only this exact host gets it.
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Expiry in Unix seconds. `None` is a session cookie; those are kept
    /// across restarts on purpose, as HTTPie sessions do, so a saved login
    /// survives closing the app.
    pub expires: Option<i64>,
}

/// Why a cookie was not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CookieError {
    Malformed { header: String, reason: String },
    InvalidUrl { url: String, reason: String },
    NoHost { url: String },
    DomainMismatch { domain: String, host: String },
    SecureOverHttp { name: String, url: String },
}

impl fmt::Display for CookieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { header, reason } => {
                write!(f, "malformed cookie {header:?}: {reason}")
            }
            Self::InvalidUrl { url, reason } => write!(f, "invalid URL {url:?}: {reason}"),
            Self::NoHost { url } => write!(f, "URL {url:?} has no host"),
            Self::DomainMismatch { domain, host } => write!(
                f,
                "Domain={domain} is not allowed for host {host} (it must be the host or a parent domain with a dot in it)"
            ),
            Self::SecureOverHttp { name, url } => {
                write!(f, "Secure cookie {name:?} set over plain HTTP ({url})")
            }
        }
    }
}

impl Error for CookieError {}

/// A line of the cookie editor that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineError {
    /// 1-based line number.
    pub line: usize,
    pub reason: String,
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

impl Error for LineError {}

/// The current time in Unix seconds. The only clock read in this module.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The request's host in lower case, and whether it is an IP address.
fn request_host(url: &Url) -> Option<(String, bool)> {
    let host = url.host_str()?.to_ascii_lowercase();
    let is_ip = host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
    Some((host, is_ip))
}

/// RFC 6265 §5.1.3: the host is the domain, or a subdomain of it (never for IPs).
fn domain_matches(host: &str, is_ip: bool, domain: &str) -> bool {
    host == domain
        || (!is_ip
            && host
                .strip_suffix(domain)
                .is_some_and(|rest| rest.ends_with('.')))
}

/// RFC 6265 §5.1.4: the cookie path is the request path or a parent directory of it.
fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    request_path
        .strip_prefix(cookie_path)
        .is_some_and(|rest| rest.is_empty() || cookie_path.ends_with('/') || rest.starts_with('/'))
}

/// RFC 6265 §5.1.4: the directory of the request path, used when `Path` is absent.
fn default_path(request_path: &str) -> String {
    match request_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => request_path[..i].to_string(),
    }
}

/// The domain the cookie belongs to, and whether it is host-only.
///
/// Without a public-suffix list, a `Domain` with no dot inside it (`com`) is
/// rejected unless it is the host itself (`localhost`), so a cookie can't be
/// set for a whole top-level domain.
fn cookie_domain(
    attr: Option<&str>,
    host: &str,
    is_ip: bool,
) -> Result<(String, bool), CookieError> {
    let Some(attr) = attr.filter(|d| !d.is_empty()) else {
        return Ok((host.to_string(), true));
    };
    let domain = attr.trim_start_matches('.').to_ascii_lowercase();
    if domain_matches(host, is_ip, &domain) && (domain == host || domain.contains('.')) {
        Ok((domain, false))
    } else {
        Err(CookieError::DomainMismatch {
            domain,
            host: host.to_string(),
        })
    }
}

/// Expiry in Unix seconds: `Max-Age` wins over `Expires` (RFC 6265 §5.3 step 3).
fn cookie_expiry(raw: &Cookie<'_>, now: i64) -> Option<i64> {
    let expires = match raw.max_age() {
        Some(age) => Some(now.saturating_add(age.whole_seconds())),
        None => raw.expires_datetime().map(|dt| dt.unix_timestamp()),
    };
    expires.map(|e| e.min(MAX_EXPIRES))
}

/// Read one `Set-Cookie` header received from `url` (RFC 6265 §5.2 and §5.3).
///
/// A cookie without `Domain` belongs to the exact host; one with `Domain`
/// belongs to that domain and its subdomains, and is rejected unless the host
/// is inside it. Following RFC 6265bis, a `Secure` cookie set over plain HTTP
/// is rejected.
pub fn parse_set_cookie(header: &str, url: &Url, now: i64) -> Result<StoredCookie, CookieError> {
    let raw = Cookie::parse(header).map_err(|e| CookieError::Malformed {
        header: header.to_string(),
        reason: e.to_string(),
    })?;
    let (host, is_ip) = request_host(url).ok_or_else(|| CookieError::NoHost {
        url: url.to_string(),
    })?;
    let (domain, host_only) = cookie_domain(raw.domain(), &host, is_ip)?;
    let secure = raw.secure().unwrap_or(false);
    if secure && url.scheme() != "https" {
        return Err(CookieError::SecureOverHttp {
            name: raw.name().to_string(),
            url: url.to_string(),
        });
    }
    let path = match raw.path() {
        Some(p) if p.starts_with('/') => p.to_string(),
        _ => default_path(url.path()),
    };
    Ok(StoredCookie {
        name: raw.name().to_string(),
        value: raw.value().to_string(),
        domain,
        host_only,
        path,
        secure,
        http_only: raw.http_only().unwrap_or(false),
        expires: cookie_expiry(&raw, now),
    })
}

impl StoredCookie {
    fn is_expired(&self, now: i64) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }

    /// RFC 6265 §5.4 step 1: whether a request to `url` gets this cookie.
    fn applies_to(&self, url: &Url, now: i64) -> bool {
        let Some((host, is_ip)) = request_host(url) else {
            return false;
        };
        let host_ok = if self.host_only {
            host == self.domain
        } else {
            domain_matches(&host, is_ip, &self.domain)
        };
        host_ok
            && path_matches(url.path(), &self.path)
            && (!self.secure || url.scheme() == "https")
            && !self.is_expired(now)
    }

    /// The cookie as an editor line: the host it came from, then `Set-Cookie` syntax.
    fn to_line(&self) -> String {
        let mut raw = Cookie::build((self.name.as_str(), self.value.as_str()))
            .path(self.path.as_str())
            .secure(self.secure)
            .http_only(self.http_only);
        if !self.host_only {
            raw = raw.domain(self.domain.as_str());
        }
        if let Some(dt) = self
            .expires
            .and_then(|e| OffsetDateTime::from_unix_timestamp(e).ok())
        {
            raw = raw.expires(dt);
        }
        format!("{} {}", self.domain, raw)
    }
}

/// The cookies the app has stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieJar {
    cookies: Vec<StoredCookie>,
}

impl CookieJar {
    /// Store a cookie, replacing any with the same name, domain and path. An
    /// expired cookie only deletes, which is how servers remove cookies.
    pub fn store(mut self, cookie: StoredCookie, now: i64) -> Self {
        self.cookies.retain(|c| {
            (c.name.as_str(), c.domain.as_str(), c.path.as_str())
                != (
                    cookie.name.as_str(),
                    cookie.domain.as_str(),
                    cookie.path.as_str(),
                )
        });
        if !cookie.is_expired(now) {
            self.cookies.push(cookie);
        }
        self
    }

    /// Store the `Set-Cookie` headers of a response from `url`, returning the jar and why
    /// each header that was not stored was rejected.
    ///
    /// A header that can't be stored (malformed, wrong domain, Secure over HTTP) is left
    /// out of the jar, as RFC 6265 §5.3 says, but returned, so the user hears of it rather
    /// than wondering where the cookie went. Only a `url` that can't be parsed is an error.
    pub fn store_response_cookies(
        self,
        set_cookies: &[String],
        url: &str,
        now: i64,
    ) -> Result<(Self, Vec<CookieError>), CookieError> {
        let url = Url::parse(url).map_err(|e| CookieError::InvalidUrl {
            url: url.to_string(),
            reason: e.to_string(),
        })?;
        let (stored, rejected): (Vec<_>, Vec<_>) = set_cookies
            .iter()
            .map(|h| parse_set_cookie(h, &url, now))
            .partition(Result::is_ok);
        let jar = stored
            .into_iter()
            .flatten()
            .fold(self, |jar, c| jar.store(c, now));
        Ok((jar, rejected.into_iter().filter_map(Result::err).collect()))
    }

    /// Stores the `Set-Cookie` headers among a response's `headers` (any spelling) under
    /// the rules of `url`, the final URL after redirects: the jar, and why each header left
    /// out was. With no readable `Set-Cookie` header the jar is returned as it was.
    pub fn store_from_headers(
        self,
        headers: &[(String, String)],
        url: &str,
        now: i64,
    ) -> Result<(Self, Vec<String>), CookieError> {
        let (set_cookies, unreadable) = set_cookie_values(headers);
        let unreadable = (0..unreadable).map(|_| UNREADABLE_SET_COOKIE.to_string());
        if set_cookies.is_empty() {
            return Ok((self, unreadable.collect()));
        }
        let (jar, rejected) = self.store_response_cookies(&set_cookies, url, now)?;
        let rejected = rejected.iter().map(ToString::to_string).chain(unreadable);
        Ok((jar, rejected.collect()))
    }

    /// The `(name, value)` pairs a request to `url` should send, longest path first.
    pub fn cookies_for(&self, url: &Url, now: i64) -> Vec<(&str, &str)> {
        let mut matching: Vec<&StoredCookie> = self
            .cookies
            .iter()
            .filter(|c| c.applies_to(url, now))
            .collect();
        matching.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        matching
            .into_iter()
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect()
    }

    /// The jar without cookies that have expired by `now`.
    pub fn without_expired(mut self, now: i64) -> Self {
        self.cookies.retain(|c| !c.is_expired(now));
        self
    }

    /// The stored cookies, in the order they were stored.
    pub fn cookies(&self) -> &[StoredCookie] {
        &self.cookies
    }

    /// A jar holding exactly these cookies, as previously saved.
    pub fn from_cookies(cookies: Vec<StoredCookie>) -> Self {
        Self { cookies }
    }

    /// Editor lines for the unexpired cookies: `host name=value; Path=/; ...`.
    pub fn to_lines(&self, now: i64) -> Vec<String> {
        self.cookies
            .iter()
            .filter(|c| !c.is_expired(now))
            .map(StoredCookie::to_line)
            .collect()
    }

    /// Read editor lines written as `host name=value; attributes...`.
    ///
    /// The host is where the cookie came from: without a `Domain` attribute the
    /// cookie is sent only to that host. Blank lines and lines starting with
    /// `#` are skipped. The first bad line fails the whole edit, so nothing the
    /// user typed is dropped silently.
    pub fn from_lines<'l>(
        lines: impl IntoIterator<Item = &'l str>,
        now: i64,
    ) -> Result<Self, LineError> {
        lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| (i + 1, line.trim()))
            .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'))
            .try_fold(Self::default(), |jar, (n, line)| {
                let cookie =
                    parse_line(line, now).map_err(|reason| LineError { line: n, reason })?;
                Ok(jar.store(cookie, now))
            })
    }
}

/// One editor line: `host` then a `Set-Cookie` value, as if `https://host/` set it.
fn parse_line(line: &str, now: i64) -> Result<StoredCookie, String> {
    let (host, set_cookie) = line
        .split_once(char::is_whitespace)
        .ok_or_else(|| format!("expected `host name=value`, got {line:?}"))?;
    let origin = format!("https://{host}/");
    let url = Url::parse(&origin).map_err(|e| format!("invalid host {host:?}: {e}"))?;
    // `api/v1` or `user@api` would parse as a URL with a path or user name.
    let bare_host = url.path() == "/"
        && url.username().is_empty()
        && url.query().is_none()
        && url.fragment().is_none();
    if !bare_host {
        return Err(format!("invalid host {host:?}: expected a host name only"));
    }
    parse_set_cookie(set_cookie.trim(), &url, now)
        .map_err(|e| format!("invalid cookie for {host:?}: {e}"))
}

/// Why a `Set-Cookie` header with bytes that are not visible ASCII was not stored.
pub const UNREADABLE_SET_COOKIE: &str = "a Set-Cookie header has bytes that are not visible ASCII";

/// The `Set-Cookie` values among `headers`, any spelling. A value that is not visible ASCII
/// is skipped: the engine shows such bytes as replacement characters, so the cookie as sent
/// is lost, and storing the altered text would send back a cookie the server never set.
/// Returns the readable values and how many were skipped.
fn set_cookie_values(headers: &[(String, String)]) -> (Vec<String>, usize) {
    let (readable, unreadable): (Vec<_>, Vec<_>) = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, value)| value.clone())
        .partition(|value| {
            value
                .bytes()
                .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
        });
    (readable, unreadable.len())
}

/// The `Cookie` header to send: the request's own cookies first, then jar
/// cookies whose names the request didn't already set (explicit values win).
pub fn cookie_header(explicit: Option<&str>, from_jar: &[(&str, &str)]) -> Option<String> {
    let explicit_pairs: Vec<&str> = explicit
        .into_iter()
        .flat_map(|h| h.split(';'))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let explicit_names: Vec<&str> = explicit_pairs
        .iter()
        .map(|p| p.split_once('=').map_or(*p, |(n, _)| n).trim())
        .collect();
    let from_jar = from_jar
        .iter()
        .filter(|(name, _)| !explicit_names.contains(name))
        .map(|(name, value)| format!("{name}={value}"));
    let all: Vec<String> = explicit_pairs
        .iter()
        .map(|p| p.to_string())
        .chain(from_jar)
        .collect();
    (!all.is_empty()).then(|| all.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_visible_ascii_set_cookie_headers_are_read() {
        let headers = [
            ("Set-Cookie".to_string(), "a=1".to_string()),
            ("set-cookie".to_string(), "b=\u{FFFD}".to_string()),
            ("x-other".to_string(), "c=3".to_string()),
        ];
        assert_eq!(set_cookie_values(&headers), (vec!["a=1".to_string()], 1));
    }

    use proptest::prelude::*;

    const NOW: i64 = 1_800_000_000;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn jar_from(headers: &[(&str, &str)]) -> CookieJar {
        headers.iter().fold(CookieJar::default(), |jar, (from, h)| {
            jar.store(parse_set_cookie(h, &url(from), NOW).unwrap(), NOW)
        })
    }

    fn sent(jar: &CookieJar, to: &str) -> Vec<String> {
        jar.cookies_for(&url(to), NOW)
            .into_iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect()
    }

    #[test]
    fn host_only_cookie_is_not_sent_to_other_hosts() {
        let jar = jar_from(&[("https://api.example.com/login", "sid=1")]);
        assert_eq!(sent(&jar, "https://api.example.com/x"), ["sid=1"]);
        assert!(sent(&jar, "https://evil.test/").is_empty());
        assert!(sent(&jar, "https://example.com/").is_empty());
        assert!(sent(&jar, "https://sub.api.example.com/").is_empty());
    }

    #[test]
    fn domain_cookie_is_sent_to_subdomains_only() {
        let jar = jar_from(&[("https://api.example.com/", "sid=1; Domain=.Example.com")]);
        assert_eq!(sent(&jar, "https://example.com/"), ["sid=1"]);
        assert_eq!(sent(&jar, "https://www.example.com/"), ["sid=1"]);
        assert!(sent(&jar, "https://notexample.com/").is_empty());
        assert!(sent(&jar, "https://example.com.evil.test/").is_empty());
    }

    #[test]
    fn domain_outside_the_host_is_rejected() {
        let from = url("https://api.example.com/");
        for domain in ["other.com", "com", "pi.example.com", "sub.api.example.com"] {
            let err = parse_set_cookie(&format!("a=1; Domain={domain}"), &from, NOW).unwrap_err();
            assert!(
                matches!(err, CookieError::DomainMismatch { .. }),
                "{domain}: {err}"
            );
        }
    }

    #[test]
    fn ip_hosts_take_no_parent_domain() {
        let from = url("http://127.0.0.1:8080/");
        assert!(parse_set_cookie("a=1; Domain=0.0.1", &from, NOW).is_err());
        let jar = jar_from(&[("http://127.0.0.1:8080/", "a=1")]);
        assert_eq!(sent(&jar, "http://127.0.0.1:9090/"), ["a=1"]);
        assert!(sent(&jar, "http://127.0.0.2/").is_empty());
    }

    #[test]
    fn localhost_may_name_itself_as_domain() {
        let jar = jar_from(&[("http://localhost/", "a=1; Domain=localhost")]);
        assert_eq!(sent(&jar, "http://localhost/"), ["a=1"]);
    }

    #[test]
    fn secure_cookies_need_https_both_ways() {
        let from_http = url("http://example.com/");
        assert!(matches!(
            parse_set_cookie("a=1; Secure", &from_http, NOW),
            Err(CookieError::SecureOverHttp { .. })
        ));
        let jar = jar_from(&[("https://example.com/", "a=1; Secure")]);
        assert_eq!(sent(&jar, "https://example.com/"), ["a=1"]);
        assert!(sent(&jar, "http://example.com/").is_empty());
    }

    #[test]
    fn path_matching_follows_directories() {
        let jar = jar_from(&[("https://example.com/", "a=1; Path=/api")]);
        assert_eq!(sent(&jar, "https://example.com/api"), ["a=1"]);
        assert_eq!(sent(&jar, "https://example.com/api/v1"), ["a=1"]);
        assert!(sent(&jar, "https://example.com/apix").is_empty());
        assert!(sent(&jar, "https://example.com/").is_empty());
    }

    #[test]
    fn default_path_is_the_request_directory() {
        assert_eq!(default_path("/"), "/");
        assert_eq!(default_path(""), "/");
        assert_eq!(default_path("/login"), "/");
        assert_eq!(default_path("/api/v1/login"), "/api/v1");
        let c = parse_set_cookie("a=1; Path=relative", &url("https://e.com/x/y"), NOW).unwrap();
        assert_eq!(c.path, "/x");
    }

    #[test]
    fn longer_paths_are_sent_first() {
        let jar = jar_from(&[
            ("https://e.com/", "a=1; Path=/"),
            ("https://e.com/", "b=2; Path=/api/v1"),
            ("https://e.com/", "c=3; Path=/api"),
        ]);
        assert_eq!(sent(&jar, "https://e.com/api/v1/x"), ["b=2", "c=3", "a=1"]);
    }

    #[test]
    fn max_age_wins_over_expires() {
        let c = parse_set_cookie(
            "a=1; Max-Age=60; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
            &url("https://e.com/"),
            NOW,
        )
        .unwrap();
        assert_eq!(c.expires, Some(NOW + 60));
        let c =
            parse_set_cookie("a=1; Max-Age=99999999999999", &url("https://e.com/"), NOW).unwrap();
        assert_eq!(c.expires, Some(MAX_EXPIRES));
    }

    #[test]
    fn expired_cookies_are_neither_sent_nor_kept() {
        let jar = jar_from(&[("https://e.com/", "a=1; Max-Age=10")]);
        assert!(jar.cookies_for(&url("https://e.com/"), NOW + 10).is_empty());
        assert!(jar.clone().without_expired(NOW + 10).cookies().is_empty());
        assert_eq!(jar.without_expired(NOW + 9).cookies().len(), 1);
    }

    #[test]
    fn server_can_delete_a_cookie() {
        let jar = jar_from(&[
            ("https://e.com/", "a=1"),
            ("https://e.com/", "b=2"),
            ("https://e.com/", "a=gone; Max-Age=0"),
            (
                "https://e.com/",
                "b=gone; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
            ),
        ]);
        assert!(jar.cookies().is_empty());
    }

    #[test]
    fn same_name_on_other_path_is_a_different_cookie() {
        let jar = jar_from(&[
            ("https://e.com/", "a=1; Path=/"),
            ("https://e.com/", "a=2; Path=/x"),
            ("https://e.com/", "a=3; Path=/"),
        ]);
        assert_eq!(sent(&jar, "https://e.com/x"), ["a=2", "a=3"]);
    }

    #[test]
    fn response_cookies_skip_bad_headers_but_say_why_and_fail_on_bad_urls() {
        let headers = vec![
            "good=1; Path=/".to_string(),
            "bad=1; Domain=other.com".to_string(),
            "=novalue".to_string(),
        ];
        let (jar, rejected) = CookieJar::default()
            .store_response_cookies(&headers, "https://e.com/", NOW)
            .unwrap();
        assert_eq!(sent(&jar, "https://e.com/"), ["good=1"]);
        let reasons: Vec<String> = rejected.iter().map(ToString::to_string).collect();
        assert_eq!(reasons.len(), 2, "{reasons:?}");
        assert!(reasons[0].starts_with("Domain=other.com is not allowed for host e.com"));
        let err = CookieJar::default()
            .store_response_cookies(&headers, "not a url", NOW)
            .unwrap_err();
        assert!(err.to_string().contains("not a url"), "{err}");
    }

    #[test]
    fn editor_lines_round_trip() {
        let jar = jar_from(&[
            ("https://api.e.com/", "sid=abc; Path=/; HttpOnly; Secure"),
            (
                "https://api.e.com/",
                "pref=dark; Domain=e.com; Max-Age=3600",
            ),
        ]);
        let lines = jar.to_lines(NOW);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("api.e.com sid=abc"), "{}", lines[0]);
        assert!(!lines[0].contains("Domain"), "{}", lines[0]);
        assert!(lines[1].contains("Domain=e.com"), "{}", lines[1]);
        let back = CookieJar::from_lines(lines.iter().map(String::as_str), NOW).unwrap();
        assert_eq!(back, jar);
    }

    #[test]
    fn editor_rejects_bad_lines_with_their_number() {
        let err =
            CookieJar::from_lines(["", "# note", "api.e.com a=1", "token=abc"], NOW).unwrap_err();
        assert_eq!(err.line, 4);
        assert!(
            err.to_string().contains("expected `host name=value`"),
            "{err}"
        );

        let err = CookieJar::from_lines(["api.e.com a=1; Domain=other.com"], NOW).unwrap_err();
        assert_eq!(err.line, 1);
        assert!(err.to_string().contains("Domain=other.com"), "{err}");
        assert!(
            err.reason.starts_with("invalid cookie for \"api.e.com\": "),
            "names the host: {err}"
        );

        for bad in ["bad/host a=1", "user@host a=1", "host?q a=1", "[::1 a=1"] {
            let err = CookieJar::from_lines([bad], NOW).unwrap_err();
            assert!(err.to_string().contains("invalid host"), "{bad}: {err}");
        }
    }

    #[test]
    fn explicit_cookie_header_wins_over_the_jar() {
        assert_eq!(cookie_header(None, &[]), None);
        assert_eq!(cookie_header(Some(" ; "), &[]), None);
        assert_eq!(
            cookie_header(None, &[("a", "1"), ("b", "2")]).as_deref(),
            Some("a=1; b=2")
        );
        assert_eq!(
            cookie_header(Some("a=mine; flag"), &[("a", "jar"), ("b", "2")]).as_deref(),
            Some("a=mine; flag; b=2")
        );
    }

    #[test]
    fn errors_name_the_input() {
        let no_host = parse_set_cookie("a=1", &url("data:text/plain,x"), NOW).unwrap_err();
        assert!(no_host.to_string().contains("has no host"), "{no_host}");
        let malformed = parse_set_cookie("=1", &url("https://e.com/"), NOW).unwrap_err();
        assert!(
            malformed.to_string().contains("malformed cookie \"=1\""),
            "{malformed}"
        );
    }

    #[test]
    fn unix_now_is_after_2020() {
        assert!(unix_now() > 1_577_836_800);
    }

    fn label() -> impl Strategy<Value = String> {
        "[a-z][a-z0-9]{0,5}"
    }

    fn host() -> impl Strategy<Value = String> {
        prop::collection::vec(label(), 1..4).prop_map(|labels| labels.join("."))
    }

    proptest! {
        /// Law: a cookie never goes to a host outside the domain it was set for.
        #[test]
        fn never_sent_outside_its_domain(
            from in host(),
            to in host(),
            use_parent in any::<bool>(),
        ) {
            let domain_attr = if use_parent {
                from.split_once('.').map(|(_, parent)| format!("; Domain={parent}"))
            } else {
                None
            };
            let header = format!("a=1{}", domain_attr.unwrap_or_default());
            if let Ok(c) = parse_set_cookie(&header, &url(&format!("https://{from}/")), NOW) {
                let jar = CookieJar::default().store(c.clone(), NOW);
                let got = !jar.cookies_for(&url(&format!("https://{to}/")), NOW).is_empty();
                let allowed = if c.host_only {
                    to == c.domain
                } else {
                    to == c.domain || to.ends_with(&format!(".{}", c.domain))
                };
                prop_assert_eq!(got, allowed);
            }
        }

        /// Law: editor lines read back as the same jar.
        #[test]
        fn lines_round_trip(
            entries in prop::collection::vec(
                (host(), "[a-z]{1,6}", "[A-Za-z0-9]{0,8}", any::<bool>(), any::<bool>(), prop::option::of(1i64..100_000_000)),
                0..6,
            ),
        ) {
            let jar = entries.iter().fold(CookieJar::default(), |jar, (h, name, value, secure, parent, age)| {
                let mut header = format!("{name}={value}");
                if *secure { header.push_str("; Secure"); }
                if let (true, Some((_, p))) = (*parent, h.split_once('.')) {
                    header.push_str(&format!("; Domain={p}"));
                }
                if let Some(age) = age { header.push_str(&format!("; Max-Age={age}")); }
                match parse_set_cookie(&header, &url(&format!("https://{h}/")), NOW) {
                    Ok(c) => jar.store(c, NOW),
                    Err(_) => jar,
                }
            });
            let lines = jar.to_lines(NOW);
            let back = CookieJar::from_lines(lines.iter().map(String::as_str), NOW).unwrap();
            prop_assert_eq!(back, jar);
        }

        /// Law: storing the same cookie twice is the same as storing it once.
        #[test]
        fn store_is_idempotent(from in host(), name in "[a-z]{1,4}", value in "[a-z0-9]{0,4}") {
            let c = parse_set_cookie(&format!("{name}={value}"), &url(&format!("https://{from}/")), NOW).unwrap();
            let once = CookieJar::default().store(c.clone(), NOW);
            let twice = once.clone().store(c, NOW);
            prop_assert_eq!(once, twice);
        }
    }
}
