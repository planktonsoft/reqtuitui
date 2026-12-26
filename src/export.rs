//! The words of `reqtuitui export`: which request to export, and in what form.
//!
//! The rule: `export oha <file>#<name>` takes `send`'s options, less `--json`, and needs a
//! request name, as oha sends one request.

use crate::models::{ApiRequest, HttpMethod};
use crate::send;

pub const USAGE: &str = "\
usage: reqtuitui export oha [options] <file>#<request name>

Prints the oha command that sends the named request of a .http file, with its variables
filled in, after sending the requests it reads a response from (such as a login). Add
oha's load options after it, e.g. -q 50 -z 30s --no-tui --output-format json. Exits 1 if a
request it reads from failed, 2 if the request could not be filled in.

options:
  --env <name>               environment from http-client.env.json and
                             http-client.private.env.json
  --env-file <path>          shared environments file (default: next to the file)
  --private-env-file <path>  private environments file (default: next to the file)
  -h, --help                 show this help";

/// What the words after `export` ask for.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    /// Export a request as an oha command; `name` is always set.
    Oha(send::Options),
}

/// The command `args`, the words after `export`, ask for, or why they can't be read.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    match args.split_first() {
        Some((help, _)) if help == "-h" || help == "--help" => Ok(Command::Help),
        Some((form, rest)) if form == "oha" => oha(rest),
        Some((form, _)) => Err(format!("cannot export as {form:?}; the one form is oha")),
        None => Err("export as what? the one form is oha".into()),
    }
}

/// The oha export `args`, the words after `oha`, ask for.
fn oha(args: &[String]) -> Result<Command, String> {
    let options = match send::parse_args(args)? {
        send::Command::Help => return Ok(Command::Help),
        send::Command::Send(options) => options,
    };
    match (&options.name, options.json) {
        (_, true) => Err("unknown option --json".into()),
        (None, _) => Err(format!(
            "name the request to export: {}#<request name>",
            options.file.display()
        )),
        (Some(_), false) => Ok(Command::Oha(options)),
    }
}

/// `request`, filled, as the one HTTP exchange a tool other than reqtuitui (curl, oha) or
/// `load` sends: a GraphQL request as its JSON `POST`. A WebSocket request is a
/// conversation, not one exchange, so it has none and is refused.
pub fn over_http(request: ApiRequest) -> Result<ApiRequest, String> {
    let url = crate::sent_url::unmarked(&request.url);
    match request.method {
        HttpMethod::WEBSOCKET => Err(format!(
            "WEBSOCKET {url} is a conversation, not one HTTP request: \
             curl, oha and load can't send it"
        )),
        HttpMethod::RUN => Err(format!(
            "'run {url}' sends other files' requests, not one of its own: name one of those \
             to curl, oha or load"
        )),
        _ => crate::graphql::sent(request).map_err(|why| format!("body of POST {url}: {why}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: HttpMethod, body: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "1".into(),
            name: "chat".into(),
            url: "ws://h/chat".into(),
            method,
            headers: Default::default(),
            body: crate::models::RequestBody {
                body_type: crate::models::BodyType::RawText,
                content: Some(body.into()),
            },
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        }
    }

    /// The parts of `request` a conversion may change.
    fn parts(request: &ApiRequest) -> (HttpMethod, String, Option<String>) {
        let content = request.body.content.clone();
        (request.method.clone(), request.url.clone(), content)
    }

    #[test]
    fn a_run_block_has_no_request_of_its_own_to_export() {
        let why = over_http(request(HttpMethod::RUN, "")).unwrap_err();
        assert!(
            why.contains("sends other files' requests, not one of its own"),
            "{why}"
        );
    }

    #[test]
    fn a_request_goes_over_http_as_sent_and_a_websocket_one_is_refused() {
        let get = request(HttpMethod::GET, "x");
        assert_eq!(parts(&over_http(get.clone()).unwrap()), parts(&get));
        let graphql = over_http(request(HttpMethod::GRAPHQL, "{ a }")).unwrap();
        assert_eq!(graphql.method, HttpMethod::POST);
        assert_eq!(
            over_http(request(HttpMethod::GRAPHQL, "")).unwrap_err(),
            "body of POST ws://h/chat: GraphQL request has no query"
        );
        assert_eq!(
            over_http(request(HttpMethod::WEBSOCKET, "===\nhi")).unwrap_err(),
            "WEBSOCKET ws://h/chat is a conversation, not one HTTP request: \
             curl, oha and load can't send it"
        );
    }

    fn parse(words: &[&str]) -> Result<Command, String> {
        parse_args(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn oha_takes_a_named_request_and_sends_options() {
        let Ok(Command::Oha(options)) = parse(&["oha", "api.http#me", "--env", "ci"]) else {
            panic!("not an oha export");
        };
        assert_eq!(options.file, std::path::Path::new("api.http"));
        assert_eq!(options.name.as_deref(), Some("me"));
        assert_eq!(options.env.as_deref(), Some("ci"));
    }

    #[test]
    fn help_is_asked_for_before_or_after_the_form() {
        assert_eq!(parse(&["--help"]), Ok(Command::Help));
        assert_eq!(parse(&["oha", "-h"]), Ok(Command::Help));
    }

    #[test]
    fn a_missing_form_name_or_unknown_option_is_refused() {
        let cases = [
            (vec![], "export as what?"),
            (vec!["k6", "a.http#x"], "cannot export as \"k6\""),
            (
                vec!["oha", "a.http"],
                "name the request to export: a.http#<request name>",
            ),
            (vec!["oha", "a.http#x", "--json"], "unknown option --json"),
            (vec!["oha"], "no .http file given"),
        ];
        for (words, expected) in cases {
            let error = parse(&words).unwrap_err();
            assert!(error.contains(expected), "{words:?}: {error}");
        }
    }
}
