//! The shell of `reqtuitui import postman`: the file side of importing a Postman
//! collection into the `./http` workspace. What the import becomes is decided in
//! [`crate::postman`].

use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::env_file::{self, EnvFiles};
use crate::errors::{self, file_error};
use crate::models::{CollectionItem, Environment};
use crate::postman::{self, Imported};
use crate::storage::{StorageError, StorageManager};
use crate::workspace;
use crate::workspace_dir::{self, Workspace};

pub const USAGE: &str = "\
usage: reqtuitui import postman <collection.json> [<environment.json>...]

Imports a Postman Collection v2.1 export into ./http as one folder named after the
collection, and Postman environment exports into ./http's env files (secrets into the
git-ignored http-client.private.env.json). Nothing is overwritten: a folder or environment
that already exists, or an environment given twice, stops the import. What could not be imported is listed.";

/// Exit status when nothing was imported.
const NOT_IMPORTED: u8 = 2;

/// Where an import reads and writes.
pub struct Places<'a> {
    /// The workspace directory, `./http`.
    pub root: &'a Path,
    /// The database older versions kept requests and environments in.
    pub db: &'a Path,
}

/// What `reqtuitui import` was asked to do.
#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Postman {
        collection: PathBuf,
        environments: Vec<PathBuf>,
    },
}

/// Runs `reqtuitui import` with `args`, the words after `import`.
pub fn main(args: &[String], places: &Places) -> ExitCode {
    let status = match parse_args(args) {
        Ok(Command::Help) => {
            println!("{USAGE}");
            0
        }
        Ok(Command::Postman {
            collection,
            environments,
        }) => finish(import(&collection, &environments, places)),
        Err(e) => {
            eprintln!("reqtuitui import: {e}\n\n{USAGE}");
            NOT_IMPORTED
        }
    };
    ExitCode::from(status)
}

/// Prints the import's report, or its error; the exit status.
fn finish(result: Result<String, Box<dyn Error>>) -> u8 {
    match result {
        Ok(report) => {
            println!("{report}");
            0
        }
        Err(e) => {
            eprintln!("reqtuitui import: {}", errors::chain(e.as_ref()));
            NOT_IMPORTED
        }
    }
}

/// The command `args` ask for, or why they can't be read.
fn parse_args(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Err("say what to import: postman".into()),
        [flag, ..] if flag == "-h" || flag == "--help" => Ok(Command::Help),
        [kind, rest @ ..] if kind == "postman" => postman_args(rest),
        [kind, ..] => Err(format!("can't import {kind:?}; only postman")),
    }
}

fn postman_args(args: &[String]) -> Result<Command, String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Command::Help);
    }
    if let Some(option) = args.iter().find(|a| a.starts_with('-')) {
        return Err(format!("unknown option {option}"));
    }
    let (collection, environments) = args.split_first().ok_or("no collection file given")?;
    Ok(Command::Postman {
        collection: collection.into(),
        environments: environments.iter().map(PathBuf::from).collect(),
    })
}

/// Imports `collection` and `environments` into the workspace at `places`; the report.
/// Everything is read and checked before anything is written.
fn import(
    collection: &Path,
    environments: &[PathBuf],
    places: &Places,
) -> Result<String, Box<dyn Error>> {
    let imported = in_file(collection, postman::collection)?;
    let mut notes = imported.notes.clone();
    let mut envs = vec![];
    for path in environments {
        let (env, env_notes) = in_file(path, postman::environment)?;
        envs.push(env);
        notes.extend(env_notes);
    }
    let envs = postman::with_collection_variables(envs, &imported.variables, &imported.folder.name);
    let target = Target::open(places)?;
    if let Some(why) = postman::clash(
        &target.tree_items,
        &imported.folder.name,
        &target.envs,
        &envs,
    ) {
        return Err(why.into());
    }
    target.write(&imported, &envs)?;
    Ok(postman::report(&imported, &envs, &notes))
}

/// What `read` makes of the text of `path`, with the path named in any error.
fn in_file<T>(path: &Path, read: impl Fn(&str) -> Result<T, String>) -> Result<T, Box<dyn Error>> {
    let text = fs::read_to_string(path).map_err(file_error("read", path))?;
    read(&text).map_err(|e| format!("{}: {e}", path.display()).into())
}

/// The workspace an import goes into, as it is now.
struct Target {
    workspace: Workspace,
    tree: crate::models::Collection,
    tree_items: Vec<CollectionItem>,
    envs: Vec<Environment>,
}

impl Target {
    /// The workspace at `places.root`. If the old database still holds requests or
    /// environments the app hasn't moved to `./http` yet, an import would stop that move,
    /// so it is refused.
    fn open(places: &Places) -> Result<Self, Box<dyn Error>> {
        let files = workspace_dir::scan(places.root)?;
        let (shared, private) = workspace_dir::read_env_files(places.root)?;
        let env_files = env_file::parse(shared.as_deref(), private.as_deref())?;
        refuse_unmoved(places.db, files.is_empty(), &env_files)?;
        let (tree, snapshot, _unread) = workspace::load("My Workspace", files);
        Ok(Self {
            envs: env_files.environments(),
            tree_items: tree.items.clone(),
            workspace: Workspace::new(places.root.to_path_buf(), snapshot, env_files),
            tree,
        })
    }

    /// Writes the imported folder, then the environments.
    fn write(mut self, imported: &Imported, envs: &[Environment]) -> Result<(), Box<dyn Error>> {
        self.tree
            .items
            .push(CollectionItem::Folder(imported.folder.clone()));
        self.workspace.save(&self.tree)?;
        if !envs.is_empty() {
            let all: Vec<Environment> = self.envs.iter().chain(envs).cloned().collect();
            self.workspace.save_environments(&all)?;
        }
        Ok(())
    }
}

/// An error if the database at `db` holds what the app moves to `./http` on its first
/// start: requests when the workspace has no files, environments when it has no env files.
fn refuse_unmoved(db: &Path, no_files: bool, env_files: &EnvFiles) -> Result<(), Box<dyn Error>> {
    if !db.exists() {
        return Ok(());
    }
    let storage = StorageManager::new(&db.display().to_string()).map_err(|source| DbOpenError {
        db: db.to_path_buf(),
        source,
    })?;
    match unmoved(&storage, no_files, env_files)? {
        true => Err(format!(
            "{} still holds requests or environments from an older version; start reqtuitui once so it moves them to ./http, then import",
            db.display()
        )
        .into()),
        false => Ok(()),
    }
}

/// The old database at `db` could not be opened, keeping the storage error as its cause.
#[derive(Debug)]
struct DbOpenError {
    db: PathBuf,
    source: StorageError,
}

impl fmt::Display for DbOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let db = self.db.display();
        write!(f, "open {db} (is reqtuitui running?): {}", self.source)
    }
}

impl Error for DbOpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// Whether `storage` holds requests the app would move (only when the workspace has no
/// files) or environments it would move (only when there are no env files).
fn unmoved(
    storage: &StorageManager,
    no_files: bool,
    env_files: &EnvFiles,
) -> Result<bool, Box<dyn Error>> {
    let requests = no_files && storage.get_collection(workspace::ROOT_ID)?.is_some();
    let no_env_files = *env_files == EnvFiles::default();
    Ok(requests || (no_env_files && !storage.get_all_environments()?.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ApiRequest, BodyType, Collection, EnvVariable, RequestBody};
    use crate::test_support::unlocked;
    use serde_json::json;

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-import-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn root(&self) -> PathBuf {
            self.0.join("http")
        }

        fn db(&self) -> PathBuf {
            self.0.join("db")
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.root().join(name)).unwrap()
        }

        /// The workspace files, path → text.
        fn files(&self) -> std::collections::BTreeMap<String, String> {
            workspace_dir::scan(&self.root()).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    const COLLECTION: &str = r#"{
        "info": {"name": "Shop", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "variable": [{"key": "base", "value": "http://shop"}, {"key": "apiKey", "value": "k-1"}],
        "item": [
            {"name": "Login", "request": {"method": "POST", "url": "{{base}}/login",
             "body": {"mode": "raw", "raw": "{\"u\": 1}", "options": {"raw": {"language": "json"}}}},
             "event": [{"listen": "test", "script": {"exec": ["pm.x()"]}}]},
            {"name": "Items", "item": [{"name": "List", "request": "{{base}}/items"}]}
        ]
    }"#;

    const DEV: &str = r#"{"name": "dev", "values": [
        {"key": "base", "value": "http://dev", "type": "default"},
        {"key": "password", "value": "pw", "type": "secret"}
    ]}"#;

    fn import_into(dir: &TempDir, collection: &Path, envs: &[PathBuf]) -> Result<String, String> {
        let (root, db) = (dir.root(), dir.db());
        let places = Places {
            root: &root,
            db: &db,
        };
        unlocked(|| import(collection, envs, &places)).map_err(|e| errors::chain(e.as_ref()))
    }

    #[test]
    fn arguments_name_a_collection_and_its_environments() {
        assert_eq!(
            parse_args(&words(&["postman", "c.json", "dev.json", "qa.json"])),
            Ok(Command::Postman {
                collection: "c.json".into(),
                environments: vec!["dev.json".into(), "qa.json".into()],
            })
        );
        assert_eq!(parse_args(&words(&["--help"])), Ok(Command::Help));
        assert_eq!(
            parse_args(&words(&["postman", "c.json", "-h"])),
            Ok(Command::Help)
        );
        let errors = [
            (vec![], "say what to import: postman"),
            (
                vec!["insomnia", "x"],
                "can't import \"insomnia\"; only postman",
            ),
            (vec!["postman"], "no collection file given"),
            (
                vec!["postman", "c.json", "--force"],
                "unknown option --force",
            ),
        ];
        for (args, why) in errors {
            assert_eq!(parse_args(&words(&args)), Err(why.to_string()), "{args:?}");
        }
    }

    #[test]
    fn main_exits_0_for_help_and_2_when_nothing_was_imported() {
        let dir = TempDir::new();
        let (root, db) = (dir.root(), dir.db());
        let places = Places {
            root: &root,
            db: &db,
        };
        assert_eq!(main(&words(&["--help"]), &places), ExitCode::SUCCESS);
        assert_eq!(main(&words(&[]), &places), ExitCode::from(NOT_IMPORTED));
        let missing = dir.0.join("gone.json").display().to_string();
        assert_eq!(
            main(&words(&["postman", &missing]), &places),
            ExitCode::from(NOT_IMPORTED)
        );
        let collection = dir.put("c.json", COLLECTION).display().to_string();
        assert_eq!(
            main(&words(&["postman", &collection]), &places),
            ExitCode::SUCCESS
        );
        assert!(root.join("Shop/Shop.http").exists());
    }

    #[test]
    fn a_collection_lands_as_one_folder_with_its_environments_and_secrets_kept_private() {
        let dir = TempDir::new();
        dir.put("http/requests.http", "### mine\nGET http://mine/\n");
        let collection = dir.put("c.json", COLLECTION);
        let dev = dir.put("dev.json", DEV);
        let report = import_into(&dir, &collection, &[dev]).unwrap();
        assert_eq!(
            report,
            "Imported 2 request(s) in 1 folder(s) into http/Shop\n\
             Imported environment dev: 3 variable(s), 2 of them private\n\
             Not imported as-is (1):\n  Shop/Login: test script left out: Postman scripts can't run here"
        );
        assert_eq!(
            dir.files().keys().collect::<Vec<_>>(),
            ["Shop/Items/Items.http", "Shop/Shop.http", "requests.http"]
        );
        assert_eq!(
            dir.read("requests.http"),
            "### mine\nGET http://mine/\n",
            "untouched"
        );
        assert_eq!(
            dir.read("Shop/Shop.http"),
            "### Login\nPOST {{base}}/login\nContent-Type: application/json\n\n{\"u\": 1}\n\n"
        );
        let shared: serde_json::Value =
            serde_json::from_str(&dir.read("http-client.env.json")).unwrap();
        let private: serde_json::Value =
            serde_json::from_str(&dir.read("http-client.private.env.json")).unwrap();
        assert_eq!(shared, json!({"dev": {"base": "http://dev"}}));
        assert_eq!(private, json!({"dev": {"password": "pw", "apiKey": "k-1"}}));
        assert!(
            dir.read(".gitignore")
                .contains("http-client.private.env.json")
        );

        // The app reads back what was written, with nothing it can't read.
        let (tree, _, unread) = workspace::load("w", dir.files());
        assert!(unread.is_empty(), "{unread:?}");
        assert_eq!(postman::counts(&tree.items), (3, 2));
    }

    #[test]
    fn without_environments_the_collection_variables_make_one_named_after_it() {
        let dir = TempDir::new();
        let collection = dir.put("c.json", COLLECTION);
        import_into(&dir, &collection, &[]).unwrap();
        let shared: serde_json::Value =
            serde_json::from_str(&dir.read("http-client.env.json")).unwrap();
        assert_eq!(shared, json!({"Shop": {"base": "http://shop"}}));
    }

    #[test]
    fn nothing_is_written_when_a_name_is_taken_or_a_file_cannot_be_read() {
        let dir = TempDir::new();
        let collection = dir.put("c.json", COLLECTION);
        let dev = dir.put("dev.json", DEV);
        import_into(&dir, &collection, std::slice::from_ref(&dev)).unwrap();
        let before = dir.files();
        let again = import_into(&dir, &collection, &[]).unwrap_err();
        assert_eq!(
            again,
            "a folder named \"Shop\" is already in ./http; rename or move it first"
        );

        let renamed = dir.put("c2.json", &COLLECTION.replace("\"Shop\"", "\"Shop 2\""));
        let env_taken = import_into(&dir, &renamed, &[dev]).unwrap_err();
        assert!(
            env_taken.starts_with("environment(s) dev already"),
            "{env_taken}"
        );
        let bad_env = dir.put("bad.json", "{}");
        let unreadable = import_into(&dir, &renamed, &[bad_env]).unwrap_err();
        assert!(
            unreadable.contains("bad.json: not a Postman environment: "),
            "{unreadable}"
        );
        assert_eq!(dir.files(), before);
    }

    #[test]
    fn a_database_that_cannot_be_opened_keeps_its_cause() {
        let dir = TempDir::new();
        let _held = unlocked(|| StorageManager::new(&dir.db().display().to_string())).unwrap();
        let err = refuse_unmoved(&dir.db(), true, &EnvFiles::default()).unwrap_err();
        assert!(
            err.to_string().contains("(is reqtuitui running?): "),
            "{err}"
        );
        assert!(err.source().is_some_and(|cause| cause.is::<StorageError>()));
    }

    fn old_db(dir: &TempDir, requests: bool, envs: bool) {
        let storage = unlocked(|| StorageManager::new(&dir.db().display().to_string())).unwrap();
        if requests {
            storage
                .save_collection(&Collection {
                    id: workspace::ROOT_ID.into(),
                    name: "old".into(),
                    description: None,
                    items: vec![CollectionItem::Request(ApiRequest {
                        id: "1".into(),
                        name: "old".into(),
                        url: "http://old/".into(),
                        method: crate::models::HttpMethod::GET,
                        headers: Default::default(),
                        query_params: Default::default(),
                        body: RequestBody {
                            body_type: BodyType::None,
                            content: None,
                        },
                        response_handlers: vec![],
                    })],
                })
                .unwrap();
        }
        if envs {
            storage
                .save_environment(&Environment {
                    id: "e".into(),
                    name: "old".into(),
                    variables: vec![EnvVariable {
                        key: "k".into(),
                        value: "v".into(),
                        enabled: true,
                        private: false,
                    }],
                    accept_invalid_certs: false,
                    auth: Default::default(),
                })
                .unwrap();
        }
    }

    #[test]
    fn an_older_versions_database_must_be_moved_to_files_first() {
        let collection_text = COLLECTION;
        for (requests, envs) in [(true, false), (false, true)] {
            let dir = TempDir::new();
            old_db(&dir, requests, envs);
            let collection = dir.put("c.json", collection_text);
            let err = import_into(&dir, &collection, &[]).unwrap_err();
            assert!(
                err.ends_with("start reqtuitui once so it moves them to ./http, then import"),
                "{err}"
            );
            assert!(!dir.root().exists(), "nothing written");
        }
        // Once moved (files in ./http), the database's copy doesn't matter.
        let dir = TempDir::new();
        old_db(&dir, true, true);
        dir.put("http/requests.http", "GET http://mine/\n");
        dir.put("http/http-client.env.json", r#"{"local": {}}"#);
        let collection = dir.put("c.json", collection_text);
        assert!(import_into(&dir, &collection, &[]).is_ok());
        // An empty database holds nothing to move.
        let dir = TempDir::new();
        old_db(&dir, false, false);
        let collection = dir.put("c.json", collection_text);
        assert!(import_into(&dir, &collection, &[]).is_ok());
    }
}
