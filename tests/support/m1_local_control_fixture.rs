#![allow(dead_code)]

#[path = "../../src"]
mod control_host {
    pub(super) use duskweave as control_domain;
    #[allow(dead_code)]
    pub(super) mod m1_run_control;
}

use duskweave::m1_run::RunRequest;
use std::path::Path;

pub fn initialize(root: &Path, request: &RunRequest) {
    control_host::m1_run_control::Binding::initialize_with_root(root, request)
        .expect("fixture local-control baseline initialization");
}

pub fn is_stopped(root: &Path, request: &RunRequest) -> bool {
    matches!(
        control_host::m1_run_control::Binding::qualify_with_root(root, request),
        Err(duskweave::Fail::State("run_control_stopped"))
    )
}
