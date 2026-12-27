//! A request as the `oha` command that sends it under load, for a CI smoke-load step.
//!
//! The rule: the command sends what the app's engine would send for the request, on one
//! line, every word quoted for a POSIX shell: its method (`-m`), headers sorted by name
//! (`-H`, as the curl export writes them), its body (`-d`), `-r 10` because the engine
//! follows up to 10 redirects where oha follows none, `--insecure` when the environment
//! turns certificate checks off, and the URL last. It says nothing about load (`-q`, `-z`,
//! `-c`, the output format): the caller adds those after it.
//!
//! A body that is one file (`< path`) goes out as `-D path`, and a multipart body of text
//! and file fields as one `-F` per field, so oha reads the files itself. oha's `-F` reads a
//! text value starting with `@` or `<`, or holding `;`, as more than text, so a body with
//! one is sent as written instead.

use crate::body_files::{self, Field};
use crate::client_cert::ClientCertificate;
use crate::curl_export::{body, certificate_words, file_field, form, header_pairs, quote};
use crate::models::ApiRequest;

/// The redirects reqwest's default policy, which the engine uses, follows.
const REDIRECTS: &str = "10";

/// `request` as an oha command on one line; `insecure` adds `--insecure`, and a client
/// `certificate` its `--cert` and `--key`.
pub fn command(
    request: &ApiRequest,
    insecure: bool,
    certificate: Option<&ClientCertificate>,
) -> String {
    let mut words = vec![
        "oha".to_string(),
        "-m".into(),
        format!("{:?}", request.method),
    ];
    let fields = form(request).and_then(|fields| fields.iter().map(form_word).collect());
    for (name, value) in header_pairs(request, fields.is_some()) {
        words.push("-H".into());
        words.push(quote(&format!("{name}: {}", value.trim())));
    }
    words.extend(body_words(request, fields));
    let redirects = match request.directives.no_redirect {
        true => "0",
        false => REDIRECTS,
    };
    words.extend(["-r".into(), redirects.into()]);
    // oha has no connect timeout of its own, so `@connection-timeout` stays out.
    if let Some(timeout) = request.directives.timeout {
        words.extend(["-t".into(), format!("{}ms", timeout.as_millis())]);
    }
    if insecure {
        words.push("--insecure".into());
    }
    words.extend(certificate_words(certificate));
    words.push(quote(request.url.trim()));
    words.join(" ")
}

/// The options that send `request`'s body: its `fields` when oha can send them, else the
/// file it is, or its text.
fn body_words(request: &ApiRequest, fields: Option<Vec<String>>) -> Vec<String> {
    if let Some(words) = fields {
        return words;
    }
    match body(request) {
        None => vec![],
        Some(body) => match body_files::single_file(body) {
            Some(path) => vec!["-D".into(), quote(path)],
            None => vec!["-d".into(), quote(body)],
        },
    }
}

/// oha's `-F` for one field, or none for a text value oha would read as more than text.
fn form_word(field: &Field) -> Option<String> {
    let word = match field {
        Field::Text { value, .. } if value.starts_with(['@', '<']) || value.contains(';') => {
            return None;
        }
        Field::Text { name, value } => format!("{name}={value}"),
        Field::File { name, .. } => file_field(name, field),
    };
    Some(format!("-F {}", quote(&word)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::split_args;
    use crate::models::{BodyType, HttpMethod, RequestBody};
    use proptest::prelude::*;

    fn request(
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<(BodyType, &str)>,
    ) -> ApiRequest {
        let (body_type, content) = body.map_or((BodyType::None, None), |(t, c)| (t, Some(c)));
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "r".into(),
            name: "r".into(),
            url: url.into(),
            method,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type,
                content: content.map(String::from),
            },
            save_to: None,
            directives: Default::default(),
        }
    }

    #[test]
    fn a_get_is_its_method_redirects_and_url() {
        let get = request(HttpMethod::GET, "https://h/me?x=1", &[], None);
        assert_eq!(
            command(&get, false, None),
            "oha -m GET -r 10 'https://h/me?x=1'"
        );
        assert_eq!(
            command(&get, true, None),
            "oha -m GET -r 10 --insecure 'https://h/me?x=1'"
        );
        let certificate = ClientCertificate {
            certificate: "/w/me.crt".into(),
            key: Some("/w/me.key".into()),
            passphrase: None,
        };
        assert_eq!(
            command(&get, false, Some(&certificate)),
            "oha -m GET -r 10 --cert /w/me.crt --key /w/me.key 'https://h/me?x=1'"
        );
        let directed = ApiRequest {
            directives: Box::new(crate::directives::read([
                "# @no-redirect",
                "# @timeout 1500 ms",
                "# @connection-timeout 2",
            ])),
            ..get
        };
        assert_eq!(
            command(&directed, false, None),
            "oha -m GET -r 0 -t 1500ms 'https://h/me?x=1'",
            "oha has no connect timeout"
        );
    }

    #[test]
    fn a_post_carries_sorted_headers_its_implied_type_and_its_body() {
        let post = request(
            HttpMethod::POST,
            "http://h/login",
            &[
                ("X-Trace", " t "),
                ("Authorization", "Bearer abc"),
                ("Content-Length", "9"),
            ],
            Some((BodyType::RawJson, r#"{"u":"it's"}"#)),
        );
        assert_eq!(
            command(&post, false, None),
            r#"oha -m POST -H 'Authorization: Bearer abc' -H 'Content-Type: application/json' -H 'X-Trace: t' -d '{"u":"it'\''s"}' -r 10 http://h/login"#
        );
    }

    #[test]
    fn head_and_a_body_type_of_none_send_no_body() {
        let head = request(
            HttpMethod::HEAD,
            "http://h/",
            &[],
            Some((BodyType::RawText, "x")),
        );
        assert_eq!(command(&head, false, None), "oha -m HEAD -r 10 http://h/");
        let none = request(HttpMethod::POST, "http://h/", &[], None);
        assert!(!command(&none, false, None).contains(" -d "));
    }

    const UPLOAD: &str = "--X\nContent-Disposition: form-data; name=\"note\"\n\nhi there\n--X\nContent-Disposition: form-data; name=\"photo\"; filename=\"b.jpg\"\n\n< http/b.jpg\n--X--";

    #[test]
    fn file_bodies_and_multipart_fields_are_read_by_oha() {
        let file = request(
            HttpMethod::PUT,
            "http://h/",
            &[],
            Some((BodyType::RawText, "< http/a b.bin")),
        );
        assert_eq!(
            command(&file, false, None),
            "oha -m PUT -H 'Content-Type: text/plain' -D 'http/a b.bin' -r 10 http://h/"
        );
        let multipart = [("Content-Type", "multipart/form-data; boundary=X")];
        let form = request(
            HttpMethod::POST,
            "http://h/",
            &multipart,
            Some((BodyType::RawText, UPLOAD)),
        );
        assert_eq!(
            command(&form, false, None),
            "oha -m POST -F 'note=hi there' -F 'photo=@http/b.jpg;filename=b.jpg' -r 10 http://h/"
        );
    }

    #[test]
    fn a_field_oha_would_misread_sends_the_body_as_written() {
        let multipart = [("Content-Type", "multipart/form-data; boundary=X")];
        for value in ["@home", "<x", "a;b"] {
            let body = UPLOAD.replace("hi there", value);
            let form = request(
                HttpMethod::POST,
                "http://h/",
                &multipart,
                Some((BodyType::RawText, &body)),
            );
            let text = command(&form, false, None);
            assert!(
                text.contains("-H 'Content-Type: multipart/form-data; boundary=X'"),
                "{text}"
            );
            assert!(text.contains(" -d ") && !text.contains(" -F "), "{text}");
        }
    }

    /// What the words of an oha command say is sent: the method, headers, body and URL.
    fn read_back(command: &str) -> (String, Vec<String>, Option<String>, String) {
        let words = split_args(command).unwrap();
        assert_eq!(words[0], "oha");
        let (mut method, mut headers, mut body) = (String::new(), vec![], None);
        let mut rest = words[1..words.len() - 1].iter();
        while let Some(flag) = rest.next() {
            match flag.as_str() {
                "-m" => method = rest.next().unwrap().clone(),
                "-H" => headers.push(rest.next().unwrap().clone()),
                "-d" => body = rest.next().cloned(),
                "-D" => body = rest.next().map(|path| format!("< {path}")),
                "-r" => assert_eq!(rest.next().unwrap(), REDIRECTS),
                "--insecure" => {}
                other => panic!("unexpected word {other:?}"),
            }
        }
        (method, headers, body, words.last().unwrap().clone())
    }

    fn methods() -> impl Strategy<Value = HttpMethod> {
        prop_oneof![
            Just(HttpMethod::GET),
            Just(HttpMethod::POST),
            Just(HttpMethod::PUT),
            Just(HttpMethod::PATCH),
            Just(HttpMethod::DELETE),
        ]
    }

    proptest! {
        /// The command splits back, as a shell would, into the request the engine sends.
        #[test]
        fn the_command_reads_back_as_the_request(
            method in methods(),
            path in "[a-z0-9/._~-]{0,12}",
            query in "[ -~]{0,12}",
            headers in proptest::collection::btree_map("[A-Za-z][A-Za-z0-9-]{0,8}", "[ -~]{0,16}", 0..4),
            body in proptest::option::of("[ -~\n]{0,24}"),
            insecure in any::<bool>(),
        ) {
            let headers: Vec<(&str, &str)> = headers
                .iter()
                .filter(|(n, _)| !n.eq_ignore_ascii_case("content-length"))
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            let url = format!("http://h/{path}?{query}");
            let req = request(
                method.clone(),
                &url,
                &headers,
                body.as_deref().map(|b| (BodyType::RawText, b)),
            );
            let (m, h, b, u) = read_back(&command(&req, insecure, None));
            prop_assert_eq!(m, format!("{method:?}"));
            prop_assert_eq!(u, url.trim());
            let expected: Vec<String> = header_pairs(&req, false)
                .iter()
                .map(|(n, v)| format!("{n}: {}", v.trim()))
                .collect();
            prop_assert_eq!(h, expected);
            // A body that is one file goes as `-D path`, which reads as that body line.
            let sent = crate::curl_export::body(&req).map(|body| {
                body_files::single_file(body).map_or(body.to_string(), |p| format!("< {p}"))
            });
            prop_assert_eq!(b, sent);
        }
    }
}
