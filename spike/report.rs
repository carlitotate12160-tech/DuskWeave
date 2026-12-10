//! Print a JSON log + a human summary. No persistence beyond one timestamped
//! file per run (so repeated runs don't clobber each other's evidence).

use crate::state::State;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn print(state: &State) {
    let adaptation_detected = detect_adaptation(state);

    let out = serde_json::json!({
        "objective": state.objective,
        "iterations_used": state.steps.len(),
        "observations": state.observations,
        "steps": state.steps,
        "rejections": state.rejections,
        "findings": state.findings,
        "adaptation_detected": adaptation_detected,
    });

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let path = format!("spike_report_{ts}.json");
    match serde_json::to_string_pretty(&out) {
        Ok(json) => {
            if let Err(e) = fs::write(&path, json) {
                eprintln!("[report] failed to write {path}: {e}");
            }
        }
        Err(e) => eprintln!("[report] failed to serialize report: {e}"),
    }

    println!("=== DuskWeave spike report ===");
    println!("Objective: {}", state.objective);
    println!("Iterations used: {}", state.steps.len());
    println!(
        "Rejections (out-of-scope / invalid steps): {}",
        state.rejections.len()
    );
    println!("Dead-end-then-different-path observed: {adaptation_detected}");
    if state.findings.is_empty() {
        println!(
            "Result: NO FINDING. Loop exhausted iterations, or concluded with no evidenced finding."
        );
    } else {
        for f in &state.findings {
            println!("--- finding (iteration {}) ---", f.iteration);
            println!("{}", f.finding);
            println!("evidence:\n{}", f.evidence);
        }
    }
    println!("Full raw JSON log: {path}");
}

/// A step is a dead end if it failed outright (ok == false), or it was an
/// HTTP step that reached the target but got a non-2xx status (3xx/4xx/5xx):
/// nothing useful came back either way. Non-HTTP actions (dns, port_probe,
/// tls_probe, subdomain_enum) have no status code and are never a dead end
/// on their own once they succeed. Adaptation = the step right after a dead
/// end targets a different host, path, or action than the dead-end step.
fn is_dead_end(o: &crate::state::Observation) -> bool {
    if !o.ok {
        return true;
    }
    matches!(o.action.as_str(), "http_get" | "http_probe")
        && !o.status.is_some_and(|s| (200..300).contains(&s))
}

fn detect_adaptation(state: &State) -> bool {
    for i in 1..state.observations.len() {
        let prev = &state.observations[i - 1];
        let cur = &state.observations[i];
        if is_dead_end(prev)
            && (cur.target != prev.target || cur.path != prev.path || cur.action != prev.action)
        {
            return true;
        }
    }
    false
}
