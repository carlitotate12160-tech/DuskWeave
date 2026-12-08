//! Parent-owned preparation wait: the SQL lease heartbeat, cancellation and the
//! hand-off to the supervised phase owner. The worker holds no SQL connection.
use crate::m1_run_control::custody_probe::{PreparationScope, ProbeOwner};
use crate::m1_run_control::local_control_bound;
use crate::m1_run_supervision::{PhaseChild, PreparedPhase, prepare_phase};
use duskweave::m1_run::{RunPhase, RunRecord, RunRequest};
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::{Fail, Res};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

const RENEW_CADENCE: Duration = Duration::from_millis(400);
const POLL: Duration = Duration::from_millis(5);
/// Lifetime `execution.run_renew` grants. Counted from before the request is
/// sent, it never outlives the server's expiry.
const LEASE_LIFETIME: Duration = Duration::from_millis(2000);
const UNQUALIFIED: Fail = Fail::Config("run_control_unqualified");

pub(super) fn launch(
    store: &mut PgRunStore,
    run: &RunRecord,
    phase: RunPhase,
    deadline: Instant,
) -> Res<PhaseChild> {
    let r = run.request.run_id;
    // In memory only: never persisted or printed.
    let copy = serde_json::to_vec(&run.request).map_err(|_| Fail::Input("invalid_run_request"))?;
    supervise_start(&mut || store.renew(r), deadline, move |scope| {
        prepare_phase(&admitted_copy(&copy)?, phase, scope)
    })
}

/// Decodes the already admitted request. The external ingress cap does not
/// apply again to this canonical internal copy.
fn admitted_copy(bytes: &[u8]) -> Res<RunRequest> {
    let request: RunRequest =
        serde_json::from_slice(bytes).map_err(|_| Fail::Input("invalid_run_request"))?;
    request.validate()?;
    Ok(request)
}

/// Spawns only after preparation settled and the delivered phase passes the gate.
fn supervise_start(
    renew: &mut dyn FnMut() -> Res<()>,
    deadline: Instant,
    prepare: impl FnOnce(&PreparationScope) -> Res<PreparedPhase> + Send + 'static,
) -> Res<PhaseChild> {
    let prepared = await_preparation(renew, deadline, prepare)?;
    renew_and_spawn(renew, prepared, deadline)
}

/// Renews, then spawns only inside the phase deadline and the renewed lease.
fn renew_and_spawn(
    renew: &mut dyn FnMut() -> Res<()>,
    prepared: PreparedPhase,
    deadline: Instant,
) -> Res<PhaseChild> {
    let requested = Instant::now();
    renew()?;
    prepared.spawn(deadline, requested + LEASE_LIFETIME)
}

fn await_preparation(
    renew: &mut dyn FnMut() -> Res<()>,
    deadline: Instant,
    prepare: impl FnOnce(&PreparationScope) -> Res<PreparedPhase> + Send + 'static,
) -> Res<PreparedPhase> {
    let entered = Instant::now();
    if entered >= deadline {
        return Err(Fail::Unresolved("run_child_deadline"));
    }
    let until = deadline.min(entered + local_control_bound());
    renew()?;
    let (scope, mut probes) = PreparationScope::parent_owned(until);
    let (done, results) = channel();
    // Never joined: a worker stalled in local I/O owns no SQL, process or effect.
    std::thread::Builder::new()
        .name("run_phase_preparation".into())
        .spawn(move || {
            let _ = done.send(prepare(&scope));
        })
        .map_err(|_| UNQUALIFIED)?;
    let outcome = wait_prepared(renew, &mut probes, &results, until);
    // Closing the port stops late queries and reaps a live one on every path.
    probes.close().and(outcome)
}

fn wait_prepared(
    renew: &mut dyn FnMut() -> Res<()>,
    probes: &mut ProbeOwner,
    results: &Receiver<Res<PreparedPhase>>,
    until: Instant,
) -> Res<PreparedPhase> {
    let mut renewal = Instant::now() + RENEW_CADENCE;
    loop {
        renew_when_due(renew, &mut renewal, until)?;
        probes.service()?;
        match delivered(results, until)? {
            Some(result) => return accept(result, probes.settled(), until),
            None => std::thread::sleep(POLL),
        }
    }
}

/// No renewal starts once the preparation cutoff has passed.
fn renew_when_due(
    renew: &mut dyn FnMut() -> Res<()>,
    due: &mut Instant,
    until: Instant,
) -> Res<()> {
    let now = Instant::now();
    if now >= *due && now < until {
        renew()?;
        *due = Instant::now() + RENEW_CADENCE;
    }
    Ok(())
}

/// `None` while the worker may still deliver inside the bound.
fn delivered(
    results: &Receiver<Res<PreparedPhase>>,
    until: Instant,
) -> Res<Option<Res<PreparedPhase>>> {
    match results.try_recv() {
        Ok(result) => Ok(Some(result)),
        Err(TryRecvError::Disconnected) => Err(Fail::Store("run_preparation_unavailable")),
        Err(TryRecvError::Empty) if Instant::now() >= until => Err(UNQUALIFIED),
        Err(TryRecvError::Empty) => Ok(None),
    }
}

/// Late output, or output with a query still live, is discarded.
fn accept(result: Res<PreparedPhase>, settled: bool, until: Instant) -> Res<PreparedPhase> {
    if !settled || Instant::now() >= until {
        return Err(UNQUALIFIED);
    }
    result
}

#[cfg(test)]
#[path = "../../tests/support/m1_phase_startup.rs"]
mod tests;
