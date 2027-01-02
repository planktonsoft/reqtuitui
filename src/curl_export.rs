//! A request as the `curl` command that sends it, for pasting into a chat or a bug report.
//!
//! The rule: the command sends what the app's engine would send for the request: its
//! method, URL, headers sorted by name (one per name, as the app holds them), the
//! `Content-Type` its body type implies when it sets none, and its body; `-L` because the
//! engine follows redirects, and `-k` when the environment turns certificate checks off.
//! Every word is quoted for a POSIX shell, so pasting it runs exactly this request, and the
//! app's own curl import reads it back as the same request.
//!
//! A body that is one file (`< path`) goes out as `--data-binary @path`, and a multipart
//! body of text and file fields as one `--form-string` or `-F` per field, so the command
//! reads the files itself. A body that mixes text and file lines any other way is copied as
//! written.

use reqwest::Url;

use crate::body_files::{self, Field};
use crate::client_cert::ClientCertificate;
use crate::cookies::{CookieJar, cookie_header};
use crate::engine::default_content_type;
use crate::models::{ApiRequest, BodyType, Environment, HttpMethod};
use crate::parser::TemplateParser;

/// `request` as a curl command, one option per line; `insecure` adds `-k`, and a client
/// `certificate` its `--cert` and `--key`.
pub fn command(
    request: &ApiRequest,
    insecure: bool,
    certificate: Option<&ClientCertificate>,
) -> String {
    let mut words: Vec<String> = vec!["curl".into()];
    words.extend(method(request));
    words.push(quote(request.url.trim()));
    let flags = [("-L", !request.directives.no_redirect), ("-k", insecure)];
    words.extend(
        flags
            .iter()
            .filter(|(_, on)| *on)
            .map(|(f, _)| f.to_string()),
    );
    words.extend(timeouts(&request.directives));
    words.extend(certificate_words(certificate));
    words.extend(
        certificate
            .filter(|c| is_bundle(&c.certificate))
            .map(|_| "--cert-type P12".to_string()),
    );
    words.extend(
        headers(request)
            .into_iter()
            .map(|h| format!("-H {}", quote(&h))),
    );
    words.extend(body_words(request));
    words.join(" \\\n  ")
}

/// The options that present `certificate`, each path quoted, as curl or oha read them.
pub fn certificate_words(certificate: Option<&ClientCertificate>) -> Vec<String> {
    let Some(certificate) = certificate else {
        return vec![];
    };
    let key = certificate.key.as_deref();
    std::iter::once(format!("--cert {}", quote(&certificate.certificate)))
        .chain(key.map(|key| format!("--key {}", quote(key))))
        .collect()
}

/// Whether `path` names a PKCS#12 bundle, which curl reads only when told its type; the
/// passphrase is left out, so curl asks for it.
fn is_bundle(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".p12") || lower.ends_with(".pfx")
}

/// curl's options for the timeouts `directives` set, in seconds as curl reads them.
fn timeouts(directives: &crate::directives::Directives) -> Vec<String> {
    [
        ("--max-time", directives.timeout),
        ("--connect-timeout", directives.connection_timeout),
    ]
    .into_iter()
    .filter_map(|(option, time)| Some(format!("{option} {}", time?.as_secs_f64())))
    .collect()
}

/// The options that send `request`'s body: its fields, the file it is, or its text.
fn body_words(request: &ApiRequest) -> Vec<String> {
    if let Some(fields) = form(request) {
        return fields.iter().map(form_word).collect();
    }
    match body(request) {
        None => vec![],
        Some(body) => match body_files::single_file(body) {
            Some(path) => vec![format!("--data-binary {}", quote(&format!("@{path}")))],
            None => vec![format!("--data-raw {}", quote(body))],
        },
    }
}

/// curl's option for one multipart field: `--form-string` for text, which curl sends as
/// is even when it starts with `@` or `<`; `-F name=@path` for a file.
fn form_word(field: &Field) -> String {
    match field {
        Field::Text { name, value } => {
            format!("--form-string {}", quote(&format!("{name}={value}")))
        }
        Field::File { name, .. } => format!("-F {}", quote(&file_field(name, field))),
    }
}

/// A file field as curl and oha's `-F` write it: `name=@path`, then its file name and type.
pub fn file_field(name: &str, field: &Field) -> String {
    let Field::File {
        path,
        filename,
        content_type,
        ..
    } = field
    else {
        return name.to_string();
    };
    let options = [("filename", filename), ("type", content_type)];
    let mut word = format!("{name}=@{path}");
    for (key, value) in options {
        if let Some(value) = value {
            word.push_str(&format!(";{key}={value}"));
        }
    }
    word
}

/// The fields of `request`'s body, when it is a multipart one a command can build itself
/// (see [`body_files::form_fields`]).
pub fn form(request: &ApiRequest) -> Option<Vec<Field>> {
    let content_type = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .filter(|value| body_files::is_multipart(value))?;
    body_files::form_fields(body(request)?, content_type)
}

/// The method option: none for a plain GET, `-I` for HEAD (curl's `-X HEAD` waits for a
/// body that never comes), and `-X` otherwise, also for a GET with a body, which curl
/// would else send as POST.
fn method(request: &ApiRequest) -> Option<String> {
    let has_body = body(request).is_some();
    match request.method {
        HttpMethod::GET if !has_body => None,
        HttpMethod::POST if has_body => None,
        HttpMethod::HEAD => Some("-I".into()),
        ref other => Some(format!("-X {other:?}")),
    }
}

/// The header lines sent, as curl's `-H` writes them.
fn headers(request: &ApiRequest) -> Vec<String> {
    header_pairs(request, form(request).is_some())
        .into_iter()
        .map(|(n, v)| header_line(&n, &v))
        .collect()
}

/// The headers sent, sorted by name: the request's own, without `Content-Length` (the
/// client sets it from the body, as the engine does), plus the `Content-Type` of its body
/// type when it sets none. A body sent `by_fields` drops its `Content-Type` too: the
/// command writes its own, with its own boundary.
pub fn header_pairs(request: &ApiRequest, by_fields: bool) -> Vec<(String, String)> {
    let mut lines: Vec<(String, String)> = request
        .headers
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("content-length"))
        .filter(|(name, _)| !(by_fields && name.eq_ignore_ascii_case("content-type")))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let has_type = by_fields
        || lines
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case("content-type"));
    let implied = body(request).and(default_content_type(&request.body.body_type));
    if let (false, Some(content_type)) = (has_type, implied) {
        lines.push(("Content-Type".into(), content_type.into()));
    }
    lines.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    lines
}

/// `-H`'s form for a header: `Name: value`, or `Name;` for an empty value, since curl
/// reads `Name:` with nothing after it as "don't send Name". curl trims the value, as
/// HTTP ignores the whitespace around it.
fn header_line(name: &str, value: &str) -> String {
    match value.trim() {
        "" => format!("{name};"),
        value => format!("{name}: {value}"),
    }
}

/// The body sent: the text, for a body type that has one; none for HEAD, which curl can't
/// send with a body.
pub fn body(request: &ApiRequest) -> Option<&str> {
    match (&request.method, &request.body.body_type) {
        (HttpMethod::HEAD, _) | (_, BodyType::None) => None,
        _ => request.body.content.as_deref(),
    }
}

/// `word` as one POSIX shell word: as is when it holds only characters no shell treats
/// specially, else in single quotes, each `'` written as `'\''`.
pub fn quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&b));
    match plain {
        true => word.to_string(),
        false => format!("'{}'", word.replace('\'', r"'\''")),
    }
}

/// `request` with the environment's values filled in, a Basic `Authorization` written in
/// plain words encoded, and the jar's cookies for its URL added to its `Cookie` header (its
/// own cookies win a clash), as the engine sends it at time `now`. An OAuth2
/// `{{$auth.token(..)}}` stays as written: copying never fetches a token.
pub fn filled(
    mut request: ApiRequest,
    env: Option<&Environment>,
    jar: &CookieJar,
    now: i64,
) -> ApiRequest {
    let parser = TemplateParser::new();
    let fill = |text: &str| parser.parse_string(text, env);
    // Marked, not yet encoded: tokens may be filled in after, and the copy encodes it.
    request.url = crate::sent_url::fill_all(&request.url, fill);
    request.headers = request
        .headers
        .iter()
        .map(|(name, value)| {
            let name = fill(name);
            let value = crate::auth::sent_header(&name, fill(value));
            (name, value)
        })
        .collect();
    request.body.content = request.body.content.as_deref().map(fill);
    with_jar_cookies(request, jar, now)
}

/// `request` with the cookies `jar` holds for its URL at time `now` merged into its
/// `Cookie` header; a URL that doesn't parse gets none.
fn with_jar_cookies(mut request: ApiRequest, jar: &CookieJar, now: i64) -> ApiRequest {
    let Ok(url) = Url::parse(&crate::sent_url::sent(&request.url)) else {
        return request;
    };
    let own = request
        .headers
        .keys()
        .find(|name| name.eq_ignore_ascii_case("cookie"))
        .cloned();
    let explicit = own
        .as_ref()
        .and_then(|name| request.headers.get(name))
        .cloned();
    if let Some(merged) = cookie_header(explicit.as_deref(), &jar.cookies_for(&url, now)) {
        request
            .headers
            .insert(own.unwrap_or_else(|| "Cookie".into()), merged);
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::parse_curl;
    use crate::models::RequestBody;
    use proptest::prelude::*;
    use std::collections::{BTreeMap, HashMap};

    fn request(method: HttpMethod, body_type: BodyType, body: Option<&str>) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "r".into(),
            name: "R".into(),
            url: "https://example.com/a?b=1".into(),
            method,
            headers: HashMap::new(),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type,
                content: body.map(str::to_string),
            },
            save_to: None,
            directives: Default::default(),
        }
    }

    fn get() -> ApiRequest {
        request(HttpMethod::GET, BodyType::None, None)
    }

    fn with_headers(mut request: ApiRequest, headers: &[(&str, &str)]) -> ApiRequest {
        request.headers = headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        request
    }

    #[test]
    fn quote_leaves_plain_words_and_single_quotes_the_rest() {
        for (word, want) in [
            ("https://h/a?b", "'https://h/a?b'"),
            (
                "https://h/a-b_c.d:8,e=f@g%h+i",
                "https://h/a-b_c.d:8,e=f@g%h+i",
            ),
            ("", "''"),
            ("a b", "'a b'"),
            ("it's", r"'it'\''s'"),
            ("$HOME `x` \\ \"q\"", "'$HOME `x` \\ \"q\"'"),
            ("line\nnext", "'line\nnext'"),
            ("{{token}}", "'{{token}}'"),
        ] {
            assert_eq!(quote(word), want, "{word:?}");
        }
    }

    #[test]
    fn a_plain_get_has_no_method_option() {
        assert_eq!(
            command(&get(), false, None),
            "curl \\\n  'https://example.com/a?b=1' \\\n  -L"
        );
    }

    #[test]
    fn insecure_adds_k_after_l() {
        assert!(command(&get(), true, None).ends_with("-L \\\n  -k"));
    }

    #[test]
    fn a_client_certificate_adds_cert_and_its_key_file() {
        let separate = ClientCertificate {
            certificate: "/w/http/me.crt".into(),
            key: Some("/w/my keys/me.key".into()),
            passphrase: None,
        };
        assert!(
            command(&get(), true, Some(&separate))
                .ends_with("-k \\\n  --cert /w/http/me.crt \\\n  --key '/w/my keys/me.key'")
        );
        let together = ClientCertificate {
            certificate: "/w/both.pem".into(),
            key: None,
            passphrase: None,
        };
        assert!(command(&get(), false, Some(&together)).ends_with("-L \\\n  --cert /w/both.pem"));
    }

    #[test]
    fn a_bundle_is_named_p12_and_no_passphrase_is_copied() {
        for name in ["/w/me.p12", "/w/ME.PFX"] {
            let bundle = ClientCertificate {
                certificate: name.into(),
                key: None,
                passphrase: Some(crate::client_cert::Passphrase::new("s3cret")),
            };
            let copied = command(&get(), false, Some(&bundle));
            assert!(
                copied.ends_with(&format!("--cert {name} \\\n  --cert-type P12")),
                "{copied}"
            );
            assert!(!copied.contains("s3cret"), "{copied}");
        }
    }

    #[test]
    fn directives_drop_l_and_add_curls_timeouts_in_seconds() {
        let request = ApiRequest {
            directives: Box::new(crate::directives::read([
                "# @no-redirect",
                "# @timeout 2 m",
                "# @connection-timeout 500 ms",
            ])),
            ..get()
        };
        assert_eq!(
            command(&request, true, None),
            "curl \\\n  'https://example.com/a?b=1' \\\n  -k \\\n  --max-time 120 \\\n  --connect-timeout 0.5"
        );
    }

    #[test]
    fn the_method_option_is_the_one_curl_needs() {
        let cases = [
            (
                HttpMethod::GET,
                BodyType::RawText,
                Some("x"),
                Some("-X GET"),
            ),
            (HttpMethod::POST, BodyType::RawText, Some("x"), None),
            (HttpMethod::POST, BodyType::None, Some("x"), Some("-X POST")),
            (HttpMethod::PUT, BodyType::None, None, Some("-X PUT")),
            (
                HttpMethod::DELETE,
                BodyType::RawJson,
                Some("{}"),
                Some("-X DELETE"),
            ),
            (
                HttpMethod::PATCH,
                BodyType::RawJson,
                Some("{}"),
                Some("-X PATCH"),
            ),
            (
                HttpMethod::OPTIONS,
                BodyType::None,
                None,
                Some("-X OPTIONS"),
            ),
            (HttpMethod::HEAD, BodyType::RawText, Some("x"), Some("-I")),
        ];
        for (method, body_type, body, want) in cases {
            let label = format!("{method:?} {body_type:?}");
            let words = command(&request(method, body_type, body), false, None);
            let second = words.split(" \\\n  ").nth(1).unwrap();
            match want {
                Some(option) => assert_eq!(second, option, "{label}"),
                None => assert!(second.starts_with('\''), "{label}: {second}"),
            }
        }
    }

    #[test]
    fn head_and_bodyless_types_send_no_data() {
        for (method, body_type) in [
            (HttpMethod::HEAD, BodyType::RawJson),
            (HttpMethod::POST, BodyType::None),
        ] {
            let text = command(&request(method, body_type, Some("{}")), false, None);
            assert!(!text.contains("--data-raw"), "{text}");
            assert!(!text.contains("Content-Type"), "{text}");
        }
    }

    #[test]
    fn a_body_type_without_content_sends_nothing() {
        let text = command(
            &request(HttpMethod::PUT, BodyType::RawJson, None),
            false,
            None,
        );
        assert!(!text.contains("--data-raw") && !text.contains("Content-Type"));
    }

    #[test]
    fn headers_are_sorted_by_name_without_content_length() {
        let req = with_headers(
            get(),
            &[
                ("x-b", "2"),
                ("Accept", "*/*"),
                ("Content-Length", "9"),
                ("X-a", "1"),
            ],
        );
        assert_eq!(
            command(&req, false, None),
            "curl \\\n  'https://example.com/a?b=1' \\\n  -L \\\n  \
             -H 'Accept: */*' \\\n  -H 'X-a: 1' \\\n  -H 'x-b: 2'"
        );
    }

    #[test]
    fn an_empty_header_ends_with_a_semicolon_and_values_are_trimmed() {
        let req = with_headers(get(), &[("A", "  "), ("B", " x y ")]);
        assert!(command(&req, false, None).ends_with("-H 'A;' \\\n  -H 'B: x y'"));
    }

    #[test]
    fn the_body_type_implies_a_content_type_unless_one_is_set() {
        for (body_type, want) in [
            (BodyType::RawJson, "application/json"),
            (BodyType::RawText, "text/plain"),
            (BodyType::FormData, "application/x-www-form-urlencoded"),
        ] {
            let text = command(
                &request(HttpMethod::POST, body_type, Some("a=1")),
                false,
                None,
            );
            assert!(
                text.contains(&format!("-H 'Content-Type: {want}'")),
                "{text}"
            );
            assert!(text.ends_with("--data-raw a=1"), "{text}");
        }
        let own = with_headers(
            request(HttpMethod::POST, BodyType::RawJson, Some("{}")),
            &[("content-type", "application/vnd.api+json")],
        );
        let text = command(&own, false, None);
        assert!(text.contains("-H 'content-type: application/vnd.api+json'"));
        assert_eq!(text.matches("ontent-").count(), 1, "{text}");
    }

    fn env(vars: &[(&str, &str)]) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            accept_invalid_certs: false,
            auth: Default::default(),
            id: "e".into(),
            name: "Dev".into(),
            variables: vars
                .iter()
                .map(|(k, v)| crate::models::EnvVariable {
                    key: k.to_string(),
                    value: v.to_string(),
                    enabled: true,
                    private: false,
                })
                .collect(),
        }
    }

    #[test]
    fn filled_fills_url_headers_and_body_from_the_environment() {
        let mut req = with_headers(
            request(
                HttpMethod::POST,
                BodyType::RawJson,
                Some("{\"t\":\"{{tok}}\"}"),
            ),
            &[("X-{{name}}", "Bearer {{tok}}")],
        );
        req.url = "{{base}}/a".into();
        let env = env(&[("base", "https://h"), ("tok", "s3"), ("name", "Auth")]);
        let sent = filled(req, Some(&env), &CookieJar::default(), 0);
        assert_eq!(crate::sent_url::sent(&sent.url), "https://h/a");
        assert_eq!(
            sent.headers,
            HashMap::from([("X-Auth".to_string(), "Bearer s3".to_string())])
        );
        assert_eq!(sent.body.content.as_deref(), Some("{\"t\":\"s3\"}"));
    }

    #[test]
    fn filled_encodes_a_basic_auth_written_in_plain_words() {
        let req = with_headers(get(), &[("authorization", "Basic {{user}} pw")]);
        let env = env(&[("user", "ann")]);
        let sent = filled(req, Some(&env), &CookieJar::default(), 0);
        assert_eq!(
            sent.headers,
            HashMap::from([("authorization".to_string(), "Basic YW5uOnB3".to_string())])
        );
    }

    #[test]
    fn filled_adds_the_jars_cookies_and_the_requests_own_win() {
        let jar = CookieJar::from_lines(["example.com a=jar", "example.com b=jar"], 0).unwrap();
        let own = with_headers(get(), &[("cookie", "a=own")]);
        let sent = filled(own, None, &jar, 0);
        assert_eq!(
            sent.headers,
            HashMap::from([("cookie".to_string(), "a=own; b=jar".to_string())])
        );
        let sent = filled(get(), None, &jar, 0);
        assert_eq!(
            sent.headers,
            HashMap::from([("Cookie".to_string(), "a=jar; b=jar".to_string())])
        );
    }

    #[test]
    fn filled_adds_no_cookies_for_another_host_or_an_unparsable_url() {
        let jar = CookieJar::from_lines(["other.org a=1"], 0).unwrap();
        assert!(filled(get(), None, &jar, 0).headers.is_empty());
        let mut bad = get();
        bad.url = "not a url".into();
        let jar = CookieJar::from_lines(["example.com a=1"], 0).unwrap();
        assert!(filled(bad, None, &jar, 0).headers.is_empty());
    }

    fn upload(body: &str, content_type: &str) -> ApiRequest {
        let mut request = request(HttpMethod::POST, BodyType::RawText, Some(body));
        request.headers = [
            ("Content-Type".to_string(), content_type.to_string()),
            ("X-Key".to_string(), "k".to_string()),
        ]
        .into();
        request
    }

    #[test]
    fn a_body_that_is_one_file_is_sent_from_that_file() {
        let text = command(&upload("< http/my photo.jpg\n", "image/jpeg"), false, None);
        assert!(
            text.ends_with("--data-binary '@http/my photo.jpg'"),
            "{text}"
        );
        let back = parse_curl(&text).unwrap();
        assert_eq!(back.body.content.as_deref(), Some("< http/my photo.jpg"));
    }

    #[test]
    fn a_multipart_body_is_sent_as_its_fields_with_curls_own_boundary() {
        let body = "--X\nContent-Disposition: form-data; name=\"note\"\n\n@not a file\n--X\nContent-Disposition: form-data; name=\"photo\"; filename=\"b.jpg\"\nContent-Type: image/jpeg\n\n< http/beach.jpg\n--X--";
        let text = command(
            &upload(body, "multipart/form-data; boundary=X"),
            false,
            None,
        );
        assert_eq!(
            text,
            "curl \\\n  'https://example.com/a?b=1' \\\n  -L \\\n  -H 'X-Key: k' \\\n  --form-string 'note=@not a file' \\\n  -F 'photo=@http/beach.jpg;filename=b.jpg;type=image/jpeg'"
        );
        // Multipart that isn't fields of text or one file each goes out as written.
        let mixed = "--X\nContent-Disposition: form-data; name=\"a\"\n\nv\n< f\n--X--";
        let text = command(
            &upload(mixed, "multipart/form-data; boundary=X"),
            false,
            None,
        );
        assert!(
            text.contains("-H 'Content-Type: multipart/form-data; boundary=X'"),
            "{text}"
        );
        assert!(text.contains("--data-raw"), "{text}");
    }

    // --- The law: the app's curl import reads the command back as the same request ---

    /// What goes on the wire for `request`: method, URL, header names (case-insensitive)
    /// and values with the implied Content-Type, and the body.
    type Sent = (String, String, BTreeMap<String, String>, Option<String>);

    fn sent(request: &ApiRequest) -> Sent {
        let headers = headers(request)
            .into_iter()
            .map(|line| {
                let (name, value) = line
                    .split_once(": ")
                    .unwrap_or_else(|| (line.strip_suffix(';').unwrap(), ""));
                (name.to_ascii_lowercase(), value.to_string())
            })
            .collect();
        (
            format!("{:?}", request.method),
            request.url.trim().to_string(),
            headers,
            body(request).map(str::to_string),
        )
    }

    fn imported(request: &ApiRequest) -> Sent {
        let content_type = request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("content-type"));
        let body = match (&request.body.body_type, content_type) {
            (BodyType::None, None) => None,
            _ => request.body.content.clone(),
        };
        (
            format!("{:?}", request.method),
            request.url.clone(),
            request
                .headers
                .iter()
                .map(|(n, v)| (n.to_ascii_lowercase(), v.clone()))
                .collect(),
            body,
        )
    }

    fn method_strategy() -> impl Strategy<Value = HttpMethod> {
        prop::sample::select(vec![
            HttpMethod::GET,
            HttpMethod::POST,
            HttpMethod::PUT,
            HttpMethod::DELETE,
            HttpMethod::PATCH,
            HttpMethod::OPTIONS,
            HttpMethod::HEAD,
        ])
    }

    fn body_type_strategy() -> impl Strategy<Value = BodyType> {
        prop::sample::select(vec![
            BodyType::None,
            BodyType::RawJson,
            BodyType::RawText,
            BodyType::FormData,
        ])
    }

    /// Text a shell would mangle if quoted wrongly: quotes, `$`, backslashes, spaces.
    const NASTY: &str = "[a-zA-Z0-9 '\"$`\\\\!*?&;|<>(){}#~é-]";

    fn regex(pattern: &str) -> prop::string::RegexGeneratorStrategy<String> {
        prop::string::string_regex(pattern).unwrap()
    }

    fn header_strategy() -> impl Strategy<Value = (String, String)> {
        (
            "[A-Za-z][A-Za-z0-9-]{0,8}",
            regex(&format!("({NASTY}{{0,12}}[a-z0-9'\"$])?")),
        )
            .prop_filter("not a header curl sets itself", |(name, _)| {
                !name.eq_ignore_ascii_case("content-length")
            })
    }

    fn request_strategy() -> impl Strategy<Value = ApiRequest> {
        (
            method_strategy(),
            regex("https://h/[a-z0-9{}'$ ]{0,10}"),
            prop::collection::vec(header_strategy(), 0..5),
            body_type_strategy(),
            prop::option::of(regex(&format!("({NASTY}|\n){{0,30}}"))),
        )
            .prop_map(|(method, url, headers, body_type, content)| {
                let mut unique: BTreeMap<String, (String, String)> = BTreeMap::new();
                for (name, value) in headers {
                    unique.insert(name.to_ascii_lowercase(), (name, value));
                }
                ApiRequest {
                    in_place: Default::default(),
                    imports: vec![],
                    id: "r".into(),
                    name: "R".into(),
                    url,
                    method,
                    headers: unique.into_values().collect(),
                    response_handlers: vec![],
                    pre_request: vec![],
                    body: RequestBody { body_type, content },
                    save_to: None,
                    directives: Default::default(),
                }
            })
    }

    proptest! {
        #[test]
        fn importing_the_command_gives_back_the_same_request(
            request in request_strategy(),
            insecure in any::<bool>(),
            certificate in proptest::option::of(("[ -~]{1,12}", proptest::option::of("[ -~]{1,12}"))),
        ) {
            // A client certificate belongs to the environment, so importing leaves it out.
            let certificate = certificate.map(|(certificate, key)| ClientCertificate { certificate, key, passphrase: None });
            let text = command(&request, insecure, certificate.as_ref());
            let back = parse_curl(&text).map_err(|e| TestCaseError::fail(format!("{e}\n{text}")))?;
            prop_assert_eq!(imported(&back), sent(&request), "{}", text);
        }
    }
}
