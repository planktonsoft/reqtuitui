//! What `reqtuitui` answers when its first argument is no command: the help, the version,
//! or that there is no such command.

use std::error::Error;
use std::io::Write;
use std::process::ExitCode;

use crate::errors;

/// The exit status for a first argument that means nothing, as for the commands' own bad
/// arguments: 1 is left to mean that a command ran and something failed.
const UNKNOWN: u8 = 2;

/// Each command with what it does, in the order the help lists them.
pub const COMMANDS: [(&str, &str); 9] = [
    (
        "run",
        "send the requests of .http files and check their tests",
    ),
    ("send", "send one request and print its response"),
    ("list", "list the requests and environments"),
    ("load", "send one request at a fixed rate and report"),
    ("export", "print a request as an oha command"),
    ("import", "import a Postman collection or an OpenAPI file"),
    ("mcp", "serve list and send to a coding agent"),
    ("remote", "drive the app open in this folder"),
    ("keys", "check which keys this terminal sends"),
];

/// Answers `first`, an argument that names no command, on `out` and `err`. An unknown one
/// is an error rather than ignored: starting the app would hide the typo.
pub fn answer(first: &str, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    let text = match first {
        "-h" | "--help" => usage(),
        "-V" | "--version" => format!("reqtuitui {}", env!("CARGO_PKG_VERSION")),
        _ => {
            // If even stderr fails, the failure exit status is all that is left.
            writeln!(err, "reqtuitui: no command {first:?}\n\n{}", usage()).ok();
            return ExitCode::from(UNKNOWN);
        }
    };
    errors::exit_code(print(&text, out), err)
}

/// Writes `text` followed by a newline to `out`.
fn print(text: &str, out: &mut impl Write) -> Result<(), Box<dyn Error>> {
    writeln!(out, "{text}").map_err(|e| format!("write to stdout: {e}").into())
}

/// How to call reqtuitui, with every command.
fn usage() -> String {
    let commands: String = COMMANDS
        .iter()
        .map(|(name, does)| format!("  {name:<8} {does}\n"))
        .collect();
    format!(
        "\
usage: reqtuitui
       reqtuitui <command> [arguments]

Without a command, opens the app on the requests in ./http.

commands:
{commands}
options:
  -h, --help     print this help
  -V, --version  print the version

'reqtuitui <command> --help' says more about a command."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status, stdout and stderr of answering `first`.
    fn answered(first: &str) -> (ExitCode, String, String) {
        let (mut out, mut err) = (vec![], vec![]);
        let code = answer(first, &mut out, &mut err);
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (code, text(out), text(err))
    }

    #[test]
    fn help_lists_every_command_on_stdout() {
        for flag in ["-h", "--help"] {
            let (code, out, err) = answered(flag);
            assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
            assert!(out.starts_with("usage: reqtuitui\n"), "{out}");
            for (name, does) in COMMANDS {
                let line = format!("  {name:<8} {does}");
                assert!(out.lines().any(|l| l == line), "{line:?} in {out}");
            }
        }
    }

    #[test]
    fn the_help_fits_a_narrow_terminal() {
        assert!(usage().lines().all(|line| line.chars().count() <= 80));
    }

    #[test]
    fn the_version_is_the_name_and_the_packages_version_on_one_line() {
        let expected = concat!("reqtuitui ", env!("CARGO_PKG_VERSION"), "\n");
        for flag in ["-V", "--version"] {
            let said = answered(flag);
            assert_eq!(said, (ExitCode::SUCCESS, expected.into(), String::new()));
        }
    }

    #[test]
    fn an_unknown_command_is_named_on_stderr_with_the_help_and_exits_2() {
        for typo in ["snd", "--verison", "Run", ""] {
            let (code, out, err) = answered(typo);
            assert_eq!((code, out.as_str()), (ExitCode::from(2), ""));
            let expected = format!("reqtuitui: no command {typo:?}\n\n{}\n", usage());
            assert_eq!(err, expected);
        }
    }

    #[test]
    fn an_answer_that_cannot_be_written_is_an_error_naming_the_operation() {
        let (mut full, mut err): (&mut [u8], _) = (&mut [], vec![]);
        let code = answer("--version", &mut full, &mut err);
        let err = String::from_utf8(err).unwrap();
        assert_eq!(code, ExitCode::FAILURE);
        assert!(err.starts_with("reqtuitui: write to stdout: "), "{err}");
    }
}
