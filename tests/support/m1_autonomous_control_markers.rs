//! Standalone stop-marker scenario and the signal-only worker. A signal uses a
//! baseline its owner already created; it never initializes one.
use super::{child, private_root, run_control};
use crate::Fail;
use crate::m1_run::RunRequest;
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub(super) fn establish_baseline(request: &RunRequest) {
    run_control::Binding::initialize(request).unwrap();
    let qualified = run_control::Binding::qualify(request).unwrap();
    qualified.current().unwrap();
}

pub(super) fn signal_only(mode: &str, request: &RunRequest) {
    let qualified = run_control::Binding::qualify(request).unwrap();
    qualified.current().unwrap();
    let mission = &request.context.mission;
    let signaled = match mode {
        "signal_run" => run_control::signal_run(request.run_id),
        _ => run_control::signal_campaign(mission.engagement_id.0, mission.campaign_id.0),
    };
    signaled.unwrap();
    let stopped = Some(Fail::State("run_control_stopped"));
    assert_eq!(qualified.current().err(), stopped);
    assert_eq!(run_control::Binding::qualify(request).err(), stopped);
}

fn succeeds(mode: &str, root: &Path, signal: bool) {
    let mut command = child(mode, root);
    if signal {
        command.env("DW_AUTONOMOUS_SIGNAL_ONLY", "1");
    }
    let status = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mode={mode} signal={signal}");
}

/// Premise and binding metadata: `(path, bytes)` for every record.
fn metadata(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut records: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect();
    records.sort();
    records
}

#[test]
fn private_root_and_write_once_markers_refuse_traversal_and_cannot_resume() {
    let root = private_root();
    succeeds("baseline_only", &root, false);
    // The same qualifying root, named through a parent component.
    let traversal = root.join("..").join(root.file_name().unwrap());
    succeeds("reject_root", &traversal, false);
    let before = metadata(&root);
    assert_eq!(before.len(), 2, "one premise state and one run baseline");
    succeeds("signal_run", &root, true);
    succeeds("reject_root", &root, false);
    let markers: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "run-stop"))
        .collect();
    assert_eq!(markers.len(), 1);
    assert_eq!(std::fs::read(&markers[0]).unwrap(), b"STOP\n");
    assert_eq!(metadata(&root), before, "immutable metadata is retained");
}
