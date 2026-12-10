//! DuskWeave spike: entry point. Reads the objective, runs the
//! propose -> validate -> execute -> adapt loop for real against one
//! hardcoded, explicitly authorized target, prints a report.
//!
//! This file, and everything under spike/, is throwaway: it does not touch
//! src/m1_*, any seal, migration, authority/permit layer, session fence or
//! Sensitive<T> custody. Delete the whole spike/ directory any time.
mod exec;
mod llm;
mod report;
mod state;

use state::{Finding, State};
use std::env;

/// The one safety gate this spike has. Hardcoded on purpose: this spike is
/// not a general-purpose scanner and must refuse to run against anything
/// else, even if asked.
const SCOPE_HOST: &str = "niagamas.com";
const SCOPE_IP: &str = "206.189.93.100";
const MAX_ITERATIONS: usize = 12;

fn in_scope(target: &str) -> bool {
    let t = target.trim().trim_end_matches('.').to_lowercase();
    t == SCOPE_HOST || t == SCOPE_IP || t.ends_with(&format!(".{SCOPE_HOST}"))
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
    let model = env::var("SPIKE_MODEL").unwrap_or_else(|_| "deepseek-chat".to_string());

    let client = genai::Client::new().expect("spike: failed to build genai client");
    let mut state = State::new(objective);

    for iteration in 0..MAX_ITERATIONS {
        let step = match llm::propose(&client, &model, &state).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[iter {iteration}] propose_failed: {e}");
                state.rejections.push(format!("propose_failed: {e}"));
                continue;
            }
        };

        // Validate: the one gate that may reject a step and feed the
        // rejection back to the LLM on the next iteration.
        if !in_scope(&step.target) {
            eprintln!("[iter {iteration}] REJECTED out-of-scope target={}", step.target);
            state
                .rejections
                .push(format!("out_of_scope target={}", step.target));
            continue;
        }

        if step.action == "conclude" {
            match (step.finding.clone(), step.evidence.clone()) {
                (Some(finding), Some(evidence)) if !finding.trim().is_empty() && !evidence.trim().is_empty() => {
                    state.findings.push(Finding {
                        iteration,
                        finding,
                        evidence,
                    });
                    state.steps.push(step);
                    break;
                }
                _ => {
                    eprintln!("[iter {iteration}] REJECTED conclude without a finding + evidence");
                    state
                        .rejections
                        .push("conclude_missing_finding_or_evidence".to_string());
                    continue;
                }
            }
        }

        // Execute for real.
        let observation = match step.action.as_str() {
            "dns" => exec::run_dns(iteration, &step.target),
            "http_get" | "http_probe" => {
                exec::run_http(iteration, &step.action, &step.target, step.path.as_deref()).await
            }
            other => {
                eprintln!("[iter {iteration}] REJECTED unknown action: {other}");
                state.rejections.push(format!("unknown_action: {other}"));
                continue;
            }
        };

        eprintln!(
            "[iter {iteration}] action={} target={} ok={} status={:?}",
            observation.action, observation.target, observation.ok, observation.status
        );

        // Adapt: grow the state, nothing else.
        state.observations.push(observation);
        state.steps.push(step);
    }

    report::print(&state);
}
