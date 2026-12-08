//! Saving the shown response's body to a file: the user types a path, and a file already at
//! that path is replaced only once they say so.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tui_input::Input;

/// Where a save stands while its popup is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The path is being typed.
    Naming,
    /// A file is already at the path; the user is asked whether to replace it.
    ConfirmingOverwrite,
}

/// What can happen to a save: the result of a write, or the user's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A file is already at the path, and was left as it was.
    Exists,
    Written,
    /// The write failed; the path can be changed and tried again.
    Failed,
    /// The user keeps the file already there.
    Keep,
    Cancel,
}

use Event::*;
use Stage::*;

/// Every move a save can make: from a stage, on an event, to a stage or closed (`None`).
/// A write only starts from Naming without replacing, so only there can it find a file.
const TRANSITIONS: &[(Stage, Event, Option<Stage>)] = &[
    (Naming, Exists, Some(ConfirmingOverwrite)),
    (Naming, Written, None),
    (Naming, Failed, Some(Naming)),
    (Naming, Cancel, None),
    (ConfirmingOverwrite, Written, None),
    (ConfirmingOverwrite, Failed, Some(Naming)),
    (ConfirmingOverwrite, Keep, Some(Naming)),
];

/// Where a save goes next. A typed path is written unless a file is already there; that
/// file is replaced only after the user says yes; a no, or a failed write, goes back to the
/// path; Esc closes. The next stage is `None` once the popup closes, and a move the table
/// does not have is an error.
pub fn step(stage: Stage, event: Event) -> Result<Option<Stage>, String> {
    TRANSITIONS
        .iter()
        .find(|(from, on, _)| *from == stage && *on == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("saving the response: {event:?} cannot happen while {stage:?}"))
}

/// The file `path` names: a leading `~/` (or a lone `~`) is `home`, when there is one; any
/// other path is as typed, so a relative one is from the folder reqtuitui started in.
pub fn resolve(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(path),
    }
}

/// An open save: the body to write, the path typed, and the stage.
#[derive(Debug, Clone)]
pub struct SaveForm {
    /// The body as it was when the popup opened, so a response arriving meanwhile does not
    /// change what is written. Shared, as a large body is handed to each write attempt.
    pub bytes: Arc<[u8]>,
    pub path: Input,
    pub stage: Stage,
}

impl SaveForm {
    /// A save of `bytes`, offering `name` as the path.
    pub fn new(bytes: &[u8], name: String) -> Self {
        SaveForm {
            bytes: bytes.into(),
            path: Input::new(name),
            stage: Naming,
        }
    }

    /// The path typed, without surrounding spaces.
    pub fn path(&self) -> &str {
        self.path.value().trim()
    }

    /// Whether a write now may replace a file: only once the user has said so.
    pub fn replaces(&self) -> bool {
        self.stage == ConfirmingOverwrite
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_table_is_the_issues_list_of_moves() {
        // The rule as `step` states it, move by move.
        let allowed = [
            (Naming, Exists, Some(ConfirmingOverwrite)),
            (Naming, Written, None),
            (Naming, Failed, Some(Naming)),
            (Naming, Cancel, None),
            (ConfirmingOverwrite, Written, None),
            (ConfirmingOverwrite, Failed, Some(Naming)),
            (ConfirmingOverwrite, Keep, Some(Naming)),
        ];
        assert_eq!(TRANSITIONS, allowed);
        for (from, on, to) in allowed {
            assert_eq!(step(from, on), Ok(to));
        }
        assert_eq!(
            step(ConfirmingOverwrite, Exists),
            Err("saving the response: Exists cannot happen while ConfirmingOverwrite".into())
        );
        assert!(step(Naming, Keep).is_err());
        assert!(step(ConfirmingOverwrite, Cancel).is_err());
    }

    #[test]
    fn a_form_offers_the_name_and_replaces_only_once_confirmed() {
        let mut form = SaveForm::new(b"\x00\xff", "  a.bin ".into());
        assert_eq!(&*form.bytes, b"\x00\xff");
        assert_eq!(form.path(), "a.bin");
        assert!(!form.replaces());
        form.stage = ConfirmingOverwrite;
        assert!(form.replaces());
    }

    #[test]
    fn a_leading_tilde_is_the_home_folder() {
        let home = Some(Path::new("/home/u"));
        assert_eq!(
            resolve("~/out/a.json", home),
            PathBuf::from("/home/u/out/a.json")
        );
        assert_eq!(resolve("~", home), PathBuf::from("/home/u/"));
        assert_eq!(
            resolve("~bob/a", home),
            PathBuf::from("~bob/a"),
            "another user's"
        );
        assert_eq!(resolve("a/~/b", home), PathBuf::from("a/~/b"));
        assert_eq!(resolve("~/a", None), PathBuf::from("~/a"), "no home known");
        assert_eq!(resolve("/tmp/a", home), PathBuf::from("/tmp/a"));
    }

    fn event() -> impl Strategy<Value = Event> {
        prop::sample::select(vec![Exists, Written, Failed, Keep, Cancel])
    }

    proptest! {
        /// Over any events, no file is replaced without the question first: the stage that
        /// replaces is reached only from Naming, on finding a file.
        #[test]
        fn replacing_always_follows_the_question(events in prop::collection::vec(event(), 0..20)) {
            let mut stage = Some(Naming);
            for event in events {
                let Some(from) = stage else { break };
                if let Ok(to) = step(from, event) {
                    if to == Some(ConfirmingOverwrite) {
                        prop_assert_eq!((from, event), (Naming, Exists));
                    }
                    stage = to;
                }
            }
        }
    }
}
