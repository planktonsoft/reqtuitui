//! Searching the collection tree for requests.
//!
//! A query finds a request when every word of it is in the request's method, name and URL
//! taken together, its letters in order though not necessarily side by side, ignoring case
//! (`gusr` finds `GET /users`). The found requests are shown in tree order under the folders
//! that hold them, opened; folders are never found by their own names.

use crate::app::{NodeType, VisibleNode};
use crate::models::{ApiRequest, CollectionItem};

/// Whether `query` finds `request`. A query with no words finds every request.
pub fn finds(query: &str, request: &ApiRequest) -> bool {
    let text = format!("{:?} {} {}", request.method, request.name, request.url).to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| in_order(word, &text))
}

/// Whether the letters of `word` appear in `text` in order.
fn in_order(word: &str, text: &str) -> bool {
    let mut rest = text.chars();
    word.chars().all(|wanted| rest.any(|c| c == wanted))
}

/// The rows of the tree `items` that `query` keeps: the requests it finds, under every folder
/// that holds one of them, opened.
pub fn found(items: &[CollectionItem], query: &str) -> Vec<VisibleNode> {
    let mut rows = vec![];
    add_found(items, query, 0, &mut rows);
    rows
}

fn add_found(items: &[CollectionItem], query: &str, depth: usize, rows: &mut Vec<VisibleNode>) {
    for item in items {
        match item {
            CollectionItem::Request(request) if finds(query, request) => rows.push(VisibleNode {
                id: request.id.clone(),
                name: request.name.clone(),
                depth,
                node_type: NodeType::Request(Box::new(request.clone())),
            }),
            CollectionItem::Request(_) => {}
            CollectionItem::Folder(folder) => {
                let mut inside = vec![];
                add_found(&folder.items, query, depth + 1, &mut inside);
                if !inside.is_empty() {
                    rows.push(VisibleNode {
                        id: folder.id.clone(),
                        name: folder.name.clone(),
                        depth,
                        node_type: NodeType::Folder { expanded: true },
                    });
                    rows.append(&mut inside);
                }
            }
        }
    }
}

/// The ids of the folders holding node `id`, outermost first; `None` if no node has that id.
pub fn folders_around(items: &[CollectionItem], id: &str) -> Option<Vec<String>> {
    let mut path = innermost_first(items, id)?;
    path.reverse();
    Some(path)
}

/// The ids of the folders holding node `id`, innermost first, so each level only appends.
fn innermost_first(items: &[CollectionItem], id: &str) -> Option<Vec<String>> {
    items.iter().find_map(|item| match item {
        CollectionItem::Request(request) => (request.id == id).then(Vec::new),
        CollectionItem::Folder(folder) if folder.id == id => Some(vec![]),
        CollectionItem::Folder(folder) => {
            let mut path = innermost_first(&folder.items, id)?;
            path.push(folder.id.clone());
            Some(path)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, Folder, HttpMethod, RequestBody};
    use proptest::prelude::*;

    fn request(id: &str, method: HttpMethod, name: &str, url: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: id.into(),
            name: name.into(),
            url: url.into(),
            method,
            headers: Default::default(),
            body: RequestBody {
                body_type: BodyType::None,
                content: None,
            },
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        }
    }

    fn folder(id: &str, items: Vec<CollectionItem>) -> CollectionItem {
        CollectionItem::Folder(Folder {
            id: id.into(),
            name: format!("Folder {id}"),
            items,
        })
    }

    fn req(id: &str, method: HttpMethod, name: &str, url: &str) -> CollectionItem {
        CollectionItem::Request(request(id, method, name, url))
    }

    /// users/ (list GET, create POST), orders/ (archive/ (old GET)), and health GET at the top.
    fn tree() -> Vec<CollectionItem> {
        vec![
            folder(
                "users",
                vec![
                    req("list", HttpMethod::GET, "List users", "{{base}}/users"),
                    req("create", HttpMethod::POST, "Create user", "{{base}}/users"),
                ],
            ),
            folder(
                "orders",
                vec![folder(
                    "archive",
                    vec![req(
                        "old",
                        HttpMethod::GET,
                        "Old orders",
                        "{{base}}/orders?old=1",
                    )],
                )],
            ),
            req("health", HttpMethod::GET, "Health", "http://h/health"),
        ]
    }

    /// The rows as `id@depth`, with a folder's `+` when shown open.
    fn rows(nodes: &[VisibleNode]) -> Vec<String> {
        nodes
            .iter()
            .map(|node| match node.node_type {
                NodeType::Folder { expanded: true } => format!("{}@{}+", node.id, node.depth),
                _ => format!("{}@{}", node.id, node.depth),
            })
            .collect()
    }

    #[test]
    fn letters_in_order_find_a_request_by_method_name_or_url_ignoring_case() {
        let get_users = request("1", HttpMethod::GET, "List users", "{{base}}/users");
        for query in [
            "gusr",
            "GET",
            "list",
            "LiSt",
            "/users",
            "get list",
            "users get",
            "",
            "  ",
        ] {
            assert!(finds(query, &get_users), "{query:?}");
        }
        for query in ["post", "qz", "get post", "listx"] {
            assert!(!finds(query, &get_users), "{query:?}");
        }
    }

    #[test]
    fn found_requests_show_under_their_folders_opened_in_tree_order() {
        assert_eq!(
            rows(&found(&tree(), "get")),
            [
                "users@0+",
                "list@1",
                "orders@0+",
                "archive@1+",
                "old@2",
                "health@0"
            ]
        );
        assert_eq!(rows(&found(&tree(), "post")), ["users@0+", "create@1"]);
        assert_eq!(
            rows(&found(&tree(), "old=1")),
            ["orders@0+", "archive@1+", "old@2"]
        );
        assert!(found(&tree(), "nothing like it").is_empty());
    }

    #[test]
    fn folders_are_not_found_by_their_own_names() {
        assert!(found(&tree(), "Folder archive").is_empty());
    }

    #[test]
    fn the_folders_around_a_node_are_listed_outermost_first() {
        assert_eq!(
            folders_around(&tree(), "old"),
            Some(vec!["orders".into(), "archive".into()])
        );
        assert_eq!(
            folders_around(&tree(), "archive"),
            Some(vec!["orders".into()])
        );
        assert_eq!(folders_around(&tree(), "health"), Some(vec![]));
        assert_eq!(folders_around(&tree(), "missing"), None);
    }

    proptest! {
        /// A query finds a request exactly when each of its words is a subsequence of the
        /// request's text, as written in the spec: compared against a plain search.
        #[test]
        fn finding_is_each_word_in_order(
            name in "[a-zA-Z /]{0,10}",
            query in "[a-zA-Z ]{0,6}",
        ) {
            let request = request("r", HttpMethod::GET, &name, "u");
            let text: Vec<char> = format!("get {name} u").to_lowercase().chars().collect();
            let spec = query.to_lowercase().split_whitespace().all(|word| {
                let mut at = 0;
                word.chars().all(|c| match text[at..].iter().position(|t| *t == c) {
                    Some(found) => { at += found + 1; true }
                    None => false,
                })
            });
            prop_assert_eq!(finds(&query, &request), spec);
        }

        /// Every request shown is found, every request found is shown, and every folder shown
        /// holds a shown request.
        #[test]
        fn the_found_tree_holds_exactly_the_found_requests(query in "[a-z/ ]{0,4}") {
            let rows = found(&tree(), &query);
            let all = [
                request("list", HttpMethod::GET, "List users", "{{base}}/users"),
                request("create", HttpMethod::POST, "Create user", "{{base}}/users"),
                request("old", HttpMethod::GET, "Old orders", "{{base}}/orders?old=1"),
                request("health", HttpMethod::GET, "Health", "http://h/health"),
            ];
            for request in &all {
                let shown = rows.iter().any(|row| row.id == request.id);
                prop_assert_eq!(shown, finds(&query, request), "{}", request.id);
            }
            for (at, row) in rows.iter().enumerate() {
                if let NodeType::Folder { .. } = row.node_type {
                    let next = rows.get(at + 1).map(|n| n.depth);
                    prop_assert_eq!(next, Some(row.depth + 1), "{} holds a row", row.id);
                }
            }
        }
    }
}
