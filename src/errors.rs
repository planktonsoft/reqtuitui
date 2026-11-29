//! Formats an error together with every cause behind it.

use std::error::Error;

/// The error's message followed by each cause in its `source()` chain,
/// joined by ": ", so a top-level message such as "error sending request"
/// still shows the "Connection refused" underneath it.
///
/// This crate's wrapper errors already end their message with their cause's
/// message; a cause whose message the text already ends with is skipped, so it
/// is not printed twice.
pub fn chain(error: &(dyn Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        let message = e.to_string();
        if !text.ends_with(&message) {
            text.push_str(": ");
            text.push_str(&message);
        }
        cause = e.source();
    }
    text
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
}
