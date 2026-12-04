//! Request headers as the app holds them: one entry per name.
//!
//! The rule: a header given more than once, names compared without case, becomes one
//! header whose values are joined in order, by `; ` for `Cookie` and `, ` for any other,
//! which HTTP treats as the same request (RFC 9110 §5.3, RFC 6265 §5.4). The first
//! spelling of the name is kept. So no header the user wrote is ever dropped.

use std::collections::HashMap;

/// `headers`, each repeated name merged into one entry, values in the order given.
pub fn merge(headers: impl IntoIterator<Item = (String, String)>) -> HashMap<String, String> {
    let mut merged: HashMap<String, String> = HashMap::new();
    for (name, value) in headers {
        match merged
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
        {
            Some((existing, values)) => {
                values.push_str(separator(existing));
                values.push_str(&value);
            }
            None => {
                merged.insert(name, value);
            }
        }
    }
    merged
}

fn separator(name: &str) -> &'static str {
    match name.eq_ignore_ascii_case("cookie") {
        true => "; ",
        false => ", ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn repeated_names_are_joined_in_order_under_the_first_spelling() {
        let merged = merge(pairs(&[
            ("Accept", "text/html"),
            ("X-Id", "1"),
            ("accept", "application/json"),
            ("Cookie", "a=1"),
            ("COOKIE", "b=2"),
        ]));
        assert_eq!(merged.len(), 3);
        assert_eq!(merged["Accept"], "text/html, application/json");
        assert_eq!(merged["Cookie"], "a=1; b=2");
        assert_eq!(merged["X-Id"], "1");
    }

    proptest! {
        /// Every value given is still sent: none is dropped by the merge.
        #[test]
        fn no_value_is_dropped(
            headers in prop::collection::vec(("[aAbB]{1,2}", "[a-z0-9]{1,4}"), 0..8)
        ) {
            let merged = merge(headers.clone());
            let names: std::collections::HashSet<String> =
                headers.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
            prop_assert_eq!(merged.len(), names.len());
            for (name, value) in &headers {
                let (_, joined) = merged
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))
                    .unwrap();
                prop_assert!(joined.split(", ").any(|v| v == value), "{joined}");
            }
        }
    }
}
