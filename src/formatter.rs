use std::sync::LazyLock;

use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use regex::{Captures, Regex};
use serde_json::Value;

use crate::theme::Theme;

/// Compiled once rather than per call: compiling cost more than highlighting a
/// small body. Benchmark `bench_highlight_cached_vs_compiled_per_call`
/// (release, 4-core 2.1 GHz Xeon, 2026-11-29) measured, per call: a 37-byte
/// body took 4 µs cached vs 236 µs compiling each time; an 80 kB body took
/// 9.5 ms vs 10.1 ms. The spec is `spec_format_json_response` in the tests.
static JSON_HIGHLIGHT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(".*?"\s*:)|(".*?")|(\b\d+\.?\d*\b)|(\b(?:true|false|null)\b)"#)
        .expect("valid json highlight regex")
});

/// `raw` indented when it is JSON, else as it is.
pub fn prettify_json(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(val) => serde_json::to_string_pretty(&val).unwrap_or_else(|_| raw.to_string()),
        Err(_) => raw.to_string(),
    }
}

/// The theme's colour for what `cap` matched: a key, a string, a number, or a literal.
fn capture_style(cap: &Captures, theme: &Theme) -> Style {
    if cap.get(1).is_some() {
        theme.fg(theme.json_key)
    } else if cap.get(2).is_some() {
        theme.fg(theme.json_string)
    } else if cap.get(3).is_some() {
        theme.fg(theme.json_number)
    } else {
        theme.fg(theme.json_literal)
    }
}

fn highlight_line(line: &str, theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    let mut last_end = 0;

    for cap in JSON_HIGHLIGHT_RE.captures_iter(line) {
        let m = cap.get(0).unwrap();

        if m.start() > last_end {
            spans.push(Span::raw(line[last_end..m.start()].to_string()));
        }

        let style = capture_style(&cap, theme);
        spans.push(Span::styled(m.as_str().to_string(), style));
        last_end = m.end();
    }

    if last_end < line.len() {
        spans.push(Span::raw(line[last_end..].to_string()));
    }

    Line::from(spans)
}

/// `raw` indented when it is JSON, its keys, strings, numbers and literals in `theme`'s
/// colours.
pub fn format_json_response(raw: &str, theme: &Theme) -> Text<'static> {
    let pretty = prettify_json(raw);
    let lines: Vec<Line<'static>> = pretty
        .lines()
        .map(|line| highlight_line(line, theme))
        .collect();
    Text::from(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use ratatui::style::Color;

    #[test]
    fn test_prettify_json_valid() {
        let raw = r#"{"name":"test","count":1}"#;
        let formatted = prettify_json(raw);
        assert!(formatted.contains('\n'));
        assert!(formatted.contains(r#""name": "test""#));
    }

    #[test]
    fn test_prettify_json_invalid() {
        let raw = "<html><body>Hello</body></html>";
        let formatted = prettify_json(raw);
        assert_eq!(formatted, raw);
    }

    #[test]
    fn test_format_json_response_all_types() {
        let raw = r#"{
            "string_key": "string_val",
            "number_val": 42.5,
            "bool_true": true,
            "bool_false": false,
            "null_val": null,
            "nested": {
                "arr": [1, 2, "three"]
            }
        }"#;

        let text = format_json_response(raw, &Theme::default());
        assert!(!text.lines.is_empty());

        let has_blue = text
            .lines
            .iter()
            .any(|l| l.spans.iter().any(|s| s.style.fg == Some(Color::LightBlue)));
        assert!(has_blue, "Expected key styling in blue");

        let has_green = text.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.style.fg == Some(Color::LightGreen))
        });
        assert!(has_green, "Expected string styling in green");

        let has_yellow = text.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.style.fg == Some(Color::LightYellow))
        });
        assert!(has_yellow, "Expected number styling in yellow");

        let has_magenta = text.lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.style.fg == Some(Color::LightMagenta))
        });
        assert!(has_magenta, "Expected boolean/null styling in magenta");
    }

    #[test]
    fn test_format_json_response_plain_text() {
        let raw = "plain unformatted text without json";
        let text = format_json_response(raw, &Theme::default());
        assert_eq!(text.lines.len(), 1);
    }

    /// The formatter as it was before commit e8811be cached the regex in a
    /// static. It is the spec the cached version must equal; only the name, the
    /// visibility and one trailing space in a comment differ from the original.
    fn spec_format_json_response<'a>(raw: &str) -> Text<'a> {
        // 1. Try to Pretty Print. If it's not valid JSON (e.g., HTML), fallback to raw text.
        let pretty = match serde_json::from_str::<Value>(raw) {
            Ok(val) => serde_json::to_string_pretty(&val).unwrap_or_else(|_| raw.to_string()),
            Err(_) => raw.to_string(),
        };

        // 2. Compile our syntax highlighter regex (we use lazy_static in production,
        // but compiling it once per response is fast enough for a TUI client)
        let re =
            Regex::new(r#"(".*?"\s*:)|(".*?")|(\b\d+\.?\d*\b)|(\b(?:true|false|null)\b)"#).unwrap();

        let mut lines = Vec::new();

        // 3. Iterate over the pretty string and apply Ratatui colors
        for line in pretty.lines() {
            let mut spans = Vec::new();
            let mut last_end = 0;

            for cap in re.captures_iter(line) {
                let m = cap.get(0).unwrap();

                // Add any uncolored text (like brackets {} []) before the match
                if m.start() > last_end {
                    spans.push(Span::raw(line[last_end..m.start()].to_string()));
                }

                let text = m.as_str().to_string();

                // Apply color based on which regex group matched
                let style = if cap.get(1).is_some() {
                    Style::default().fg(Color::LightBlue) // Keys
                } else if cap.get(2).is_some() {
                    Style::default().fg(Color::LightGreen) // Strings
                } else if cap.get(3).is_some() {
                    Style::default().fg(Color::LightYellow) // Numbers
                } else if cap.get(4).is_some() {
                    Style::default().fg(Color::LightMagenta) // Booleans/Null
                } else {
                    Style::default()
                };

                spans.push(Span::styled(text, style));
                last_end = m.end();
            }

            // Add remaining text at the end of the line
            if last_end < line.len() {
                spans.push(Span::raw(line[last_end..].to_string()));
            }

            lines.push(Line::from(spans));
        }

        Text::from(lines)
    }

    /// Any JSON value: the shapes a response body is made of, nested a few
    /// levels, with strings that contain quotes, colons and digits so the
    /// highlighter's key/string/number alternatives compete on every line.
    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::from),
            any::<f64>()
                .prop_filter("JSON has no NaN or infinity", |f| f.is_finite())
                .prop_map(Value::from),
            "[a-z0-9 :\"\\\\.-]{0,12}".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 32, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                prop::collection::btree_map("[a-z0-9 :\"]{0,8}", inner, 0..6)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #[test]
        fn cached_regex_formats_json_like_the_spec(value in json_value()) {
            let raw = value.to_string();
            prop_assert_eq!(format_json_response(&raw, &Theme::default()), spec_format_json_response(&raw));
        }

        #[test]
        fn cached_regex_formats_any_text_like_the_spec(raw in "\\PC{0,200}") {
            // Arbitrary printable text, mostly not JSON: the raw-fallback path.
            prop_assert_eq!(format_json_response(&raw, &Theme::default()), spec_format_json_response(&raw));
        }
    }

    /// Benchmark behind e8811be: compiling the regex once versus per response.
    /// Run with `cargo test --release bench_highlight -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark: run explicitly in release mode"]
    fn bench_highlight_cached_vs_compiled_per_call() {
        use std::hint::black_box;
        use std::time::Instant;

        let small = r#"{"id":1,"title":"hello","done":false}"#.to_string();
        let large = serde_json::to_string(
            &(0..2_000)
                .map(|i| serde_json::json!({"id": i, "name": format!("item {i}"), "ok": true}))
                .collect::<Vec<_>>(),
        )
        .unwrap();

        for (label, raw, runs) in [("small", &small, 20_000), ("large", &large, 50)] {
            let time = |f: fn(&str) -> Text<'static>| {
                f(raw); // warm up, and build the cached regex outside the timing
                let start = Instant::now();
                for _ in 0..runs {
                    black_box(f(black_box(raw)));
                }
                start.elapsed() / runs
            };
            let cached = time(|raw| format_json_response(raw, &Theme::default()));
            let per_call = time(spec_format_json_response);
            eprintln!(
                "{label} ({} bytes): cached {cached:?}, compiled per call {per_call:?}",
                raw.len()
            );
        }
    }
}
