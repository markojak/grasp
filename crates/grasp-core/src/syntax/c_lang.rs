use super::{collect_comments, has_deep_nesting, node_line_range, RawUnit};
use crate::types::LineRange;
use tree_sitter::{Node, Parser};

/// Parse C/Header source files (`.c`, `.h`) into top-level functions, structs, enums,
/// typedefs, macros, and prototypes. Tolerates isolated GCC/kernel macro syntax errors
/// (e.g. `SYSCALL_DEFINE3`, `__acquires`) as long as valid top-level declarations are extracted.
pub fn parse_c(source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_c::LANGUAGE.into()).ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    if has_deep_nesting(&tree, 50_000) {
        return None;
    }
    let comments = collect_comments(root);
    let src = source.as_bytes();
    let mut units = Vec::new();
    visit_c_children(root, src, &mut units);

    // If the tree had syntax errors and we recovered fewer than 2 real declarations,
    // fall back to text chunking cleanly.
    if root.has_error() && units.len() < 2 {
        return None;
    }
    if units.is_empty() {
        return None;
    }
    Some((units, comments))
}

fn visit_c_children(parent: Node<'_>, src: &[u8], units: &mut Vec<RawUnit>) {
    let mut cursor = parent.walk();
    for node in parent.named_children(&mut cursor) {
        match node.kind() {
            "comment" | "preproc_include" | "ERROR" => continue,
            "preproc_ifdef" | "preproc_if" | "preproc_else" | "preproc_elif" => {
                visit_c_children(node, src, units);
            }
            "function_definition" => {
                let name = node
                    .child_by_field_name("declarator")
                    .and_then(|d| extract_declarator_ident(d, src))
                    .unwrap_or_else(|| "function".to_string());
                units.push(RawUnit {
                    name,
                    range: node_line_range(node),
                    owner_headers: Vec::new(),
                    class_context: false,
                });
            }
            "preproc_function_def" | "preproc_def" => {
                let range = node_line_range(node);
                if node.kind() == "preproc_def" && range.end_line == range.start_line {
                    // Only index non-trivial #define macros or exported constants >= 6 chars.
                    if let Some(n) = node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(src).ok())
                        && n.len() >= 6
                    {
                        units.push(RawUnit {
                            name: n.to_string(),
                            range,
                            owner_headers: Vec::new(),
                            class_context: false,
                        });
                    }
                    continue;
                }
                let name = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("macro")
                    .to_string();
                units.push(RawUnit {
                    name,
                    range,
                    owner_headers: Vec::new(),
                    class_context: false,
                });
            }
            "type_definition" => {
                let name = node
                    .child_by_field_name("declarator")
                    .and_then(|d| extract_declarator_ident(d, src))
                    .unwrap_or_else(|| "typedef".to_string());
                units.push(RawUnit {
                    name,
                    range: node_line_range(node),
                    owner_headers: Vec::new(),
                    class_context: false,
                });
            }
            "struct_specifier" | "enum_specifier" | "union_specifier" => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src).ok())
                    .map(|s| format!("{} {s}", node.kind().trim_end_matches("_specifier")))
                    .unwrap_or_else(|| node.kind().to_string());
                units.push(RawUnit {
                    name,
                    range: node_line_range(node),
                    owner_headers: Vec::new(),
                    class_context: false,
                });
            }
            "declaration" => {
                let range = node_line_range(node);
                let name = node
                    .child_by_field_name("declarator")
                    .and_then(|d| extract_declarator_ident(d, src))
                    .or_else(|| {
                        // struct foo { ... }; or enum bar { ... }; inside declaration
                        let mut c = node.walk();
                        node.named_children(&mut c).find_map(|ch| {
                            if matches!(
                                ch.kind(),
                                "struct_specifier" | "enum_specifier" | "union_specifier"
                            ) {
                                ch.child_by_field_name("name")
                                    .and_then(|n| n.utf8_text(src).ok())
                                    .map(|s| {
                                        format!("{} {s}", ch.kind().trim_end_matches("_specifier"))
                                    })
                            } else {
                                None
                            }
                        })
                    });
                if let Some(name) = name {
                    units.push(RawUnit {
                        name,
                        range,
                        owner_headers: Vec::new(),
                        class_context: false,
                    });
                }
            }
            "expression_statement" => {
                // Capture kernel EXPORT_SYMBOL*(sym) / DEFINE_*(sym) top-level macros.
                if let Ok(txt) = node.utf8_text(src)
                    && (txt.starts_with("EXPORT_SYMBOL")
                        || txt.starts_with("DEFINE_")
                        || txt.starts_with("SYSCALL_DEFINE"))
                {
                    let name = txt
                        .split(')')
                        .next()
                        .unwrap_or(txt)
                        .lines()
                        .next()
                        .unwrap_or("macro")
                        .trim()
                        .to_string();
                    units.push(RawUnit {
                        name,
                        range: node_line_range(node),
                        owner_headers: Vec::new(),
                        class_context: false,
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_declarator_ident(node: Node<'_>, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "type_identifier" | "field_identifier" => {
            node.utf8_text(src).ok().map(str::to_string)
        }
        "function_declarator"
        | "pointer_declarator"
        | "array_declarator"
        | "parenthesized_declarator"
        | "init_declarator" => node
            .child_by_field_name("declarator")
            .and_then(|d| extract_declarator_ident(d, src))
            .or_else(|| {
                let mut cur = node.walk();
                node.named_children(&mut cur)
                    .find_map(|ch| extract_declarator_ident(ch, src))
            }),
        _ => {
            let mut cur = node.walk();
            node.named_children(&mut cur)
                .find_map(|ch| extract_declarator_ident(ch, src))
        }
    }
}
