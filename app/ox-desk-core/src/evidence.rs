use crate::{host_protocol::Scope, runtime::Route};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EvidenceBoard {
    #[serde(flatten)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
    pub scope: Scope,
    pub thread_id: String,
    pub snapshot_fingerprint: String,
    pub facts: Vec<EvidenceFact>,
    pub claims: Vec<EvidenceClaim>,
    pub updated_at: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EvidenceFact {
    #[serde(flatten)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
    pub id: String,
    pub host_id: String,
    pub snapshot_fingerprint: String,
    pub kind: FactKind,
    pub command: String,
    pub exit_code: i32,
    pub passed: Option<u32>,
    pub failed: Option<u32>,
    pub duration_ms: u64,
    pub summary: String,
    pub artifact_path: Option<String>,
    pub recorded_at: u64,
    pub stale: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Copy)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    TestRun,
    Build,
    Command,
    DiffCheck,
    Screenshot,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EvidenceClaim {
    #[serde(flatten)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
    pub id: String,
    pub source_turn_id: String,
    pub route: Route,
    pub statement: String,
    pub matched_fact_id: Option<String>,
    pub status: ClaimStatus,
    pub recorded_at: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Copy)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ClaimStatus {
    VerifiedByFact,
    Unverified,
    Stale,
    Contradicted,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EvidenceSummary {
    pub verified: usize,
    pub failed: usize,
    pub stale: usize,
}

impl EvidenceBoard {
    pub fn summary(&self) -> EvidenceSummary {
        EvidenceSummary {
            verified: self
                .facts
                .iter()
                .filter(|f| !f.stale && f.exit_code == 0)
                .count(),
            failed: self
                .facts
                .iter()
                .filter(|f| !f.stale && f.exit_code != 0)
                .count(),
            stale: self.facts.iter().filter(|f| f.stale).count(),
        }
    }
    pub fn refresh(&mut self, fingerprint: &str) {
        if self.snapshot_fingerprint != fingerprint {
            self.snapshot_fingerprint = fingerprint.into();
            for c in &mut self.claims {
                c.status = ClaimStatus::Stale
            }
        }
        for f in &mut self.facts {
            f.stale = f.snapshot_fingerprint != fingerprint
        }
    }
    pub fn extract(&mut self, turn: &str, text: &str, time: u64) {
        for (idx, line) in text.lines().enumerate() {
            let statement = line.trim().chars().take(320).collect::<String>();
            let lower = statement.to_ascii_lowercase();
            let id = format!("{turn}-{idx}");
            if ![
                "passed",
                "failed",
                "succeeded",
                "tests pass",
                "build passes",
                "verified",
            ]
            .iter()
            .any(|s| lower.contains(s))
                || self.claims.iter().any(|c| c.id == id)
            {
                continue;
            }
            let fact = self
                .facts
                .iter()
                .filter(|f| !f.stale && !f.command.is_empty())
                .filter_map(|f| {
                    let cmd = statement.trim_start_matches(['-', ' ', '`']);
                    let suffix = cmd.strip_prefix(&f.command)?;
                    let verdict = suffix
                        .trim_start_matches(['`', ' ', ':'])
                        .to_ascii_lowercase();
                    ["passed", "failed", "succeeded"]
                        .iter()
                        .any(|word| {
                            verdict
                                .strip_prefix(word)
                                .is_some_and(|rest| rest.trim_matches(['.', '!', ' ']).is_empty())
                        })
                        .then_some((f, verdict.starts_with("failed")))
                })
                .max_by_key(|(f, _)| f.recorded_at);
            let status = match fact {
                None => ClaimStatus::Unverified,
                Some((f, claimed_failed)) if (f.exit_code == 0) != claimed_failed => {
                    ClaimStatus::VerifiedByFact
                }
                _ => ClaimStatus::Contradicted,
            };
            self.claims.push(EvidenceClaim {
                extra: Default::default(),
                id,
                source_turn_id: turn.into(),
                route: self.scope.route.clone(),
                statement,
                matched_fact_id: fact.map(|(f, _)| f.id.clone()),
                status,
                recorded_at: time,
            })
        }
    }
}
impl ClaimStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::VerifiedByFact => "VERIFIED",
            Self::Stale => "STALE",
            Self::Unverified => "UNVERIFIED",
            Self::Contradicted => "CONTRADICTED",
        }
    }
}
impl EvidenceFact {
    pub fn duration_label(&self) -> String {
        if self.duration_ms == 0 {
            String::new()
        } else {
            format!(" / {} ms", self.duration_ms)
        }
    }
    pub fn counts(&self) -> String {
        let n = |v: Option<u32>| v.map_or_else(|| "-".into(), |v| v.to_string());
        format!("{} passed / {} failed", n(self.passed), n(self.failed))
    }
}
