use super::{collect_comments, has_deep_nesting, node_line_range, RawUnit};
use crate::types::LineRange;
use tree_sitter::{Node, Parser};

pub fn parse_go(source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_go::LANGUAGE.into()).ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    if root.has_error() || has_deep_nesting(&tree, 50_000) {
        return None;
    }
    let comments = collect_comments(root);
    let src = source.as_bytes();
    let mut units = Vec::new();
    let mut cursor = root.walk();

    for node in root.named_children(&mut cursor) {
        if node.kind() == "comment" {
            continue;
        }
        let mut name = node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .unwrap_or(node.kind())
            .to_string();

        match node.kind() {
            "method_declaration" => {
                if let Some(recv) = node.child_by_field_name("receiver") {
                    let mut rcur = recv.walk();
                    for param in recv.named_children(&mut rcur) {
                        if param.kind() == "parameter_declaration" {
                            if let Some(ty) = param.child_by_field_name("type") {
                                let owner = ty
                                    .utf8_text(src)
                                    .unwrap_or("")
                                    .trim_start_matches('*');
                                if !owner.is_empty() {
                                    name = format!("{owner}.{name}");
                                }
                            }
                            break;
                        }
                    }
                }
            }
            "type_declaration" | "var_declaration" | "const_declaration" => {
                let mut names = Vec::new();
                collect_spec_names(node, src, &mut names);
                if !names.is_empty() {
                    name = names.join(", ");
                }
            }
            "package_clause" => {
                let mut pcur = node.walk();
                for ch in node.named_children(&mut pcur) {
                    if ch.kind() == "package_identifier" {
                        if let Ok(pkg) = ch.utf8_text(src) {
                            name = format!("package {pkg}");
                        }
                        break;
                    }
                }
            }
            _ => {}
        }

        units.push(RawUnit {
            name,
            range: node_line_range(node),
            owner_headers: Vec::new(),
            class_context: false,
        });
    }

    Some((units, comments))
}

fn collect_spec_names(node: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "var_spec_list" | "const_spec_list" | "type_spec" | "var_spec" | "const_spec"
        ) {
            let mut ncur = child.walk();
            for name_node in child.children_by_field_name("name", &mut ncur) {
                if let Ok(t) = name_node.utf8_text(src)
                    && !t.is_empty() {
                        out.push(t.to_string());
                    }
            }
            if matches!(child.kind(), "var_spec_list" | "const_spec_list") {
                collect_spec_names(child, src, out);
            }
        }
    }
}
