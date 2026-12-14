//! The shell of `reqtuitui list`: reads the `.http` files and env files the paths name, and
//! prints what [`crate::list`] makes of them.

use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::env_file::{self, PRIVATE_FILE, SHARED_FILE};
use crate::errors;
use crate::list::{self, Command, EnvFolder, FileEntry, Options};
use crate::run_cli::{self, env_dir, env_text, read_error};
use crate::workspace_dir;

/// Exit status when nothing could be listed: bad arguments, or a path that can't be read.
/// 1 means a request or env file in it could not be read.
const CANNOT_LIST: u8 = 2;

/// Runs `reqtuitui list` with `args`, the words after `list`.
pub fn main(args: &[String]) -> ExitCode {
    match list::parse_args(args) {
        Ok(Command::Help) => {
            println!("{}", list::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Command::List(options)) => match print(&options, &mut io::stdout().lock()) {
            Ok(code) => ExitCode::from(code),
            Err(e) => {
                eprintln!("reqtuitui list: {}", errors::chain(e.as_ref()));
                ExitCode::from(CANNOT_LIST)
            }
        },
        Err(e) => {
            eprintln!("reqtuitui list: {e}\n\n{}", list::USAGE);
            ExitCode::from(CANNOT_LIST)
        }
    }
}

/// Prints the list `options` asks for to `out`; the status is 1 when something in it could
/// not be read, else 0.
pub(crate) fn print(options: &Options, out: &mut impl Write) -> Result<u8, Box<dyn Error>> {
    let files = read_files(&options.paths)?;
    let envs = env_folders(&options.paths, Path::new(crate::WORKSPACE_ROOT));
    let text = match options.json {
        true => list::json(&files, &envs),
        false => list::text(&files, &envs).join("\n"),
    };
    writeln!(out, "{text}").map_err(|e| format!("write the list: {e}"))?;
    Ok(u8::from(list::has_errors(&files, &envs)))
}

/// The `.http` files `paths` name, in order: a file as given, a folder's files by path. A
/// path that does not exist is an error, as listing nothing would hide the typo.
fn read_files(paths: &[PathBuf]) -> Result<Vec<FileEntry>, Box<dyn Error>> {
    let mut files = vec![];
    for path in paths {
        if path.is_dir() {
            let found = workspace_dir::scan(path)?;
            files.extend(found.iter().map(|(file, text)| {
                list::file_entry(
                    &workspace_dir::file_path(path, file).display().to_string(),
                    text,
                )
            }));
        } else {
            let text = fs::read_to_string(path).map_err(|e| read_error(path, e))?;
            files.push(list::file_entry(&path.display().to_string(), &text));
        }
    }
    Ok(files)
}

/// The env files that serve each of `paths`, found as `send` and `run` find them below the
/// workspace `root`: one folder once, in the order first named, read once.
fn env_folders(paths: &[PathBuf], root: &Path) -> Vec<EnvFolder> {
    let mut seen: Vec<PathBuf> = vec![];
    let mut folders = vec![];
    for path in paths {
        match run_cli::env_folder(path, root) {
            Ok(dir) => {
                // `http` and `./http` are one folder. A folder that can't be resolved is
                // its own key; reading it below reports what is wrong with it.
                let key = dir.canonicalize().unwrap_or_else(|_| dir.clone());
                if !seen.contains(&key) {
                    seen.push(key);
                    folders.push(env_folder(&dir));
                }
            }
            Err(e) => folders.push(EnvFolder {
                folder: env_dir(path).display().to_string(),
                environments: Err(format!("env files for {}: {e}", path.display())),
            }),
        }
    }
    folders
}

/// The environments in the env files of `dir`, or why they can't be read.
fn env_folder(dir: &Path) -> EnvFolder {
    let environments = read_envs(dir).map_err(|e| format!("env files in {}: {e}", dir.display()));
    EnvFolder {
        folder: dir.display().to_string(),
        environments,
    }
}

/// The environments in the shared and private env files of `dir`.
fn read_envs(dir: &Path) -> Result<Vec<list::EnvEntry>, Box<dyn Error>> {
    let shared = env_text(None, &dir.join(SHARED_FILE))?;
    let private = env_text(None, &dir.join(PRIVATE_FILE))?;
    let envs = env_file::parse(shared.as_deref(), private.as_deref())?.environments();
    Ok(envs.iter().map(list::env_entry).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    /// A folder of files, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(files: &[(&str, &str)]) -> Self {
            let dir = std::env::temp_dir().join(format!("reqtuitui-list-{}", uuid::Uuid::new_v4()));
            for (name, text) in files {
                let path = dir.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn listed(paths: Vec<PathBuf>, json: bool) -> (Result<u8, String>, String) {
        let mut out = vec![];
        let code = print(&Options { paths, json }, &mut out).map_err(|e| format!("list: {e}"));
        (code, String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_folder_lists_its_files_and_the_environments_beside_them() {
        let dir = TempDir::new(&[
            ("api/a.http", "### me\nGET https://{{host}}/me\n"),
            ("api/sub/b.http", "### b\nGET http://h/\n"),
            (
                "api/http-client.env.json",
                r#"{"dev": {"host": "localhost"}}"#,
            ),
            (
                "api/http-client.private.env.json",
                r#"{"dev": {"token": "t0p"}}"#,
            ),
        ]);
        let api = dir.path("api");
        let (code, out) = listed(vec![api.clone()], false);
        assert_eq!(code, Ok(0));
        let a = api.join("a.http").display().to_string();
        let b = api.join("sub").join("b.http").display().to_string();
        assert_eq!(
            out,
            format!(
                "{a}\n  me: GET https://{{{{host}}}}/me  needs host\n{b}\n  b: GET http://h/\n\
                 environments in {}\n  dev: host, token (private)\n",
                api.display()
            )
        );
        assert!(!out.contains("localhost") && !out.contains("t0p"));
    }

    #[test]
    fn a_file_deep_in_the_workspace_lists_the_env_files_above_it_once() {
        let dir = TempDir::new(&[
            ("http/r.http", ""),
            ("http/api/a.http", ""),
            ("http/api/pets/b.http", ""),
            ("http/http-client.env.json", r#"{"dev": {"host": "h"}}"#),
            ("other/c.http", ""),
        ]);
        let paths = [
            dir.path("http/r.http"),
            dir.path("http/api/a.http"),
            dir.path("http/./api/pets/b.http"),
            dir.path("other/c.http"),
        ];
        let folders = env_folders(&paths, &dir.path("http"));
        let found: Vec<(String, usize)> = folders
            .iter()
            .map(|f| (f.folder.clone(), f.environments.as_ref().unwrap().len()))
            .collect();
        assert_eq!(
            found,
            [
                (dir.path("http").display().to_string(), 1),
                (dir.path("other").display().to_string(), 0)
            ]
        );
    }

    #[test]
    fn files_in_one_folder_share_its_environments_and_json_is_one_object() {
        let dir = TempDir::new(&[
            ("a.http", "### a\nGET http://h/\n"),
            ("b.http", "### b\nGET http://h/\n"),
        ]);
        let (code, out) = listed(vec![dir.path("a.http"), dir.path("b.http")], true);
        assert_eq!(code, Ok(0));
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["files"].as_array().unwrap().len(), 2);
        assert_eq!(
            value["environments"],
            serde_json::json!([{"folder": dir.0.display().to_string(), "environments": []}])
        );
    }

    #[test]
    fn an_unreadable_request_or_env_file_exits_1_and_a_missing_path_fails() {
        let dir = TempDir::new(&[
            ("bad/a.http", "### a\nTRACE http://h/\n"),
            ("env/a.http", "### a\nGET http://h/\n"),
            ("env/http-client.env.json", "{not json"),
        ]);
        let (code, out) = listed(vec![dir.path("bad")], false);
        assert_eq!(code, Ok(1));
        assert!(out.contains("  request 1: cannot read: "), "{out}");
        let (code, out) = listed(vec![dir.path("env")], false);
        assert_eq!(code, Ok(1));
        assert!(out.contains("  cannot read: "), "{out}");
        let (code, out) = listed(vec![dir.path("none.http")], false);
        assert!(code.unwrap_err().contains("none.http"));
        assert_eq!(out, "");
    }

    #[test]
    fn main_exits_0_for_help_and_2_when_nothing_can_be_listed() {
        assert_eq!(main(&words(&["--help"])), ExitCode::SUCCESS);
        assert_eq!(main(&words(&["--nope"])), ExitCode::from(CANNOT_LIST));
        assert_eq!(
            main(&words(&["/no/such/file.http"])),
            ExitCode::from(CANNOT_LIST)
        );
        let dir = TempDir::new(&[("a.http", "### a\nGET http://h/\n")]);
        let path = dir.0.display().to_string();
        assert_eq!(main(&words(&[&path])), ExitCode::SUCCESS);
    }
}
