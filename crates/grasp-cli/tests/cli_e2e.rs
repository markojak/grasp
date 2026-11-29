use serde_json::Value;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use tempfile::tempdir;

fn grasp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_grasp")
}

#[test]
fn cli_rerank_local_only_from_stdin_and_input_file() {
    let jsonl = concat!(
        "{\"id\":\"d1\",\"title\":\"Pasta\",\"text\":\"Boil salted water and cook pasta for ten minutes.\"}\n",
        "{\"id\":\"d2\",\"title\":\"OAuth Refresh\",\"text\":\"Session refresh tokens rotate on every token renewal call.\"}\n",
    );

    // 1. Stdin mode with --query and --format json
    let mut child = Command::new(grasp_bin())
        .args([
            "rerank",
            "--query",
            "How do refresh tokens rotate?",
            "--local-only",
            "--format",
            "json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn grasp rerank");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(jsonl.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["local_only"], true);
    assert_eq!(parsed["items"][0]["id"], "d2");
    assert_eq!(parsed["items"][0]["rank"], 1);
    assert!(parsed["items"][0]["score"].is_null());

    // 2. --input file mode with text output
    let dir = tempdir().unwrap();
    let file = dir.path().join("cands.jsonl");
    fs::write(&file, jsonl).unwrap();
    let out2 = Command::new(grasp_bin())
        .args([
            "rerank",
            "--query",
            "How do refresh tokens rotate?",
            "--input",
            file.to_str().unwrap(),
            "--local-only",
            "--top-k",
            "1",
        ])
        .output()
        .unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stdout2.contains("1\td2\tnull (unjudged)"));
    assert!(!stdout2.contains("d1"));
}

#[test]
fn cli_docs_exploration_local_only_chunks_at_headings_and_emits_null_scores() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("ops.md"),
        "# Operations\n\nIntro.\n\n## Backup Retention\n\nSnapshots are retained for 30 days in object storage.\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("notes.rst"),
        "Logging\n=======\n\nLogs are emitted as structured JSON.\n",
    )
    .unwrap();

    let out = Command::new(grasp_bin())
        .args([
            "How long are backup snapshots retained?",
            dir.path().to_str().unwrap(),
            "--only",
            "docs",
            "--local-only",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["files"][0]["path"], "ops.md");
    assert!(parsed["files"][0]["score"].is_null());
    assert_eq!(parsed["files"][0]["origin"], "lexical_fallback");
    assert_eq!(
        parsed["files"][0]["leads"][0]["name"],
        "Operations > Backup Retention"
    );
    assert!(parsed["files"][0]["excerpts"][0]["source"]
        .as_str()
        .unwrap()
        .contains("30 days"));
}

#[test]
fn cli_impact_and_callers_local_only_mark_judged_false() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/a.ts"),
        "export function parseToken(s: string) { return s.trim(); }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/b.ts"),
        "import { parseToken } from './a';\nexport function run(s: string) { return parseToken(s); }\n",
    )
    .unwrap();

    let out = Command::new(grasp_bin())
        .args([
            "impact",
            "parseToken",
            dir.path().to_str().unwrap(),
            "--local-only",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["judged_by_model"], false);
    assert_eq!(parsed["sweep"]["judged_by_model"], false);
    assert_eq!(parsed["sweep"]["total_sites"], 3);

    let out_callers = Command::new(grasp_bin())
        .args([
            "callers",
            "parseToken",
            dir.path().to_str().unwrap(),
            "--local-only",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(out_callers.status.success());
    let parsed_c: Value = serde_json::from_slice(&out_callers.stdout).unwrap();
    assert_eq!(parsed_c["judged_by_model"], false);
    assert_eq!(parsed_c["total_sites"], 3);
}

#[test]
fn cli_grep_supports_code_only_and_glob_filters() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/a.rs"),
        "// marker_sym in comment\nfn f() { let _ = marker_sym(); }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/a_test.rs"),
        "fn t() { let _ = marker_sym(); }\n",
    )
    .unwrap();

    let out = Command::new(grasp_bin())
        .args([
            "grep",
            "marker_sym",
            dir.path().to_str().unwrap(),
            "--code-only",
            "-g",
            "*.rs",
            "-g",
            "!*_test.rs",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["total_matches"], 1);
    assert_eq!(parsed["matches"][0]["path"], "src/a.rs");
    assert_eq!(parsed["matches"][0]["line"], 2);
}
