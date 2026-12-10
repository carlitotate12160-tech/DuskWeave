//! Print a JSON log + a human summary. No persistence beyond one file.

use crate::state::State;
use std::fs;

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

    let path = "spike_report.json";
    match serde_json::to_string_pretty(&out) {
        Ok(json) => {
            if let Err(e) = fs::write(path, json) {
                eprintln!("[report] failed to write {path}: {e}");
            }
        }
        Err(e) => eprintln!("[report] failed to serialize report: {e}"),
    }

    println!("=== DuskWeave spike report ===");
    println!("Objective: {}", state.objective);
    println!("Iterations used: {}", state.steps.len());
    println!("Rejections (out-of-scope / invalid steps): {}", state.rejections.len());
    println!("Dead-end-then-different-path observed: {adaptation_detected}");
    if state.findings.is_empty() {
        println!("Result: NO FINDING. Loop exhausted iterations, or concluded with no evidenced finding.");
    } else {
        for f in &state.findings {
            println!("--- finding (iteration {}) ---", f.iteration);
            println!("{}", f.finding);
            println!("evidence:\n{}", f.evidence);
        }
    }
    println!("Full raw JSON log: {path}");
}

/// Adaptation = the step right after an observation that failed (ok == false)
/// targets a different host, path, or action than the failing one.
fn detect_adaptation(state: &State) -> bool {
    for i in 1..state.observations.len() {
        let prev = &state.observations[i - 1];
        let cur = &state.observations[i];
        if !prev.ok && (cur.target != prev.target || cur.path != prev.path || cur.action != prev.action) {
            return true;
        }
    }
    false
}
