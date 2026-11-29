use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LineRange {
    pub start_line: usize,
    pub end_line: usize,
}

impl LineRange {
    pub fn new(start_line: usize, end_line: usize) -> Self {
        Self {
            start_line,
            end_line: end_line.max(start_line),
        }
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.start_line <= other.end_line && self.end_line >= other.start_line
    }

    pub fn contains(&self, other: &Self) -> bool {
        self.start_line <= other.start_line && self.end_line >= other.end_line
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EvidenceRange {
    pub start_line: usize,
    pub end_line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_byte_start: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_byte_end: Option<usize>,
}

impl EvidenceRange {
    pub fn whole_lines(range: LineRange) -> Self {
        Self {
            start_line: range.start_line,
            end_line: range.end_line,
            source_byte_start: None,
            source_byte_end: None,
        }
    }

    pub fn is_partial(&self) -> bool {
        self.source_byte_start.is_some() || self.source_byte_end.is_some()
    }

    pub fn line_range(&self) -> LineRange {
        LineRange::new(self.start_line, self.end_line)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadingLead {
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_byte_start: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_byte_end: Option<usize>,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Excerpt {
    pub start_line: usize,
    pub end_line: usize,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_byte_start: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_byte_end: Option<usize>,
    pub partial: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDecision {
    pub range: EvidenceRange,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceOrigin {
    /// Scored directly by the decision model.
    #[default]
    Model,
    /// Attached deterministically via AST definition closure (not judged by the model).
    AstClosure,
    /// Returned from lexical BM25 fallback when budget/timeout prevented model evaluation.
    LexicalFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEvidence {
    pub path: String,
    pub content_hash: String,
    /// Calibrated decision-model probability, or `None` when the item was not judged by the model.
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_score: Option<f64>,
    #[serde(default)]
    pub origin: EvidenceOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<f64>,
    pub roles: Vec<String>,
    pub selected: Vec<EvidenceRange>,
    pub excerpts: Vec<Excerpt>,
    #[serde(skip)]
    pub all_excerpts: Vec<Excerpt>,
    #[serde(skip)]
    pub selected_presentation_excerpts: Vec<Excerpt>,
    #[serde(skip)]
    pub source_decisions: Vec<SourceDecision>,
    pub leads: Vec<ReadingLead>,
    pub source_omitted: bool,
}

impl FileEvidence {
    pub fn score_or_zero(&self) -> f64 {
        self.score.unwrap_or(0.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueCount {
    pub kind: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepositoryContext {
    pub instruction_files: Vec<String>,
    pub instruction_lookup_incomplete: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchCounts {
    pub requests: usize,
    pub cache_hits: usize,
    pub inspected_files: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub wall_ms: u64,
    pub server_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RetrievalStatus {
    Complete,
    Incomplete,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalResult {
    pub schema_version: u32,
    pub root: String,
    pub query: String,
    pub status: RetrievalStatus,
    pub files: Vec<FileEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_leads: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub additional_lead_symbols: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted_candidates: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lexical_match_files: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caller_sweeps: Vec<crate::callers::CallerSweep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calibrated_discover_scores: Vec<(String, f64)>,
    pub repository_context: RepositoryContext,
    pub issues: Vec<IssueCount>,
    pub warnings: Vec<IssueCount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_failure: Option<String>,
    pub counts: SearchCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryStats {
    pub path: String,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InventoryResult {
    pub root: String,
    pub status: RetrievalStatus,
    pub files: usize,
    pub bytes: u64,
    pub directories: Vec<DirectoryStats>,
    pub excluded: BTreeMap<String, usize>,
    pub issues: Vec<IssueCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProgressSnapshot {
    pub files: usize,
    pub bytes: u64,
    pub requests: usize,
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}
