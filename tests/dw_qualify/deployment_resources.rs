//! Exclusive fixture temp roots, owned OCI images, and PG receipt ledger registration.

#[path = "deployment_resources/acquisition_guard.rs"]
mod acquisition_guard;
#[path = "deployment_resources/pg.rs"]
mod pg;
pub(super) use acquisition_guard::run_unknown_fault_case;

use super::super::input::os_random_hex;
pub(super) use pg::{
    OwnedPgFixture, OwnedRoleRecord, PgFixtureLedger, attach_pg_observer, run_psql_admin_strict,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) struct OwnedTempDir {
    path: PathBuf,
    owned: bool,
}

impl OwnedTempDir {
    pub(super) fn new(tag: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), tag)
    }

    pub(super) fn new_in(base: &Path, tag: &str) -> Self {
        for _ in 0..32 {
            let rand = os_random_hex(6).expect("random dir suffix");
            let candidate = base.join(format!("dw_pdc_fix1_{tag}_{}_{rand}", std::process::id()));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    let guard = Self {
                        path: candidate,
                        owned: true,
                    };
                    fs::set_permissions(&guard.path, fs::Permissions::from_mode(0o755))
                        .expect("chmod exclusive temp dir");
                    return guard;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("exclusive create_dir {} failed: {e}", candidate.display()),
            }
        }
        panic!("exhausted exclusive temp dir creation for {tag}");
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        if self.owned {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum ImageDisposalState {
    Owned,
    Disposed,
    Failed(String),
}

pub(super) struct OwnedDockerImage {
    pub repo_tag: String,
    pub digest: String,
    expected_digest: Option<String>,
    state: ImageDisposalState,
}

impl OwnedDockerImage {
    pub(super) fn new_loaded(repo_tag: String) -> Self {
        Self {
            repo_tag,
            digest: String::new(),
            expected_digest: None,
            state: ImageDisposalState::Owned,
        }
    }

    pub(super) fn set_verified_digest(&mut self, digest: String) {
        self.digest = digest.clone();
        self.expected_digest = Some(digest);
    }

    fn verify_image_identity(&self) -> Result<(), String> {
        let out = Command::new("/usr/bin/docker")
            .args([
                "image",
                "inspect",
                "--format",
                "{{.Id}}|{{json .RepoTags}}",
                &self.repo_tag,
            ])
            .output()
            .map_err(|e| format!("docker_image_inspect_spawn_failed:{e}"))?;
        if !out.status.success() {
            return Err(format!("docker_image_inspect_failed:{}", self.repo_tag));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let Some((id, tags_json)) = text.trim().split_once('|') else {
            return Err(format!("docker_image_inspect_malformed:{}", self.repo_tag));
        };
        let tags: Vec<String> = serde_json::from_str(tags_json)
            .map_err(|_| format!("docker_image_tags_malformed:{}", self.repo_tag))?;
        if !tags.iter().any(|t| t == &self.repo_tag) {
            return Err(format!("docker_image_tag_mismatch:{}", self.repo_tag));
        }
        if let Some(exp) = self.expected_digest.as_deref()
            && id != exp
        {
            return Err(format!(
                "docker_image_digest_mismatch:{}:expected={exp}:actual={id}",
                self.repo_tag
            ));
        }
        Ok(())
    }

    fn confirm_image_absent_by_listing(&self) -> Result<(), String> {
        let out = Command::new("/usr/bin/docker")
            .args([
                "image",
                "ls",
                "--no-trunc",
                "--format",
                "{{.Repository}}:{{.Tag}}|{{.ID}}",
                &self.repo_tag,
            ])
            .output()
            .map_err(|e| format!("docker_image_ls_spawn_failed:{e}"))?;
        if !out.status.success() {
            return Err(format!("docker_image_ls_failed:{}", self.repo_tag));
        }
        let present = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .any(|line| {
                line.split_once('|')
                    .is_some_and(|(tag, _)| tag == self.repo_tag)
            });
        if present {
            return Err(format!("docker_image_still_present:{}", self.repo_tag));
        }
        Ok(())
    }

    fn run_dispose(&mut self) -> Result<(), String> {
        self.verify_image_identity()?;
        let rm = Command::new("/usr/bin/docker")
            .args(["rmi", "-f", &self.repo_tag])
            .output()
            .map_err(|e| format!("docker_rmi_spawn_failed:{e}"))?;
        if !rm.status.success() {
            return Err(format!(
                "docker_rmi_failed:{}:{}",
                self.repo_tag,
                String::from_utf8_lossy(&rm.stderr)
            ));
        }
        self.confirm_image_absent_by_listing()
    }

    pub(super) fn dispose_confirmed(&mut self) -> Result<(), String> {
        match &self.state {
            ImageDisposalState::Disposed => return Ok(()),
            ImageDisposalState::Failed(err) => return Err(err.clone()),
            ImageDisposalState::Owned => {}
        }
        match self.run_dispose() {
            Ok(()) => {
                self.state = ImageDisposalState::Disposed;
                Ok(())
            }
            Err(err) => {
                self.state = ImageDisposalState::Failed(err.clone());
                Err(err)
            }
        }
    }
}

impl Drop for OwnedDockerImage {
    fn drop(&mut self) {
        if matches!(self.state, ImageDisposalState::Owned) {
            let _ = self.dispose_confirmed();
        }
    }
}

#[test]
fn owned_temp_dir_uses_exclusive_creation_and_preserves_existing_sibling() {
    let parent = OwnedTempDir::new("parent");
    let sibling = parent.path().join("keep-sibling");
    fs::create_dir(&sibling).unwrap();
    fs::write(sibling.join("sentinel.txt"), b"intact").unwrap();
    {
        let child = OwnedTempDir::new_in(parent.path(), "child");
        assert!(child.path().is_dir());
    }
    assert_eq!(fs::read(sibling.join("sentinel.txt")).unwrap(), b"intact");
}
