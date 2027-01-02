//! Requests reused from other `.http` files, as JetBrains HTTP Client reuses them.
//!
//! The rule: an `import ./login.http` line lets its file name that file's requests. A
//! `run #login` line sends the request of that name from the files its file imports, the
//! first import that has it winning, and `run ./login.http` sends every request of that
//! file. An import reaches one file only, not the files that one imports. The variables
//! passed, `run #login (@user=ada, @role=admin)`, fill the request before its own file's
//! `@name` lines, which fill it before the running file's.
//!
//! Everything here is decided from the files already read: [`load`] is handed the reader,
//! and a [`Files`] looks them up.

use std::collections::{BTreeMap, VecDeque};

use crate::http_file::run_target;
use crate::in_place::{self, InPlace};
use crate::models::{ApiRequest, HttpMethod};
use crate::request_paths;
use crate::run::{self, Entry};
use crate::value_lists::{self, Variables};

/// The requests of the file at a path (as [`path_from`] gives it), or why it can't be read.
pub type Files<'a> = dyn Fn(&str) -> Result<Vec<Entry>, String> + Sync + 'a;

/// What one `run` line sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `#name`: the request of that name in an imported file.
    Named(String),
    /// `./file.http`: every request of that file, in order.
    File(String),
}

/// One `run` line, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLine {
    pub target: Target,
    /// The variables it passes to what it sends.
    pub variables: InPlace,
}

/// One request a `run` block sends, or why it can't be sent.
#[derive(Debug, Clone)]
pub struct Step {
    /// The names of the block and of the request, as `block > request`.
    pub name: String,
    pub request: Result<ApiRequest, String>,
}

// -----------------------------------------
// Reading `run` lines
// -----------------------------------------

/// The `run` line whose words after `run` are `text`, or why it can't be read.
pub fn run_line(text: &str) -> Result<RunLine, String> {
    let (target, passed) = split_passed(text.trim());
    let target = match target.strip_prefix('#').map(str::trim) {
        Some("") => return Err(format!("'run {}' names no request", text.trim())),
        Some(name) => Target::Named(name.to_string()),
        None => Target::File(target.to_string()),
    };
    if let Some(bad) = passed.iter().find(|text| in_place::line(text).is_none()) {
        let bad = bad.trim();
        return Err(format!("{bad:?} passes no variable: write @name=value"));
    }
    Ok(RunLine {
        target,
        variables: in_place::set(vec![], passed),
    })
}

/// `text` parted before its closing `(@name=value, ...)`, which is cut into its variables.
/// Brackets that don't start with `@` belong to the name: `run #login (v2)`. A comma parts
/// two variables only when an `@` follows it, so a value may hold commas.
fn split_passed(text: &str) -> (&str, Vec<&str>) {
    let passed = text.strip_suffix(')').and_then(|inside| {
        let opens = inside
            .match_indices('(')
            .find(|(at, _)| inside[at + 1..].trim_start().starts_with('@'))?;
        Some((text[..opens.0].trim_end(), &inside[opens.0 + 1..]))
    });
    let Some((target, passed)) = passed else {
        return (text, vec![]);
    };
    let cuts = passed
        .match_indices(',')
        .map(|(at, _)| at)
        .filter(|at| passed[at + 1..].trim_start().starts_with('@'));
    let mut variables = vec![];
    let mut start = 0;
    for cut in cuts {
        variables.push(&passed[start..cut]);
        start = cut + 1;
    }
    variables.push(&passed[start..]);
    (target, variables)
}

/// The `run` lines of `block`, a request whose method is `RUN`: its URL is the first one's
/// words, its body the lines after it.
pub fn run_lines(block: &ApiRequest) -> Result<Vec<RunLine>, String> {
    let more = block.body.content.as_deref().unwrap_or_default();
    let more = more.lines().map(str::trim).filter(|line| !line.is_empty());
    std::iter::once(Ok(block.url.as_str()))
        .chain(more.map(|line| run_target(line).ok_or_else(|| not_a_run(line))))
        .map(|text| run_line(text?))
        .collect()
}

/// Why `line`, in a `run` block, can't be read.
fn not_a_run(line: &str) -> String {
    format!("line {line:?} is not a 'run' line")
}

// -----------------------------------------
// Finding requests
// -----------------------------------------

/// `path`, as the file at `from` names it, from where `from` itself starts: relative to
/// `from`'s folder, with its `.` and `..` parts worked out, so one file has one path.
pub fn path_from(from: &str, path: &str) -> String {
    normal(&request_paths::join(
        &request_paths::dir_of(&format!("{from}#"), ""),
        path,
    ))
}

/// `path` without `.` parts, with each `..` taking off the part before it, and with `/`
/// between parts, which Windows reads too.
pub fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = vec![];
    for part in path.split(['/', '\\']) {
        match (part, parts.last()) {
            (".", _) => {}
            ("..", Some(last)) if !matches!(*last, ".." | "") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// The path of the file request `id` (`file#place`) is in, as an `import` would lead to it;
/// empty for a request in no file. The id keeps the path as the user gave it, `.\\a.http`
/// say, for what is shown and saved.
pub fn file_of(id: &str) -> String {
    id.rsplit_once('#')
        .map_or_else(String::new, |(file, _)| normal(file))
}

/// The paths of the files `request`'s file imports, in order.
pub fn imported_paths(request: &ApiRequest) -> impl Iterator<Item = String> + '_ {
    let from = file_of(&request.id);
    request
        .imports
        .iter()
        .map(move |path| path_from(&from, path))
}

/// The readable requests a `{{name.response...}}` in `request` may read, the first of a
/// name winning: its own file's, then those of the files it imports, in order. A file that
/// can't be read has none.
pub fn in_reach(request: &ApiRequest, files: &Files) -> Vec<ApiRequest> {
    std::iter::once(file_of(&request.id))
        .chain(imported_paths(request))
        .filter_map(|path| files(&path).ok())
        .flatten()
        .filter_map(|(_, request)| request.ok())
        .collect()
}

/// The first of `entries` that `run #name` means: JetBrains goes by the `# @name` tag, and
/// by the `###` title where there is none. A title beside another tag finds its request
/// when nothing else has the name, as it names it everywhere else in reqtuitui.
fn of_name(entries: Vec<Entry>, name: &str) -> Option<Entry> {
    let tag = |(_, request): &Entry| request.as_ref().ok()?.directives.tag.clone();
    let by_tag = |e: &Entry| tag(e).unwrap_or_else(|| e.0.clone()) == name;
    let at = entries
        .iter()
        .position(by_tag)
        .or_else(|| entries.iter().position(|(title, _)| title == name))?;
    entries.into_iter().nth(at)
}

/// The request `run #name` in `block` sends, or why there is none, naming the files looked
/// in and any that can't be read.
fn named(block: &ApiRequest, name: &str, files: &Files) -> Result<Entry, String> {
    let mut looked = vec![];
    for (written, path) in block.imports.iter().zip(imported_paths(block)) {
        match files(&path) {
            Ok(entries) => {
                if let Some(found) = of_name(entries, name) {
                    return Ok(found);
                }
                looked.push(written.clone());
            }
            Err(why) => looked.push(format!("{written} ({why})")),
        }
    }
    Err(match looked.is_empty() {
        true => format!("run #{name}: the file imports no file to find it in"),
        false => format!(
            "run #{name}: no request of that name in {}",
            looked.join("; ")
        ),
    })
}

// -----------------------------------------
// What a block sends
// -----------------------------------------

/// Everything `block`, a request whose method is `RUN`, sends, in order. A line that finds
/// nothing is one step that says why; the lines after it are still sent.
pub fn steps(block: &ApiRequest, files: &Files) -> Vec<Step> {
    within(block, &block.name, &[], files)
}

/// The steps of `block`, whose requests are named after `name`, run by the blocks whose
/// ids are `running`: a block that comes round to itself would never end.
fn within(block: &ApiRequest, name: &str, running: &[&str], files: &Files) -> Vec<Step> {
    let failed = |why: String| Step {
        name: name.to_string(),
        request: Err(why),
    };
    if running.contains(&block.id.as_str()) {
        return vec![failed(format!(
            "'{}' in {} runs itself, so it would never end",
            block.name,
            file_of(&block.id)
        ))];
    }
    let lines = match run_lines(block) {
        Ok(lines) => lines,
        Err(why) => return vec![failed(why)],
    };
    let running: Vec<&str> = running.iter().copied().chain([block.id.as_str()]).collect();
    lines
        .into_iter()
        .flat_map(|line| match found(block, &line.target, files) {
            Err(why) => vec![failed(why)],
            Ok(entries) => entries
                .into_iter()
                .flat_map(|(title, request)| {
                    let name = format!("{name} > {title}");
                    match request.map(|r| passed_to(r, block, &line.variables)) {
                        Ok(inner) if inner.method == HttpMethod::RUN => {
                            within(&inner, &name, &running, files)
                        }
                        request => vec![Step { name, request }],
                    }
                })
                .collect(),
        })
        .collect()
}

/// The requests `target`, a line of `block`, names, or why there are none.
fn found(block: &ApiRequest, target: &Target, files: &Files) -> Result<Vec<Entry>, String> {
    match target {
        Target::Named(name) => named(block, name, files).map(|entry| vec![entry]),
        Target::File(path) => {
            files(&path_from(&file_of(&block.id), path)).map_err(|why| format!("run {path}: {why}"))
        }
    }
}

/// `request` as `block` runs it with `variables`: they win over its own file's variables,
/// which win over those of `block`.
fn passed_to(request: ApiRequest, block: &ApiRequest, variables: &InPlace) -> ApiRequest {
    let caller = filled(&block.in_place, &InPlace::new());
    // A value passed is written in the running file, so it reads that file's names.
    let variables = filled(variables, &caller);
    let own = |(name, _): &&(String, String)| !sets(&variables, name);
    let own: InPlace = request.in_place.iter().filter(own).cloned().collect();
    let callers = |(name, _): &(String, String)| !sets(&variables, name) && !sets(&own, name);
    // A value is filled from those before it, so the file's own come last.
    let in_place = caller
        .into_iter()
        .filter(callers)
        .chain(variables.iter().cloned())
        .chain(own.iter().cloned())
        .collect();
    ApiRequest {
        in_place,
        ..request
    }
}

/// Whether `variables` has one called `name`.
fn sets(variables: &InPlace, name: &str) -> bool {
    variables.iter().any(|(known, _)| known == name)
}

/// `variables` with the names in their values filled in from `known` and from the
/// variables before them; a name neither sets is left for the globals and the environment.
fn filled(variables: &InPlace, known: &InPlace) -> InPlace {
    let known = known
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().into()));
    let values = in_place::names(&known.collect(), variables, &Variables::new(), None);
    variables
        .iter()
        .map(|(name, _)| (name.clone(), value_lists::text(&values[name])))
        .collect()
}

// -----------------------------------------
// Reading the files
// -----------------------------------------

/// The files a `.http` file reuses, by path: their requests, or why each can't be read.
pub type Library = BTreeMap<String, Result<Vec<Entry>, String>>;

/// The file `own`, whose requests are `entries`, and every file it reaches through `import`
/// and `run` lines, read with `read`, each once.
pub fn load(
    own: &str,
    entries: &[Entry],
    read: impl Fn(&str) -> Result<String, String>,
) -> Library {
    let mut library = Library::from([(normal(own), Ok(entries.to_vec()))]);
    let mut waiting = VecDeque::from(reached(entries));
    while let Some(path) = waiting.pop_front() {
        if library.contains_key(&path) {
            continue;
        }
        let requests = read(&path).map(|text| run::requests(&path, &text));
        waiting.extend(requests.iter().flat_map(|entries| reached(entries)));
        library.insert(path, requests);
    }
    library
}

/// The paths of the files `entries` import or run.
fn reached(entries: &[Entry]) -> Vec<String> {
    let requests = || entries.iter().filter_map(|(_, r)| r.as_ref().ok());
    let run = requests()
        .filter(|r| r.method == HttpMethod::RUN)
        .flat_map(|block| {
            let lines = run_lines(block).unwrap_or_default().into_iter();
            lines.filter_map(|line| match line.target {
                Target::File(path) => Some(path_from(&file_of(&block.id), &path)),
                Target::Named(_) => None,
            })
        });
    requests().flat_map(imported_paths).chain(run).collect()
}

/// The requests of every file in `library` but `own`.
pub fn others(library: &Library, own: &str) -> Vec<Entry> {
    let own = normal(own);
    library
        .iter()
        .filter(|(path, _)| **path != own)
        .filter_map(|(_, entries)| entries.as_ref().ok())
        .flatten()
        .cloned()
        .collect()
}

/// Looks files up in `library`.
pub fn look_up(library: &Library) -> impl Fn(&str) -> Result<Vec<Entry>, String> + Sync + '_ {
    |path| {
        library
            .get(path)
            .cloned()
            .unwrap_or_else(|| Err(format!("{path} was not read")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The files `texts` hold, by path.
    fn library(texts: &[(&str, &str)]) -> Library {
        texts
            .iter()
            .map(|(path, text)| (path.to_string(), Ok(run::requests(path, text))))
            .collect()
    }

    /// The first request of the file at `path`.
    fn first(library: &Library, path: &str) -> ApiRequest {
        library[path].as_ref().unwrap()[0].1.clone().unwrap()
    }

    /// What the first block of `a.http` sends: each step's name, then its id or problem.
    fn sent(texts: &[(&str, &str)]) -> Vec<(String, String)> {
        let library = library(texts);
        steps(&first(&library, "a.http"), &look_up(&library))
            .into_iter()
            .map(|s| (s.name, s.request.map_or_else(|why| why, |r| r.id)))
            .collect()
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    fn line(target: Target, variables: &[(&str, &str)]) -> Result<RunLine, String> {
        Ok(RunLine {
            target,
            variables: pairs(variables),
        })
    }

    #[test]
    fn a_run_line_names_a_request_or_a_file_and_the_variables_it_passes() {
        let named = |name: &str| Target::Named(name.into());
        assert_eq!(run_line("#login"), line(named("login"), &[]));
        assert_eq!(run_line("# log in (v2)"), line(named("log in (v2)"), &[]));
        assert_eq!(
            run_line("./x.http"),
            line(Target::File("./x.http".into()), &[])
        );
        assert_eq!(
            run_line("#log in (v2) ( @a = 1, 2 ,@b=f(x) y)"),
            line(named("log in (v2)"), &[("a", "1, 2"), ("b", "f(x) y")])
        );
        assert_eq!(
            run_line("x.http(@a=)"),
            line(Target::File("x.http".into()), &[("a", "")])
        );
    }

    #[test]
    fn a_run_line_that_names_nothing_or_passes_no_variable_is_refused() {
        assert_eq!(run_line("# "), Err("'run #' names no request".into()));
        assert_eq!(
            run_line("#a (@b=1, @c)"),
            Err("\"@c\" passes no variable: write @name=value".into())
        );
    }

    #[test]
    fn paths_start_at_the_folder_of_the_file_that_names_them() {
        assert_eq!(path_from("a.http", "./b.http"), "b.http");
        assert_eq!(path_from("x/y/a.http", "../b.http"), "x/b.http");
        assert_eq!(path_from("x/a.http", "../../b.http"), "../b.http");
        assert_eq!(path_from("../a.http", "../b.http"), "../../b.http");
        assert_eq!(path_from("x/a.http", "/tmp/./b.http"), "/tmp/b.http");
        assert_eq!(normal("/../b.http"), "/../b.http");
        assert_eq!(path_from("C:\\x\\y\\a.http", "../b.http"), "C:/x/b.http");
        assert_eq!(file_of("x/a#1.http#2"), "x/a#1.http");
        assert_eq!(file_of("loose"), "");
    }

    const LIB: &str = "### login\nPOST /login\n\n### Shown\n# @name tagged\nGET /tagged\n";

    #[test]
    fn a_name_is_looked_for_in_the_imports_in_order_and_never_in_the_file_itself() {
        let run = "import ./b.http\nimport c/c.http\n\n### go\nrun #login\nrun #deep\nrun #own\n\n### own\nGET /\n";
        assert_eq!(
            sent(&[
                ("a.http", run),
                ("b.http", LIB),
                ("c/c.http", "### deep\nGET /\n\n### login\nGET /\n"),
            ]),
            pairs(&[
                ("go > login", "b.http#0"),
                ("go > deep", "c/c.http#0"),
                (
                    "go",
                    "run #own: no request of that name in ./b.http; c/c.http"
                ),
            ])
        );
    }

    #[test]
    fn a_tag_beats_a_title_and_a_title_beside_a_tag_still_finds_its_request() {
        let b = "### tagged\nGET /title\n\n### Shown\n# @name tagged\nGET /t\n\n### Other\n# @name Shown\nGET /o\n\n### Lone\n# @name x\nGET /l\n";
        let a = "import b.http\n\n### go\nrun #tagged\nrun #Shown\nrun #Lone\n";
        let ids = |b: &str| -> Vec<String> {
            let sent = sent(&[("a.http", a), ("b.http", b)]);
            sent.into_iter().map(|(_, id)| id).collect()
        };
        assert_eq!(ids(b), ["b.http#0", "b.http#2", "b.http#3"]);
    }

    #[test]
    fn what_can_not_be_found_fails_its_own_line_and_says_where_it_looked() {
        let library = Library::from([
            (
                "a.http".to_string(),
                Ok(run::requests(
                    "a.http",
                    "import gone.http\n\n### go\nrun #x\nrun ./no.http\nrun ./b.http\n",
                )),
            ),
            ("gone.http".to_string(), Err("no such file".to_string())),
            (
                "b.http".to_string(),
                Ok(run::requests("b.http", "TRACE /\n")),
            ),
        ]);
        let steps = steps(&first(&library, "a.http"), &look_up(&library));
        let why = |i: usize| steps[i].request.clone().unwrap_err();
        assert_eq!(
            why(0),
            "run #x: no request of that name in gone.http (no such file)"
        );
        assert_eq!(why(1), "run ./no.http: no.http was not read");
        assert_eq!(steps[2].name, "go > request 1");
        assert_eq!(steps.len(), 3);
        assert_eq!(
            sent(&[("a.http", "run #x\n")]),
            pairs(&[("run #x", "run #x: the file imports no file to find it in")])
        );
    }

    #[test]
    fn a_run_of_a_file_sends_its_own_run_blocks_by_its_own_imports() {
        assert_eq!(
            sent(&[
                ("a.http", "### go\nrun ./x/b.http\n"),
                (
                    "x/b.http",
                    "import ../c.http\n\n### one\nGET /\n\n### two\nrun #login\n\n### three\nGET /\n"
                ),
                ("c.http", LIB),
            ]),
            pairs(&[
                ("go > one", "x/b.http#0"),
                ("go > two > login", "c.http#0"),
                ("go > three", "x/b.http#2"),
            ])
        );
    }

    #[test]
    fn a_block_that_comes_round_to_itself_ends_there() {
        assert_eq!(
            sent(&[
                ("a.http", "import b.http\n\n### go\nrun #back\n"),
                ("b.http", "import a.http\n\n### back\nrun #go\n"),
            ]),
            pairs(&[(
                "go > back > go",
                "'go' in a.http runs itself, so it would never end"
            )])
        );
    }

    #[test]
    fn a_body_line_that_is_no_run_line_fails_the_block() {
        let library = library(&[("a.http", "### go\nrun #x\n")]);
        let mut block = first(&library, "a.http");
        block.body.content = Some("\n  run #y\nGET /\n".into());
        let steps = steps(&block, &look_up(&library));
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0].request.clone().unwrap_err(),
            "line \"GET /\" is not a 'run' line"
        );
    }

    /// The variables the one request of `b.http` goes out with, run by `line`.
    fn passed(caller: &str, line: &str, own: &str) -> BTreeMap<String, String> {
        let library = library(&[
            (
                "a.http",
                &format!("import b.http\n{caller}\n### go\n{line}\n"),
            ),
            ("b.http", &format!("{own}\n### x\nGET /\n")),
        ]);
        let steps = steps(&first(&library, "a.http"), &look_up(&library));
        let request = steps[0].request.clone().unwrap();
        let none = Variables::new();
        in_place::names(&none, &request.in_place, &none, None)
            .iter()
            .map(|(name, value)| (name.clone(), value_lists::text(value)))
            .collect()
    }

    #[test]
    fn a_variable_passed_beats_the_files_own_which_beats_the_running_files() {
        let names = |line| {
            passed(
                "@a = caller\n@b = caller\n@c = caller",
                line,
                "@a = own\n@b = own",
            )
        };
        assert_eq!(
            names("run #x (@a=passed)"),
            pairs(&[("a", "passed"), ("b", "own"), ("c", "caller")])
                .into_iter()
                .collect()
        );
    }

    #[test]
    fn a_value_passed_reads_the_running_file_and_an_own_value_reads_both() {
        assert_eq!(
            passed(
                "@host = h",
                "run #x (@id=7, @url={{host}}/{{id}}, @env={{e}})",
                "@host = own\n@path = {{url}}?{{host}}"
            ),
            pairs(&[
                ("host", "own"),
                ("id", "7"),
                ("url", "h/7"),
                ("env", "{{e}}"),
                ("path", "h/7?own"),
            ])
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn a_name_its_own_file_sets_further_down_never_reads_the_running_files() {
        assert_eq!(
            passed("@host = caller", "run #x", "@url = {{host}}/x\n@host = own"),
            pairs(&[("url", "{{host}}/x"), ("host", "own")])
                .into_iter()
                .collect()
        );
    }

    #[test]
    fn a_request_may_read_its_own_file_then_its_imports() {
        let library = library(&[
            (
                "x/a.http",
                "import ../b.http\nimport gone.http\n\n### a\nGET /\n",
            ),
            ("b.http", LIB),
        ]);
        let reach = in_reach(&first(&library, "x/a.http"), &look_up(&library));
        let ids: Vec<&str> = reach.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["x/a.http#0", "b.http#0", "b.http#1"]);
    }

    #[test]
    fn a_file_is_one_file_however_its_path_was_given() {
        for given in ["./x/a.http", "x\\a.http", "x/y/../a.http"] {
            let a = run::requests(given, "import ./b.http\n\n### a\nGET /\n");
            let b = "import a.http\n\n### b\nGET /\n";
            let library = load(given, &a, |path| match path {
                "x/b.http" => Ok(b.to_string()),
                other => Err(format!("read {other}")),
            });
            assert_eq!(library.len(), 2, "{given}");
            let reach = in_reach(&first(&library, "x/b.http"), &look_up(&library));
            let ids: Vec<&str> = reach.iter().map(|r| r.id.as_str()).collect();
            assert_eq!(ids, ["x/b.http#0", &format!("{given}#0")]);
            assert_eq!(others(&library, given).len(), 1);
        }
    }

    #[test]
    fn loading_reads_each_file_in_reach_once() {
        let files = BTreeMap::from([
            ("x/b.http", "import ../a.http\n\nrun ./c.http\nrun #y\n"),
            ("x/c.http", "import ./b.http\n\nGET /\n"),
        ]);
        let reads = std::cell::RefCell::new(vec![]);
        let own = run::requests("a.http", "import x/b.http\nimport ./gone.http\n\nGET /\n");
        let library = load("./a.http", &own, |path| {
            reads.borrow_mut().push(path.to_string());
            files
                .get(path)
                .map(|text| text.to_string())
                .ok_or_else(|| "no such file".to_string())
        });
        assert_eq!(*reads.borrow(), ["x/b.http", "gone.http", "x/c.http"]);
        assert_eq!(library["gone.http"].as_ref().unwrap_err(), "no such file");
        let others: Vec<String> = others(&library, "./a.http")
            .into_iter()
            .map(|(_, r)| r.unwrap().id)
            .collect();
        assert_eq!(others, ["x/b.http#0", "x/c.http#0"]);
    }

    proptest! {
        /// A run line gives back the name and the variables it was written from.
        #[test]
        fn a_written_run_line_reads_back(
            name in "[a-z]([a-z (]{0,8}[a-z)])?",
            variables in prop::collection::btree_map("[a-z]{1,3}", "[a-z0-9]([a-z0-9 ,(){}/]{0,8}[a-z0-9])?", 0..4),
        ) {
            let passed: Vec<String> = variables.iter().map(|(n, v)| format!("@{n}={v}")).collect();
            let text = match passed.is_empty() {
                true => format!("#{name}"),
                false => format!("#{name} ({})", passed.join(", ")),
            };
            let line = run_line(&text).unwrap();
            prop_assert_eq!(line.target, Target::Named(name));
            prop_assert_eq!(line.variables, variables.into_iter().collect::<Vec<_>>());
        }

        /// Working a path out twice changes nothing more, and it has no `.` part and no
        /// `..` after another part.
        #[test]
        fn a_normal_path_stays_as_it_is(path in "(/)?((a|b|\\.|\\.\\.)/){0,6}c") {
            let once = normal(&path);
            prop_assert_eq!(normal(&once), once.clone());
            let parts: Vec<&str> = once.split('/').collect();
            prop_assert!(!parts.contains(&"."));
            let climbs_back = parts.windows(2).any(|w| w[1] == ".." && !["..", ""].contains(&w[0]));
            prop_assert!(!climbs_back, "{}", once);
        }

        /// However blocks run each other, the steps end, and each names the block first.
        #[test]
        fn blocks_that_run_each_other_always_end(
            runs in prop::collection::vec(prop::collection::vec(0..4usize, 1..3), 4),
        ) {
            let texts: Vec<(String, String)> = runs
                .iter()
                .enumerate()
                .map(|(i, targets)| {
                    let lines: String = targets.iter().map(|t| format!("run ./f{t}.http\n")).collect();
                    (format!("f{i}.http"), format!("### b{i}\n{lines}\n### r{i}\nGET /\n"))
                })
                .collect();
            let library: Library = texts
                .iter()
                .map(|(path, text)| (path.clone(), Ok(run::requests(path, text))))
                .collect();
            let steps = steps(&first(&library, "f0.http"), &look_up(&library));
            prop_assert!(!steps.is_empty());
            prop_assert!(steps.iter().all(|s| s.name.starts_with("b0")));
        }
    }
}
