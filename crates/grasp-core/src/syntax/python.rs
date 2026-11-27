use super::{collect_comments, has_deep_nesting, RawUnit};
use crate::types::LineRange;
use tree_sitter::{Node, Parser};

pub fn parse_python(source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    if source
        .as_bytes()
        .windows(2)
        .any(|w| w[0] == b'\r' && w[1] != b'\n')
    {
        return None;
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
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

fn unwrap_def(node: Node<'_>) -> Node<'_> {
    if node.kind() == "decorated_definition" {
        node.child_by_field_name("definition").unwrap_or(node)
    } else {
        node
    }
}

fn is_def(node: Node<'_>) -> bool {
    matches!(
        unwrap_def(node).kind(),
        "function_definition" | "class_definition"
    )
}

fn end_line_no_trailing_comments(node: Node<'_>) -> usize {
    let mut last = node;
    while last.child_count() > 0 {
        let mut cursor = last.walk();
        let next = last
            .children(&mut cursor)
            .filter(|c| c.kind() != "comment")
            .last();
        match next {
            Some(c) => last = c,
            None => break,
        }
    }
    last.end_position().row + 1
}

fn py_range(node: Node<'_>) -> LineRange {
    LineRange::new(node.start_position().row + 1, end_line_no_trailing_comments(node))
}

fn visit(
    nodes: &[Node<'_>],
    src: &[u8],
    prefix: &str,
    headers: &[LineRange],
    units: &mut Vec<RawUnit>,
) {
    for &wrapped in nodes {
        if !is_def(wrapped) {
            continue;
        }
        let inner = unwrap_def(wrapped);
        let name = inner
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .unwrap_or("def");
        let full_name = format!("{prefix}{name}");
        let r = py_range(wrapped);

        if inner.kind() == "class_definition"
            && let Some(body) = inner.child_by_field_name("body") {
                let mut bcursor = body.walk();
                let child_defs: Vec<Node<'_>> = body
                    .named_children(&mut bcursor)
                    .filter(|c| is_def(*c))
                    .collect();
                if !child_defs.is_empty() {
                    let first_start = py_range(child_defs[0]).start_line;
                    let mut own = headers.to_vec();
                    if first_start > r.start_line {
                        own.push(LineRange::new(r.start_line, first_start - 1));
                    }
                    let mut cur = r.start_line;
                    for child in child_defs {
                        let cr = py_range(child);
                        if cur < cr.start_line {
                            units.push(RawUnit {
                                name: format!("{full_name}.context"),
                                range: LineRange::new(cur, cr.start_line - 1),
                                owner_headers: own.clone(),
                                class_context: true,
                            });
                        }
                        visit(&[child], src, &format!("{full_name}."), &own, units);
                        cur = cr.end_line + 1;
                    }
                    if cur <= r.end_line {
                        units.push(RawUnit {
                            name: format!("{full_name}.context"),
                            range: LineRange::new(cur, r.end_line),
                            owner_headers: own,
                            class_context: true,
                        });
                    }
                    continue;
                }
            }

        units.push(RawUnit {
            name: full_name,
            range: r,
            owner_headers: headers.to_vec(),
            class_context: false,
        });
    }
}
