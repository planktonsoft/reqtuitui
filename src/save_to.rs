//! Where a `>> path` line saves a response, as JetBrains HTTP Client does it: `>>! path`
//! replaces a file already there; `>> path` keeps it and writes `name-1.ext` beside it, or
//! the first `name-N.ext` free.

use crate::models::SaveTo;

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

    fn save(path: &str, overwrite: bool) -> SaveTo {
        SaveTo {
            path: path.into(),
            overwrite,
        }
    }

    #[test]
    fn a_kept_file_gets_the_first_free_number_beside_it() {
        let taken: HashSet<&str> = ["out/a.json", "out/a-1.json", "x", ".env", "d.v/f"].into();
        let is_taken = |p: &str| taken.contains(p);
        let target = |save: SaveTo| target(&save, is_taken).unwrap();
        assert_eq!(target(save("out/a.json", false)), "out/a-2.json");
        assert_eq!(target(save("out/a.json", true)), "out/a.json");
        assert_eq!(target(save("out/b.json", false)), "out/b.json");
        assert_eq!(target(save("x", false)), "x-1");
        assert_eq!(target(save(".env", false)), ".env-1");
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
