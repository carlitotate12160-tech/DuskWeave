//! DuskWeave spike: entry point. Reads the objective, runs the
//! propose -> validate -> execute -> adapt loop for real against one
//! hardcoded, explicitly authorized target, prints a report.
//!
//! This file, and everything under spike/, is throwaway: it does not touch
//! src/m1_*, any seal, migration, authority/permit layer, session fence or
//! Sensitive<T> custody. Delete the whole spike/ directory any time.
mod exec;
mod exec_dns;
mod exec_port;
mod exec_subdomain;
mod exec_tls;
mod llm;
mod report;
mod state;

use state::{Finding, State, Step};
use std::env;

/// The one safety gate this spike has. Hardcoded on purpose: this spike is
/// not a general-purpose scanner and must refuse to run against anything
/// else, even if asked.
const SCOPE_HOST: &str = "niagamas.com";
const SCOPE_IP: &str = "206.189.93.100";
const MAX_ITERATIONS: usize = 18;

fn in_scope(target: &str) -> bool {
    let t = target.trim().trim_end_matches('.').to_lowercase();
    t == SCOPE_HOST || t == SCOPE_IP || t.ends_with(&format!(".{SCOPE_HOST}"))
}

/// Validate a step before execution. Scope applies to every action;
/// `port_probe`/`dns` additionally validate their extra field.
fn validate_step(step: &Step) -> Result<(), String> {
    if !in_scope(&step.target) {
        return Err(format!("out_of_scope target={}", step.target));
    }
    match step.action.as_str() {
        "port_probe" => validate_port(step),
        "dns" => validate_dns_record_type(step),
        _ => Ok(()),
    }
}

fn validate_port(step: &Step) -> Result<(), String> {
    match step.port {
        Some(p) if exec_port::port_allowed(p) => Ok(()),
        Some(p) => Err(format!("port_not_allowed: {p}")),
        None => Err("port_probe_missing_port".to_string()),
    }
}

fn validate_dns_record_type(step: &Step) -> Result<(), String> {
    match step.record_type.as_deref() {
        None | Some("A") | Some("a") => Ok(()),
        Some(rt) if exec_dns::record_type_supported(rt) => Ok(()),
        Some(rt) => Err(format!("unsupported_record_type: {rt}")),
    }
}

/// Try to admit a `conclude` step. Returns the Finding on success, or a
/// rejection reason on failure (empty/missing finding or evidence).
fn admit_conclusion(step: &Step, iteration: usize) -> Result<Finding, &'static str> {
    let finding = step.finding.as_deref().unwrap_or_default().trim();
    let evidence = step.evidence.as_deref().unwrap_or_default().trim();
    if finding.is_empty() || evidence.is_empty() {
        return Err("conclude_missing_finding_or_evidence");
    }
    Ok(Finding {
        iteration,
        finding: finding.to_string(),
        evidence: evidence.to_string(),
    })
}

/// Execute one validated step. Returns `None` for an unrecognized action (a
/// reject, not an execution).
async fn execute(iteration: usize, step: &Step) -> Option<state::Observation> {
    match step.action.as_str() {
        "dns" => Some(execute_dns(iteration, step).await),
        "http_get" | "http_probe" => {
            Some(exec::run_http(iteration, &step.action, &step.target, step.path.as_deref()).await)
        }
        "port_probe" => step
            .port
            .map(|p| exec_port::run_port_probe(iteration, &step.target, p)),
        "tls_probe" => Some(exec_tls::run_tls_probe(iteration, &step.target)),
        "subdomain_enum" => Some(exec_subdomain::run_subdomain_enum(iteration, &step.target)),
        _ => None,
    }
}

async fn execute_dns(iteration: usize, step: &Step) -> state::Observation {
    match step.record_type.as_deref() {
        None | Some("A") | Some("a") => exec::run_dns(iteration, &step.target),
        Some(rt) => exec_dns::run_dns_record(iteration, &step.target, rt).await,
    }
}

/// Run one loop iteration. Returns `true` when the loop should stop
/// (a conclusion was admitted).
async fn run_iteration(
    client: &genai::Client,
    model: &str,
    api_key: &str,
    iteration: usize,
    state: &mut State,
) -> bool {
    let step = match llm::propose(client, model, api_key, state).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[iter {iteration}] propose_failed: {e}");
            state.rejections.push(format!("propose_failed: {e}"));
            return false;
        }
    };

    // Validate: the one gate that may reject a step and feed the rejection
    // back to the LLM on the next iteration.
    if let Err(reason) = validate_step(&step) {
        eprintln!("[iter {iteration}] REJECTED {reason}");
        state.rejections.push(reason);
        return false;
    }

    if step.action == "conclude" {
        return match admit_conclusion(&step, iteration) {
            Ok(finding) => {
                state.findings.push(finding);
                state.steps.push(step);
                true
            }
            Err(reason) => {
                eprintln!("[iter {iteration}] REJECTED conclude: {reason}");
                state.rejections.push(reason.to_string());
                false
            }
        };
    }

    // Execute for real, then adapt: grow the state, nothing else.
    let Some(observation) = execute(iteration, &step).await else {
        eprintln!(
            "[iter {iteration}] REJECTED unknown action: {}",
            step.action
        );
        state
            .rejections
            .push(format!("unknown_action: {}", step.action));
        return false;
    };

    eprintln!(
        "[iter {iteration}] action={} target={} ok={} status={:?}",
        observation.action, observation.target, observation.ok, observation.status
    );
    state.observations.push(observation);
    state.steps.push(step);
    false
}

/// Read `DEEPSEEK_API_KEY` from the environment, or exit(1) with a clear
/// message. No fallback, no default: the spec requires the credential to
/// live only in an env var the caller sets.
fn required_deepseek_key() -> String {
    match env::var("DEEPSEEK_API_KEY") {
        Ok(k) if !k.trim().is_empty() => k,
        _ => {
            eprintln!("spike: DEEPSEEK_API_KEY is not set. Exiting.");
            std::process::exit(1);
        }
    }
}

fn required_genai_client() -> genai::Client {
    match genai::Client::new() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("spike: failed to build genai client: {e}");
            std::process::exit(1);
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Single hardcoded scope check, before anything else runs.
    let requested_target = env::args().nth(1).unwrap_or_else(|| SCOPE_HOST.to_string());
    if !in_scope(&requested_target) {
        eprintln!(
            "OUT_OF_SCOPE: this spike only runs against {SCOPE_HOST} / {SCOPE_IP}. \
             Got: {requested_target}. Exiting."
        );
        std::process::exit(1);
    }

    let objective = env::var("SPIKE_OBJECTIVE").unwrap_or_else(|_| {
        "find a web entry point on niagamas.com and prove one concrete weakness".to_string()
    });
    let model = env::var("SPIKE_MODEL").unwrap_or_else(|_| "deepseek-v4-pro".to_string());
    let api_key = required_deepseek_key();
    let client = required_genai_client();
    let mut state = State::new(objective);

    for iteration in 0..MAX_ITERATIONS {
        if run_iteration(&client, &model, &api_key, iteration, &mut state).await {
            break;
        }
    }

    report::print(&state);
}
