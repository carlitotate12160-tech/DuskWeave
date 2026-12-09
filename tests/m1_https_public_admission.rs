//! Public HTTPS campaign admission (`DW-M1-PUBLIC-HTTPS-ADMISSION-R1`) integration target.
#[path = "support/registration_db.rs"]
mod db_support;
#[path = "support/m1_genai_fixture.rs"]
mod fixture;
#[path = "support/m1_https_loop.rs"]
mod https_support;
#[path = "support/m1_https_lab.rs"]
mod lab_support;
#[cfg(target_os = "linux")]
#[path = "support/m1_public_https_pair.rs"]
mod public_pair;
#[path = "support/m1_public_https_process.rs"]
mod public_process;
#[path = "support/m1_run.rs"]
mod run_support;
#[path = "support/m1_terrain_context.rs"]
mod terrain;

use terrain::terrain_support::native;

#[path = "m1_https_public_admission/admission.rs"]
mod admission;
#[path = "m1_https_public_admission/decision.rs"]
mod decision;
#[path = "m1_https_public_admission/decision_context.rs"]
mod decision_context;
#[path = "m1_https_public_admission/decision_context_catalog.rs"]
mod decision_context_catalog;
#[path = "m1_https_public_admission/decision_context_fixture.rs"]
mod decision_context_fixture;
#[path = "m1_https_public_admission/decision_context_upgrade.rs"]
mod decision_context_upgrade;
#[path = "m1_https_public_admission/fixture.rs"]
mod pub_fixture;
#[path = "m1_https_public_admission/public_head.rs"]
mod public_head;
#[path = "m1_https_public_admission/public_head_decision.rs"]
mod public_head_decision;
#[path = "m1_https_public_admission/public_head_fencing.rs"]
mod public_head_fencing;
#[path = "m1_https_public_admission/public_head_fixture.rs"]
mod public_head_fixture;
#[path = "m1_https_public_admission/public_head_protocol.rs"]
mod public_head_protocol;
#[path = "m1_https_public_admission/public_head_source.rs"]
mod public_head_source;
#[path = "m1_https_public_admission/public_head_upgrade.rs"]
mod public_head_upgrade;
#[cfg(target_os = "linux")]
#[path = "m1_https_public_admission/public_head_worker.rs"]
mod public_head_worker;
#[path = "m1_https_public_admission/upgrade.rs"]
mod upgrade;
#[path = "m1_https_public_admission/window.rs"]
mod window;
