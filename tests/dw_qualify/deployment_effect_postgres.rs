//! Real PostgreSQL exit-3 script errors, own-session commit-then-loss, post-0041 faults, and custody receipts.

use super::super::files::PhaseJournal;
use super::super::input::{DeployStatus, os_random_hex, system_now_ms};
use super::super::process::{OperationBudget, run_psql_protected_stdin};
use super::super::reconcile::run_reconcile;
use super::super::{run_prepare, test_hooks};
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::run_as_root_with_witness;
use super::deployment_image_fixture::{build_and_load_oci_arm64_image, make_elf64_aarch64_bytes};
use super::deployment_resources::{PgFixtureLedger, run_psql_admin_strict};
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn real_sql_exit3_is_incomplete_and_own_session_commit_loss_is_unknown() {
    run_as_root_with_witness(
        module_path!(),
        "real_sql_exit3_is_incomplete_and_own_session_commit_loss_is_unknown",
        || {
            let ws = TestWorkspace::create("pg_eff", false, true);
            let env = ws.deploy_env(false);
            let pg_ctr = ws.pg_container.as_deref().unwrap();
            let scratch = env.lock_path.parent().unwrap().to_path_buf();
            fs::create_dir_all(&scratch).unwrap();
            fs::set_permissions(&scratch, fs::Permissions::from_mode(0o755)).unwrap();

            let mut ledger = PgFixtureLedger::new(pg_ctr.to_owned());
            let rand = os_random_hex(3).unwrap();
            let owner = ledger
                .create_owned_role(
                    &format!("dw_pdc_fix2_e_{rand}_own"),
                    &format!("fix2_eff_{rand}"),
                    "LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION",
                )
                .unwrap();
            let db_name = format!("dw_native_pdc_fix2_e_{rand}");
            ledger.create_owned_db(&db_name, &owner).unwrap();

            // 1. Definite SQL error on `-f -` / ON_ERROR_STOP=1 -> INCOMPLETE (exit 3), without claiming earlier statements rolled back.
            let script_err = run_psql_protected_stdin(
                pg_ctr,
                &db_name,
                "CREATE TABLE public.ef_partial_canary(id int);\nSELECT 1/0;\n",
                &scratch,
                &env.expected_uids,
                &env.stop_at,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(script_err.status, DeployStatus::Incomplete);
            assert_eq!(script_err.reason, "psql_script_error");
            let partial_tbl = run_psql_admin_strict(
                pg_ctr,
                &db_name,
                "SELECT count(*) FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relname = 'ef_partial_canary';",
            )
            .unwrap();
            assert_eq!(
                partial_tbl, "1",
                "exit 3 does not prove earlier autocommitted statements rolled back"
            );

            // 2. Spoofed psql meta-command rejected before dispatch.
            let meta_err = run_psql_protected_stdin(
                pg_ctr,
                &db_name,
                "\\quit\nSELECT 1;\n",
                &scratch,
                &env.expected_uids,
                &env.stop_at,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(meta_err.status, DeployStatus::Refused);
            assert_eq!(meta_err.reason, "psql_meta_command_forbidden");

            // 3. Real own-session connection loss AFTER durable commit -> UNKNOWN, separate connection observes committed row.
            let loss_err = run_psql_protected_stdin(
                pg_ctr,
                &db_name,
                "CREATE TABLE public.commit_before_loss(val int NOT NULL);\n\
                 INSERT INTO public.commit_before_loss VALUES (42);\n\
                 SELECT pg_terminate_backend(pg_backend_pid());\n",
                &scratch,
                &env.expected_uids,
                &env.stop_at,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(loss_err.status, DeployStatus::Unknown);
            assert_eq!(loss_err.reason, "psql_command_failed");
            let committed_val = run_psql_admin_strict(
                pg_ctr,
                &db_name,
                "SELECT val::text FROM public.commit_before_loss;",
            )
            .unwrap();
            assert_eq!(
                committed_val, "42",
                "durable committed state before own-session connection loss must be observed independently"
            );
            assert!(!ledger.has_unknown_retained());
            ledger.cleanup_all();
        },
    );
}

#[test]
fn post_0041_commit_delivery_fault_preserves_durable_db_and_unknown_journal() {
    run_as_root_with_witness(
        module_path!(),
        "post_0041_commit_delivery_fault_preserves_durable_db_and_unknown_journal",
        || {
            let ws = TestWorkspace::create("post41", true, true);
            let env = ws.deploy_env(false);
            let pg_ctr = ws.pg_container.as_deref().unwrap();
            let now_ms = system_now_ms().unwrap();
            let arg_s = ws.prepare_arg_strings(now_ms);
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();

            test_hooks::set_unknown_fail_stage(Some("after_0041_migration_commit".to_owned()));
            let err = run_prepare(&args, &env).unwrap_err();
            test_hooks::set_unknown_fail_stage(None);

            assert_eq!(err.status, DeployStatus::Unknown);
            assert_eq!(err.reason, "injected_fault:after_0041_migration_commit");
            assert!(!ws.report_root.join("preparation-receipt.json").exists());

            // Separate connection proves 0041 schema was durably committed before delivery loss.
            let q_cnt = run_psql_admin_strict(
                pg_ctr,
                &env.database,
                "SELECT count(*) FROM execution.live_qualifications;",
            )
            .unwrap();
            assert_eq!(q_cnt, "0");

            let j: PhaseJournal = serde_json::from_str(
                &fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(j.status, "UNKNOWN");
            assert!(j.database_custody_written);
            assert_eq!(
                j.reason.as_deref(),
                Some("injected_fault:after_0041_migration_commit")
            );

            let intent_sha = super::super::super::descriptor::sha256_hex(
                &fs::read(ws.report_root.join("preparation-intent.json")).unwrap(),
            );
            let rec_args = [
                "--operator-commit",
                &ws.op_commit,
                "--operator-tree",
                &ws.op_tree,
                "--operator-sha256",
                &ws.op_sha256,
                "--expected-preparation-sha256",
                &intent_sha,
            ];
            let rec_err = run_reconcile(&rec_args, &env).unwrap_err();
            assert_eq!(rec_err.status, DeployStatus::Refused);
        },
    );
}

#[test]
fn fixture_custody_conserves_unresolved_pg_and_image_receipts_without_drop_retry() {
    run_as_root_with_witness(
        module_path!(),
        "fixture_custody_conserves_unresolved_pg_and_image_receipts_without_drop_retry",
        || {
            let ws = TestWorkspace::create("cust_rec", false, true);
            let pg_ctr = ws.pg_container.as_deref().unwrap();
            let rand = os_random_hex(3).unwrap();

            // 1. PG ledger: role owning unrecorded table cannot drop -> typed receipt preserved, Drop does not retry.
            let mut ledger = PgFixtureLedger::new(pg_ctr.to_owned());
            let role_a = ledger
                .create_owned_role(
                    &format!("dw_pdc_fix2_c_{rand}_a"),
                    &format!("fix2_ca_{rand}"),
                    "LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION",
                )
                .unwrap();
            let db_a = ledger
                .create_owned_db(&format!("dw_native_pdc_fix2_c_{rand}"), &role_a)
                .unwrap();
            run_psql_admin_strict(
                pg_ctr,
                "postgres",
                &format!(
                    "CREATE TABLE public.dw_dep_{rand}(x int); \
                     ALTER TABLE public.dw_dep_{rand} OWNER TO {};",
                    role_a.name
                ),
            )
            .unwrap();

            ledger.cleanup_all();
            assert!(ledger.recorded_dbs().is_empty());
            assert!(ledger.recorded_roles().is_empty());
            assert!(ledger.unresolved_dbs().is_empty());
            assert_eq!(ledger.unresolved_roles().len(), 1);
            assert_eq!(ledger.unresolved_roles()[0].record, role_a);
            assert!(ledger.has_unknown_retained());

            // Calling cleanup_all again must NOT retry unresolved_roles or alter them.
            ledger.cleanup_all();
            assert_eq!(ledger.unresolved_roles().len(), 1);
            assert_eq!(db_a.owner_oid, role_a.oid);

            // Explicit retry while blocker remains still fails and keeps typed receipt.
            assert!(ledger.retry_unresolved_cleanup().is_err());
            assert_eq!(ledger.unresolved_roles().len(), 1);

            // Restore condition (drop blocking table in postgres) and explicitly retry unresolved cleanup!
            run_psql_admin_strict(
                pg_ctr,
                "postgres",
                &format!("DROP TABLE public.dw_dep_{rand};"),
            )
            .unwrap();
            ledger
                .retry_unresolved_cleanup()
                .expect("explicit bounded retry succeeds after condition restored");
            assert!(!ledger.has_unknown_retained());

            // 2. OwnedDockerImage: wrong expected digest refuses removal, preserves real image, Drop does not retry.
            let cap = make_elf64_aarch64_bytes("cust-cap");
            let exp = make_elf64_aarch64_bytes("cust-exp");
            let ca = b"fake-ca";
            let mut img = build_and_load_oci_arm64_image("cust", &cap, &exp, ca);
            let real_digest = img.digest.clone();
            let repo_tag = img.repo_tag.clone();
            img.set_verified_digest(format!("sha256:{}", "0".repeat(64)));
            let mismatch_err = img.dispose_confirmed().unwrap_err();
            assert!(mismatch_err.contains("docker_image_digest_mismatch"));
            // Drop img in Failed state -> must not remove mismatched image!
            drop(img);
            let mut cleanup_img =
                super::deployment_resources::OwnedDockerImage::new_loaded(repo_tag);
            cleanup_img.set_verified_digest(real_digest);
            cleanup_img
                .dispose_confirmed()
                .expect("cleanup with real verified digest removes fixture image");
        },
    );
}
