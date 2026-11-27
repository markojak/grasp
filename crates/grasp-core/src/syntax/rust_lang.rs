use super::{collect_comments, has_deep_nesting, node_line_range, RawUnit};
use crate::types::LineRange;
use tree_sitter::{Node, Parser};

pub fn parse_rust(source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    if root.has_error() || has_deep_nesting(&tree, 50_000) {
        return None;
    }
    let comments = collect_comments(root);
    let mut units = Vec::new();
    let mut cursor = root.walk();
    let children: Vec<Node<'_>> = root.named_children(&mut cursor).collect();
    visit(&children, source.as_bytes(), "", &[], &mut units);
    Some((units, comments))
}

fn is_comment(n: Node<'_>) -> bool {
    n.kind() == "comment" || n.kind().ends_with("_comment")
}

fn is_attr(n: Node<'_>) -> bool {
    matches!(n.kind(), "attribute_item" | "inner_attribute_item")
}

fn text_of<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

fn start_with_attributes(siblings: &[Node<'_>], idx: usize) -> usize {
    let mut start = idx;
    while start > 0 {
        let prev = siblings[start - 1];
        if prev.kind() != "attribute_item" && !is_comment(prev) {
            break;
        }
        if is_comment(prev) && start >= 2 {
            let before = siblings[start - 2];
            if !is_comment(before)
                && !is_attr(before)
                && before.end_position().row == prev.start_position().row
            {
                break;
            }
        }
        start -= 1;
    }
    node_line_range(siblings[start]).start_line
}

fn visit(
    nodes: &[Node<'_>],
    src: &[u8],
    prefix: &str,
    headers: &[LineRange],
    units: &mut Vec<RawUnit>,
) {
    let mut owned_headers = headers.to_vec();
    for &n in nodes {
        if n.kind() == "inner_attribute_item" {
            owned_headers.push(node_line_range(n));
        }
    }

    let mut idx = 0;
    while idx < nodes.len() {
        let node = nodes[idx];
        if is_comment(node) || is_attr(node) {
            idx += 1;
            continue;
        }
        // Coalesce contiguous `use` statements into a single `imports` unit instead of one unit per line.
        if node.kind() == "use_declaration" {
            let start_line = start_with_attributes(nodes, idx);
            let mut end_line = node_line_range(node).end_line;
            while idx + 1 < nodes.len()
                && (nodes[idx + 1].kind() == "use_declaration" || is_comment(nodes[idx + 1]))
            {
                idx += 1;
                if nodes[idx].kind() == "use_declaration" {
                    end_line = node_line_range(nodes[idx]).end_line;
                }
            }
            units.push(RawUnit {
                name: format!("{prefix}imports"),
                range: LineRange::new(start_line, end_line),
                owner_headers: owned_headers.clone(),
                class_context: false,
            });
            idx += 1;
            continue;
        }
        let start_line = start_with_attributes(nodes, idx);
        let full_range = node_line_range(node);
        let owner = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("type"))
            .or_else(|| node.child_by_field_name("macro"))
            .map(|n| text_of(n, src).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| node.kind().to_string());

        if node.kind() == "mod_item" && node.child_by_field_name("body").is_none() {
            // Skip external module declarations (`mod auth;`, `pub mod go;`) as declaration leads.
            idx += 1;
            continue;
        }

        let is_container = matches!(
            node.kind(),
            "impl_item" | "trait_item" | "mod_item" | "foreign_mod_item"
        );
        if is_container
            && let Some(body) = node.child_by_field_name("body")
        {
            let mut bcursor = body.walk();
            let children: Vec<Node<'_>> = body.named_children(&mut bcursor).collect();
            let has_real_child = children.iter().any(|c| !is_comment(*c) && !is_attr(*c));
            if has_real_child {
                let hdr = LineRange::new(start_line, body.start_position().row + 1);
                let mut next_headers = owned_headers.clone();
                next_headers.push(hdr);
                units.push(RawUnit {
                    name: format!("{prefix}{owner}.context"),
                    range: hdr,
                    owner_headers: next_headers.clone(),
                    class_context: true,
                });
                let next_prefix = if node.kind() == "foreign_mod_item" {
                    prefix.to_string()
                } else {
                    format!("{prefix}{owner}.")
                };
                visit(&children, src, &next_prefix, &next_headers, units);
                idx += 1;
                continue;
            }
        }

        units.push(RawUnit {
            name: format!("{prefix}{owner}"),
            range: LineRange::new(start_line, full_range.end_line),
            owner_headers: owned_headers.clone(),
            class_context: false,
        });
        idx += 1;
    }
}
