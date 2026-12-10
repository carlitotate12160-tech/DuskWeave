//! One function: ask the LLM for the next Step, given the state so far.
//! No tool-calling, no schema enforcement beyond "parse this JSON" -- ugly on
//! purpose, this is a spike. The model is never told the scope rule results
//! or any finding in advance; it only sees objective + observations.

use crate::state::{State, Step};
use genai::Client;
use genai::chat::{ChatOptions, ChatRequest};

const SYSTEM: &str = r#"You are an autonomous security-research agent inside a bounded,
authorized test spike against a single owner-controlled target. You may act ONLY on the
target named in the objective and its subdomains/IP. Reply with EXACTLY one JSON object
and nothing else (no markdown fences, no prose before or after) matching this shape:

{"action":"dns|http_get|http_probe|conclude","target":"<host>","path":"<path, required for http_get/http_probe>","rationale":"<why this step>","finding":"<required only if action=conclude>","evidence":"<required only if action=conclude: the exact request and response you are citing>"}

Pick exactly one next step based on the objective and the observations/rejections so far.
If your previous step was rejected (out of scope or invalid), pick a different, in-scope
step -- do not repeat it. If an attempted step failed or returned nothing useful, pick a
genuinely different path (different host, path or action), not a repeat or an empty
conclude. Only use action=conclude once you have a concrete finding backed by a raw
request/response you actually observed -- never invent one."#;

pub async fn propose(client: &Client, model: &str, state: &State) -> Result<Step, String> {
    let context = serde_json::json!({
        "objective": state.objective,
        "observations": state.observations,
        "rejections": state.rejections,
        "prior_steps": state.steps,
    });
    let user = serde_json::to_string(&context).map_err(|e| e.to_string())?;
    let req = ChatRequest::from_user(user).with_system(SYSTEM);
    let options = ChatOptions {
        max_tokens: Some(900),
        ..Default::default()
    };

    let resp = client
        .exec_chat(model, req, Some(&options))
        .await
        .map_err(|e| format!("provider_error: {e}"))?;

    let text = resp.first_text().ok_or("empty_response")?;
    let cleaned = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();

    serde_json::from_str::<Step>(cleaned).map_err(|e| format!("bad_step_json ({e}): {cleaned}"))
}
