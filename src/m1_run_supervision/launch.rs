//! Unspawned phase preparation, the physical spawn gate and bounded phase deadlines.
use super::{PhaseChild, monitor_control, monitor_readiness};
use crate::m1_run_control::custody_probe::PreparationScope;
use crate::m1_run_control::{Binding, PROVIDER_HINT, preparation_bound, ready_frame};
use duskweave::m1_inference_profile::{Backend, Timing, lookup};
#[cfg(test)]
use duskweave::m1_run::RunRecord;
use duskweave::m1_run::{RunPhase, RunRequest};
use duskweave::{Fail, Res};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A qualified but unspawned fixed phase command. Holding it starts no process.
pub(crate) struct PreparedPhase {
    command: Command,
    control: Option<Binding>,
    readiness: Option<String>,
    timing: Option<&'static Timing>,
}

/// Local preparation only: no SQL, subprocess phase or effect. Only the first
/// decision of a supervised run creates its baseline; everything else loads.
pub(crate) fn prepare_phase(
    request: &RunRequest,
    phase: RunPhase,
    scope: &PreparationScope,
) -> Res<PreparedPhase> {
    let creates = phase == RunPhase::DecisionOne && request.supervised_inference();
    let created = creates
        .then(|| Binding::initialize_within(request, scope))
        .transpose()?;
    assemble(request, phase, created, scope)
}

fn spawn_gate(now: Instant, deadline: Instant, lease_until: Instant) -> Res<()> {
    if now >= deadline {
        return Err(Fail::Unresolved("run_child_deadline"));
    }
    (now < lease_until)
        .then_some(())
        .ok_or(Fail::State("run_stopped"))
}

impl PreparedPhase {
    /// Last gate before a process exists: the original phase deadline and the
    /// renewed lease. Supervision keeps the phase deadline.
    pub(crate) fn spawn(mut self, deadline: Instant, lease_until: Instant) -> Res<PhaseChild> {
        let launched = Instant::now();
        spawn_gate(launched, deadline, lease_until)?;
        let prepared_by = launched + preparation_bound();
        let mut spawned = self
            .command
            .spawn()
            .map_err(|_| Fail::Store("run_child_start_unknown"))?;
        let pipe = self.readiness.as_ref().and_then(|_| spawned.stdout.take());
        let mut owned = PhaseChild::supervise(spawned, deadline)?;
        owned.launched = launched;
        owned.timing = self.timing;
        owned.arm_guards(
            self.control,
            self.readiness.zip(pipe),
            prepared_by,
            deadline,
        )?;
        Ok(owned)
    }
    /// Owner-local observable command for spawn-gate tests.
    #[cfg(test)]
    pub(crate) fn observable(command: Command) -> Self {
        Self {
            command,
            control: None,
            readiness: None,
            timing: None,
        }
    }
}

impl PhaseChild {
    pub(super) fn arm_guards(
        &mut self,
        control: Option<Binding>,
        ready: Option<(String, ChildStdout)>,
        prepared_by: Instant,
        deadline: Instant,
    ) -> Res<()> {
        if let Some(binding) = control {
            monitor_control(
                Arc::clone(&self.child),
                binding,
                deadline,
                Arc::clone(&self.observation),
            )?;
        }
        if let Some((expected, pipe)) = ready {
            self.readiness_required = true;
            self.terminal = Some(monitor_readiness(
                Arc::clone(&self.child),
                pipe,
                expected,
                prepared_by,
                deadline,
                Arc::clone(&self.observation),
            )?);
        }
        Ok(())
    }
}

/// A baseline this preparation just created is not qualified a second time.
fn ready_control(
    request: &RunRequest,
    phase: RunPhase,
    created: Option<Binding>,
    scope: &PreparationScope,
) -> Res<(Option<Binding>, Option<String>)> {
    if !request.supervised_inference() {
        return Ok((None, None));
    }
    let control = match created {
        Some(binding) => Some(binding),
        None => Some(Binding::qualify_within(request, scope)?),
    };
    let readiness = phase
        .is_decision()
        .then(|| ready_frame(request.run_id, phase.name()));
    Ok((control, readiness))
}

/// The final blocking local check precedes delivery to the parent.
fn final_check(control: Option<&Binding>, scope: &PreparationScope) -> Res<()> {
    if let Some(binding) = control {
        binding.current()?;
    }
    scope.check()
}

fn assemble(
    request: &RunRequest,
    phase: RunPhase,
    created: Option<Binding>,
    scope: &PreparationScope,
) -> Res<PreparedPhase> {
    request.validate()?;
    scope.check()?;
    let (control, readiness) = ready_control(request, phase, created, scope)?;
    let command = phase_arguments(request, phase)?;
    final_check(control.as_ref(), scope)?;
    Ok(PreparedPhase {
        command,
        control,
        readiness,
        timing: request.timing_profile()?,
    })
}

fn phase_arguments(request: &RunRequest, phase: RunPhase) -> Res<Command> {
    let mut command =
        Command::new(std::env::current_exe().map_err(|_| Fail::Config("run_binary_unavailable"))?);
    command
        .env_clear()
        .arg("m1-run-phase")
        .arg("--run")
        .arg(request.run_id.to_string())
        .arg("--phase")
        .arg(phase.name())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    install_launch_environment(&mut command, request)?;
    if request.supervised_inference() {
        provider_environment(&mut command, phase, request)?;
    }
    Ok(command)
}

/// Whitebox view of load-only preparation.
#[cfg(all(test, unix))]
pub(super) fn phase_command(
    run: &RunRecord,
    phase: RunPhase,
) -> Res<(Command, Option<Binding>, Option<String>)> {
    assemble(&run.request, phase, None, &PreparationScope::bounded())
        .map(|p| (p.command, p.control, p.readiness))
}

#[cfg(test)]
pub(super) fn install_provider_environment(
    c: &mut Command,
    phase: RunPhase,
    run: &RunRecord,
) -> Res<()> {
    provider_environment(c, phase, &run.request)
}

fn provider_environment(c: &mut Command, phase: RunPhase, request: &RunRequest) -> Res<()> {
    if let Some(root) = std::env::var_os("DW_M1_RUN_CONTROL_ROOT") {
        c.env("DW_M1_RUN_CONTROL_ROOT", root);
    }
    c.env_remove("DEEPSEEK_API_KEY");
    c.env_remove("DEEPSEEK_API_KEY_FILE");
    if !phase.is_decision() {
        return Ok(());
    }
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env(PROVIDER_HINT, "1");
    install_decision_credential(c, request)
}

fn install_decision_credential(c: &mut Command, request: &RunRequest) -> Res<()> {
    let Some(name) = request.inference_profile.as_deref() else {
        if let Some(key) = std::env::var_os("DEEPSEEK_API_KEY") {
            c.env("DEEPSEEK_API_KEY", key);
        }
        return Ok(());
    };
    let Ok(profile) = lookup(name) else {
        return Ok(());
    };
    let Some(env_var) = profile.connection.credential_environment else {
        return Ok(());
    };
    if profile.backend == Backend::Genai {
        return install_sdk_credential(c, env_var);
    }
    if let Some(key) = std::env::var_os(env_var) {
        c.env(env_var, key);
    }
    Ok(())
}

fn install_sdk_credential(c: &mut Command, env_var: &str) -> Res<()> {
    match (
        std::env::var_os("DEEPSEEK_API_KEY_FILE"),
        std::env::var_os(env_var),
    ) {
        (Some(_), Some(_)) => Err(Fail::Config("live_key_invalid")),
        (Some(selector), None) => {
            c.env("DEEPSEEK_API_KEY_FILE", selector);
            Ok(())
        }
        (None, Some(key)) => {
            c.env(env_var, key);
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

fn install_launch_environment(c: &mut Command, request: &RunRequest) -> Res<()> {
    if let Some(timing) = request.timing_profile()? {
        c.args(["--timing-profile", timing.name]);
    }
    // Base owner allowlist; selected inference key/control are added separately, never PATH/proxies/flags.
    for key in [
        "DW_DATABASE_CONFIG_MODE",
        "DW_DATABASE_URL",
        "DW_DATABASE_URL_FILE",
        "DW_INFERENCE_BROKER_DATABASE_URL",
        "DW_INFERENCE_BROKER_DATABASE_URL_FILE",
        "DW_COGNITION_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL_FILE",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL_FILE",
        "DW_TERRAIN_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL_FILE",
        "SystemRoot",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            c.env(key, value);
        }
    }
    Ok(())
}

pub(super) fn phase_deadline(run: Instant, phase: RunPhase) -> Instant {
    let ceiling = if phase.is_acquisition() { 60000 } else { 50000 };
    run.min(Instant::now() + Duration::from_millis(ceiling))
}

pub(crate) fn selected_phase_deadline(
    run: Instant,
    phase: RunPhase,
    timing: Option<&Timing>,
) -> Instant {
    if let Some(t) = timing
        && phase.is_decision()
    {
        return run.min(Instant::now() + Duration::from_millis(t.phase_ms));
    }
    phase_deadline(run, phase)
}

#[cfg(test)]
#[path = "../../tests/support/m1_provider_key_launch.rs"]
mod provider_key_tests;
