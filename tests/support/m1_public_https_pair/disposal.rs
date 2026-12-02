//! Cohesive `PairContainer` exit observation, confirmed removal, and bounded Drop fallback.
use super::{PairContainer, docker_run};
use crate::public_process::{kill_and_reap, wait_child};
use std::process::{Child, ExitStatus};
use std::time::Duration;

pub(crate) type RemoveHook = Box<dyn FnMut(&str) -> bool + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FinishOutcome {
    pub exit: ExitStatus,
    pub removed: bool,
}

impl FinishOutcome {
    pub(crate) fn succeeded_and_removed(self) -> bool {
        self.exit.success() && self.removed
    }

    pub(crate) fn rejected_and_removed(self) -> bool {
        !self.exit.success() && self.removed
    }
}

pub(crate) fn is_observed_rejection_and_removed(res: &Result<FinishOutcome, String>) -> bool {
    matches!(res, Ok(out) if out.rejected_and_removed())
}

impl PairContainer {
    pub(crate) fn for_lifecycle_test(
        name: &str,
        container_id: &str,
        mut child: Child,
        wait_timeout: Duration,
        remove_hook: impl FnMut(&str) -> bool + Send + 'static,
    ) -> Self {
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        Self {
            name: name.into(),
            container_id: container_id.into(),
            image_id: "sha256:test".into(),
            user: "65532:65532".into(),
            network_mode: "none".into(),
            child: Some(child),
            stdin,
            stdout,
            observed_exit: None,
            cleaned: false,
            wait_timeout,
            remove_hook: Some(Box::new(remove_hook)),
        }
    }

    pub(crate) fn is_running(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    pub(crate) fn is_cleaned(&self) -> bool {
        self.cleaned
    }

    pub(crate) fn observed_exit(&self) -> Option<ExitStatus> {
        self.observed_exit
    }

    fn remove_container(&mut self) -> bool {
        if self.cleaned {
            return true;
        }
        let removed = if let Some(hook) = self.remove_hook.as_mut() {
            hook(&self.name)
        } else {
            let _ = docker_run(&["rm", "-f", &self.name], None, &self.name);
            let f = format!("name=^{}$", self.name);
            docker_run(&["ps", "-aq", "--filter", &f], None, "check-rm")
                .is_ok_and(|out| out.trim().is_empty())
        };
        if removed {
            self.cleaned = true;
        }
        self.cleaned
    }

    fn observe_exit(&mut self) -> Result<ExitStatus, String> {
        if let Some(status) = self.observed_exit {
            return Ok(status);
        }
        let wait_timeout = self.wait_timeout;
        let mut child = self
            .child
            .take()
            .ok_or_else(|| format!("{} missing child handle", self.name))?;
        let status = wait_child(&mut child, &self.name, wait_timeout)?;
        self.observed_exit = Some(status);
        Ok(status)
    }

    pub(crate) fn finish_and_remove(&mut self) -> Result<FinishOutcome, String> {
        drop(self.stdin.take());
        let exit = self.observe_exit()?;
        let removed = self.remove_container();
        Ok(FinishOutcome { exit, removed })
    }

    pub(crate) fn kill_and_remove(&mut self) -> bool {
        drop(self.stdin.take());
        drop(self.stdout.take());
        if let Some(mut c) = self.child.take() {
            kill_and_reap(&mut c);
        }
        self.remove_container()
    }
}

impl Drop for PairContainer {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.kill_and_remove();
        }
    }
}
