use async_trait::async_trait;
use grasp_core::cache::{CacheNamespace, CacheOptions, EvaluationCache};
use grasp_core::client::{
    DecisionBackend, EvalError, Evaluator, HealthInfo, ReplayBackend, PARSER_VERSION,
    PROMPT_VERSION,
};
use grasp_core::config::{AuthKind, ProfileConfig, PromptMode, RetrievalStrategy};
use grasp_core::fs::FilesystemPolicy;
use grasp_core::protocol::{
    AnswerValue, QuestionSpec, SystemOneRequest, SystemOneResponse, SystemOneUsage,
};
use grasp_core::render::{render_result_json, render_result_text};
use grasp_core::retrieve::{retrieve, SearchOptions};
use grasp_core::trace::{ReplayStore, TraceRecorder};
use grasp_core::types::RetrievalStatus;
use indexmap::IndexMap;
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::tempdir;

struct SyntheticBackend;

#[async_trait]
impl DecisionBackend for SyntheticBackend {
    async fn send(
        &self,
        request: &SystemOneRequest,
        _navigation: bool,
    ) -> Result<(SystemOneResponse, u16), EvalError> {
        let mut answers = IndexMap::new();
        let state_str = serde_json::to_string(&request.state).unwrap_or_default();

        for (qid, spec) in &request.questions {
            let instr = serde_json::to_string(spec)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let score = if qid.starts_with("q") {
                if instr.contains("auth") || instr.contains("session") || instr.contains("token") {
                    0.92
                } else if state_str.contains("verifySessionToken") && instr.contains("session") {
                    0.95
                } else if instr.contains("src") || instr.contains("packages") {
                    0.85
                } else {
                    0.08
                }
            } else if qid.starts_with("rel") || qid.starts_with("scope") || qid.starts_with("s") {
                if instr.contains("verify")
                    || instr.contains("session")
                    || instr.contains("token")
                    || (instr.contains("source") && state_str.contains("verifySessionToken"))
                {
                    0.91
                } else {
                    0.12
                }
            } else if qid.starts_with("ref") {
                if instr.contains("helper") {
                    0.10
                } else {
                    0.05
                }
            } else if qid == "implementation" || qid.starts_with("impl") {
                if state_str.contains("verifySessionToken") {
                    0.93
                } else {
                    0.20
                }
            } else if qid == "test" || qid.starts_with("test") {
                if state_str.contains(".test.ts") && instr.contains(".test.ts") {
                    0.94
                } else {
                    0.05
                }
            } else if qid == "priority" || qid.starts_with("prio") {
                if state_str.contains("verifySessionToken") && instr.contains("session.ts") {
                    0.96
                } else {
                    0.40
                }
            } else {
                0.15
            };
            let ans = match spec {
                QuestionSpec::Noul { .. } => AnswerValue::Noul { noul: score },
                QuestionSpec::Score { criteria, .. } => {
                    let max_l = criteria.len().saturating_sub(1).max(1) as f64;
                    let mut legend = IndexMap::new();
                    let mut probs = IndexMap::new();
                    for (idx, c) in criteria.iter().enumerate() {
                        legend.insert(idx.to_string(), c.to_string());
                        probs.insert(
                            idx.to_string(),
                            if idx == 0 {
                                1.0 - score
                            } else {
                                score / max_l
                            },
                        );
                    }
                    AnswerValue::Score {
                        score: score * max_l,
                        confidence: 0.9,
                        legend,
                        probabilities: probs,
                    }
                }
                QuestionSpec::Choice { criteria, .. } => {
                    let choice = if state_str.contains(".test.ts") && criteria.contains_key("test") {
                        "test".to_string()
                    } else {
                        criteria
                            .keys()
                            .next()
                            .cloned()
                            .unwrap_or_else(|| "implementation".into())
                    };
                    let mut probs = IndexMap::new();
                    for k in criteria.keys() {
                        probs.insert(k.clone(), if *k == choice { 0.9 } else { 0.02 });
                    }
                    AnswerValue::Choice {
                        choice,
                        confidence: 0.9,
                        probabilities: probs,
                    }
                }
            };
            answers.insert(qid.clone(), ans);
        }

        Ok((
            SystemOneResponse {
                model: Some("jev-latest".into()),
                answers,
                usage: Some(SystemOneUsage {
                    input_tokens: Some(420),
                    output_tokens: Some(12),
                }),
                latency_ms: Some(45.0),
                prefix_cache_hit: Some(false),
            },
            200,
        ))
    }

    async fn health(&self) -> Result<HealthInfo, EvalError> {
        Ok(HealthInfo {
            status_code: 200,
            body: serde_json::json!({ "ok": true }),
            whoami: None,
        })
    }
}

#[tokio::test]
async fn end_to_end_retrieval_trace_and_deterministic_replay() {
    let repo_dir = tempdir().unwrap();
    fs::create_dir_all(repo_dir.path().join("packages/auth/src")).unwrap();
    fs::create_dir_all(repo_dir.path().join("packages/unrelated/src")).unwrap();
    fs::write(repo_dir.path().join("AGENTS.md"), "# Root rules\n").unwrap();
    fs::write(
        repo_dir.path().join("packages/auth/AGENTS.md"),
        "# Auth rules\n",
    )
    .unwrap();
    fs::write(
        repo_dir.path().join("packages/auth/src/session.ts"),
        r#"// Validates session token signature before handling requests
export function verifySessionToken(signature: string): boolean {
  return signature.trim().length >= 3;
}

export function formatDebugLabel(x: string): string {
  return `[debug] ${x}`;
}
"#,
    )
    .unwrap();
    fs::write(
        repo_dir.path().join("packages/auth/src/session.test.ts"),
        r#"import { verifySessionToken } from "./session";
export function testVerifySession() {
  return verifySessionToken("valid-token");
}
"#,
    )
    .unwrap();
    fs::write(
        repo_dir.path().join("packages/unrelated/src/math.ts"),
        "export function add(a: number, b: number) { return a + b; }\n",
    )
    .unwrap();

    let trace_dir = tempdir().unwrap();
    let cache_dir = tempdir().unwrap();
    let profile = ProfileConfig::systemone_default(
        "https://api.example.com/v1".into(),
        "jev-latest".into(),
        AuthKind::Bearer,
        Some("tok".into()),
        None,
        None,
    );
    let policy = FilesystemPolicy::default();

    let evaluator = Arc::new(Evaluator::new(
        "default".into(),
        profile.clone(),
        policy.fingerprint(),
        Arc::new(SyntheticBackend),
        Some(Arc::new(EvaluationCache::new(CacheOptions::new(
            cache_dir.path().to_path_buf(),
            true,
        )))),
        Some(Arc::new(TraceRecorder::open(trace_dir.path()).unwrap())),
    ));

    let res = retrieve(
        SearchOptions {
            root: repo_dir.path().to_path_buf(),
            query: "Where is the session token verified?".into(),
            policy: policy.clone(),
            callers: Vec::new(),
            exhaustive: false,
            max_files: None,
            fast: false,
        },
        evaluator,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .await
    .unwrap();

    assert_eq!(res.status, RetrievalStatus::Complete);
    assert!(
        res.files
            .iter()
            .any(|f| f.path == "packages/auth/src/session.ts"),
        "expected session.ts in {:?}",
        res.files.iter().map(|f| &f.path).collect::<Vec<_>>()
    );
    assert!(
        res.repository_context
            .instruction_files
            .contains(&"AGENTS.md".to_string())
    );
    assert!(
        res.repository_context
            .instruction_files
            .contains(&"packages/auth/AGENTS.md".to_string())
    );
    assert!(res.counts.requests > 0);
    assert!(res.counts.input_tokens > 0);

    let text1 = render_result_text(&res, 0, 256_000, false);
    assert!(text1.starts_with("grasp: "));
    assert!(text1.contains("verifySessionToken"));
    assert!(text1.ends_with("End context.\n"));

    let json_out = render_result_json(&res).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["status"], "complete");

    // Replay offline from trace.jsonl with ZERO network calls and confirm identical text output.
    let replay_store = ReplayStore::load(trace_dir.path()).unwrap();
    assert!(!replay_store.is_empty());
    let ns = CacheNamespace {
        protocol: profile.protocol.as_str().to_string(),
        scoring_mode: profile.scoring_mode.as_str().to_string(),
        endpoint: profile.decision_url(),
        model: profile.model.clone(),
        policy_version: policy.fingerprint(),
        prompt_version: format!(
            "{PROMPT_VERSION}-{:?}-{}",
            profile.prompt_mode,
            grasp_core::prompts::prompt_fingerprint(profile.prompt_mode)
        ),
        parser_version: PARSER_VERSION.to_string(),
    };
    let replay_eval = Arc::new(Evaluator::new(
        "replay".into(),
        profile.clone(),
        policy.fingerprint(),
        Arc::new(ReplayBackend::new(replay_store, ns)),
        None,
        None,
    ));
    let res2 = retrieve(
        SearchOptions {
            root: repo_dir.path().to_path_buf(),
            query: "Where is the session token verified?".into(),
            policy: policy.clone(),
            callers: Vec::new(),
            exhaustive: false,
            max_files: None,
            fast: false,
        },
        replay_eval,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .await
    .unwrap();

    let text2 = render_result_text(&res2, 0, 256_000, false);
    assert_eq!(text1, text2, "replay output diverged from live capture");

    // Verify Hybrid + ScoreChoice mode with concurrency=4 end-to-end.
    let mut sc_profile = profile;
    sc_profile.strategy = RetrievalStrategy::Hybrid;
    sc_profile.prompt_mode = PromptMode::ScoreChoice;
    sc_profile.max_concurrency = 4;
    let sc_eval = Arc::new(Evaluator::new(
        "score-choice".into(),
        sc_profile,
        policy.fingerprint(),
        Arc::new(SyntheticBackend),
        None,
        None,
    ));
    let res_sc = retrieve(
        SearchOptions {
            root: repo_dir.path().to_path_buf(),
            query: "Where is the session token verified?".into(),
            policy: policy.clone(),
            callers: Vec::new(),
            exhaustive: false,
            max_files: None,
            fast: false,
        },
        sc_eval,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(res_sc.status, RetrievalStatus::Complete);
    assert!(
        res_sc
            .files
            .iter()
            .any(|f| f.path == "packages/auth/src/session.ts" && !f.excerpts.is_empty())
    );

    // Verify Hierarchical strategy end-to-end.
    let mut h_profile = ProfileConfig::systemone_default(
        "https://api.example.com/v1".into(),
        "jev-latest".into(),
        AuthKind::Bearer,
        Some("tok".into()),
        None,
        None,
    );
    h_profile.strategy = RetrievalStrategy::Hierarchical;
    let h_eval = Arc::new(Evaluator::new(
        "hierarchical".into(),
        h_profile.clone(),
        policy.fingerprint(),
        Arc::new(SyntheticBackend),
        None,
        None,
    ));
    let res_h = retrieve(
        SearchOptions {
            root: repo_dir.path().to_path_buf(),
            query: "Where is the session token verified?".into(),
            policy: policy.clone(),
            callers: Vec::new(),
            exhaustive: false,
            max_files: None,
            fast: false,
        },
        h_eval,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(res_h.status, RetrievalStatus::Complete);
    assert!(
        res_h
            .files
            .iter()
            .any(|f| f.path == "packages/auth/src/session.ts")
    );

    // Verify AGENTS.md is STILL discovered even when --only code filters out docs.
    let code_only_policy = FilesystemPolicy {
        only: [grasp_core::file_types::FileType::Code].into_iter().collect(),
        ..Default::default()
    };
    let code_only_eval = Arc::new(Evaluator::new(
        "code-only".into(),
        h_profile.clone(),
        code_only_policy.fingerprint(),
        Arc::new(SyntheticBackend),
        None,
        None,
    ));
    let res_co = retrieve(
        SearchOptions {
            root: repo_dir.path().to_path_buf(),
            query: "Where is the session token verified?".into(),
            policy: code_only_policy,
            callers: Vec::new(),
            exhaustive: false,
            max_files: None,
            fast: false,
        },
        code_only_eval,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .await
    .unwrap();
    assert!(
        res_co
            .repository_context
            .instruction_files
            .contains(&"AGENTS.md".to_string()),
        "AGENTS.md must still be found under --only code, got {:?}",
        res_co.repository_context.instruction_files
    );

    // Verify provider failure injection marks result Incomplete cleanly without panicking.
    struct FailingBackend;
    #[async_trait]
    impl DecisionBackend for FailingBackend {
        async fn send(
            &self,
            _request: &SystemOneRequest,
            _navigation: bool,
        ) -> Result<(SystemOneResponse, u16), EvalError> {
            Err(EvalError::Provider {
                status: Some(503),
                message: "simulated outage".into(),
                split_eligible: false,
            })
        }
        async fn health(&self) -> Result<HealthInfo, EvalError> {
            Err(EvalError::EndpointOffline("down".into()))
        }
    }
    let fail_eval = Arc::new(Evaluator::new(
        "failing".into(),
        h_profile,
        policy.fingerprint(),
        Arc::new(FailingBackend),
        None,
        None,
    ));
    let res_fail = retrieve(
        SearchOptions {
            root: repo_dir.path().to_path_buf(),
            query: "Where is the session token verified?".into(),
            policy,
            callers: Vec::new(),
            exhaustive: false,
            max_files: None,
            fast: false,
        },
        fail_eval,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(res_fail.status, RetrievalStatus::Incomplete);
    assert!(res_fail.issues.iter().any(|i| i.kind == "provider"));
}
