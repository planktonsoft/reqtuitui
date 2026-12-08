//! Finding text in an editor's lines, as Vim's `/`, `n` and `N` do.
//!
//! A pattern is literal text matched within one line. It ignores case unless it has a
//! capital letter (Vim's `smartcase`). The search wraps: past the last match it starts
//! again at the first, and before the first it goes on from the last.

/// A position in the lines: row, then column in characters.
pub type Pos = (usize, usize);

/// The next match of `pattern` after `from`, or the one before it when `backward`, wrapping
/// around the text; `None` if the pattern is empty or found nowhere.
pub fn find(lines: &[String], from: Pos, pattern: &str, backward: bool) -> Option<Pos> {
    let found = matches(lines, pattern);
    if backward {
        found.iter().rev().find(|at| **at < from).or(found.last())
    } else {
        found.iter().find(|at| **at > from).or(found.first())
    }
    .copied()
}

/// Every position where `pattern` starts, in order.
fn matches(lines: &[String], pattern: &str) -> Vec<Pos> {
    let wanted: Vec<char> = pattern.chars().collect();
    if wanted.is_empty() {
        return vec![];
    }
    let same = if wanted.iter().any(|c| c.is_uppercase()) {
        exactly
    } else {
        ignoring_case
    };
    lines
        .iter()
        .enumerate()
        .flat_map(|(row, line)| {
            let chars: Vec<char> = line.chars().collect();
            let wanted = &wanted;
            (0..chars.len())
                .filter(move |&col| starts_with(&chars[col..], wanted, same))
                .map(move |col| (row, col))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn starts_with(text: &[char], wanted: &[char], same: fn(char, char) -> bool) -> bool {
    text.len() >= wanted.len() && text.iter().zip(wanted).all(|(a, b)| same(*a, *b))
}

fn exactly(a: char, b: char) -> bool {
    a == b
}

fn ignoring_case(a: char, b: char) -> bool {
    a.to_lowercase().eq(b.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_next_match_is_after_the_cursor_and_wraps_to_the_first() {
        let text = lines(&["foo bar", "a foo", "x"]);
        assert_eq!(find(&text, (0, 0), "foo", false), Some((1, 2)));
        assert_eq!(find(&text, (1, 2), "foo", false), Some((0, 0)), "wraps");
        assert_eq!(find(&text, (0, 0), "foo", true), Some((1, 2)), "wraps back");
        assert_eq!(find(&text, (1, 2), "foo", true), Some((0, 0)));
        assert_eq!(find(&text, (0, 0), "zzz", false), None);
        assert_eq!(find(&text, (0, 0), "", false), None);
        assert_eq!(
            find(&text, (0, 3), "o b", false),
            Some((0, 2)),
            "spaces count"
        );
    }

    #[test]
    fn case_is_ignored_unless_the_pattern_has_a_capital() {
        let text = lines(&["Foo foo"]);
        assert_eq!(find(&text, (0, 0), "foo", false), Some((0, 4)));
        assert_eq!(find(&text, (0, 4), "foo", false), Some((0, 0)));
        assert_eq!(find(&text, (0, 4), "Foo", false), Some((0, 0)));
        assert_eq!(
            find(&text, (0, 0), "Foo", false),
            Some((0, 0)),
            "the only one"
        );
    }

    #[test]
    fn a_pattern_is_text_not_a_regex() {
        let text = lines(&["{{base}}/a.b?x=1", "axb"]);
        assert_eq!(find(&text, (1, 0), "{{base}}", false), Some((0, 0)));
        assert_eq!(find(&text, (0, 0), "a.b", false), Some((0, 9)));
        assert_eq!(
            find(&text, (0, 9), "a.b", false),
            Some((0, 9)),
            "axb is no match"
        );
    }

    proptest! {
        /// `find` equals walking every position from the cursor in its direction, wrapping,
        /// and stopping at the first where the pattern starts.
        #[test]
        fn find_is_a_walk_to_the_nearest_match(
            text in prop::collection::vec("[abAB ]{0,6}", 1..4),
            from in (0usize..4, 0usize..7),
            pattern in "[abAB]{1,2}",
            backward in any::<bool>(),
        ) {
            let every: Vec<Pos> = text
                .iter()
                .enumerate()
                .flat_map(|(row, line)| (0..line.chars().count()).map(move |col| (row, col)))
                .collect();
            let (ahead, behind): (Vec<Pos>, Vec<Pos>) = if backward {
                every.iter().copied().rev().partition(|pos| *pos < from)
            } else {
                every.iter().copied().partition(|pos| *pos > from)
            };
            let walk = ahead.into_iter().chain(behind);
            let starts_here = |(row, col): Pos| {
                let rest: String = text[row].chars().skip(col).collect();
                if pattern.chars().any(char::is_uppercase) {
                    rest.starts_with(&pattern)
                } else {
                    rest.to_lowercase().starts_with(&pattern.to_lowercase())
                }
            };
            let spec = walk.into_iter().find(|pos| starts_here(*pos));
            prop_assert_eq!(find(&text, from, &pattern, backward), spec);
        }

        /// A match is the pattern's text, ignoring case unless the pattern has a capital.
        #[test]
        fn every_match_is_the_pattern(
            text in prop::collection::vec("[abAB ]{0,6}", 1..4),
            pattern in "[abAB]{1,2}",
        ) {
            let smart = pattern.chars().any(char::is_uppercase);
            for (row, col) in matches(&text, &pattern) {
                let found: String = text[row].chars().skip(col).take(pattern.chars().count()).collect();
                if smart {
                    prop_assert_eq!(found, pattern.clone());
                } else {
                    prop_assert_eq!(found.to_lowercase(), pattern.to_lowercase());
                }
            }
        }
    }
}
