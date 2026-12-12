//! Editing a text area's text in the user's own editor.
//!
//! The editor is `$VISUAL`, else `$EDITOR`, run on a temporary file named with an extension
//! that matches the text (`.json`, `.txt`), so the editor highlights it. The text comes back
//! only if the editor exits successfully; otherwise the caller keeps what it had.

use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};

/// The variables naming the editor, in the order they are tried.
const EDITOR_VARIABLES: [&str; 2] = ["VISUAL", "EDITOR"];

/// The editor command `lookup` names: the first of `$VISUAL` and `$EDITOR` that is set to
/// something other than blanks, split into words at whitespace (`code --wait` is the program
/// `code` with the argument `--wait`). Quotes are not read.
pub fn command(lookup: impl Fn(&str) -> Option<String>) -> Result<Vec<String>, String> {
    EDITOR_VARIABLES
        .iter()
        .filter_map(|name| lookup(name))
        .map(|value| {
            value
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .find(|words| !words.is_empty())
        .ok_or_else(|| "set $VISUAL or $EDITOR to the editor to use".to_string())
}

/// `text` as edited by `editor`, run with `run` on a new temporary file in `dir` ending in
/// `.extension`. The file is removed afterwards.
pub fn edit(
    text: &str,
    extension: &str,
    editor: &[String],
    dir: &Path,
    run: impl FnOnce(&mut Command) -> io::Result<ExitStatus>,
) -> Result<String, String> {
    let path = dir.join(format!("reqtuitui-{}.{extension}", uuid::Uuid::new_v4()));
    write_new(&path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
    let edited = run_editor(editor, &path, run).and_then(|()| read(&path));
    // Removed whatever the editor did, so no copy of the text is left behind; a file that
    // can't be removed is named, so it can be removed by hand.
    let removed = match std::fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(format!("remove {}: {e}; remove it by hand", path.display()))
        }
        _ => Ok(()),
    };
    removed.and(edited)
}

/// Writes `text` to `path`, which must not exist yet, so no other file is ever overwritten.
/// Only its owner may read it: headers often hold tokens, and the temp directory is shared.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    use io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

/// The text of the file at `path`, as the editor left it.
fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))
}

/// Runs `editor` on `path`; an editor that can't start or exits with a failure is an error.
fn run_editor(
    editor: &[String],
    path: &Path,
    run: impl FnOnce(&mut Command) -> io::Result<ExitStatus>,
) -> Result<(), String> {
    let (program, args) = editor.split_first().ok_or("no editor given")?;
    let mut command = Command::new(program);
    command.args(args).arg(path);
    let status = run(&mut command).map_err(|e| format!("start {program:?}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program:?} {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-editor-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn status(command: &mut Command) -> io::Result<ExitStatus> {
        command.status()
    }

    /// Runs `script` as the editor: `sh -c script sh <file>`, so `$1` is the file.
    fn shell(script: &str) -> Vec<String> {
        words(&["sh", "-c", script, "sh"])
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_may_read_the_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let edited = edit(
            "Authorization: Bearer t",
            "txt",
            &words(&["true"]),
            &dir.path(),
            |c| {
                let file = c.get_args().last().unwrap().to_owned();
                let mode = std::fs::metadata(&file)?.permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
                c.status()
            },
        );
        assert_eq!(edited, Ok("Authorization: Bearer t".into()));
    }

    #[test]
    fn visual_comes_before_editor_and_blank_ones_are_skipped() {
        let both = env(&[("VISUAL", "code --wait"), ("EDITOR", "vi")]);
        assert_eq!(command(both), Ok(words(&["code", "--wait"])));
        let blank_visual = env(&[("VISUAL", "  "), ("EDITOR", "nano")]);
        assert_eq!(command(blank_visual), Ok(words(&["nano"])));
        assert_eq!(command(env(&[("EDITOR", "vi")])), Ok(words(&["vi"])));
    }

    #[test]
    fn no_editor_says_which_variables_to_set() {
        assert_eq!(
            command(env(&[("EDITOR", "")])),
            Err("set $VISUAL or $EDITOR to the editor to use".into())
        );
    }

    #[test]
    fn the_editor_edits_a_file_with_the_extension_and_the_file_is_removed() {
        let dir = TempDir::new();
        let editor =
            shell(r#"case "$1" in *.json) ;; *) exit 9;; esac; printf '{"a": 2}\n' > "$1""#);
        let edited = edit(r#"{"a": 1}"#, "json", &editor, &dir.path(), status);
        assert_eq!(edited, Ok("{\"a\": 2}\n".into()));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_editor_sees_the_text() {
        let dir = TempDir::new();
        let editor = shell(r#"grep -q '^X-Id: 7$' "$1" || exit 3"#);
        assert_eq!(
            edit("X-Id: 7", "txt", &editor, &dir.path(), status),
            Ok("X-Id: 7".into())
        );
    }

    #[test]
    fn a_failing_editor_keeps_the_text_and_says_how_it_ended() {
        let dir = TempDir::new();
        let editor = shell(r#"echo changed > "$1"; exit 1"#);
        let error = edit("kept", "txt", &editor, &dir.path(), status).unwrap_err();
        // How an exit status reads is the platform's own ("exit status: 1" on Unix,
        // "exit code: 1" on Windows).
        let failed = std::process::Command::new("sh")
            .args(["-c", "exit 1"])
            .status()
            .unwrap();
        assert_eq!(error, format!("\"sh\" {failed}"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_editor_is_named() {
        let dir = TempDir::new();
        let editor = words(&["/no/such/editor", "-w"]);
        let error = edit("kept", "txt", &editor, &dir.path(), status).unwrap_err();
        assert!(error.starts_with("start \"/no/such/editor\": "), "{error}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_command_gets_its_arguments_then_the_file() {
        let dir = TempDir::new();
        let mut seen = vec![];
        let editor = words(&["ed", "-s"]);
        let ran = edit("t", "txt", &editor, &dir.path(), |command| {
            seen = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            Command::new("true").status()
        });
        assert_eq!(ran, Ok("t".into()));
        assert_eq!(seen[0], "-s");
        assert!(seen[1].ends_with(".txt"), "{seen:?}");
    }

    #[test]
    fn an_unwritable_directory_is_named_and_nothing_runs() {
        let dir = TempDir::new();
        let missing = dir.path().join("gone");
        let error = edit("t", "txt", &words(&["vi"]), &missing, |_| {
            panic!("the editor must not run")
        })
        .unwrap_err();
        assert!(error.starts_with("write "), "{error}");
    }

    #[test]
    fn a_file_the_editor_removed_cannot_be_read_back() {
        let dir = TempDir::new();
        let error = edit("t", "txt", &shell(r#"rm "$1""#), &dir.path(), status).unwrap_err();
        assert!(error.starts_with("read "), "{error}");
    }

    #[test]
    fn a_file_that_cannot_be_removed_is_named() {
        let dir = TempDir::new();
        // Swapping the file for a directory makes removing it as a file fail.
        let editor = shell(r#"rm "$1" && mkdir "$1""#);
        let error = edit("t", "txt", &editor, &dir.path(), status).unwrap_err();
        assert!(error.starts_with("remove "), "{error}");
        assert!(error.ends_with("remove it by hand"), "{error}");
    }

    #[test]
    fn an_empty_command_is_refused() {
        let dir = TempDir::new();
        assert_eq!(
            edit("t", "txt", &[], &dir.path(), status),
            Err("no editor given".into())
        );
    }
}
