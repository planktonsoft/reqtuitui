//! Lines up two lists by their equal items, as a text diff does.
//!
//! The rule: the equal items of both lists that keep the same order are the same item, as
//! many of them as can be (a longest common subsequence). What lies between two of them
//! changed: there, the first old item became the first new one, and so on, and whatever is
//! left over was removed or added.

use std::collections::HashMap;
use std::hash::Hash;

/// How many places of a repeated item are tried for each of its uses, the nearest first. A
/// body of thousands of blank lines would otherwise be tried every line against every
/// other; past this many repeats the line-up is still right, though maybe not the longest.
const NEAREST: usize = 32;

/// One difference between the lists, by the items' places in them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difference {
    /// The old item became the new one.
    Became(usize, usize),
    Removed(usize),
    Added(usize),
}

/// What differs between `old` and `new`, in order.
pub fn differences<T: Eq + Hash>(old: &[T], new: &[T]) -> Vec<Difference> {
    let mut found = vec![];
    let (mut i, mut j) = (0, 0);
    let end = (old.len(), new.len());
    for (same_old, same_new) in equal(old, new).into_iter().chain([end]) {
        let both = (same_old - i).min(same_new - j);
        found.extend((0..both).map(|n| Difference::Became(i + n, j + n)));
        found.extend((i + both..same_old).map(Difference::Removed));
        found.extend((j + both..same_new).map(Difference::Added));
        (i, j) = (same_old + 1, same_new + 1);
    }
    found
}

/// The places of the items that stayed the same, in both lists' order.
fn equal<T: Eq + Hash>(old: &[T], new: &[T]) -> Vec<(usize, usize)> {
    // Most of two versions of a body is the same at both ends, which needs no search.
    let start = common(old.iter(), new.iter());
    let end = common(old[start..].iter().rev(), new[start..].iter().rev());
    let (old_end, new_end) = (old.len() - end, new.len() - end);
    let middle = longest(&old[start..old_end], &new[start..new_end]);
    let head = (0..start).map(|at| (at, at));
    let middle = middle.into_iter().map(|(i, j)| (start + i, start + j));
    let tail = (0..end).map(|at| (old_end + at, new_end + at));
    head.chain(middle).chain(tail).collect()
}

/// How many items `a` and `b` start with in common.
fn common<T: Eq>(a: impl Iterator<Item = T>, b: impl Iterator<Item = T>) -> usize {
    a.zip(b).take_while(|(a, b)| a == b).count()
}

/// A longest common subsequence, as places in `old` and `new` (Hunt and Szymanski): the
/// longest run of equal pairs that goes forward in both lists, which takes about as many
/// steps as there are equal pairs.
fn longest<T: Eq + Hash>(old: &[T], new: &[T]) -> Vec<(usize, usize)> {
    let mut places: HashMap<&T, Vec<usize>> = HashMap::new();
    for (j, item) in new.iter().enumerate() {
        places.entry(item).or_default().push(j);
    }
    // Each pair taken, with the pair before it in its run.
    let mut pairs: Vec<(usize, usize, Option<usize>)> = vec![];
    // For each length, the pair that ends a run of it soonest in `new`.
    let mut ends: Vec<usize> = vec![];
    for (i, item) in old.iter().enumerate() {
        let places = places.get(item).map_or(&[][..], Vec::as_slice);
        // Backwards, so a run never takes two pairs of the same old item.
        for &j in nearest(places, i).iter().rev() {
            let length = ends.partition_point(|&end| pairs[end].1 < j);
            let before = length.checked_sub(1).map(|shorter| ends[shorter]);
            pairs.push((i, j, before));
            match ends.get_mut(length) {
                Some(end) => *end = pairs.len() - 1,
                None => ends.push(pairs.len() - 1),
            }
        }
    }
    let last = ends.last().copied();
    let run = std::iter::successors(last, |&at| pairs[at].2);
    let mut run: Vec<_> = run.map(|at| (pairs[at].0, pairs[at].1)).collect();
    run.reverse();
    run
}

/// The up to [`NEAREST`] of `places`, in order, around the place `at`.
fn nearest(places: &[usize], at: usize) -> &[usize] {
    let middle = places.partition_point(|&place| place < at);
    let start = middle
        .saturating_sub(NEAREST / 2)
        .min(places.len().saturating_sub(NEAREST));
    &places[start..places.len().min(start + NEAREST)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use Difference::{Added, Became, Removed};
    use proptest::prelude::*;

    fn of(old: &str, new: &str) -> Vec<Difference> {
        let chars = |text: &str| text.chars().collect::<Vec<_>>();
        differences(&chars(old), &chars(new))
    }

    #[test]
    fn items_line_up_by_the_ones_that_stayed() {
        let cases = [
            ("", "", vec![]),
            ("abc", "abc", vec![]),
            ("abc", "xabc", vec![Added(0)]),
            ("abc", "abcx", vec![Added(3)]),
            ("abc", "ac", vec![Removed(1)]),
            ("abc", "axc", vec![Became(1, 1)]),
            ("abc", "axyc", vec![Became(1, 1), Added(2)]),
            ("axyc", "abc", vec![Became(1, 1), Removed(2)]),
            ("ab", "xy", vec![Became(0, 0), Became(1, 1)]),
            ("", "a", vec![Added(0)]),
            ("a", "", vec![Removed(0)]),
            ("aa", "a", vec![Removed(1)]),
            (
                "1a2b3",
                "4a5b6",
                vec![Became(0, 0), Became(2, 2), Became(4, 4)],
            ),
        ];
        for (old, new, want) in cases {
            assert_eq!(of(old, new), want, "{old} {new}");
        }
    }

    #[test]
    fn only_the_places_around_an_item_are_tried() {
        let places: Vec<usize> = (0..100).collect();
        assert_eq!(nearest(&places, 50), &places[34..66]);
        assert_eq!(nearest(&places, 0), &places[..32]);
        assert_eq!(nearest(&places, 99), &places[68..]);
        assert_eq!(nearest(&places[..5], 2), &places[..5]);
        assert_eq!(nearest(&[], 2), &[] as &[usize]);
    }

    /// The plain definition of the length of a longest common subsequence.
    fn length(old: &[u8], new: &[u8]) -> usize {
        match (old, new) {
            ([a, old @ ..], [b, new @ ..]) if a == b => 1 + length(old, new),
            ([_, old_rest @ ..], [_, new_rest @ ..]) => {
                length(old_rest, new).max(length(old, new_rest))
            }
            _ => 0,
        }
    }

    proptest! {
        #[test]
        fn as_many_items_as_can_be_stay_the_same(
            old in proptest::collection::vec(0u8..4, 0..9),
            new in proptest::collection::vec(0u8..4, 0..9),
        ) {
            let same = equal(&old, &new);
            prop_assert_eq!(same.len(), length(&old, &new));
            prop_assert!(same.iter().all(|&(i, j)| old[i] == new[j]));
            prop_assert!(same.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        }

        /// Undoing the differences gives the other list, however often items repeat.
        #[test]
        fn the_differences_turn_old_into_new(
            old in proptest::collection::vec(0u8..3, 0..150),
            new in proptest::collection::vec(0u8..3, 0..150),
        ) {
            let differences = differences(&old, &new);
            let gone: Vec<usize> = differences.iter().filter_map(|d| match d {
                Became(i, _) | Removed(i) => Some(*i),
                Added(_) => None,
            }).collect();
            let came: Vec<usize> = differences.iter().filter_map(|d| match d {
                Became(_, j) | Added(j) => Some(*j),
                Removed(_) => None,
            }).collect();
            let left = |items: &[u8], out: &[usize]| -> Vec<u8> {
                let kept = items.iter().enumerate().filter(|(at, _)| !out.contains(at));
                kept.map(|(_, item)| *item).collect()
            };
            prop_assert_eq!(left(&old, &gone), left(&new, &came));
            prop_assert!(gone.is_sorted() && came.is_sorted());
        }
    }
}
