//! Exclusive fixture temp roots, owned OCI images, and proven-OID PostgreSQL cleanup ledger.

use super::super::input::os_random_hex;
use super::super::provision::acquisition::{CreatedRolesBatch, DbAcquisition};
use super::super::test_hooks::{self, AcquisitionEvent};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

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

pub(super) struct OwnedDockerImage {
    pub repo_tag: String,
    pub digest: String,
    disposed: bool,
}

impl OwnedDockerImage {
    pub(super) fn new(repo_tag: String, digest: String) -> Self {
        Self {
            repo_tag,
            digest,
            disposed: false,
        }
    }

    pub(super) fn dispose_confirmed(&mut self) -> Result<(), String> {
        if self.disposed {
            return Ok(());
        }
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
        let check = Command::new("/usr/bin/docker")
            .args(["image", "inspect", &self.repo_tag])
            .output()
            .map_err(|e| format!("docker_inspect_spawn_failed:{e}"))?;
        if check.status.success() {
            return Err(format!("docker_image_still_present:{}", self.repo_tag));
        }
        self.disposed = true;
        Ok(())
    }
}

impl Drop for OwnedDockerImage {
    fn drop(&mut self) {
        let _ = self.dispose_confirmed();
    }
}

pub(super) fn run_psql_admin_strict(
    container: &str,
    db: &str,
    sql: &str,
) -> Result<String, String> {
    let mut child = Command::new("/usr/bin/docker")
        .args([
            "exec",
            "-i",
            container,
            "psql",
            "-X",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
            "-d",
            db,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn_psql_failed:{e}"))?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| "psql_stdin_missing".to_owned())?
        .write_all(sql.as_bytes())
        .map_err(|e| format!("psql_stdin_write_failed:{e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("psql_wait_failed:{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "psql_failed:{:?}:{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[derive(Debug, Clone)]
pub(super) struct OwnedRoleRecord {
    pub name: String,
    pub oid: u32,
    pub marker: String,
}

#[derive(Debug, Clone)]
pub(super) struct OwnedDbRecord {
    pub name: String,
    pub oid: u32,
    pub owner_oid: u32,
}

pub(super) struct PgFixtureLedger {
    container: String,
    dbs: Vec<OwnedDbRecord>,
    roles: Vec<OwnedRoleRecord>,
    retained_service_groups: Vec<String>,
    unknown_retained: Vec<String>,
}

impl PgFixtureLedger {
    pub(super) fn new(container: String) -> Self {
        Self {
            container,
            dbs: Vec::new(),
            roles: Vec::new(),
            retained_service_groups: Vec::new(),
            unknown_retained: Vec::new(),
        }
    }

    pub(super) fn create_owned_role(
        &mut self,
        name: &str,
        marker: &str,
        attrs_sql: &str,
    ) -> Result<OwnedRoleRecord, String> {
        if marker.is_empty() {
            return Err("role_marker_empty".to_owned());
        }
        let sql = format!(
            "BEGIN;\n\
             CREATE ROLE {name} {attrs_sql};\n\
             COMMENT ON ROLE {name} IS '{marker}';\n\
             SELECT oid::text FROM pg_roles WHERE rolname = '{name}';\n\
             COMMIT;\n"
        );
        let out = run_psql_admin_strict(&self.container, "postgres", &sql)?;
        let oid_line = out
            .lines()
            .rev()
            .find(|l| l.bytes().all(|b| b.is_ascii_digit()) && !l.is_empty())
            .ok_or_else(|| format!("missing_role_oid:{name}"))?;
        let oid: u32 = oid_line
            .parse()
            .map_err(|_| format!("invalid_role_oid:{name}:{oid_line}"))?;
        let rec = OwnedRoleRecord {
            name: name.to_owned(),
            oid,
            marker: marker.to_owned(),
        };
        self.roles.push(rec.clone());
        Ok(rec)
    }

    pub(super) fn create_owned_db(
        &mut self,
        db_name: &str,
        owner: &OwnedRoleRecord,
    ) -> Result<OwnedDbRecord, String> {
        let create_sql = format!(
            "CREATE DATABASE {db_name} OWNER {} ENCODING 'UTF8' TEMPLATE template0;\n",
            owner.name
        );
        run_psql_admin_strict(&self.container, "postgres", &create_sql)?;
        let probe_sql = format!(
            "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{db_name}';\n"
        );
        let out = run_psql_admin_strict(&self.container, "postgres", &probe_sql)?;
        let Some((oid_s, dba_s)) = out.trim().split_once('|') else {
            self.unknown_retained.push(format!("db:{db_name}"));
            return Err(format!("unverified_created_db:{db_name}"));
        };
        let (Ok(oid), Ok(dba)) = (oid_s.parse::<u32>(), dba_s.parse::<u32>()) else {
            self.unknown_retained.push(format!("db:{db_name}"));
            return Err(format!("invalid_db_oid:{db_name}"));
        };
        if dba != owner.oid {
            self.unknown_retained.push(format!("db:{db_name}"));
            return Err(format!("db_owner_oid_mismatch:{db_name}"));
        }
        let rec = OwnedDbRecord {
            name: db_name.to_owned(),
            oid,
            owner_oid: owner.oid,
        };
        self.dbs.push(rec.clone());
        Ok(rec)
    }

    pub(super) fn record_created_roles(&mut self, batch: &CreatedRolesBatch) {
        for group in &batch.retained_service_groups {
            if !self.retained_service_groups.contains(group) {
                self.retained_service_groups.push(group.clone());
            }
        }
        for role in &batch.roles {
            if !self.roles.iter().any(|r| r.name == role.name) {
                self.roles.push(OwnedRoleRecord {
                    name: role.name.clone(),
                    oid: role.oid,
                    marker: role.marker.clone(),
                });
            }
        }
    }

    pub(super) fn record_created_db(&mut self, db: &DbAcquisition) {
        let admin_proven = self
            .roles
            .iter()
            .any(|r| r.oid == db.owner_oid && !r.marker.is_empty());
        if !admin_proven {
            self.unknown_retained.push(format!(
                "db:{}:oid={}:owner_oid={}:unproven_owner",
                db.name, db.oid, db.owner_oid
            ));
            return;
        }
        if !self.dbs.iter().any(|d| d.name == db.name) {
            self.dbs.push(OwnedDbRecord {
                name: db.name.clone(),
                oid: db.oid,
                owner_oid: db.owner_oid,
            });
        }
    }

    fn verify_db_ownership(&mut self, db: &OwnedDbRecord) -> Result<bool, String> {
        let probe = format!(
            "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{}';\n",
            db.name
        );
        let Ok(out) = run_psql_admin_strict(&self.container, "postgres", &probe) else {
            self.unknown_retained.push(format!(
                "db:{}:oid={}:owner_oid={}:verify_failed",
                db.name, db.oid, db.owner_oid
            ));
            return Err("db_verify_failed".to_owned());
        };
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        if trimmed != format!("{}|{}", db.oid, db.owner_oid) {
            self.unknown_retained.push(format!(
                "db:{}:expected={}|{}:actual={}:identity_mismatch",
                db.name, db.oid, db.owner_oid, trimmed
            ));
            return Err("db_identity_mismatch".to_owned());
        }
        Ok(true)
    }

    fn verify_and_drop_db(&mut self, db: &OwnedDbRecord) -> Result<(), String> {
        if !self.verify_db_ownership(db)? {
            return Ok(());
        }
        let term = format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' AND pid <> pg_backend_pid();\n",
            db.name
        );
        let _ = run_psql_admin_strict(&self.container, "postgres", &term);
        let drop_sql = format!("DROP DATABASE {};\n", db.name);
        if run_psql_admin_strict(&self.container, "postgres", &drop_sql).is_err() {
            self.unknown_retained
                .push(format!("db:{}:oid={}:drop_failed", db.name, db.oid));
            return Err("db_drop_failed".to_owned());
        }
        Ok(())
    }

    fn verify_role_ownership(&mut self, role: &OwnedRoleRecord) -> Result<bool, String> {
        let probe = format!(
            "SELECT oid::text || '|' || COALESCE(shobj_description(oid, 'pg_authid'), '') \
             FROM pg_roles WHERE rolname = '{}';\n",
            role.name
        );
        let Ok(out) = run_psql_admin_strict(&self.container, "postgres", &probe) else {
            self.unknown_retained
                .push(format!("role:{}:oid={}:verify_failed", role.name, role.oid));
            return Err("role_verify_failed".to_owned());
        };
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        if role.marker.is_empty() || trimmed != format!("{}|{}", role.oid, role.marker) {
            self.unknown_retained.push(format!(
                "role:{}:expected={}|{}:actual={}:identity_mismatch",
                role.name, role.oid, role.marker, trimmed
            ));
            return Err("role_identity_mismatch".to_owned());
        }
        Ok(true)
    }

    fn verify_and_drop_role(&mut self, role: &OwnedRoleRecord) -> Result<(), String> {
        if !self.verify_role_ownership(role)? {
            return Ok(());
        }
        let drop_sql = format!("DROP ROLE {};\n", role.name);
        if run_psql_admin_strict(&self.container, "postgres", &drop_sql).is_err() {
            self.unknown_retained
                .push(format!("role:{}:oid={}:drop_failed", role.name, role.oid));
            return Err("role_drop_failed".to_owned());
        }
        Ok(())
    }

    pub(super) fn has_unknown_retained(&self) -> bool {
        !self.unknown_retained.is_empty()
    }

    pub(super) fn unknown_retained(&self) -> &[String] {
        &self.unknown_retained
    }

    pub(super) fn retained_service_groups(&self) -> &[String] {
        &self.retained_service_groups
    }

    pub(super) fn recorded_roles(&self) -> &[OwnedRoleRecord] {
        &self.roles
    }

    pub(super) fn recorded_dbs(&self) -> &[OwnedDbRecord] {
        &self.dbs
    }

    pub(super) fn cleanup_all(&mut self) {
        let dbs = std::mem::take(&mut self.dbs);
        for db in dbs.iter().rev() {
            let _ = self.verify_and_drop_db(db);
        }
        let roles = std::mem::take(&mut self.roles);
        for role in roles.iter().rev() {
            let _ = self.verify_and_drop_role(role);
        }
    }
}

impl Drop for PgFixtureLedger {
    fn drop(&mut self) {
        self.cleanup_all();
    }
}

pub(super) struct AcquisitionObserverGuard {
    id: u64,
}

impl Drop for AcquisitionObserverGuard {
    fn drop(&mut self) {
        test_hooks::unregister_acq_observer(self.id);
    }
}

pub(super) fn attach_pg_observer(
    database: &str,
    role_prefix: &str,
    ledger: &Arc<Mutex<PgFixtureLedger>>,
) -> AcquisitionObserverGuard {
    let target = Arc::clone(ledger);
    let id = test_hooks::register_acq_observer(
        database.to_owned(),
        role_prefix.to_owned(),
        Box::new(move |ev| {
            if let Ok(mut guard) = target.lock() {
                match ev {
                    AcquisitionEvent::Roles(batch) => guard.record_created_roles(&batch),
                    AcquisitionEvent::Database(db) => guard.record_created_db(&db),
                }
            }
        }),
    );
    AcquisitionObserverGuard { id }
}

pub(super) struct OwnedPgFixture {
    pub ledger: Arc<Mutex<PgFixtureLedger>>,
    guard: Option<AcquisitionObserverGuard>,
}

impl OwnedPgFixture {
    pub(super) fn attach(container: &str, database: &str, role_prefix: &str) -> Self {
        let ledger = Arc::new(Mutex::new(PgFixtureLedger::new(container.to_owned())));
        let guard = attach_pg_observer(database, role_prefix, &ledger);
        Self {
            ledger,
            guard: Some(guard),
        }
    }
}

impl Drop for OwnedPgFixture {
    fn drop(&mut self) {
        self.guard.take();
        if let Ok(mut guard) = self.ledger.lock() {
            guard.cleanup_all();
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
