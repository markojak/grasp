use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum QuestionSpec {
    Noul {
        instructions: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        criteria: Option<IndexMap<String, Value>>,
    },
    Choice {
        instructions: Value,
        criteria: IndexMap<String, Value>,
    },
    Score {
        instructions: Value,
        criteria: Vec<Value>,
    },
}

impl QuestionSpec {
    pub fn noul(instructions: impl Into<String>) -> Self {
        Self::Noul {
            instructions: Value::String(instructions.into()),
            criteria: None,
        }
    }

    pub fn choice(instructions: impl Into<String>, criteria: IndexMap<String, Value>) -> Self {
        Self::Choice {
            instructions: Value::String(instructions.into()),
            criteria,
        }
    }

    pub fn score(instructions: impl Into<String>, criteria: Vec<Value>) -> Self {
        Self::Score {
            instructions: Value::String(instructions.into()),
            criteria,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemOneRequest {
    pub model: String,
    pub state: Value,
    pub questions: IndexMap<String, QuestionSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AnswerValue {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        confidence: f64,
        probabilities: IndexMap<String, f64>,
    },
    Score {
        score: f64,
        confidence: f64,
        legend: IndexMap<String, String>,
        probabilities: IndexMap<String, f64>,
    },
}

impl AnswerValue {
    pub fn as_probability(&self) -> Option<f64> {
        match self {
            AnswerValue::Noul { noul } if noul.is_finite() && (0.0..=1.0).contains(noul) => {
                Some(*noul)
            }
            _ => None,
        }
    }

    pub fn as_normalized_score(&self) -> Option<f64> {
        match self {
            AnswerValue::Noul { noul } if noul.is_finite() && (0.0..=1.0).contains(noul) => {
                Some(*noul)
            }
            AnswerValue::Score { score, legend, .. } if score.is_finite() => {
                let max_level = legend.len().saturating_sub(1).max(1) as f64;
                Some((score / max_level).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }

    pub fn validate(&self) -> bool {
        match self {
            AnswerValue::Noul { noul } => noul.is_finite() && (0.0..=1.0).contains(noul),
            AnswerValue::Choice {
                choice,
                confidence,
                probabilities,
            } => {
                !choice.is_empty()
                    && confidence.is_finite()
                    && probabilities
                        .values()
                        .all(|p| p.is_finite() && (0.0..=1.0).contains(p))
            }
            AnswerValue::Score {
                score,
                confidence,
                probabilities,
                ..
            } => {
                score.is_finite()
                    && confidence.is_finite()
                    && probabilities
                        .values()
                        .all(|p| p.is_finite() && (0.0..=1.0).contains(p))
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemOneUsage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemOneResponse {
    #[serde(default)]
    pub model: Option<String>,
    pub answers: IndexMap<String, AnswerValue>,
    #[serde(default)]
    pub usage: Option<SystemOneUsage>,
    #[serde(default)]
    pub latency_ms: Option<f64>,
    #[serde(default)]
    pub prefix_cache_hit: Option<bool>,
}

/// Flatten arbitrary JSON state into compact indented plain text for both client-side
/// token estimation and prompt rendering on OpenAI-compatible backends.
pub fn render_state_text(value: &Value, indent: usize) -> String {
    let pad = "  ".repeat(indent);
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                let rendered = render_state_text(item, indent + 1);
                format!("{pad}- {}", rendered.trim_start())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| match v {
                Value::Object(_) | Value::Array(_) => {
                    format!("{pad}{k}:\n{}", render_state_text(v, indent + 1))
                }
                _ => format!("{pad}{k}: {}", render_state_text(v, 0)),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Conservative per-byte token estimate for source code, markup, and numeric literals.
/// Weights digits and punctuation heavily so batching stays within model context ceilings
/// even on dense JSON, CSS, or SVG blocks.
pub fn estimate_text_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut weight = 0.0f64;
    for b in text.bytes() {
        weight += match b {
            b'a'..=b'z' | b'A'..=b'Z' => 0.34,
            b'0'..=b'9' => 1.05,
            b' ' | b'\t' => 0.30,
            b'\n' | b'\r' => 0.90,
            0x80..=0xff => 1.05,
            _ => 0.85,
        };
    }
    weight.ceil() as usize
}

pub fn estimate_state_tokens(state: &Value) -> usize {
    let rendered = render_state_text(state, 0);
    estimate_text_tokens(&rendered) + 32
}

pub fn estimate_question_branch_tokens(spec: &QuestionSpec) -> usize {
    match spec {
        QuestionSpec::Noul {
            instructions,
            criteria,
        } => {
            let mut n = estimate_text_tokens(&render_state_text(instructions, 0)) + 28;
            if let Some(map) = criteria {
                for (k, v) in map {
                    n += estimate_text_tokens(k)
                        + estimate_text_tokens(&render_state_text(v, 0))
                        + 4;
                }
            }
            n
        }
        QuestionSpec::Choice {
            instructions,
            criteria,
        } => {
            let mut n = estimate_text_tokens(&render_state_text(instructions, 0)) + 28;
            for (k, v) in criteria {
                n += estimate_text_tokens(k) + estimate_text_tokens(&render_state_text(v, 0)) + 6;
            }
            n
        }
        QuestionSpec::Score {
            instructions,
            criteria,
        } => {
            let mut n = estimate_text_tokens(&render_state_text(instructions, 0)) + 28;
            for item in criteria {
                n += estimate_text_tokens(&render_state_text(item, 0)) + 6;
            }
            n
        }
    }
}

pub fn estimate_request_tokens(req: &SystemOneRequest) -> (usize, usize, usize) {
    let state_tokens = estimate_state_tokens(&req.state);
    let max_branch = req
        .questions
        .values()
        .map(estimate_question_branch_tokens)
        .max()
        .unwrap_or(0);
    let total_branches: usize = req
        .questions
        .values()
        .map(estimate_question_branch_tokens)
        .sum();
    (state_tokens, max_branch, state_tokens + total_branches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serializes_noul_choice_score_cleanly() {
        let mut qs = IndexMap::new();
        qs.insert("q0".into(), QuestionSpec::noul("Is it relevant?"));
        let mut choices = IndexMap::new();
        choices.insert("impl".into(), Value::Null);
        choices.insert("test".into(), Value::String("unit test".into()));
        qs.insert("role".into(), QuestionSpec::choice("Role?", choices));
        qs.insert(
            "rel".into(),
            QuestionSpec::score("Score?", vec![json!("none"), json!("high")]),
        );

        let req = SystemOneRequest {
            model: "jev-latest".into(),
            state: json!({"query": "auth"}),
            questions: qs,
        };
        let encoded = serde_json::to_value(&req).unwrap();
        assert_eq!(encoded["questions"]["q0"]["type"], "noul");
        assert_eq!(encoded["questions"]["role"]["type"], "choice");
        assert_eq!(encoded["questions"]["rel"]["type"], "score");
    }

    #[test]
    fn parses_systemone_response() {
        let raw = r#"{
            "model": "jev-latest",
            "answers": {
                "relevant": {"type": "noul", "noul": 0.94}
            },
            "usage": {"input_tokens": 58, "output_tokens": 19},
            "latency_ms": 478.2
        }"#;
        let parsed: SystemOneResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.answers["relevant"].as_probability(), Some(0.94));
        assert_eq!(parsed.usage.unwrap().input_tokens, Some(58));
    }

    #[test]
    fn token_estimator_is_conservative_for_code() {
        let code = "export async function handleRequest(req: Request): Promise<Response> {\n  return new Response('ok');\n}\n".repeat(40);
        let tokens = estimate_state_tokens(&json!({ "source": code }));
        assert!(tokens > 1000 && tokens < 3500, "unexpected estimate: {tokens}");
    }
}
