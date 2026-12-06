//! Fixed production layout constants and deployment environment configuration.

use super::super::descriptor::RELEASE_BASELINE_COMMIT;
use super::input::{DRes, system_now_ms};
use std::path::PathBuf;

pub(super) const PROD_OPERATOR_SOURCE: &str = "/srv/duskweave/src/public-https-deployment-r1";
pub(super) const PROD_REPORT_ROOT: &str = "/srv/duskweave/reports/public-https-deployment-r1";
pub(super) const PROD_CONFIG_ROOT: &str = "/etc/duskweave/m1/public-https-deployment-r1";
pub(super) const PROD_INSTALL_BIN_DIR: &str = "/usr/local/libexec/duskweave";
pub(super) const PROD_ACTIVE_MANIFEST: &str = "/etc/duskweave/m1/deployment.json";
pub(super) const PROD_LOCK_PATH: &str = "/run/duskweave/public-https-deployment.lock";
pub(super) const PROD_CORE_UID_PATH: &str = "/srv/duskweave/.core-account-uid";
pub(super) const PROD_SUDOERS_PATH: &str = "/etc/sudoers.d/duskweave-m1-launcher";
pub(super) const PROD_LIVE_DNS_OWNER_PATH: &str = "/etc/duskweave/m1/.live-dns-owner";
pub(super) const PROD_CONTROL_ROOT: &str = "/run/duskweave/m1";
pub(super) const PROD_LAUNCHER_ROOT: &str = "/run/duskweave/launcher";
pub(super) const PROD_NETNS_DIR: &str = "/run/netns";
pub(super) const PROD_PROC_ROOT: &str = "/proc";
pub(super) const PROD_PASSWD_PATH: &str = "/etc/passwd";
pub(super) const PROD_GROUP_PATH: &str = "/etc/group";
pub(super) const PROD_CORE_ACCOUNT: &str = "duskweave-core";
pub(super) const PROD_PG_CONTAINER: &str = "dw-live-dns-20261030-pg";
pub(super) const PROD_PG_IMAGE: &str =
    "postgres@sha256:ac359420747e1f5f8ac4d23f40d7ce022c0a39090ed6cdd8dde5f596affbe41d";
pub(super) const PROD_DATABASE: &str = "dw_native_public_https_deploy_r1_20261202";
pub(super) const PROD_ROLE_PREFIX: &str = "dw_pdc_r1";
pub(super) const EXPECTED_SUDOERS: &str =
    "duskweave-core ALL=(root) NOPASSWD: /usr/local/libexec/duskweave/dw-boundary-launcher \"\"\n";
pub(super) const EXPECTED_LIVE_DNS_OWNER: &str = "DW-IMPLEMENT-M1-LIVE-DNS-GENAI";
pub(super) const RETAINED_QUIESCENCE_DBS: [&str; 4] = [
    "dw_native_final_release_qual_20261110b",
    "dw_native_diag_release_20261111r1",
    "dw_native_provider_confirm_20261111r1",
    "dw_native_prop_diag_green2suite_20261111r1",
];

#[derive(Clone)]
pub(super) struct DeployEnv {
    pub stop_at: PathBuf,
    pub expected_uids: Vec<u32>,
    pub operator_exe_uids: Vec<u32>,
    pub operator_source_root: PathBuf,
    pub operator_baseline_commit: Option<String>,
    pub operator_exe_override: Option<PathBuf>,
    pub report_root: PathBuf,
    pub config_root: PathBuf,
    pub install_bin_dir: PathBuf,
    pub active_manifest_path: PathBuf,
    pub lock_path: PathBuf,
    pub core_uid_path: PathBuf,
    pub sudoers_path: PathBuf,
    pub expected_sudoers: String,
    pub verify_visudo: bool,
    pub live_dns_owner_path: PathBuf,
    pub control_root: PathBuf,
    pub launcher_root: PathBuf,
    pub netns_dir: PathBuf,
    pub proc_root: PathBuf,
    pub passwd_path: PathBuf,
    pub group_path: PathBuf,
    pub core_account_name: String,
    pub pg_container: String,
    pub expected_pg_image: Option<String>,
    pub require_log_driver_none: bool,
    pub pg_host: String,
    pub pg_port: u16,
    pub database: String,
    pub role_prefix: String,
    pub retained_dbs: Vec<String>,
    pub allow_synthetic_bundle: bool,
    pub require_root_euid: bool,
}

impl DeployEnv {
    pub(super) fn production() -> Self {
        Self {
            stop_at: "/".into(),
            expected_uids: vec![0],
            operator_exe_uids: vec![0],
            operator_source_root: PROD_OPERATOR_SOURCE.into(),
            operator_baseline_commit: Some(RELEASE_BASELINE_COMMIT.to_owned()),
            operator_exe_override: None,
            report_root: PROD_REPORT_ROOT.into(),
            config_root: PROD_CONFIG_ROOT.into(),
            install_bin_dir: PROD_INSTALL_BIN_DIR.into(),
            active_manifest_path: PROD_ACTIVE_MANIFEST.into(),
            lock_path: PROD_LOCK_PATH.into(),
            core_uid_path: PROD_CORE_UID_PATH.into(),
            sudoers_path: PROD_SUDOERS_PATH.into(),
            expected_sudoers: EXPECTED_SUDOERS.to_owned(),
            verify_visudo: true,
            live_dns_owner_path: PROD_LIVE_DNS_OWNER_PATH.into(),
            control_root: PROD_CONTROL_ROOT.into(),
            launcher_root: PROD_LAUNCHER_ROOT.into(),
            netns_dir: PROD_NETNS_DIR.into(),
            proc_root: PROD_PROC_ROOT.into(),
            passwd_path: PROD_PASSWD_PATH.into(),
            group_path: PROD_GROUP_PATH.into(),
            core_account_name: PROD_CORE_ACCOUNT.to_owned(),
            pg_container: PROD_PG_CONTAINER.to_owned(),
            expected_pg_image: Some(PROD_PG_IMAGE.to_owned()),
            require_log_driver_none: true,
            pg_host: "127.0.0.1".to_owned(),
            pg_port: 5432,
            database: PROD_DATABASE.to_owned(),
            role_prefix: PROD_ROLE_PREFIX.to_owned(),
            retained_dbs: RETAINED_QUIESCENCE_DBS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            allow_synthetic_bundle: false,
            require_root_euid: true,
        }
    }

    pub(super) fn now_ms(&self) -> DRes<i64> {
        super::test_now_ms().unwrap_or_else(system_now_ms)
    }
}
