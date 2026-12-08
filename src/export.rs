//! The words of `reqtuitui export`: which request to export, and in what form.
//!
//! The rule: `export oha <file>#<name>` takes `send`'s options, less `--json`, and needs a
//! request name, as oha sends one request.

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

#[cfg(test)]
mod tests {
    use super::*;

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
