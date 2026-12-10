//! Spike state: a struct that grows by appending observations. No DB, no
//! durability, no relation to M1's CyberTerrain/FootholdGraph domain model.
//! Deleted alongside the rest of spike/ whenever the spike is done with.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Observation {
    pub iteration: usize,
    pub timestamp: String,
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub path: Option<String>,
    pub ok: bool,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_truncated: String,
    pub raw_request: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// One proposal from the LLM. `conclude` requires `finding` + `evidence`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub path: Option<String>,
    /// `port_probe` only: one TCP port from the allowed list.
    #[serde(default)]
    pub port: Option<u16>,
    /// `dns` only: "A" (default), "MX" or "TXT".
    #[serde(default)]
    pub record_type: Option<String>,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub finding: Option<String>,
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub iteration: usize,
    pub finding: String,
    pub evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct State {
    pub objective: String,
    pub observations: Vec<Observation>,
    pub steps: Vec<Step>,
    pub findings: Vec<Finding>,
    pub rejections: Vec<String>,
}

impl State {
    pub fn new(objective: impl Into<String>) -> Self {
        Self {
            objective: objective.into(),
            ..Default::default()
        }
    }
}
