//! Where a `>> path` line saves a response, as JetBrains HTTP Client does it: `>>! path`
//! replaces a file already there; `>> path` keeps it and writes `name-1.ext` beside it, or
//! the first `name-N.ext` free.

use crate::dynamic::{self, Source};
use crate::models::{Environment, SaveTo};
use crate::parser::TemplateParser;

/// `save` with its path as the request goes out: `env` filled in, as the engine fills it
/// into what it sends, then fresh values from `source` for its `{{$...}}`; or why one
/// can't be filled. Globals and request variables are in the path already.
pub fn filled(
    save: &SaveTo,
    env: Option<&Environment>,
    source: &mut impl Source,
) -> Result<SaveTo, String> {
    let path = TemplateParser::new().parse_string(&save.path, env);
    let path = dynamic::fill(&path, source).map_err(|why| format!("save path {path:?}: {why}"))?;
    Ok(SaveTo {
        path,
        overwrite: save.overwrite,
    })
}

/// How many `-N` names beside a kept file are tried before giving up.
const TRIES: usize = 10_000;

/// The path `save` writes to, given which paths are `taken`: its own path when it may
/// replace a file or none is there, else the first free `-N` name beside it; an error
/// once [`TRIES`] names are all taken.
pub fn target(save: &SaveTo, taken: impl Fn(&str) -> bool) -> Result<String, String> {
    if save.overwrite || !taken(&save.path) {
        return Ok(save.path.clone());
    }
    let (stem, ext) = split(&save.path);
    (1..=TRIES)
        .map(|n| format!("{stem}-{n}{ext}"))
        .find(|path| !taken(path))
        .ok_or_else(|| {
            format!(
                "no free name beside {}: {stem}-1{ext} to -{TRIES} are taken",
                save.path
            )
        })
}

/// `path` as the part before its extension and the extension with its dot (`out/a` and
/// `.json`); a file name that only starts with a dot (`.env`) has no extension.
fn split(path: &str) -> (&str, &str) {
    let name_start = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match path[name_start..].rfind('.') {
        Some(dot) if dot > 0 => path.split_at(name_start + dot),
        _ => (path, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;

    /// A source that draws only zeros at a fixed time.
    struct Zeros;

    impl Source for Zeros {
        fn now_ms(&self) -> i64 {
            0
        }
        fn next(&mut self) -> u64 {
            0
        }
        fn env(&self, _: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn a_save_path_is_filled_from_the_environment_then_with_dynamic_variables() {
        let env = Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            accept_invalid_certs: false,
            id: "e-dev".into(),
            name: "dev".into(),
            variables: vec![crate::models::EnvVariable {
                key: "user".into(),
                value: "ann".into(),
                enabled: true,
                private: false,
            }],
        };
        let got = filled(
            &save("out/{{user}}-{{$randomInt 5 6}}.json", true),
            Some(&env),
            &mut Zeros,
        );
        assert_eq!(got, Ok(save("out/ann-5.json", true)));
        let bad = filled(
            &save("out/{{$randomInt 9 1}}.json", false),
            None,
            &mut Zeros,
        );
        let why = bad.unwrap_err();
        assert!(
            why.starts_with("save path \"out/{{$randomInt 9 1}}.json\": "),
            "{why}"
        );
    }

    fn save(path: &str, overwrite: bool) -> SaveTo {
        SaveTo {
            path: path.into(),
            overwrite,
        }
    }

    #[test]
    fn a_kept_file_gets_the_first_free_number_beside_it() {
        let taken: HashSet<&str> = [
            "out/a.json",
            "out/a-1.json",
            "x",
            ".env",
            "d.v/f",
            "out/.env",
        ]
        .into();
        let is_taken = |p: &str| taken.contains(p);
        let target = |save: SaveTo| target(&save, is_taken).unwrap();
        assert_eq!(target(save("out/a.json", false)), "out/a-2.json");
        assert_eq!(target(save("out/a.json", true)), "out/a.json");
        assert_eq!(target(save("out/b.json", false)), "out/b.json");
        assert_eq!(target(save("x", false)), "x-1");
        assert_eq!(target(save(".env", false)), ".env-1");
        assert_eq!(
            target(save("out/.env", false)),
            "out/.env-1",
            "a dot file in a folder has no extension either"
        );
        assert_eq!(target(save("d.v/f", false)), "d.v/f-1");
        assert_eq!(
            super::target(&save("x.json", false), |_| true),
            Err("no free name beside x.json: x-1.json to -10000 are taken".into()),
            "it gives up rather than searching forever"
        );
        assert_eq!(
            super::target(&save("x.json", true), |_| true),
            Ok("x.json".into())
        );
        assert_eq!(split("a.tar.gz"), ("a.tar", ".gz"));
        assert_eq!(split("a\\b.txt"), ("a\\b", ".txt"));
    }

    proptest! {
        /// `>>` never writes over a file, and only moves off its path when one is there;
        /// the new name keeps the folder and the extension.
        #[test]
        fn a_kept_file_is_never_written_over(
            stem in "[a-z]{1,5}(/[a-z]{1,5})?",
            ext in prop::option::of("\\.[a-z]{1,4}"),
            taken_numbers in prop::collection::hash_set(0usize..6, 0..6),
        ) {
            let ext = ext.unwrap_or_default();
            let path = format!("{stem}{ext}");
            let mut taken: HashSet<String> = taken_numbers
                .iter()
                .map(|n| format!("{stem}-{n}{ext}"))
                .collect();
            let original_taken = taken_numbers.contains(&0);
            if original_taken {
                taken.insert(path.clone());
            }
            let got = target(&save(&path, false), |p| taken.contains(p)).unwrap();
            prop_assert!(!taken.contains(&got));
            prop_assert_eq!(got == path, !original_taken);
            prop_assert!(got.starts_with(&stem) && got.ends_with(&ext));
            prop_assert_eq!(target(&save(&path, true), |p| taken.contains(p)), Ok(path));
        }
    }
}
