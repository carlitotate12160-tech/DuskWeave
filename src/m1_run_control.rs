//! Same-host revocation and premise lifecycle control. Local files never confer authority.
use super::control_domain::m1_reasoning::transport_control::{Permit, ReportedGuard};
use super::control_domain::m1_run::RunRequest;
use super::control_domain::{Fail, Res};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, SyncSender, channel};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) mod premise;
pub(crate) mod storage;

#[allow(dead_code)] // This module is also included by the library's private control fixtures.
static REPORTER: OnceLock<SyncSender<ReportedGuard>> = OnceLock::new();

/// Only the fixed successor inference child installs this bounded output worker.
#[allow(dead_code)]
pub(crate) fn install_reporter() -> Res<()> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<ReportedGuard>(4);
    REPORTER.set(tx).map_err(|_| UNAVAILABLE)?;
    std::thread::Builder::new()
        .name("run_guard_reporter".into())
        .spawn(move || {
            for guard in rx {
                if writeln!(
                    std::io::stdout().lock(),
                    "m1_run_guard_v1 {}",
                    guard.as_str()
                )
                .is_err()
                {
                    return;
                }
            }
        })
        .map_err(|_| UNAVAILABLE)?;
    Ok(())
}
#[allow(dead_code)]
pub(crate) fn reporter() -> Option<SyncSender<ReportedGuard>> {
    REPORTER.get().cloned()
}
#[allow(dead_code)]
pub(crate) fn report_guard(guard: ReportedGuard) {
    super::control_domain::m1_reasoning::transport_control::report_guard(REPORTER.get(), guard);
}

const UNAVAILABLE: Fail = Fail::Config("run_control_unqualified");
const CONTROL_BOUND: Duration = Duration::from_millis(2000);

/// Closed launch hint: the parent marks provider decision children so the child
/// can arm preparation protection before its first database wait. It grants no
/// authority and is verified against the authoritatively claimed run/phase.
#[allow(dead_code)]
pub(crate) const PROVIDER_HINT: &str = "DW_M1_RUN_PROVIDER_DECISION";
/// Bounded readiness frame prefix on the fixed child's stdout pipe.
#[allow(dead_code)]
pub(crate) const READY_PREFIX: &str = "m1_run_ready_v1";
/// The single readiness frame binding the preallocated run UUID and exact phase.
#[allow(dead_code)]
pub(crate) fn ready_frame(run: Uuid, phase: &str) -> String {
    format!("{READY_PREFIX} {run} {phase}")
}
/// Fixed launch-to-readiness policy; instrumentation cannot widen it.
#[allow(dead_code)]
pub(crate) fn preparation_bound() -> Duration {
    Duration::from_millis(5000)
}
#[derive(Clone)]
pub(crate) struct Binding {
    root: PathBuf,
    run: Uuid,
    engagement: Uuid,
    campaign: Uuid,
    generation: u64,
    request_sha256: String,
}
#[allow(unused_imports)]
pub(crate) use premise::TerrainGuard;
#[cfg(unix)]
fn private_access(root: &Path, deadline: Instant) -> Res<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if Instant::now() >= deadline {
        return Err(UNAVAILABLE);
    }
    let metadata = fs::metadata(root).map_err(|_| UNAVAILABLE)?;
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(UNAVAILABLE);
    }
    let probe = write_probe(root)?;
    let owned = fs::metadata(&probe).map_err(|_| UNAVAILABLE)?.uid() == metadata.uid();
    fs::remove_file(probe).map_err(|_| UNAVAILABLE)?;
    owned.then_some(()).ok_or(UNAVAILABLE)
}
fn write_probe(root: &Path) -> Res<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| UNAVAILABLE)?
        .as_nanos();
    let probe = root.join(format!("qualification-{}-{stamp}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|_| UNAVAILABLE)?;
    Ok(probe)
}
#[cfg(windows)]
fn private_access(root: &Path, deadline: Instant) -> Res<()> {
    use std::process::{Command, Stdio};
    if Instant::now() >= deadline {
        return Err(UNAVAILABLE);
    }
    // Fixed read-only ACL query. No input is interpolated into script text.
    let script = "$ErrorActionPreference='Stop'; $a=Get-Acl -LiteralPath $env:DW_M1_RUN_CONTROL_ROOT; \
        $s=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
        if($a.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $s){exit 1}; \
        foreach($r in $a.Access){if($r.AccessControlType -eq 'Allow' -and \
        $r.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value -notin \
        @($s,'S-1-5-18','S-1-5-32-544')){exit 1}}; exit 0";
    let system = std::env::var_os("SystemRoot").ok_or(UNAVAILABLE)?;
    let child =
        Command::new(Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
            .env_clear()
            .env("SystemRoot", system)
            .env("DW_M1_RUN_CONTROL_ROOT", root)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
    wait_acl_probe(child, deadline)?;
    let probe = write_probe(root)?;
    fs::remove_file(probe).map_err(|_| UNAVAILABLE)
}
#[cfg(windows)]
fn wait_acl_probe(mut child: std::process::Child, deadline: Instant) -> Res<()> {
    let end = deadline.min(Instant::now() + Duration::from_millis(1500));
    loop {
        if let Some(status) = child.try_wait().map_err(|_| UNAVAILABLE)? {
            return status.success().then_some(()).ok_or(UNAVAILABLE);
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(UNAVAILABLE);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn qualify_root(root: &Path, deadline: Instant) -> Res<()> {
    storage::safe_root(root)?;
    private_access(root, deadline)
}
fn root_until(deadline: Instant) -> Res<PathBuf> {
    let root = PathBuf::from(std::env::var_os("DW_M1_RUN_CONTROL_ROOT").ok_or(UNAVAILABLE)?);
    qualify_root(&root, deadline)?;
    Ok(root)
}
fn run_marker(root: &Path, run: Uuid) -> PathBuf {
    root.join(format!("{run}.run-stop"))
}
fn campaign_marker(root: &Path, e: Uuid, c: Uuid) -> PathBuf {
    root.join(format!("{e}.{c}.campaign-stop"))
}
fn absent(path: &Path) -> Res<bool> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Ok(_) => Ok(false),
        Err(_) => Err(UNAVAILABLE),
    }
}
#[allow(dead_code)]
fn write_stop(path: &Path) -> Res<()> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(b"STOP\n").map_err(|_| UNAVAILABLE),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => Err(UNAVAILABLE),
    }
}
impl Binding {
    #[allow(dead_code)]
    pub(crate) fn initialize(q: &RunRequest) -> Res<Self> {
        let deadline = Instant::now() + CONTROL_BOUND;
        let root = root_until(deadline)?;
        Self::initialize_in_root(root, q, deadline)
    }
    #[allow(dead_code)]
    pub(crate) fn initialize_with_root(root: &Path, q: &RunRequest) -> Res<Self> {
        let deadline = Instant::now() + CONTROL_BOUND;
        qualify_root(root, deadline)?;
        Self::initialize_in_root(root.to_path_buf(), q, deadline)
    }
    #[allow(dead_code)]
    fn initialize_in_root(root: PathBuf, q: &RunRequest, deadline: Instant) -> Res<Self> {
        let request_sha256 = premise::request_sha256(q)?;
        let (run, engagement, campaign) = (
            q.run_id,
            q.context.mission.engagement_id.0,
            q.context.mission.campaign_id.0,
        );
        let lock = storage::lock_campaign(
            &root,
            &premise::lock_path(&root, engagement, campaign),
            deadline,
        )?;
        Self::check_stop_markers(&root, run, engagement, campaign)?;
        let generation =
            premise::bind_new_run(&root, engagement, campaign, run, &request_sha256, deadline)?;
        drop(lock);
        if Instant::now() >= deadline {
            return Err(UNAVAILABLE);
        }
        let binding = Self {
            root,
            run,
            engagement,
            campaign,
            generation,
            request_sha256,
        };
        binding.current()?;
        Ok(binding)
    }
    pub(crate) fn qualify(q: &RunRequest) -> Res<Self> {
        let deadline = Instant::now() + CONTROL_BOUND;
        let root = root_until(deadline)?;
        Self::load_in_root(root, q, deadline)
    }
    #[allow(dead_code)]
    pub(crate) fn qualify_with_root(root: &Path, q: &RunRequest) -> Res<Self> {
        let deadline = Instant::now() + CONTROL_BOUND;
        qualify_root(root, deadline)?;
        Self::load_in_root(root.to_path_buf(), q, deadline)
    }
    fn load_in_root(root: PathBuf, q: &RunRequest, deadline: Instant) -> Res<Self> {
        let request_sha256 = premise::request_sha256(q)?;
        let (run, engagement, campaign) = (
            q.run_id,
            q.context.mission.engagement_id.0,
            q.context.mission.campaign_id.0,
        );
        let baseline = premise::load_baseline(&root, engagement, campaign, run, &request_sha256)?;
        let binding = Self {
            root,
            run,
            engagement,
            campaign,
            generation: baseline.generation,
            request_sha256,
        };
        binding.current()?;
        if Instant::now() >= deadline {
            return Err(UNAVAILABLE);
        }
        Ok(binding)
    }
    fn check_stop_markers(root: &Path, run: Uuid, engagement: Uuid, campaign: Uuid) -> Res<()> {
        let clear = absent(&run_marker(root, run))?
            && absent(&campaign_marker(root, engagement, campaign))?;
        clear
            .then_some(())
            .ok_or(Fail::State("run_control_stopped"))
    }
    pub(crate) fn current(&self) -> Res<()> {
        storage::safe_root(&self.root)?;
        Self::check_stop_markers(&self.root, self.run, self.engagement, self.campaign)?;
        premise::verify_current(
            &self.root,
            self.engagement,
            self.campaign,
            self.run,
            self.generation,
            &self.request_sha256,
        )
    }
}

/// Bound caller waiting even if local storage stalls. Failure never skips the SQL stop attempt.
#[allow(dead_code)]
fn bounded_signal(work: impl FnOnce() -> Res<()> + Send + 'static) -> Res<()> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("run_local_stop".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|_| UNAVAILABLE)?;
    rx.recv_timeout(CONTROL_BOUND).map_err(|_| UNAVAILABLE)?
}
#[allow(dead_code)]
pub(crate) fn signal_run(run: Uuid) -> Res<()> {
    if std::env::var_os("DW_M1_RUN_CONTROL_ROOT").is_none() {
        return Ok(());
    }
    bounded_signal(move || {
        write_stop(&run_marker(
            &root_until(Instant::now() + CONTROL_BOUND)?,
            run,
        ))
    })
}
#[allow(dead_code)]
pub(crate) fn signal_campaign(e: Uuid, c: Uuid) -> Res<()> {
    if std::env::var_os("DW_M1_RUN_CONTROL_ROOT").is_none() {
        return Ok(());
    }
    bounded_signal(move || {
        write_stop(&campaign_marker(
            &root_until(Instant::now() + CONTROL_BOUND)?,
            e,
            c,
        ))
    })
}

/// The parent owns this pipe; unexpected data and EOF can only revoke.
pub(crate) fn read_parent(permit: Permit) -> Res<()> {
    std::thread::Builder::new()
        .name("run_parent_control".into())
        .spawn(move || {
            let mut byte = [0u8; 1];
            let _ = std::io::stdin().read(&mut byte);
            permit.stop();
        })
        .map_err(|_| UNAVAILABLE)?;
    Ok(())
}

pub(crate) struct Preparation(Sender<()>);
impl Preparation {
    pub(crate) fn start() -> Res<Self> {
        let (tx, rx) = channel();
        let end = Instant::now() + preparation_bound();
        std::thread::Builder::new()
            .name("run_inference_preparation".into())
            .spawn(move || {
                if matches!(
                    rx.recv_timeout(end.saturating_duration_since(Instant::now())),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    std::process::exit(124);
                }
            })
            .map_err(|_| UNAVAILABLE)?;
        Ok(Self(tx))
    }
}
impl Drop for Preparation {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
