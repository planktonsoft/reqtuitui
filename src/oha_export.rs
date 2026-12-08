//! A request as the `oha` command that sends it under load, for a CI smoke-load step.
//!
//! The rule: the command sends what the app's engine would send for the request, on one
//! line, every word quoted for a POSIX shell: its method (`-m`), headers sorted by name
//! (`-H`, as the curl export writes them), its body (`-d`), `-r 10` because the engine
//! follows up to 10 redirects where oha follows none, `--insecure` when the environment
//! turns certificate checks off, and the URL last. It says nothing about load (`-q`, `-z`,
//! `-c`, the output format): the caller adds those after it.

use crate::curl_export::{body, header_pairs, quote};
use crate::models::ApiRequest;

/// The redirects reqwest's default policy, which the engine uses, follows.
const REDIRECTS: &str = "10";

/// `request` as an oha command on one line; `insecure` adds `--insecure`.
pub fn command(request: &ApiRequest, insecure: bool) -> String {
    let mut words = vec![
        "oha".to_string(),
        "-m".into(),
        format!("{:?}", request.method),
    ];
    for (name, value) in header_pairs(request) {
        words.push("-H".into());
        words.push(quote(&format!("{name}: {}", value.trim())));
    }
    if let Some(body) = body(request) {
        words.push("-d".into());
        words.push(quote(body));
    }
    words.extend(["-r".into(), REDIRECTS.into()]);
    if insecure {
        words.push("--insecure".into());
    }
    words.push(quote(request.url.trim()));
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::split_args;
    use crate::models::{BodyType, HttpMethod, RequestBody};
    use proptest::prelude::*;
    use std::collections::HashMap;

    fn request(
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<(BodyType, &str)>,
    ) -> ApiRequest {
        let (body_type, content) = body.map_or((BodyType::None, None), |(t, c)| (t, Some(c)));
        ApiRequest {
            id: "r".into(),
            name: "r".into(),
            url: url.into(),
            method,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            response_handlers: vec![],
            query_params: HashMap::new(),
            body: RequestBody {
                body_type,
                content: content.map(String::from),
            },
        }
    }

    #[test]
    fn a_get_is_its_method_redirects_and_url() {
        let get = request(HttpMethod::GET, "https://h/me?x=1", &[], None);
        assert_eq!(command(&get, false), "oha -m GET -r 10 'https://h/me?x=1'");
        assert_eq!(
            command(&get, true),
            "oha -m GET -r 10 --insecure 'https://h/me?x=1'"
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
            command(&post, false),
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
        assert_eq!(command(&head, false), "oha -m HEAD -r 10 http://h/");
        let none = request(HttpMethod::POST, "http://h/", &[], None);
        assert!(!command(&none, false).contains(" -d "));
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
            let (m, h, b, u) = read_back(&command(&req, insecure));
            prop_assert_eq!(m, format!("{method:?}"));
            prop_assert_eq!(u, url.trim());
            let expected: Vec<String> = header_pairs(&req)
                .iter()
                .map(|(n, v)| format!("{n}: {}", v.trim()))
                .collect();
            prop_assert_eq!(h, expected);
            prop_assert_eq!(b.as_deref(), crate::curl_export::body(&req));
        }
    }
}
