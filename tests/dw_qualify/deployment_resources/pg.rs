//! Proven-OID PostgreSQL fixture ledger, typed unresolved receipts, explicit bounded retry, and observer.

use super::super::super::provision::acquisition::{CreatedRolesBatch, DbAcquisition};
use super::super::super::test_hooks::{self, AcquisitionEvent};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

pub(in super::super) fn run_psql_admin_strict(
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct OwnedRoleRecord {
    pub name: String,
    pub oid: u32,
    pub marker: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct OwnedDbRecord {
    pub name: String,
    pub oid: u32,
    pub owner_oid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct UnresolvedDbReceipt {
    pub record: OwnedDbRecord,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct UnresolvedRoleReceipt {
    pub record: OwnedRoleRecord,
    pub reason: String,
}

pub(in super::super) struct PgFixtureLedger {
    container: String,
    dbs: Vec<OwnedDbRecord>,
    roles: Vec<OwnedRoleRecord>,
    retained_service_groups: Vec<String>,
    unresolved_dbs: Vec<UnresolvedDbReceipt>,
    unresolved_roles: Vec<UnresolvedRoleReceipt>,
    unknown_retained: Vec<String>,
}

impl PgFixtureLedger {
    pub(in super::super) fn new(container: String) -> Self {
        Self {
            container,
            dbs: Vec::new(),
            roles: Vec::new(),
            retained_service_groups: Vec::new(),
            unresolved_dbs: Vec::new(),
            unresolved_roles: Vec::new(),
            unknown_retained: Vec::new(),
        }
    }

    pub(in super::super) fn create_owned_role(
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

    pub(in super::super) fn create_owned_db(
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
            self.unknown_retained
                .push(format!("db:{db_name}:unverified"));
            return Err(format!("unverified_created_db:{db_name}"));
        };
        let (Ok(oid), Ok(dba)) = (oid_s.parse::<u32>(), dba_s.parse::<u32>()) else {
            self.unknown_retained
                .push(format!("db:{db_name}:invalid_oid"));
            return Err(format!("invalid_db_oid:{db_name}"));
        };
        if dba != owner.oid {
            let rec = OwnedDbRecord {
                name: db_name.to_owned(),
                oid,
                owner_oid: owner.oid,
            };
            self.record_unresolved_db(rec, "db_owner_oid_mismatch");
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

    pub(in super::super) fn record_created_roles(&mut self, batch: &CreatedRolesBatch) {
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

    pub(in super::super) fn record_created_db(&mut self, db: &DbAcquisition) {
        let rec = OwnedDbRecord {
            name: db.name.clone(),
            oid: db.oid,
            owner_oid: db.owner_oid,
        };
        let admin_proven = self
            .roles
            .iter()
            .any(|r| r.oid == db.owner_oid && !r.marker.is_empty());
        if !admin_proven {
            self.record_unresolved_db(rec, "unproven_owner");
            return;
        }
        if !self.dbs.iter().any(|d| d.name == db.name) {
            self.dbs.push(rec);
        }
    }

    fn record_unresolved_db(&mut self, record: OwnedDbRecord, reason: &str) {
        self.unknown_retained.push(format!(
            "db:{}:oid={}:owner_oid={}:{reason}",
            record.name, record.oid, record.owner_oid
        ));
        if !self.unresolved_dbs.iter().any(|u| u.record == record) {
            self.unresolved_dbs.push(UnresolvedDbReceipt {
                record,
                reason: reason.to_owned(),
            });
        }
    }

    fn record_unresolved_role(&mut self, record: OwnedRoleRecord, reason: &str) {
        self.unknown_retained.push(format!(
            "role:{}:oid={}:marker={}:{reason}",
            record.name, record.oid, record.marker
        ));
        if !self.unresolved_roles.iter().any(|u| u.record == record) {
            self.unresolved_roles.push(UnresolvedRoleReceipt {
                record,
                reason: reason.to_owned(),
            });
        }
    }

    fn verify_db_ownership(&self, db: &OwnedDbRecord) -> Result<bool, String> {
        let probe = format!(
            "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{}';\n",
            db.name
        );
        let out = run_psql_admin_strict(&self.container, "postgres", &probe)
            .map_err(|_| "verify_failed".to_owned())?;
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        if trimmed != format!("{}|{}", db.oid, db.owner_oid) {
            return Err(format!("identity_mismatch:{trimmed}"));
        }
        Ok(true)
    }

    fn verify_and_drop_db(&self, db: &OwnedDbRecord) -> Result<(), String> {
        if !self.verify_db_ownership(db)? {
            return Ok(());
        }
        let term = format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' AND pid <> pg_backend_pid();\n",
            db.name
        );
        let _ = run_psql_admin_strict(&self.container, "postgres", &term);
        let drop_sql = format!("DROP DATABASE {};\n", db.name);
        run_psql_admin_strict(&self.container, "postgres", &drop_sql)
            .map(|_| ())
            .map_err(|_| "drop_failed".to_owned())
    }

    fn verify_role_ownership(&self, role: &OwnedRoleRecord) -> Result<bool, String> {
        let probe = format!(
            "SELECT oid::text || '|' || COALESCE(shobj_description(oid, 'pg_authid'), '') \
             FROM pg_roles WHERE rolname = '{}';\n",
            role.name
        );
        let out = run_psql_admin_strict(&self.container, "postgres", &probe)
            .map_err(|_| "verify_failed".to_owned())?;
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        if role.marker.is_empty() || trimmed != format!("{}|{}", role.oid, role.marker) {
            return Err(format!("identity_mismatch:{trimmed}"));
        }
        Ok(true)
    }

    fn verify_and_drop_role(&self, role: &OwnedRoleRecord) -> Result<(), String> {
        if !self.verify_role_ownership(role)? {
            return Ok(());
        }
        let drop_sql = format!("DROP ROLE {};\n", role.name);
        run_psql_admin_strict(&self.container, "postgres", &drop_sql)
            .map(|_| ())
            .map_err(|_| "drop_failed".to_owned())
    }

    pub(in super::super) fn has_unknown_retained(&self) -> bool {
        !self.unknown_retained.is_empty()
            || !self.unresolved_dbs.is_empty()
            || !self.unresolved_roles.is_empty()
    }

    pub(in super::super) fn unknown_retained(&self) -> &[String] {
        &self.unknown_retained
    }

    pub(in super::super) fn unresolved_dbs(&self) -> &[UnresolvedDbReceipt] {
        &self.unresolved_dbs
    }

    pub(in super::super) fn unresolved_roles(&self) -> &[UnresolvedRoleReceipt] {
        &self.unresolved_roles
    }

    pub(in super::super) fn retained_service_groups(&self) -> &[String] {
        &self.retained_service_groups
    }

    pub(in super::super) fn recorded_roles(&self) -> &[OwnedRoleRecord] {
        &self.roles
    }

    pub(in super::super) fn recorded_dbs(&self) -> &[OwnedDbRecord] {
        &self.dbs
    }

    pub(in super::super) fn cleanup_all(&mut self) {
        let dbs = std::mem::take(&mut self.dbs);
        for db in dbs.into_iter().rev() {
            if let Err(reason) = self.verify_and_drop_db(&db) {
                self.record_unresolved_db(db, &reason);
            }
        }
        let roles = std::mem::take(&mut self.roles);
        for role in roles.into_iter().rev() {
            if let Err(reason) = self.verify_and_drop_role(&role) {
                self.record_unresolved_role(role, &reason);
            }
        }
    }

    fn retry_unresolved_dbs(&mut self) {
        let pending_dbs = std::mem::take(&mut self.unresolved_dbs);
        for item in pending_dbs {
            if let Err(reason) = self.verify_and_drop_db(&item.record) {
                self.unresolved_dbs.push(UnresolvedDbReceipt {
                    record: item.record,
                    reason,
                });
            }
        }
    }

    fn retry_unresolved_roles(&mut self) {
        let pending_roles = std::mem::take(&mut self.unresolved_roles);
        for item in pending_roles {
            if let Err(reason) = self.verify_and_drop_role(&item.record) {
                self.unresolved_roles.push(UnresolvedRoleReceipt {
                    record: item.record,
                    reason,
                });
            }
        }
    }

    pub(in super::super) fn retry_unresolved_cleanup(&mut self) -> Result<(), String> {
        run_psql_admin_strict(&self.container, "postgres", "SELECT 1;")
            .map_err(|e| format!("pg_unhealthy_for_retry:{e}"))?;
        self.retry_unresolved_dbs();
        self.retry_unresolved_roles();
        if self.unresolved_dbs.is_empty() && self.unresolved_roles.is_empty() {
            self.unknown_retained.clear();
            Ok(())
        } else {
            Err("unresolved_pg_resources_remain".to_owned())
        }
    }
}

impl Drop for PgFixtureLedger {
    fn drop(&mut self) {
        self.cleanup_all();
    }
}

pub(in super::super) struct AcquisitionObserverGuard {
    id: u64,
}

impl Drop for AcquisitionObserverGuard {
    fn drop(&mut self) {
        test_hooks::unregister_acq_observer(self.id);
    }
}

pub(in super::super) fn attach_pg_observer(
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

pub(in super::super) struct OwnedPgFixture {
    pub ledger: Arc<Mutex<PgFixtureLedger>>,
    guard: Option<AcquisitionObserverGuard>,
}

impl OwnedPgFixture {
    pub(in super::super) fn attach(container: &str, database: &str, role_prefix: &str) -> Self {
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
