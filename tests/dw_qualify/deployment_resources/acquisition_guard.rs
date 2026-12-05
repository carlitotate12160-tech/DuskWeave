//! Independent exact-identity witnesses for fixture effects with intentionally lost acknowledgments.

use super::super::super::input::{DeployEnv, DeployStatus};
use super::super::super::process::OperationBudget;
use super::super::super::provision::acquisition::{
    CreatedRolesBatch, DbAcquisition, RoleAcquisition,
};
use super::super::super::provision::{check_pg_preconditions, create_roles_and_closed_db};
use super::super::super::provision_custody::{OwnerCustodyDoc, build_custody_doc};
use super::super::super::test_hooks;
use super::super::deployment_fixture::TestWorkspace;
use super::pg::{PgFixtureLedger, run_psql_admin_strict};
use std::fs;
use std::io::Write;
use std::sync::{Arc, Mutex};

struct CaptureState {
    ledger: PgFixtureLedger,
    unknown: Vec<String>,
}

pub(in super::super) struct IndependentAcquisitionGuard {
    hook_id: u64,
    state: Arc<Mutex<CaptureState>>,
    disposed: bool,
}

fn role_names(doc: &OwnerCustodyDoc) -> Vec<String> {
    std::iter::once(doc.admin_role.clone())
        .chain(doc.logins.values().map(|login| login.role.clone()))
        .collect()
}

fn observe_role(container: &str, name: &str, marker: &str) -> Result<RoleAcquisition, ()> {
    let sql = format!(
        "SELECT oid::text || '|' || COALESCE(shobj_description(oid, 'pg_authid'), '') FROM pg_roles WHERE rolname = '{name}';"
    );
    let out = run_psql_admin_strict(container, "postgres", &sql).map_err(|_| ())?;
    let (oid, observed_marker) = out.split_once('|').ok_or(())?;
    let oid = oid.parse::<u32>().map_err(|_| ())?;
    if oid == 0 || observed_marker != marker {
        return Err(());
    }
    Ok(RoleAcquisition {
        name: name.to_owned(),
        oid,
        marker: marker.to_owned(),
    })
}

fn observe_database(container: &str, name: &str, owner_oid: u32) -> Result<DbAcquisition, ()> {
    let sql = format!(
        "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{name}';"
    );
    let out = run_psql_admin_strict(container, "postgres", &sql).map_err(|_| ())?;
    let (oid, owner) = out.split_once('|').ok_or(())?;
    let oid = oid.parse::<u32>().map_err(|_| ())?;
    if oid == 0 || owner.parse::<u32>().map_err(|_| ())? != owner_oid {
        return Err(());
    }
    Ok(DbAcquisition {
        name: name.to_owned(),
        oid,
        owner_oid,
    })
}

fn capture_roles(state: &mut CaptureState, container: &str, doc: &OwnerCustodyDoc) -> Option<u32> {
    let marker = format!("dw_pdc_op:{}:{}", doc.qualification_ref, doc.suffix);
    let mut admin_oid = None;
    for name in role_names(doc) {
        match observe_role(container, &name, &marker) {
            Ok(role) => {
                if name == doc.admin_role {
                    admin_oid = Some(role.oid);
                }
                // Record every proven receipt before observing another resource or asserting.
                state.ledger.record_created_roles(&CreatedRolesBatch {
                    admin_role: doc.admin_role.clone(),
                    admin_oid: admin_oid.unwrap_or(0),
                    roles: vec![role],
                    retained_service_groups: Vec::new(),
                });
            }
            Err(()) => state
                .unknown
                .push(format!("role:{name}:observation_unknown")),
        }
    }
    admin_oid
}

fn capture(state: &mut CaptureState, container: &str, doc: &OwnerCustodyDoc, database: bool) {
    let admin_oid = capture_roles(state, container, doc);
    if database {
        let observed = admin_oid
            .ok_or(())
            .and_then(|oid| observe_database(container, &doc.database, oid));
        match observed {
            Ok(db) => state.ledger.record_created_db(&db),
            Err(()) => state
                .unknown
                .push(format!("db:{}:observation_unknown", doc.database)),
        }
    }
}

impl IndependentAcquisitionGuard {
    pub(in super::super) fn arm(
        env: &DeployEnv,
        doc: &OwnerCustodyDoc,
        stage: &str,
    ) -> Result<Self, String> {
        let names = role_names(doc)
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT (SELECT count(*) FROM pg_roles WHERE rolname IN ({names}))::text || '|' || (SELECT count(*) FROM pg_database WHERE datname = '{}')::text;",
            doc.database
        );
        let absent = run_psql_admin_strict(&env.pg_container, "postgres", &sql)
            .map_err(|_| "acquisition_absence_unknown".to_owned())?;
        if absent != "0|0" {
            return Err("acquisition_names_not_fresh".to_owned());
        }
        let state = Arc::new(Mutex::new(CaptureState {
            ledger: PgFixtureLedger::new(env.pg_container.clone()),
            unknown: Vec::new(),
        }));
        let target = state.clone();
        let container = env.pg_container.clone();
        let doc = doc.clone();
        let database = stage == "after_db_create_before_observe";
        let hook_id = test_hooks::register_lost_ack_hook(
            stage,
            Box::new(move || {
                let mut state = target.lock().unwrap_or_else(|poison| poison.into_inner());
                capture(&mut state, &container, &doc, database);
            }),
        );
        Ok(Self {
            hook_id,
            state,
            disposed: false,
        })
    }

    pub(in super::super) fn counts(&self) -> (usize, usize) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        (
            state.ledger.recorded_roles().len(),
            state.ledger.recorded_dbs().len(),
        )
    }

    pub(in super::super) fn has_unknown_retained(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        !state.unknown.is_empty() || state.ledger.has_unknown_retained()
    }

    pub(in super::super) fn cleanup(&mut self) {
        test_hooks::unregister_lost_ack_hook(self.hook_id);
        if self.disposed {
            return;
        }
        self.disposed = true;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for role in state.ledger.recorded_roles() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "independent_fixture_role={} oid={}",
                role.name,
                role.oid
            );
        }
        for db in state.ledger.recorded_dbs() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "independent_fixture_database={} oid={} owner_oid={}",
                db.name,
                db.oid,
                db.owner_oid
            );
        }
        state.ledger.cleanup_all();
        for unknown in state.unknown.iter().chain(state.ledger.unknown_retained()) {
            let _ = writeln!(
                std::io::stderr().lock(),
                "independent_fixture_UNKNOWN={unknown}"
            );
        }
    }
}

impl Drop for IndependentAcquisitionGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[test]
fn independent_guard_retains_database_with_unproven_owner() {
    super::super::deployment_harness::run_as_root_with_witness(
        module_path!(),
        "independent_guard_retains_database_with_unproven_owner",
        || {
            let ws = TestWorkspace::create("foreign_db_acq", false, true);
            let env = ws.deploy_env(false);
            let doc =
                build_custody_doc("66666666-6666-4666-8666-666666666666", &env, "abba").unwrap();
            let stage = "after_db_create_before_observe";
            let mut guard = IndependentAcquisitionGuard::arm(&env, &doc, stage).unwrap();
            let mut owner = PgFixtureLedger::new(env.pg_container.clone());
            let marker = format!("dw_pdc_op:{}:{}", doc.qualification_ref, doc.suffix);
            owner
                .create_owned_role(&doc.admin_role, &marker, "NOLOGIN NOSUPERUSER")
                .unwrap();
            let foreign_owner = owner
                .create_owned_role(
                    &format!("{}_other", doc.admin_role),
                    "foreign_db_owner",
                    "NOLOGIN NOSUPERUSER",
                )
                .unwrap();
            let foreign_db = owner
                .create_owned_db(&doc.database, &foreign_owner)
                .unwrap();
            assert!(test_hooks::check_unknown_fail(stage).is_err());
            assert_eq!(guard.counts(), (1, 0));
            assert!(guard.has_unknown_retained());
            guard.cleanup();
            let identity = run_psql_admin_strict(&env.pg_container, "postgres", &format!(
            "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{}';", doc.database)).unwrap();
            assert_eq!(
                identity,
                format!("{}|{}", foreign_db.oid, foreign_owner.oid)
            );
            owner.cleanup_all();
            assert!(!owner.has_unknown_retained());
            assert!(test_hooks::check_unknown_fail(stage).is_ok());
        },
    );
}

pub(in super::super) fn run_unknown_fault_case(
    tag: &str,
    suffix: &str,
    stage: &str,
) -> (TestWorkspace, OwnerCustodyDoc, IndependentAcquisitionGuard) {
    let ws = TestWorkspace::create(tag, false, true);
    let env = ws.deploy_env(false);
    fs::create_dir_all(env.lock_path.parent().unwrap()).unwrap();
    let groups = check_pg_preconditions(&env, suffix, OperationBudget::new()).unwrap();
    let doc = build_custody_doc("22222222-2222-4222-8222-222222222222", &env, suffix).unwrap();
    let guard = IndependentAcquisitionGuard::arm(&env, &doc, stage)
        .expect("arm independent acquisition witness");
    let err = create_roles_and_closed_db(&env, &doc, &groups, OperationBudget::new()).unwrap_err();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, format!("injected_fault:{stage}"));
    assert!(!guard.has_unknown_retained());
    let db_count = usize::from(stage == "after_db_create_before_observe");
    assert_eq!(guard.counts(), (7, db_count));
    (ws, doc, guard)
}

#[test]
fn independent_guard_disposes_captures_on_unwind_and_unregisters_hooks() {
    super::super::deployment_harness::run_as_root_with_witness(
        module_path!(),
        "independent_guard_disposes_captures_on_unwind_and_unregisters_hooks",
        || {
            for stage in ["after_role_tx_before_ack", "after_db_create_before_observe"] {
                let (mut ws, doc, guard) = run_unknown_fault_case("unwind_acq", "abba", stage);
                let container = ws.pg_container.clone().unwrap();
                let production = ws.pg_ledger.as_ref().unwrap().ledger.clone();
                let production_roles = if stage == "after_role_tx_before_ack" {
                    0
                } else {
                    7
                };
                assert_eq!(
                    production.lock().unwrap().recorded_roles().len(),
                    production_roles
                );
                assert!(production.lock().unwrap().recorded_dbs().is_empty());
                let state = guard.state.clone();
                let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _guard = guard;
                    panic!("controlled assertion unwind after independent acquisition");
                }));
                assert!(unwind.is_err());
                assert!(!state.lock().unwrap().ledger.has_unknown_retained());
                let names = role_names(&doc)
                    .iter()
                    .map(|r| format!("'{r}'"))
                    .collect::<Vec<_>>()
                    .join(",");
                let counts = run_psql_admin_strict(&container, "postgres", &format!(
                "SELECT (SELECT count(*) FROM pg_roles WHERE rolname IN ({names}))::text || '|' || (SELECT count(*) FROM pg_database WHERE datname = '{}')::text;", doc.database)).unwrap();
                assert_eq!(counts, "0|0");
                assert!(
                    test_hooks::check_unknown_fail(stage).is_ok(),
                    "unwinding unregisters fault and callback"
                );
                ws.pg_ledger.take();
                assert!(!production.lock().unwrap().has_unknown_retained());
            }
        },
    );
}

#[test]
fn independent_guard_retains_unproven_identity_and_disposes_partial_capture() {
    super::super::deployment_harness::run_as_root_with_witness(
        module_path!(),
        "independent_guard_retains_unproven_identity_and_disposes_partial_capture",
        || {
            let ws = TestWorkspace::create("unknown_acq", false, true);
            let env = ws.deploy_env(false);
            let doc =
                build_custody_doc("55555555-5555-4555-8555-555555555555", &env, "abba").unwrap();
            let stage = "after_role_tx_before_ack";
            let mut guard = IndependentAcquisitionGuard::arm(&env, &doc, stage).unwrap();
            let mut owner = PgFixtureLedger::new(env.pg_container.clone());
            let foreign = owner
                .create_owned_role(
                    &doc.admin_role,
                    "independent_foreign_owner",
                    "NOLOGIN NOSUPERUSER",
                )
                .unwrap();
            let marker = format!("dw_pdc_op:{}:{}", doc.qualification_ref, doc.suffix);
            let proven = owner
                .create_owned_role(&doc.logins["core"].role, &marker, "NOLOGIN NOSUPERUSER")
                .unwrap();
            // Exercise a failed independent observation with acknowledged fixture SQL.
            assert_eq!(
                test_hooks::check_unknown_fail(stage).unwrap_err().status,
                DeployStatus::Unknown
            );
            assert_eq!(guard.counts(), (1, 0));
            assert!(guard.has_unknown_retained());
            guard.cleanup();
            let identity = run_psql_admin_strict(&env.pg_container, "postgres", &format!(
            "SELECT oid::text || '|' || shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = '{}';", foreign.name)).unwrap();
            assert_eq!(identity, format!("{}|{}", foreign.oid, foreign.marker));
            assert_eq!(
                run_psql_admin_strict(
                    &env.pg_container,
                    "postgres",
                    &format!(
                        "SELECT count(*) FROM pg_roles WHERE rolname = '{}';",
                        proven.name
                    )
                )
                .unwrap(),
                "0"
            );
            owner.cleanup_all();
            assert!(!owner.has_unknown_retained());
            assert!(test_hooks::check_unknown_fail(stage).is_ok());
        },
    );
}
