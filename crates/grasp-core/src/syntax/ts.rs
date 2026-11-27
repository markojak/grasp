use super::{collect_comments, has_deep_nesting, node_line_range, RawUnit};
use crate::types::LineRange;
use tree_sitter::{Node, Parser};

pub fn parse_ts(source: &str, tsx: bool) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let mut parser = Parser::new();
    let lang = if tsx {
        tree_sitter_typescript::LANGUAGE_TSX
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT
    };
    parser.set_language(&lang.into()).ok()?;
    parse_with_parser(parser, source)
}

pub fn parse_js(source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .ok()?;
    parse_with_parser(parser, source)
}

fn parse_with_parser(mut parser: Parser, source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    if root.has_error() || has_deep_nesting(&tree, 50_000) {
        return None;
    }
    let comments = collect_comments(root);
    let mut units = Vec::new();
    let mut cursor = root.walk();
    let children: Vec<Node<'_>> = root.named_children(&mut cursor).collect();
    let mut idx = 0;
    while idx < children.len() {
        let child = children[idx];
        if is_comment(child) {
            idx += 1;
            continue;
        }
        // Coalesce contiguous top-level import statements into a single `imports` unit.
        if child.kind() == "import_statement" {
            let start_line = node_line_range(child).start_line;
            let mut end_line = node_line_range(child).end_line;
            while idx + 1 < children.len()
                && (children[idx + 1].kind() == "import_statement" || is_comment(children[idx + 1]))
            {
                idx += 1;
                if children[idx].kind() == "import_statement" {
                    end_line = node_line_range(children[idx]).end_line;
                }
            }
            units.push(RawUnit {
                name: "imports".to_string(),
                range: LineRange::new(start_line, end_line),
                owner_headers: Vec::new(),
                class_context: false,
            });
            idx += 1;
            continue;
        }
        extract_statement(child, source.as_bytes(), "", &[], &mut units);
        idx += 1;
    }
    Some((units, comments))
}

fn is_comment(n: Node<'_>) -> bool {
    n.kind() == "comment" || n.kind().ends_with("_comment")
}

fn text_of<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

fn extract_statement(
    node: Node<'_>,
    src: &[u8],
    prefix: &str,
    owner_headers: &[LineRange],
    units: &mut Vec<RawUnit>,
) {
    let outer_range = node_line_range(node);
    let inner = if node.kind() == "export_statement" {
        node.child_by_field_name("declaration").unwrap_or(node)
    } else {
        node
    };

    match inner.kind() {
        "class_declaration" | "abstract_class_declaration" | "class" => {
            let class_name = inner
                .child_by_field_name("name")
                .map(|n| text_of(n, src).to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "class".to_string());
            let full_name = format!("{prefix}{class_name}");
            if let Some(body) = inner.child_by_field_name("body") {
                let mut bcursor = body.walk();
                let members: Vec<Node<'_>> = body
                    .named_children(&mut bcursor)
                    .filter(|c| !is_comment(*c))
                    .collect();
                if !members.is_empty() {
                    let first_member_line = node_line_range(members[0]).start_line;
                    let mut headers = owner_headers.to_vec();
                    if first_member_line > outer_range.start_line {
                        let hdr = LineRange::new(outer_range.start_line, first_member_line - 1);
                        headers.push(hdr);
                        units.push(RawUnit {
                            name: format!("{full_name}.context"),
                            range: hdr,
                            owner_headers: headers.clone(),
                            class_context: true,
                        });
                    }
                    let member_prefix = format!("{full_name}.");
                    for member in members {
                        let mname = member
                            .child_by_field_name("name")
                            .map(|n| text_of(n, src).to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| member.kind().to_string());
                        units.push(RawUnit {
                            name: format!("{member_prefix}{mname}"),
                            range: node_line_range(member),
                            owner_headers: headers.clone(),
                            class_context: false,
                        });
                    }
                    return;
                }
            }
            units.push(RawUnit {
                name: full_name,
                range: outer_range,
                owner_headers: owner_headers.to_vec(),
                class_context: false,
            });
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut names = Vec::new();
            let mut cursor = inner.walk();
            for child in inner.named_children(&mut cursor) {
                if child.kind() == "variable_declarator"
                    && let Some(name_node) = child.child_by_field_name("name") {
                        let t = text_of(name_node, src).trim();
                        if !t.is_empty() {
                            names.push(t.to_string());
                        }
                    }
            }
            let label = if names.is_empty() {
                "source".to_string()
            } else {
                names.join(", ")
            };
            units.push(RawUnit {
                name: format!("{prefix}{label}"),
                range: outer_range,
                owner_headers: owner_headers.to_vec(),
                class_context: false,
            });
        }
        _ => {
            let name = inner
                .child_by_field_name("name")
                .map(|n| text_of(n, src).to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if inner.kind() == "import_statement" {
                        "import".to_string()
                    } else {
                        "source".to_string()
                    }
                });
            units.push(RawUnit {
                name: format!("{prefix}{name}"),
                range: outer_range,
                owner_headers: owner_headers.to_vec(),
                class_context: false,
            });
        }
    }
}
