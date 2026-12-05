//! Reserved never-started inspection container identity, exact daemon observation, and verified disposal.

use super::super::super::descriptor::{is_hex_lower, sha256_hex};
use super::super::input::{DRes, DeployError};
use super::super::process::{OperationBudget, run_docker_status};

pub(super) const OWNER_LABEL: &str = "public-https-deployment-r1";
const INSPECT_FMT: &str = "{{.Id}}|{{.Name}}|{{.State.Running}}|{{.State.Status}}|{{.HostConfig.NetworkMode}}|{{.Image}}|{{index .Config.Labels \"org.duskweave.owner\"}}|{{index .Config.Labels \"org.duskweave.op\"}}";

pub(super) struct ContainerInspectMeta {
    pub id: String,
    pub name: String,
    pub running: String,
    pub status: String,
    pub network_mode: String,
    pub image: String,
    pub owner_label: String,
    pub op_label: String,
}

pub(in super::super) fn derive_inspection_container_name(op_ref: &str) -> DRes<String> {
    let safe = !op_ref.is_empty()
        && op_ref.len() <= 64
        && op_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !safe {
        return Err(DeployError::refused("inspection_op_ref_invalid"));
    }
    let digest = sha256_hex(op_ref.as_bytes());
    Ok(format!("dw-pdc-inspect-{}", &digest[..32]))
}

fn parse_ps_row(line: &str) -> DRes<(String, String)> {
    let Some((id, name)) = line.split_once('|') else {
        return Err(DeployError::unknown(
            "image_container_observation_malformed",
        ));
    };
    if id.is_empty() || name.is_empty() {
        return Err(DeployError::unknown(
            "image_container_observation_malformed",
        ));
    }
    Ok((id.to_owned(), name.to_owned()))
}

fn list_containers_by_filter(filter: &str, budget: OperationBudget) -> DRes<Vec<(String, String)>> {
    super::super::check_test_unknown("image_container_observe_fault")?;
    let out = run_docker_status(
        &[
            "ps",
            "-a",
            "--no-trunc",
            "--filter",
            filter,
            "--format",
            "{{.ID}}|{{.Names}}",
        ],
        budget,
    )
    .map_err(|_| DeployError::unknown("image_container_observation_failed"))?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("image_container_observation_failed"));
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| DeployError::unknown("image_container_observation_malformed"))?;
    let mut rows = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        rows.push(parse_ps_row(line)?);
    }
    Ok(rows)
}

pub(super) fn ensure_inspection_name_absent(cname: &str, budget: OperationBudget) -> DRes<()> {
    let filter = format!("name=^/{cname}$");
    let rows = list_containers_by_filter(&filter, budget)?;
    if rows.iter().any(|(_, name)| name == cname) {
        return Err(DeployError::refused("inspection_container_name_collision"));
    }
    Ok(())
}

pub(super) fn inspect_container_metadata(
    target: &str,
    budget: OperationBudget,
) -> DRes<ContainerInspectMeta> {
    super::super::check_test_unknown("image_container_observe_fault")?;
    let out = run_docker_status(&["inspect", "--format", INSPECT_FMT, target], budget)
        .map_err(|_| DeployError::unknown("image_container_observation_failed"))?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("image_container_observation_failed"));
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| DeployError::unknown("image_container_observation_malformed"))?;
    let parts: Vec<&str> = text.trim().split('|').collect();
    if parts.len() != 8 || !is_hex_lower(parts[0], 64) {
        return Err(DeployError::unknown(
            "image_container_observation_malformed",
        ));
    }
    Ok(ContainerInspectMeta {
        id: parts[0].to_owned(),
        name: parts[1].to_owned(),
        running: parts[2].to_owned(),
        status: parts[3].to_owned(),
        network_mode: parts[4].to_owned(),
        image: parts[5].to_owned(),
        owner_label: parts[6].to_owned(),
        op_label: parts[7].to_owned(),
    })
}

pub(super) fn verify_container_matches(
    meta: &ContainerInspectMeta,
    expected_id: Option<&str>,
    cname: &str,
    image_digest: &str,
    op_ref: &str,
) -> DRes<()> {
    let expected_name = format!("/{cname}");
    let id_ok = expected_id.is_none_or(|exp| meta.id == exp);
    let fields_ok = [
        id_ok,
        meta.name == expected_name,
        meta.running == "false",
        meta.status == "created",
        meta.network_mode == "none",
        meta.image == image_digest,
        meta.owner_label == OWNER_LABEL,
        meta.op_label == op_ref,
    ]
    .into_iter()
    .all(|ok| ok);
    if !fields_ok {
        return Err(DeployError::unknown("image_container_identity_mismatch"));
    }
    Ok(())
}

pub(super) fn verify_never_started_container(
    cid: &str,
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let meta = inspect_container_metadata(cid, budget)?;
    verify_container_matches(&meta, Some(cid), cname, image_digest, op_ref).map_err(|e| {
        if e.reason == "image_container_identity_mismatch" {
            DeployError::refused("inspection_container_state_invalid")
        } else {
            e
        }
    })
}

pub(super) fn acquire_inspection_container(
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    work_budget: OperationBudget,
) -> DRes<String> {
    super::super::check_test_unknown("container_create_ambiguous_empty")?;
    let op_lbl = format!("org.duskweave.op={op_ref}");
    let owner_lbl = format!("org.duskweave.owner={OWNER_LABEL}");
    let create_out = run_docker_status(
        &[
            "create",
            "--name",
            cname,
            "--label",
            &owner_lbl,
            "--label",
            &op_lbl,
            "--network",
            "none",
            "--read-only",
            "--log-driver",
            "none",
            "--entrypoint",
            "/dw-dns-exporter",
            image_digest,
        ],
        work_budget,
    )?;
    if create_out.code != Some(0) {
        return Err(DeployError::unknown("inspection_container_create_failed"));
    }
    let cid = String::from_utf8(create_out.stdout)
        .map_err(|_| DeployError::unknown("inspection_container_id_invalid"))?
        .trim()
        .to_owned();
    if !is_hex_lower(&cid, 64) {
        return Err(DeployError::unknown("inspection_container_id_invalid"));
    }
    super::super::observe_container_created(op_ref, cname, &cid);
    super::super::check_test_unknown("after_container_create_lost_result")?;
    Ok(cid)
}

fn confirm_absent_by_id(cid: &str, budget: OperationBudget) -> DRes<()> {
    let filter = format!("id={cid}");
    let rows = list_containers_by_filter(&filter, budget)?;
    if rows.iter().any(|(id, _)| id == cid) {
        return Err(DeployError::unknown("image_container_disposal_unresolved"));
    }
    Ok(())
}

fn remove_verified_container_id(
    cid: &str,
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    cleanup_budget: OperationBudget,
) -> DRes<()> {
    if super::super::check_test_fail("image_cleanup").is_err() {
        let _ = run_docker_status(&["rm", "--force", cid], cleanup_budget);
        return Err(DeployError::unknown("image_container_disposal_unresolved"));
    }
    let meta = inspect_container_metadata(cid, cleanup_budget)?;
    verify_container_matches(&meta, Some(cid), cname, image_digest, op_ref)?;
    let out = run_docker_status(&["rm", "--force", cid], cleanup_budget)
        .map_err(|_| DeployError::unknown("image_container_disposal_unresolved"))?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("image_container_disposal_unresolved"));
    }
    confirm_absent_by_id(cid, cleanup_budget)
}

pub(super) fn dispose_acquired_container(
    cid: &str,
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    cleanup_budget: OperationBudget,
) -> DRes<()> {
    let filter = format!("id={cid}");
    let rows = list_containers_by_filter(&filter, cleanup_budget)?;
    if !rows.iter().any(|(id, _)| id == cid) {
        return Ok(());
    }
    remove_verified_container_id(cid, cname, image_digest, op_ref, cleanup_budget)
}

pub(in super::super) fn recover_ambiguous_container(
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    cleanup_budget: OperationBudget,
) -> DRes<()> {
    let filter = format!("name=^/{cname}$");
    let rows = list_containers_by_filter(&filter, cleanup_budget)?;
    let matched: Vec<&String> = rows
        .iter()
        .filter(|(_, name)| name == cname)
        .map(|(id, _)| id)
        .collect();
    if matched.is_empty() {
        return Err(DeployError::unknown(format!(
            "image_container_ambiguous_absent:{op_ref}"
        )));
    }
    if matched.len() > 1 {
        return Err(DeployError::unknown(format!(
            "image_container_ambiguous_multiple:{op_ref}"
        )));
    }
    let found_id = matched[0];
    if !is_hex_lower(found_id, 64) {
        return Err(DeployError::unknown("inspection_container_id_invalid"));
    }
    remove_verified_container_id(found_id, cname, image_digest, op_ref, cleanup_budget)
}
