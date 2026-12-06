//! Real-Docker inspection container lost-result, observation-failure, empty-lookup, and collision proofs.

use super::super::super::descriptor::sha256_hex;
use super::super::files::PhaseJournal;
use super::super::input::{DeployStatus, os_random_hex, system_now_ms};
use super::super::{run_prepare, test_hooks};
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::run_as_root_with_witness;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

fn snapshot_binary_hashes(bin_dir: &Path) -> BTreeMap<String, String> {
    super::super::super::descriptor::BINARY_MEMBERS
        .iter()
        .map(|&name| {
            (
                name.to_owned(),
                sha256_hex(&fs::read(bin_dir.join(name)).unwrap()),
            )
        })
        .collect()
}

fn docker_container_names() -> Vec<String> {
    let out = Command::new("/usr/bin/docker")
        .args(["ps", "-a", "--format", "{{.Names}}"])
        .output()
        .expect("docker ps");
    assert!(out.status.success());
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    names.sort();
    names
}

struct ForeignContainerGuard {
    name: String,
    cid: Option<String>,
}

impl ForeignContainerGuard {
    fn create(name: &str, image: &str, op_label: &str) -> Self {
        let out = Command::new("/usr/bin/docker")
            .args([
                "create",
                "--name",
                name,
                "--label",
                "org.duskweave.owner=foreign-sentinel",
                "--label",
                &format!("org.duskweave.op={op_label}"),
                "--network",
                "none",
                "--read-only",
                "--log-driver",
                "none",
                "--entrypoint",
                "/dw-dns-exporter",
                image,
            ])
            .output()
            .expect("create foreign sentinel container");
        assert!(
            out.status.success(),
            "foreign sentinel create failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Self {
            name: name.to_owned(),
            cid: Some(cid),
        }
    }

    fn verify_intact(&self) {
        let out = Command::new("/usr/bin/docker")
            .args(["inspect", "--format", "{{.Id}}|{{.Name}}", &self.name])
            .output()
            .expect("inspect foreign sentinel");
        assert!(out.status.success(), "foreign sentinel must remain present");
        let text = String::from_utf8_lossy(&out.stdout);
        let exp_cid = self.cid.as_deref().unwrap();
        assert_eq!(text.trim(), format!("{exp_cid}|/{}", self.name));
    }
}

impl Drop for ForeignContainerGuard {
    fn drop(&mut self) {
        if let Some(cid) = self.cid.take() {
            let _ = Command::new("/usr/bin/docker")
                .args(["rm", "--force", &cid])
                .output();
        }
    }
}

#[test]
fn prepare_recovers_and_disposes_lost_result_inspection_container_and_returns_unknown() {
    run_as_root_with_witness(
        module_path!(),
        "prepare_recovers_and_disposes_lost_result_inspection_container_and_returns_unknown",
        || {
            let ws = TestWorkspace::create("lostctr", true, true);
            let env = ws.deploy_env(false);
            let foreign_name = format!("dw-foreign-sentinel-{}", os_random_hex(4).unwrap());
            let foreign =
                ForeignContainerGuard::create(&foreign_name, &ws.image_digest, "foreign-op");
            let before_ctrs = docker_container_names();
            let old_hashes = snapshot_binary_hashes(&ws.install_bin_dir);
            let observed = Rc::new(RefCell::new(None::<(String, String, String)>));
            let obs_clone = Rc::clone(&observed);
            let expected_image = ws.image_digest.clone();
            test_hooks::set_container_created_hook(Some(Box::new(move |op_ref, cname, cid| {
                let insp = Command::new("/usr/bin/docker")
                    .args([
                        "inspect",
                        "--format",
                        "{{.Id}}|{{.State.Running}}|{{.Image}}|{{index .Config.Labels \"org.duskweave.owner\"}}|{{index .Config.Labels \"org.duskweave.op\"}}",
                        cid,
                    ])
                    .output()
                    .expect("independent docker inspect on created container");
                assert!(insp.status.success());
                let row = String::from_utf8_lossy(&insp.stdout);
                assert_eq!(
                    row.trim(),
                    format!("{cid}|false|{expected_image}|public-https-deployment-r1|{op_ref}")
                );
                *obs_clone.borrow_mut() =
                    Some((op_ref.to_owned(), cname.to_owned(), cid.to_owned()));
            })));
            test_hooks::set_unknown_fail_stage(Some(
                "after_container_create_lost_result".to_owned(),
            ));
            let arg_s = ws.prepare_arg_strings(system_now_ms().unwrap());
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
            let err = run_prepare(&args, &env).unwrap_err();
            test_hooks::set_unknown_fail_stage(None);
            test_hooks::set_container_created_hook(None);

            assert_eq!(err.status, DeployStatus::Unknown);
            let (op_ref, cname, cid) = observed
                .borrow_mut()
                .take()
                .expect("real inspection container must be observed before lost result");
            assert!(!op_ref.is_empty() && !cname.is_empty() && cid.len() == 64);
            assert_eq!(
                docker_container_names(),
                before_ctrs,
                "recovered lost-result container must be disposed while foreign sentinel survives"
            );
            foreign.verify_intact();
            assert_eq!(snapshot_binary_hashes(&ws.install_bin_dir), old_hashes);
            assert!(!ws.report_root.join("preparation-receipt.json").exists());
            assert!(!ws.config_root.exists());
            let j: PhaseJournal = serde_json::from_str(
                &fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(j.qualification_ref, op_ref);
            assert_eq!(j.status, "UNKNOWN");
            assert!(j.replaced_leaves.is_empty());
            assert!(!j.database_custody_written);
        },
    );
}

#[test]
fn observation_failure_preserves_acquired_container_and_empty_ambiguous_keeps_unknown() {
    use super::super::super::descriptor::PublicReleaseDescriptor;
    use super::super::image::{
        derive_inspection_container_name, recover_ambiguous_container,
        verify_image_via_inspection_container,
    };
    use super::super::process::OperationBudget;

    run_as_root_with_witness(
        module_path!(),
        "observation_failure_preserves_acquired_container_and_empty_ambiguous_keeps_unknown",
        || {
            let ws = TestWorkspace::create("obsfail", true, true);
            let env = ws.deploy_env(false);
            let desc: PublicReleaseDescriptor = serde_json::from_str(
                &fs::read_to_string(ws.pkg_dir.join("release-descriptor.json")).unwrap(),
            )
            .unwrap();

            // 1. Real acquired container remains present when daemon observation fails during cleanup.
            let observed_cid = Rc::new(RefCell::new(None::<String>));
            let cid_clone = Rc::clone(&observed_cid);
            test_hooks::set_container_created_hook(Some(Box::new(move |_op, _cname, cid| {
                *cid_clone.borrow_mut() = Some(cid.to_owned());
                test_hooks::set_unknown_fail_stage(Some(
                    "image_container_observe_fault".to_owned(),
                ));
            })));
            let obs_err = verify_image_via_inspection_container(
                &env,
                &desc,
                "55555555-5555-4555-8555-555555555555",
                OperationBudget::new(),
            )
            .unwrap_err();
            test_hooks::set_unknown_fail_stage(None);
            test_hooks::set_container_created_hook(None);
            assert_eq!(obs_err.status, DeployStatus::Unknown);
            let real_cid = observed_cid
                .borrow_mut()
                .take()
                .expect("created cid observed");
            let check = Command::new("/usr/bin/docker")
                .args(["inspect", "--format", "{{.Id}}", &real_cid])
                .output()
                .expect("docker inspect after observation fault");
            assert!(
                check.status.success(),
                "real acquired container must remain present when observation port fails"
            );
            assert_eq!(String::from_utf8_lossy(&check.stdout).trim(), real_cid);
            let rm = Command::new("/usr/bin/docker")
                .args(["rm", "--force", &real_cid])
                .output()
                .expect("explicit test cleanup");
            assert!(rm.status.success());

            // 2. Empty lookup after ambiguous create does not prove disposal; keeps UNKNOWN + qref.
            let qref_amb = "66666666-6666-4666-8666-666666666666";
            test_hooks::set_unknown_fail_stage(Some("container_create_ambiguous_empty".to_owned()));
            let amb_err = verify_image_via_inspection_container(
                &env,
                &desc,
                qref_amb,
                OperationBudget::new(),
            )
            .unwrap_err();
            test_hooks::set_unknown_fail_stage(None);
            assert_eq!(amb_err.status, DeployStatus::Unknown);
            assert_eq!(
                amb_err.reason,
                format!("image_container_ambiguous_absent:{qref_amb}")
            );

            // 3. Preexisting container at derived reserved name is preserved on precheck AND recovery.
            let qref_col = "77777777-7777-4777-8777-777777777777";
            let reserved_name = derive_inspection_container_name(qref_col).unwrap();
            let foreign =
                ForeignContainerGuard::create(&reserved_name, &ws.image_digest, "unrelated-op");
            let col_err = verify_image_via_inspection_container(
                &env,
                &desc,
                qref_col,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(col_err.status, DeployStatus::Refused);
            assert_eq!(col_err.reason, "inspection_container_name_collision");
            let rec_err = recover_ambiguous_container(
                &reserved_name,
                &desc.image_digest,
                qref_col,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(rec_err.status, DeployStatus::Unknown);
            assert_eq!(rec_err.reason, "image_container_identity_mismatch");
            foreign.verify_intact();
        },
    );
}
