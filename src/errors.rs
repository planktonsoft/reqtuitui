//! Formats an error together with every cause behind it.

use std::error::Error;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The error's message followed by each cause in its `source()` chain,
/// joined by ": ", so a top-level message such as "error sending request"
/// still shows the "Connection refused" underneath it.
///
/// This crate's wrapper errors already end their message with ": " and their
/// cause's message; such a cause is skipped, so it is not printed twice. Only a
/// whole ": "-separated part counts: a cause "error" is still printed after the
/// unrelated message "Asset error".
pub fn chain(error: &(dyn Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        let message = e.to_string();
        if !(text == message || text.ends_with(&format!(": {message}"))) {
            text.push_str(": ");
            text.push_str(&message);
        }
        cause = e.source();
    }
    text
}

/// The exit status for the app's `result`, after writing any error to `stderr` as one
/// `reqtuitui: …` line with its full cause chain. Returning the error from `main` instead
/// would print its `Debug` form, which buries the message in struct fields.
pub fn exit_code(result: Result<(), Box<dyn Error>>, stderr: &mut impl Write) -> ExitCode {
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    // If even stderr fails, the failure exit status is all that is left to report with.
    writeln!(stderr, "reqtuitui: {}", chain(error.as_ref())).ok();
    ExitCode::FAILURE
}

/// A file operation that failed, on which path, keeping the `io::Error` as its cause.
#[derive(Debug)]
pub struct FileError {
    /// What was being done, e.g. "read".
    operation: &'static str,
    path: PathBuf,
    source: io::Error,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl Error for FileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// Wraps an `io::Error` from `operation` on `path`.
pub fn file_error(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> FileError {
    let path = path.to_path_buf();
    move |source| FileError {
        operation,
        path,
        source,
    }
}

/// A file whose text could not be read as what it should hold, keeping the parser's error
/// (with its line and column) as the cause.
#[derive(Debug)]
pub struct ParseError<E> {
    /// What was being read, e.g. "parse settings".
    operation: &'static str,
    path: PathBuf,
    source: E,
}

impl<E: Error> fmt::Display for ParseError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl<E: Error + 'static> Error for ParseError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// Wraps a parser's error from `operation` on the text of `path`.
pub fn parse_error<E>(operation: &'static str, path: &Path) -> impl FnOnce(E) -> ParseError<E> {
    let path = path.to_path_buf();
    move |source| ParseError {
        operation,
        path,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;

    /// A test error with a message and an optional cause.
    #[derive(Debug)]
    struct Layer(String, Option<Box<Layer>>);

    impl fmt::Display for Layer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl Error for Layer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.1.as_deref().map(|e| e as &(dyn Error + 'static))
        }
    }

    fn layer(message: &str, cause: Option<Layer>) -> Layer {
        Layer(message.to_string(), cause.map(Box::new))
    }

    #[test]
    fn an_error_without_causes_is_its_message() {
        assert_eq!(chain(&layer("disk full", None)), "disk full");
    }

    #[test]
    fn causes_follow_the_message_in_order() {
        let e = layer(
            "error sending request",
            Some(layer(
                "tcp connect",
                Some(layer("Connection refused", None)),
            )),
        );

        assert_eq!(
            chain(&e),
            "error sending request: tcp connect: Connection refused"
        );
    }

    #[test]
    fn a_cause_already_in_the_message_is_not_repeated() {
        let e = layer(
            "save collection \"root\": disk full",
            Some(layer("disk full", None)),
        );

        assert_eq!(chain(&e), "save collection \"root\": disk full");
    }

    #[test]
    fn success_exits_zero_and_prints_nothing() {
        let mut stderr = Vec::new();
        assert_eq!(exit_code(Ok(()), &mut stderr), ExitCode::SUCCESS);
        assert!(stderr.is_empty());
    }

    #[test]
    fn failure_prints_the_chain_on_one_line_and_exits_non_zero() {
        let error = layer("open database", Some(layer("Not a directory", None)));
        let mut stderr = Vec::new();

        let code = exit_code(Err(Box::new(error)), &mut stderr);

        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(
            String::from_utf8(stderr).unwrap(),
            "reqtuitui: open database: Not a directory\n"
        );
    }

    #[test]
    fn a_cause_that_only_ends_a_word_of_the_message_is_kept() {
        let e = layer("Asset error", Some(layer("error", None)));

        assert_eq!(chain(&e), "Asset error: error");
    }

    #[test]
    fn a_parse_error_names_the_operation_and_file_and_keeps_the_parsers_error() {
        let cause = toml::from_str::<toml::Value>("a = ").unwrap_err();
        let error = parse_error("parse settings", Path::new("/c/config.toml"))(cause.clone());
        assert_eq!(
            error.to_string(),
            format!("parse settings /c/config.toml: {cause}")
        );
        assert_eq!(error.source().unwrap().to_string(), cause.to_string());
    }
}
