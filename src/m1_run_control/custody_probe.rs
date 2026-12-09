//! One preparation's local-control scope and the owned lifecycle of the fixed
//! custody query of the control root. The query grants no authority.
//! Only Windows starts a query process, so its driver exists only there; other
//! platforms check custody in-process and share the deadline and cancellation.
#[cfg(windows)]
use super::super::control_domain::Fail;
use super::super::control_domain::Res;
use super::{CONTROL_BOUND, UNAVAILABLE};
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel};
#[cfg(windows)]
use std::time::Duration;
use std::time::Instant;

#[cfg(windows)]
const QUERY_CEILING: Duration = Duration::from_millis(1500);
#[cfg(windows)]
const DISPOSAL_BOUND: Duration = Duration::from_millis(2000);
#[cfg(windows)]
const UNRESOLVED: Fail = Fail::Unresolved("run_control_probe_unresolved");

/// Absolute bound, cancellation and query owner shared by one preparation.
/// On Windows, without an owner port the calling thread runs the query itself.
pub(crate) struct PreparationScope {
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    #[cfg(windows)]
    owner: Option<Sender<ProbeRequest>>,
}

#[cfg(windows)]
pub(crate) struct ProbeRequest {
    root: PathBuf,
    reply: SyncSender<Res<()>>,
}

impl PreparationScope {
    pub(crate) fn until(deadline: Instant) -> Self {
        Self {
            deadline,
            cancelled: Arc::default(),
            #[cfg(windows)]
            owner: None,
        }
    }
    #[allow(dead_code)]
    pub(crate) fn bounded() -> Self {
        Self::until(Instant::now() + CONTROL_BOUND)
    }
    /// A scope the returned owner can cancel; on Windows the owner also starts,
    /// polls and reaps its custody queries.
    #[allow(dead_code)]
    pub(crate) fn parent_owned(deadline: Instant) -> (Self, ProbeOwner) {
        #[cfg(windows)]
        let (port, requests) = channel();
        let scope = Self {
            deadline,
            cancelled: Arc::default(),
            #[cfg(windows)]
            owner: Some(port),
        };
        let owner = ProbeOwner {
            cancelled: Arc::clone(&scope.cancelled),
            #[cfg(windows)]
            requests,
            #[cfg(windows)]
            deadline,
            #[cfg(windows)]
            live: None,
        };
        (scope, owner)
    }
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Cooperative stop between blocking steps.
    pub(crate) fn check(&self) -> Res<()> {
        let open = !self.cancelled.load(Ordering::SeqCst) && Instant::now() < self.deadline;
        open.then_some(()).ok_or(UNAVAILABLE)
    }
    #[cfg(windows)]
    pub(super) fn query_custody(&self, root: &Path) -> Res<()> {
        self.check()?;
        let Some(port) = &self.owner else {
            return run_here(root, self.deadline);
        };
        let (reply, outcome) = std::sync::mpsc::sync_channel(1);
        let request = ProbeRequest {
            root: root.to_path_buf(),
            reply,
        };
        port.send(request).map_err(|_| UNAVAILABLE)?;
        outcome.recv().map_err(|_| UNAVAILABLE)?
    }
}

/// Parent-side port: at most one live query, never a blocking wait.
#[allow(dead_code)]
pub(crate) struct ProbeOwner {
    cancelled: Arc<AtomicBool>,
    #[cfg(windows)]
    requests: Receiver<ProbeRequest>,
    #[cfg(windows)]
    deadline: Instant,
    #[cfg(windows)]
    live: Option<(OwnedProbe, SyncSender<Res<()>>)>,
}

#[cfg(windows)]
#[allow(dead_code)]
impl ProbeOwner {
    /// Advance the live query, or accept the next request while still open.
    pub(crate) fn service(&mut self) -> Res<()> {
        if self.live.is_some() {
            return self.advance();
        }
        let Ok(request) = self.requests.try_recv() else {
            return Ok(());
        };
        match OwnedProbe::start(&request.root, self.deadline) {
            Ok(probe) => self.live = Some((probe, request.reply)),
            Err(error) => {
                let _ = request.reply.send(Err(error));
            }
        }
        Ok(())
    }
    fn advance(&mut self) -> Res<()> {
        let Some(outcome) = self.live.as_mut().and_then(|(probe, _)| probe.poll()) else {
            return Ok(());
        };
        if let Some((_, reply)) = self.live.take() {
            let _ = reply.send(outcome);
        }
        match outcome {
            Err(UNRESOLVED) => Err(UNRESOLVED),
            _ => Ok(()),
        }
    }
    pub(crate) fn settled(&self) -> bool {
        self.live.is_none()
    }
    /// Refuse later requests, then stop and reap any live query before returning.
    pub(crate) fn close(self) -> Res<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        drop(self.requests);
        match self.live {
            Some((mut probe, _reply)) => probe.dispose(),
            None => Ok(()),
        }
    }
}

/// No query exists here: closing only cancels the shared scope.
#[cfg(not(windows))]
#[allow(dead_code)]
impl ProbeOwner {
    pub(crate) fn service(&mut self) -> Res<()> {
        Ok(())
    }
    pub(crate) fn settled(&self) -> bool {
        true
    }
    pub(crate) fn close(self) -> Res<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(windows)]
struct OwnedProbe {
    child: Child,
    end: Instant,
    reaped: bool,
    abandoned: bool,
}

#[cfg(windows)]
impl OwnedProbe {
    fn start(root: &Path, deadline: Instant) -> Res<Self> {
        if Instant::now() >= deadline {
            return Err(UNAVAILABLE);
        }
        let child = custody_command(root)?.spawn().map_err(|_| UNAVAILABLE)?;
        #[cfg(test)]
        {
            witness::started(child.id());
        }
        Ok(Self {
            child,
            end: deadline.min(Instant::now() + QUERY_CEILING),
            reaped: false,
            abandoned: false,
        })
    }
    fn exited(&mut self) -> Option<bool> {
        #[cfg(test)]
        {
            if witness::withheld() {
                return None;
            }
        }
        let status = self.child.try_wait().ok().flatten()?;
        self.reaped = true;
        #[cfg(test)]
        {
            witness::reaped(self.child.id());
        }
        Some(status.success())
    }
    fn poll(&mut self) -> Option<Res<()>> {
        if let Some(success) = self.exited() {
            return Some(success.then_some(()).ok_or(UNAVAILABLE));
        }
        if Instant::now() < self.end {
            return None;
        }
        Some(self.dispose().and(Err(UNAVAILABLE)))
    }
    /// One bounded cleanup wait; unconfirmed disposal stays unresolved.
    fn dispose(&mut self) -> Res<()> {
        if self.reaped {
            return Ok(());
        }
        if self.abandoned {
            return Err(UNRESOLVED);
        }
        let _ = self.child.kill();
        let end = Instant::now() + DISPOSAL_BOUND;
        while self.exited().is_none() {
            if Instant::now() >= end {
                self.abandoned = true;
                return Err(UNRESOLVED);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for OwnedProbe {
    fn drop(&mut self) {
        let _ = self.dispose();
    }
}

#[cfg(windows)]
fn run_here(root: &Path, deadline: Instant) -> Res<()> {
    let mut probe = OwnedProbe::start(root, deadline)?;
    loop {
        if let Some(outcome) = probe.poll() {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fixed read-only ACL query. No input is interpolated into script text.
#[cfg(windows)]
fn custody_command(root: &Path) -> Res<Command> {
    use std::process::Stdio;
    let script = "$ErrorActionPreference='Stop'; $a=Get-Acl -LiteralPath $env:DW_M1_RUN_CONTROL_ROOT; \
        $s=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
        if($a.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $s){exit 1}; \
        foreach($r in $a.Access){if($r.AccessControlType -eq 'Allow' -and \
        $r.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value -notin \
        @($s,'S-1-5-18','S-1-5-32-544')){exit 1}}; exit 0";
    #[cfg(test)]
    let script: &str = &witness::lingered(script);
    let system = std::env::var_os("SystemRoot").ok_or(UNAVAILABLE)?;
    let mut command =
        Command::new(Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe"));
    command
        .env_clear()
        .env("SystemRoot", system)
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// Per-thread record of query processes, so tests can prove which thread owned them.
#[cfg(all(test, windows))]
pub(crate) mod witness {
    use std::cell::{Cell, RefCell};
    thread_local! {
        static LOG: RefCell<Vec<(u32, bool)>> = const { RefCell::new(Vec::new()) };
        static WITHHELD: Cell<bool> = const { Cell::new(false) };
        static LINGER: Cell<bool> = const { Cell::new(false) };
    }
    /// Keep queries the calling thread starts running after their custody check.
    #[allow(dead_code)]
    pub(crate) fn linger(on: bool) {
        LINGER.set(on);
    }
    #[allow(dead_code)]
    pub(super) fn lingered(script: &str) -> String {
        let stay = if LINGER.get() {
            "Start-Sleep -Seconds 30; exit 0"
        } else {
            "exit 0"
        };
        script.replace("; exit 0", &format!("; {stay}"))
    }
    /// Hide query exit from the calling thread, so a query stays live until released.
    #[allow(dead_code)]
    pub(crate) fn withhold_exit(on: bool) {
        WITHHELD.set(on);
    }
    pub(super) fn withheld() -> bool {
        WITHHELD.get()
    }
    pub(super) fn started(pid: u32) {
        LOG.with_borrow_mut(|log| log.push((pid, false)));
    }
    pub(super) fn reaped(pid: u32) {
        LOG.with_borrow_mut(|log| {
            log.iter_mut()
                .filter(|entry| entry.0 == pid)
                .for_each(|entry| entry.1 = true);
        });
    }
    /// `(pid, reaped)` for every query started by the calling thread.
    #[allow(dead_code)]
    pub(crate) fn log() -> Vec<(u32, bool)> {
        LOG.with_borrow(Clone::clone)
    }
}
