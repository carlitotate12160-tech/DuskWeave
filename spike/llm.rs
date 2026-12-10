//! One function: ask the LLM for the next Step, given the state so far.
//! Targets DeepSeek's deepseek-v4-pro over its /responses endpoint -- the
//! same protocol/model DuskWeave's own M1 inference profiles already use
//! (see src/m1_inference_profile.rs), since the plain DeepSeek chat-
//! completions endpoint genai would otherwise auto-resolve does not serve
//! this model. No tool-calling beyond a JSON response-format hint -- ugly on
//! purpose, this is a spike. The model is never told the scope rule results
//! or any finding in advance; it only sees objective + observations.

use crate::state::{State, Step};
use genai::Client;
use genai::adapter::AdapterKind;
use genai::chat::{ChatOptions, ChatRequest, ChatResponseFormat, JsonSpec, ReasoningEffort};
use genai::resolver::{AuthData, Endpoint};
use genai::{ModelIden, ModelSpec, ServiceTarget};

// The OpenAIResp adapter appends the terminal "responses" path segment
// itself; the endpoint handed to it must be the bare base URL (see
// src/m1_reasoning/sdk_transport.rs's `service_target`, which strips that
// same suffix before constructing its ServiceTarget the same way).
const DEEPSEEK_RESPONSES_BASE_ENDPOINT: &str = "https://api.deepseek.com/";

// Keep in sync with exec_port::ALLOWED_PORTS -- duplicated here only because
// this prompt is a plain const str, not worth a format! for one list.
const SYSTEM: &str = r#"You are an autonomous security-research agent inside a bounded,
authorized test spike against a single owner-controlled target. You may act ONLY on the
target named in the objective and its subdomains/IP. Reply with EXACTLY one JSON object
and nothing else (no markdown fences, no prose before or after) matching this shape:

{"action":"dns|http_get|http_probe|port_probe|tls_probe|subdomain_enum|conclude","target":"<host>","path":"<path, required for http_get/http_probe>","port":"<integer, required for port_probe>","record_type":"<A|MX|TXT, dns only, defaults to A>","rationale":"<why this step>","finding":"<required only if action=conclude>","evidence":"<required only if action=conclude: the exact request and response you are citing>"}

http_probe sends HEAD only (status/headers, no body) -- use it to cheaply check many
paths. http_get fetches the body too -- use it once a path looks worth reading in full.
port_probe opens a raw TCP connection to one port on target; allowed ports are exactly
21, 22, 25, 53, 80, 110, 143, 443, 465, 587, 993, 995, 3306, 3389, 8080, 8443 -- any other
port is rejected. tls_probe does a TLS handshake to target:443 and reports the server
certificate's subject/issuer/validity/SANs (no trust check -- it reports whatever
certificate the server sent, even if invalid). subdomain_enum tries a small fixed list of
common subdomain labels under target and reports which resolve -- use target as the bare
parent domain, not a guessed subdomain.

Pick exactly one next step based on the objective and the observations/rejections so far.
If your previous step was rejected (out of scope or invalid), pick a different, in-scope
step -- do not repeat it. If an attempted step failed or returned nothing useful, pick a
genuinely different path (different host, path, port or action), not a repeat or an empty
conclude. Only use action=conclude once you have a concrete finding backed by a raw
request/response you actually observed -- never invent one."#;

fn step_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": [
                "dns", "http_get", "http_probe", "port_probe", "tls_probe",
                "subdomain_enum", "conclude"
            ]},
            "target": {"type": "string"},
            "path": {"type": ["string", "null"]},
            "port": {"type": ["integer", "null"]},
            "record_type": {"type": ["string", "null"]},
            "rationale": {"type": "string"},
            "finding": {"type": ["string", "null"]},
            "evidence": {"type": ["string", "null"]}
        },
        "required": ["action", "target", "rationale"]
    })
}

pub async fn propose(
    client: &Client,
    model: &str,
    api_key: &str,
    state: &State,
) -> Result<Step, String> {
    // Headers add bulk without much reasoning value and genai enforces a
    // 16 KiB request-entity cap on the whole payload; drop them from what
    // the model sees (they stay in state/spike_report.json for evidence).
    let slim_observations: Vec<_> = state
        .observations
        .iter()
        .map(|o| {
            serde_json::json!({
                "iteration": o.iteration,
                "action": o.action,
                "target": o.target,
                "path": o.path,
                "ok": o.ok,
                "status": o.status,
                "body_truncated": o.body_truncated,
                "error": o.error,
            })
        })
        .collect();
    let context = serde_json::json!({
        "objective": state.objective,
        "observations": slim_observations,
        "rejections": state.rejections,
        "prior_steps": state.steps,
    });
    let user = serde_json::to_string(&context).map_err(|e| e.to_string())?;
    let req = ChatRequest::from_user(user).with_system(SYSTEM);
    let options = ChatOptions {
        reasoning_effort: Some(ReasoningEffort::Low),
        // deepseek-v4-pro spends a chunk of this on an internal reasoning
        // block before its final JSON message; 900 was too tight and
        // truncated the JSON mid-object on a live run. Generous on purpose.
        max_tokens: Some(3000),
        response_format: Some(ChatResponseFormat::JsonSpec(JsonSpec::new(
            "spike_step",
            step_schema(),
        ))),
        ..Default::default()
    };

    let target = ServiceTarget {
        endpoint: Endpoint::from_owned(DEEPSEEK_RESPONSES_BASE_ENDPOINT),
        auth: AuthData::from_single(api_key.to_string()),
        model: ModelIden::new(AdapterKind::OpenAIResp, model.to_string()),
    };

    let resp = client
        .exec_chat(ModelSpec::Target(target), req, Some(&options))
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
