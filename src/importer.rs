use std::collections::HashMap;
use std::str::FromStr;

use regex::Regex;
use uuid::Uuid;

use crate::models::{ApiRequest, BodyType, HttpMethod, RequestBody};

/// A pasted curl command could not be imported.
#[derive(Debug)]
pub enum ImportError {
    /// The pasted text has no `curl` in it at all.
    NotCurl { input: String },
    /// curl_parser rejected the command. `normalized` is the text it was
    /// actually given, which is what to look at when normalization broke it.
    Parse {
        normalized: String,
        source: curl_parser::Error,
    },
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotCurl { input } => {
                write!(f, "import curl: no curl command in {input:?}")
            }
            Self::Parse { normalized, source } => {
                write!(f, "import curl: parse {normalized:?}: {source}")
            }
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotCurl { .. } => None,
            Self::Parse { source, .. } => Some(source),
        }
    }
}

/// Turns a pasted `curl ...` command into a request named "Imported from cURL".
///
/// Text before the first `curl` is ignored. The command is rewritten into the subset of curl
/// syntax that `curl_parser` understands (see `normalize_flags`) and then parsed.
pub fn parse_curl(curl_string: &str) -> Result<ApiRequest, ImportError> {
    let curl_start = curl_string
        .find("curl")
        .ok_or_else(|| ImportError::NotCurl {
            input: curl_string.to_string(),
        })?;
    let sanitized = normalize_flags(&join_lines(curl_string[curl_start..].trim()));

    let parsed =
        curl_parser::ParsedRequest::from_str(&sanitized).map_err(|source| ImportError::Parse {
            normalized: sanitized.clone(),
            source,
        })?;

    Ok(ApiRequest {
        id: Uuid::new_v4().to_string(),
        name: "Imported from cURL".to_string(),
        url: parsed.url.to_string(),
        method: method_from(parsed.method.as_str()),
        headers: headers_from(&parsed.headers),
        query_params: HashMap::new(),
        body: body_from(&parsed.body),
        pre_script: None,
        post_script: None,
    })
}

/// Joins a multi-line shell command into one line: drops `\` line continuations (LF, CRLF or
/// CR) and any other line breaks, and turns typographic quotes pasted from docs into ASCII ones.
fn join_lines(command: &str) -> String {
    command
        .replace("\\\r\n", "")
        .replace("\\\n", "")
        .replace("\\\r", "")
        .replace(['\n', '\r'], "")
        .replace(['‘', '’'], "'")
        .replace(['“', '”'], "\"")
}

/// Literal rewrites that map curl flags `curl_parser` doesn't support onto ones it does.
/// Applied in order, after a quoted `-X 'PUT'` method has been unquoted.
const FLAG_REWRITES: &[(&str, &str)] = &[
    ("--request ", "-X "),
    ("--url ", ""),
    ("--data-raw ", "--data "),
    ("--data-binary ", "--data "),
    ("--data-ascii ", "--data "),
    ("--data-urlencode ", "--data "),
    ("--compressed ", " "),
    ("--compressed", " "),
];

/// Cookie flags become a `Cookie:` header, since `curl_parser` ignores `--cookie` and `-b`.
/// Applied in order, after output-only flags are stripped.
const COOKIE_REWRITES: &[(&str, &str)] = &[
    ("--cookie '", "--header 'Cookie: "),
    ("--cookie \"", "--header \"Cookie: "),
    ("-b '", "--header 'Cookie: "),
    ("-b \"", "--header \"Cookie: "),
    ("--cookie ", "--header Cookie:"),
    ("-b ", "--header Cookie:"),
];

/// Headers ending in `;` (`-H 'x-token;'`), which curl sends with an empty value, rewritten to
/// `x-token:` so `curl_parser` keeps them. One pattern per quoting style.
const EMPTY_HEADER_REWRITES: &[(&str, &str)] = &[
    (r#"(?i)(-H|--header)\s+'([^'":;]+);\s*'"#, "$1 '$2:'"),
    (r#"(?i)(-H|--header)\s+"([^'":;]+);\s*""#, "$1 \"$2:\""),
    (r#"(?i)(-H|--header)\s+([^'":;\s]+);"#, "$1 '$2:'"),
];

/// Rewrites a one-line curl command into the flag subset `curl_parser` understands.
fn normalize_flags(command: &str) -> String {
    let method_regex = Regex::new(r#"(?i)(?:-X|--request)\s+['"]([A-Za-z]+)['"]"#).unwrap();
    let command = method_regex.replace_all(command, "-X $1").to_string();
    let command = replace_all(&command, FLAG_REWRITES);
    let command = strip_output_flags(command);
    let command = replace_all(&command, COOKIE_REWRITES);
    EMPTY_HEADER_REWRITES
        .iter()
        .fold(command, |acc, (pattern, replacement)| {
            Regex::new(pattern)
                .unwrap()
                .replace_all(&acc, *replacement)
                .to_string()
        })
}

fn replace_all(text: &str, rewrites: &[(&str, &str)]) -> String {
    rewrites
        .iter()
        .fold(text.to_string(), |acc, (from, to)| acc.replace(from, to))
}

/// Removes flags that only change curl's own output (`-s`, `-v`, `--include`, ...).
/// Repeats until none are left, because adjacent flags share the whitespace the pattern needs.
fn strip_output_flags(mut command: String) -> String {
    let flag_regex =
        Regex::new(r#"(?i)(?:\s|^)(?:--silent|--verbose|--show-error|--include|-[sSvi])(?:\s|$)"#)
            .unwrap();
    while flag_regex.is_match(&command) {
        command = flag_regex.replace_all(&command, " ").to_string();
    }
    command
}

/// Methods an imported request can have; anything else, OPTIONS and HEAD included, imports as GET.
const IMPORTED_METHODS: &[(&str, HttpMethod)] = &[
    ("POST", HttpMethod::POST),
    ("PUT", HttpMethod::PUT),
    ("DELETE", HttpMethod::DELETE),
    ("PATCH", HttpMethod::PATCH),
];

fn method_from(name: &str) -> HttpMethod {
    IMPORTED_METHODS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(HttpMethod::GET, |(_, m)| m.clone())
}

/// Headers as strings; values that aren't valid visible ASCII are dropped.
fn headers_from(headers: &reqwest::header::HeaderMap) -> HashMap<String, String> {
    headers
        .iter()
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_string())))
        .collect()
}

/// Every `--data` part joined with `&`, as curl does, and typed as raw JSON; no data means no body.
fn body_from(parts: &[String]) -> RequestBody {
    if parts.is_empty() {
        return RequestBody {
            body_type: BodyType::None,
            content: None,
        };
    }
    RequestBody {
        body_type: BodyType::RawJson,
        content: Some(parts.join("&")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The single-function implementation this module replaced, kept word for word as the spec.
    fn parse_curl_spec(curl_string: &str) -> Result<ApiRequest, String> {
        let curl_start = curl_string
            .find("curl")
            .ok_or_else(|| "Input does not appear to be a valid curl command".to_string())?;

        let cleaned = curl_string[curl_start..].trim();

        let mut sanitized = String::new();
        let mut chars = cleaned.chars().peekable();

        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(&'\n') = chars.peek() {
                    chars.next();
                    continue;
                } else if let Some(&'\r') = chars.peek() {
                    chars.next();
                    if let Some(&'\n') = chars.peek() {
                        chars.next();
                    }
                    continue;
                }
            }

            if c == '\n' || c == '\r' {
                continue;
            }

            sanitized.push(match c {
                '‘' | '’' => '\'',
                '“' | '”' => '"',
                _ => c,
            });
        }

        // Unquote HTTP methods for -X and --request (curl-parser expects unquoted methods like -X PUT)
        let method_regex =
            regex::Regex::new(r#"(?i)(?:-X|--request)\s+['"]([A-Za-z]+)['"]"#).unwrap();
        let sanitized = method_regex.replace_all(&sanitized, "-X $1").to_string();

        // curl_parser doesn't support --request or --url properly
        let sanitized = sanitized.replace("--request ", "-X ");
        let sanitized = sanitized.replace("--url ", "");

        // curl_parser doesn't support --data-raw, --data-binary, --data-ascii, --data-urlencode
        let sanitized = sanitized.replace("--data-raw ", "--data ");
        let sanitized = sanitized.replace("--data-binary ", "--data ");
        let sanitized = sanitized.replace("--data-ascii ", "--data ");
        let sanitized = sanitized.replace("--data-urlencode ", "--data ");

        // Remove flags not supported by curl_parser
        let mut sanitized = sanitized.replace("--compressed ", " ");
        sanitized = sanitized.replace("--compressed", " ");

        let flag_regex = regex::Regex::new(
            r#"(?i)(?:\s|^)(?:--silent|--verbose|--show-error|--include|-[sSvi])(?:\s|$)"#,
        )
        .unwrap();
        while flag_regex.is_match(&sanitized) {
            sanitized = flag_regex.replace_all(&sanitized, " ").to_string();
        }

        // curl_parser doesn't support --cookie or -b properly
        let sanitized = sanitized.replace("--cookie '", "--header 'Cookie: ");
        let sanitized = sanitized.replace("--cookie \"", "--header \"Cookie: ");
        let sanitized = sanitized.replace("-b '", "--header 'Cookie: ");
        let sanitized = sanitized.replace("-b \"", "--header \"Cookie: ");
        // If it's not quoted:
        let sanitized = sanitized.replace("--cookie ", "--header Cookie:");
        let sanitized = sanitized.replace("-b ", "--header Cookie:");

        // Handle header ending in semicolon (e.g. -H 'x-refresh-token;' or -H "x-refresh-token;" or -H x-refresh-token;)
        // In curl, trailing semicolon sends an empty header without a value.
        let header_single_quote_regex =
            regex::Regex::new(r#"(?i)(-H|--header)\s+'([^'":;]+);\s*'"#).unwrap();
        let sanitized = header_single_quote_regex
            .replace_all(&sanitized, "$1 '$2:'")
            .to_string();

        let header_double_quote_regex =
            regex::Regex::new(r#"(?i)(-H|--header)\s+"([^'":;]+);\s*""#).unwrap();
        let sanitized = header_double_quote_regex
            .replace_all(&sanitized, "$1 \"$2:\"")
            .to_string();

        let header_unquoted_regex =
            regex::Regex::new(r#"(?i)(-H|--header)\s+([^'":;\s]+);"#).unwrap();
        let sanitized = header_unquoted_regex
            .replace_all(&sanitized, "$1 '$2:'")
            .to_string();

        let parsed = curl_parser::ParsedRequest::from_str(&sanitized)
            .map_err(|e| format!("Failed to parse curl: {}", e))?;

        let http_method = match parsed.method.as_str() {
            "POST" => HttpMethod::POST,
            "PUT" => HttpMethod::PUT,
            "DELETE" => HttpMethod::DELETE,
            "PATCH" => HttpMethod::PATCH,
            "GET" => HttpMethod::GET,
            _ => HttpMethod::GET, // default
        };

        let mut headers = HashMap::new();
        for (name, value) in parsed.headers.iter() {
            if let Ok(v) = value.to_str() {
                headers.insert(name.to_string(), v.to_string());
            }
        }

        let req_body = if !parsed.body.is_empty() {
            let content = parsed.body.join("&");
            RequestBody {
                body_type: BodyType::RawJson,
                content: Some(content),
            }
        } else {
            RequestBody {
                body_type: BodyType::None,
                content: None,
            }
        };

        Ok(ApiRequest {
            id: Uuid::new_v4().to_string(),
            name: "Imported from cURL".to_string(),
            url: parsed.url.to_string(),
            method: http_method,
            headers,
            query_params: HashMap::new(),
            body: req_body,
            pre_script: None,
            post_script: None,
        })
    }

    /// Everything about a parse result except the random id.
    /// Errors compare only as "rejected": the error type gained context on purpose.
    fn comparable<E>(r: Result<ApiRequest, E>) -> Result<String, ()> {
        r.map_err(|_| ()).map(|req| {
            let mut headers: Vec<_> = req.headers.into_iter().collect();
            headers.sort();
            format!(
                "{} {:?} {:?} {:?} {:?} {}",
                req.url, req.method, headers, req.body.body_type, req.body.content, req.name
            )
        })
    }

    const FRAGMENTS: &[&str] = &[
        "-X 'PUT' ",
        "-X \"patch\" ",
        "--request POST ",
        "-X HEAD ",
        "-X OPTIONS ",
        "--url ",
        "'https://a.example/c' ",
        "https://b.example/d?q=1 ",
        "-H 'k: v' ",
        "-H 'x-t;' ",
        "-H \"y-t;\" ",
        "-H z-t; ",
        "--header 'Accept: */*' ",
        "--data-raw '{\"a\":1}' ",
        "--data-binary 'b' ",
        "--data-ascii c ",
        "--data-urlencode d=1 ",
        "--data 'e' ",
        "-d f ",
        "-b 'c=1' ",
        "--cookie \"d=2\" ",
        "-b e=3 ",
        "--cookie f=4 ",
        "-s ",
        "-v -i ",
        "-S ",
        "--silent ",
        "--verbose ",
        "--show-error ",
        "--include ",
        "--compressed",
        "--compressed ",
        "--insecure ",
        "\\\n",
        "\\\r\n",
        "\\\r",
        "\n",
        "\r",
        "\\",
        "‘",
        "’",
        "“",
        "”",
        " ",
    ];

    #[test]
    fn split_version_matches_spec_on_generated_commands() {
        // Small LCG so the cases are random but the same on every run.
        let mut seed: u64 = 0x5eed;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let mut parsed_ok = 0;
        for _ in 0..400 {
            let mut cmd = String::from(["", "  ", "$ ", "pasted: "][next(4)]);
            cmd.push_str("curl ");
            for _ in 0..next(10) {
                cmd.push_str(FRAGMENTS[next(FRAGMENTS.len())]);
            }
            if next(2) == 0 {
                cmd.push_str("'https://z.example/' ");
            }
            let want = comparable(parse_curl_spec(&cmd));
            parsed_ok += usize::from(want.is_ok());
            assert_eq!(comparable(parse_curl(&cmd)), want, "input: {cmd:?}");
        }
        // Guard against a generator that only ever produces parse errors.
        assert!(parsed_ok > 100, "only {parsed_ok} of 400 cases parsed");
    }

    #[test]
    fn split_version_matches_spec_without_curl() {
        assert_eq!(
            comparable(parse_curl("wget http://x")),
            comparable(parse_curl_spec("wget http://x"))
        );
    }

    #[test]
    fn test_parse_curl_input() {
        let curl_string = r#"curl --request POST \
  --url https://localhost:8080/v1/login \
  --header 'accept: */*' \
  --header 'content-type: application/json' \
  --header 'cookie: token_a=.mock_token_a; token_b=mock_token_b' \
  --cookie 'token_a=.mock_token_a; token_b=mock_token_b' \
  --data '{
  "user_id": "MOCK-USER-ID-1234-5678",
  "customer_id": "MOCK_CUSTOMER_ID",
  "code": "MOCK_CODE"
}'"#;
        let res = parse_curl(curl_string);
        println!("{:?}", res);
        assert!(res.is_ok());
    }

    #[test]
    fn test_parse_user_curl() {
        let curl_string = r#"curl --url 'https://api.example.com/v1/users' \
  -X 'PUT' \
  -H 'accept: application/json' \
  -H 'accept-language: en-US,en;q=0.9' \
  -H 'authorization: Bearer' \
  -H 'content-type: application/json' \
  -b 'access_token=mock_access_token_jwt; refresh_token=mock_refresh_token_jwt; authStore={%22state%22:{%22token%22:%22mockToken%22}%2C%22version%22:0}' \
  -H 'origin: https://api.example.com' \
  -H 'priority: u=1, i' \
  -H 'referer: https://api.example.com/settings' \
  -H 'sec-ch-ua: "Not=A?Brand";v="99", "Google Chrome";v="151", "Chromium";v="151"' \
  -H 'sec-ch-ua-mobile: ?0' \
  -H 'sec-ch-ua-platform: "macOS"' \
  -H 'sec-fetch-dest: empty' \
  -H 'sec-fetch-mode: cors' \
  -H 'sec-fetch-site: same-origin' \
  -H 'user-agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36' \
  -H 'x-refresh-token;' \
  --data-raw '{"email":"[EMAIL_ADDRESS]","full_name":"John Doe","user_id":"MOCK-USER-ID-1234-5678","role":"admin"}' \
  --insecure"#;
        let res = parse_curl(curl_string);
        assert!(res.is_ok(), "parse_curl error: {:?}", res.err());
        let req = res.unwrap();
        assert_eq!(req.method, HttpMethod::PUT);
        assert_eq!(req.url, "https://api.example.com/v1/users");
        assert!(req.headers.contains_key("cookie") || req.headers.contains_key("Cookie"));
        assert!(
            req.headers.contains_key("x-refresh-token")
                || req.headers.contains_key("X-Refresh-Token")
        );
        assert!(req.body.content.is_some());
    }

    #[test]
    fn test_parse_curl_edge_cases() {
        let curl = r#"curl -X "PATCH" 'https://example.com/api' \
            --compressed \
            -s -v \
            --data-binary '{"key":"val"}' \
            -H custom-empty;"#;
        let res = parse_curl(curl);
        assert!(res.is_ok(), "edge case failed: {:?}", res.err());
        let req = res.unwrap();
        assert_eq!(req.method, HttpMethod::PATCH);
        assert!(req.headers.contains_key("custom-empty"));
    }
}
