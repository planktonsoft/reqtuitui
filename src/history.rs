//! Request history: each response a request got, kept after the app quits.
//!
//! The rule: every response is filed under its request's place in the tree (the folders
//! above it, which name its `.http` file, and its name), newest last; only the last
//! [`LIMIT`] per request are kept, and a body over [`BODY_LIMIT`] bytes is cut. Requests in
//! `.http` files have no stable id, so renaming a request, or moving it to another folder,
//! starts a fresh history.

use serde::{Deserialize, Serialize};

use crate::models::{ApiRequest, ApiResponse, Collection, CollectionItem, HttpMethod};

/// Responses kept per request; older ones are dropped.
pub const LIMIT: usize = 50;
/// Bytes of a response body kept; the rest is cut, so one large download can't fill the
/// history.
pub const BODY_LIMIT: usize = 1 << 20;

/// Where a request's history is filed: the names of the folders above it, from the top,
/// and its own name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HistoryKey {
    pub folders: Vec<String>,
    pub name: String,
}

/// One response a request got, as the app showed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unix seconds when the response arrived.
    pub received_at: i64,
    pub method: HttpMethod,
    pub response: ApiResponse,
    /// Whether the body was cut at [`BODY_LIMIT`].
    pub body_cut: bool,
}

impl HistoryKey {
    /// The folders and name joined by `/`, for messages; unlike [`Self::prefix`] it can
    /// be the same for two requests.
    pub fn label(&self) -> String {
        self.folders
            .iter()
            .chain([&self.name])
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The key as stored: the folders and name as JSON, then NUL. JSON escapes any NUL in
    /// a name, so one request's key is never the start of another's, which a scan by
    /// prefix needs: joining names by a separator would let request `b` in folder `a`
    /// read the history of folder `a/b`.
    pub fn prefix(&self) -> Vec<u8> {
        let json =
            serde_json::to_string(&(&self.folders, &self.name)).expect("strings always serialize");
        [json.as_bytes(), b"\0"].concat()
    }
}

/// The request with `id` in `tree` and its history key, if `id` is a request there.
pub fn find<'a>(tree: &'a Collection, id: &str) -> Option<(HistoryKey, &'a ApiRequest)> {
    find_in(&tree.items, id, &mut Vec::new())
}

fn find_in<'a>(
    items: &'a [CollectionItem],
    id: &str,
    folders: &mut Vec<String>,
) -> Option<(HistoryKey, &'a ApiRequest)> {
    items.iter().find_map(|item| match item {
        CollectionItem::Request(req) if req.id == id => Some((key(folders, req), req)),
        CollectionItem::Request(_) => None,
        CollectionItem::Folder(folder) => {
            folders.push(folder.name.clone());
            let found = find_in(&folder.items, id, folders);
            folders.pop();
            found
        }
    })
}

fn key(folders: &[String], req: &ApiRequest) -> HistoryKey {
    HistoryKey {
        folders: folders.to_vec(),
        name: req.name.clone(),
    }
}

/// The entry for `response`, received at `now`, with its body cut to [`BODY_LIMIT`] bytes
/// at a character boundary.
pub fn entry(method: HttpMethod, response: &ApiResponse, now: i64) -> HistoryEntry {
    let mut response = response.clone();
    let cut = cut_point(&response.body, BODY_LIMIT);
    let body_cut = cut < response.body.len();
    response.body.truncate(cut);
    HistoryEntry {
        received_at: now,
        method,
        response,
        body_cut,
    }
}

/// The largest index up to `limit` that falls on a character boundary of `text`.
fn cut_point(text: &str, limit: usize) -> usize {
    (0..=limit.min(text.len()))
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0)
}

/// How many of a request's `count` entries, oldest first, to drop to keep [`LIMIT`].
pub fn dropped(count: usize) -> usize {
    count.saturating_sub(LIMIT)
}

/// One row of the history list: when (UTC), status, time taken, method and URL.
pub fn row(entry: &HistoryEntry) -> String {
    let response = &entry.response;
    let cut = if entry.body_cut { "  (body cut)" } else { "" };
    format!(
        "{}  {}  {} ms  {:?} {}{cut}",
        utc(entry.received_at),
        response.status_code,
        response.duration_ms,
        entry.method,
        response.url
    )
}

/// `secs` after the Unix epoch as `YYYY-MM-DD HH:MM:SSZ`.
pub fn utc(secs: i64) -> String {
    let (days, time) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

/// The proleptic Gregorian date `days` after 1970-01-01: Howard Hinnant's
/// `civil_from_days`, which counts in 400-year eras starting on March 1st so leap days
/// fall at the end of each year.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The folder name for a project's history: its last path part, for people browsing the
/// data directory, then a hash of the whole path, so two projects with one name differ.
pub fn project_dir_name(project: &str) -> String {
    let hash = path_hash(project);
    let last = project
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("root");
    let slug: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{slug}-{hash:016x}")
}

/// A hash of the path `project` that names it in the user's data directory. FNV-1a,
/// because it is stable across Rust versions, unlike `DefaultHasher`.
pub fn path_hash(project: &str) -> u64 {
    project
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, Folder, RequestBody};
    use proptest::prelude::*;

    fn response(body: &str) -> ApiResponse {
        ApiResponse {
            stream: None,
            messages: None,
            status_code: 201,
            headers: vec![],
            body: body.into(),
            duration_ms: 12,
            url: "https://api.test/x".into(),
            raw: None,
        }
    }

    fn request(id: &str, name: &str) -> CollectionItem {
        CollectionItem::Request(ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: id.into(),
            name: name.into(),
            url: String::new(),
            method: HttpMethod::PUT,
            headers: Default::default(),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type: BodyType::None,
                content: None,
            },
            save_to: None,
            directives: Default::default(),
        })
    }

    fn folder(name: &str, items: Vec<CollectionItem>) -> CollectionItem {
        CollectionItem::Folder(Folder {
            id: format!("f-{name}"),
            name: name.into(),
            items,
        })
    }

    #[test]
    fn a_request_is_found_with_the_folders_above_it() {
        let tree = Collection {
            id: "root".into(),
            name: "Root".into(),
            description: None,
            items: vec![
                request("top", "Top"),
                folder("api", vec![folder("users", vec![request("r", "List")])]),
                folder("empty", vec![]),
            ],
        };
        let (key, req) = find(&tree, "r").unwrap();
        assert_eq!(key.folders, ["api", "users"]);
        assert_eq!((key.name.as_str(), &req.method), ("List", &HttpMethod::PUT));
        assert_eq!(find(&tree, "top").unwrap().0.folders.len(), 0);
        assert!(find(&tree, "f-api").is_none(), "a folder has no history");
        assert!(find(&tree, "missing").is_none());
    }

    #[test]
    fn keys_never_start_another_requests_key() {
        let key = |folders: &[&str], name: &str| HistoryKey {
            folders: folders.iter().map(|f| f.to_string()).collect(),
            name: name.into(),
        };
        assert_eq!(key(&["a"], "b").prefix(), b"[[\"a\"],\"b\"]\0");
        assert_eq!(key(&["a", "b"], "c").label(), "a/b/c");
        assert_eq!(key(&[], "c").label(), "c");
        let short = key(&["a"], "b").prefix();
        assert!(!key(&["a"], "bc").prefix().starts_with(&short));
        assert!(!key(&["a", "b"], "c").prefix().starts_with(&short));
        assert!(!key(&["a"], "b\0x").prefix().starts_with(&short));
    }

    #[test]
    fn a_body_over_the_limit_is_cut_at_a_character_boundary() {
        let small = entry(HttpMethod::GET, &response("ok"), 5);
        assert_eq!(
            (
                small.response.body.as_str(),
                small.body_cut,
                small.received_at
            ),
            ("ok", false, 5)
        );

        let exact = "a".repeat(BODY_LIMIT);
        assert!(!entry(HttpMethod::GET, &response(&exact), 0).body_cut);

        // 'é' is two bytes, so the limit falls inside the last one.
        let big = "a".repeat(BODY_LIMIT - 1) + "é" + "tail";
        let cut = entry(HttpMethod::GET, &response(&big), 0);
        assert!(cut.body_cut);
        assert_eq!(cut.response.body, "a".repeat(BODY_LIMIT - 1));
        assert_eq!(cut_point("é", 1), 0);
    }

    #[test]
    fn only_the_newest_fifty_are_kept() {
        assert_eq!([0, 49, 50, 51, 60].map(dropped), [0, 0, 0, 1, 10]);
    }

    #[test]
    fn a_row_shows_when_status_time_method_and_url() {
        let mut past = entry(HttpMethod::POST, &response("x"), 1_764_806_400);
        assert_eq!(
            row(&past),
            "2025-12-04 00:00:00Z  201  12 ms  POST https://api.test/x"
        );
        past.body_cut = true;
        assert!(row(&past).ends_with("  (body cut)"));
    }

    #[test]
    fn utc_times_match_known_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(utc(-1), "1969-12-31 23:59:59Z");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(utc(1_709_210_096), "2024-02-29 12:34:56Z");
        assert_eq!(utc(4_107_542_400), "2100-03-01 00:00:00Z");
    }

    /// The date after `date`, counted by hand: the spec `civil_from_days` must agree with.
    fn next_day((year, month, day): (i64, i64, i64)) -> (i64, i64, i64) {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let days_in_month = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        match (day < days_in_month[(month - 1) as usize], month < 12) {
            (true, _) => (year, month, day + 1),
            (false, true) => (year, month + 1, 1),
            (false, false) => (year + 1, 1, 1),
        }
    }

    proptest! {
        #[test]
        fn each_day_follows_the_one_before(days in -1_000_000i64..1_000_000) {
            prop_assert_eq!(civil_from_days(days + 1), next_day(civil_from_days(days)));
        }
    }

    #[test]
    fn project_folders_are_named_by_path_and_hash() {
        assert_eq!(
            project_dir_name("/home/me/my app"),
            project_dir_name("/home/me/my app")
        );
        let name = project_dir_name("/home/me/my app");
        assert!(
            name.starts_with("my_app-") && name.len() == "my_app-".len() + 16,
            "{name}"
        );
        assert_ne!(name, project_dir_name("/work/my app"));
        assert!(project_dir_name("C:\\code\\api\\").starts_with("api-"));
        assert!(project_dir_name("/").starts_with("root-"));
        // FNV-1a of the empty string is its offset basis: the hash is the published one.
        assert_eq!(project_dir_name(""), "root-cbf29ce484222325");
        // The published FNV-1a 64 hash of "a".
        assert_eq!(project_dir_name("a"), "a-af63dc4c8601ec8c");
        assert!(project_dir_name("/x/my-app_2").starts_with("my-app_2-"));
    }
}
