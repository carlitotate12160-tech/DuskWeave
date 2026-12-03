//! Exclusive fixture temp roots, owned OCI images, and proven-OID PostgreSQL cleanup ledger.

use super::super::input::os_random_hex;
use super::super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    pub marker: Option<String>,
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
    unknown_retained: Vec<String>,
}

impl PgFixtureLedger {
    pub(super) fn new(container: String) -> Self {
        Self {
            container,
            dbs: Vec::new(),
            roles: Vec::new(),
            unknown_retained: Vec::new(),
        }
    }

    pub(super) fn create_owned_role(
        &mut self,
        name: &str,
        marker: &str,
        attrs_sql: &str,
    ) -> Result<OwnedRoleRecord, String> {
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
            marker: Some(marker.to_owned()),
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

    fn record_exact_role_if_present(&mut self, role_name: &str) -> Option<u32> {
        let sql = format!("SELECT oid::text FROM pg_roles WHERE rolname = '{role_name}';\n");
        let out = run_psql_admin_strict(&self.container, "postgres", &sql).ok()?;
        let oid = out.trim().parse::<u32>().ok()?;
        if !self
            .roles
            .iter()
            .any(|r| r.oid == oid && r.name == role_name)
        {
            self.roles.push(OwnedRoleRecord {
                name: role_name.to_owned(),
                oid,
                marker: None,
            });
        }
        Some(oid)
    }

    fn record_owned_db_if_matching(&mut self, db_name: &str, admin_oid: u32) {
        let db_sql = format!(
            "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{db_name}';\n"
        );
        let Ok(out) = run_psql_admin_strict(&self.container, "postgres", &db_sql) else {
            return;
        };
        let Some((oid_s, dba_s)) = out.trim().split_once('|') else {
            return;
        };
        let (Ok(oid), Ok(dba)) = (oid_s.parse::<u32>(), dba_s.parse::<u32>()) else {
            return;
        };
        if dba == admin_oid && !self.dbs.iter().any(|d| d.oid == oid && d.name == db_name) {
            self.dbs.push(OwnedDbRecord {
                name: db_name.to_owned(),
                oid,
                owner_oid: admin_oid,
            });
        }
    }

    pub(super) fn observe_custody_owned_objects(&mut self, config_root: &Path) {
        let custody_path = config_root.join("owner-custody.json");
        let Ok(raw) = fs::read_to_string(&custody_path) else {
            return;
        };
        let Ok(doc) = serde_json::from_str::<OwnerCustodyDoc>(&raw) else {
            return;
        };
        let admin_oid = self.record_exact_role_if_present(&doc.admin_role);
        for spec in &CANONICAL_ROLE_SPECS {
            if let Some(login) = doc.logins.get(spec.key) {
                let _ = self.record_exact_role_if_present(&login.role);
            }
        }
        if let Some(a_oid) = admin_oid {
            self.record_owned_db_if_matching(&doc.database, a_oid);
        }
    }

    fn verify_and_drop_db(&self, db: &OwnedDbRecord) -> Result<(), String> {
        let check = format!(
            "SELECT count(*) FROM pg_database WHERE oid = {} AND datname = '{}' AND datdba = {};\n",
            db.oid, db.name, db.owner_oid
        );
        let cnt = run_psql_admin_strict(&self.container, "postgres", &check)?;
        if cnt.trim() != "1" {
            return Ok(());
        }
        let term = format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' AND pid <> pg_backend_pid();\n",
            db.name
        );
        let _ = run_psql_admin_strict(&self.container, "postgres", &term);
        let drop_sql = format!("DROP DATABASE {};\n", db.name);
        run_psql_admin_strict(&self.container, "postgres", &drop_sql)?;
        Ok(())
    }

    fn verify_and_drop_role(&self, role: &OwnedRoleRecord) -> Result<(), String> {
        let marker_clause = match &role.marker {
            Some(m) => format!(" AND shobj_description(oid, 'pg_authid') = '{m}'"),
            None => String::new(),
        };
        let check = format!(
            "SELECT count(*) FROM pg_roles WHERE oid = {} AND rolname = '{}'{marker_clause};\n",
            role.oid, role.name
        );
        let cnt = run_psql_admin_strict(&self.container, "postgres", &check)?;
        if cnt.trim() != "1" {
            return Ok(());
        }
        let drop_sql = format!("DROP ROLE {};\n", role.name);
        run_psql_admin_strict(&self.container, "postgres", &drop_sql)?;
        Ok(())
    }

    pub(super) fn has_unknown_retained(&self) -> bool {
        !self.unknown_retained.is_empty()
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
