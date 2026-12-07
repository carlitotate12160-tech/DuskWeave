//! Fixed root boundary. No command arguments, environment overrides or ordinary raw output.
#![forbid(unsafe_code)]
#[cfg(target_os = "linux")]
mod admission;
#[cfg(target_os = "linux")]
mod attempt;
#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod custody;
#[cfg(target_os = "linux")]
mod docker;
#[cfg(target_os = "linux")]
mod network;
#[cfg(target_os = "linux")]
mod qualification;
#[cfg(target_os = "linux")]
mod relay;

fn run() -> i32 {
    #[cfg(target_os = "linux")]
    let accepted = admission::serve().is_ok();
    #[cfg(not(target_os = "linux"))]
    let accepted = false;
    if !accepted { 1 } else { 0 }
}

fn main() {
    std::process::exit(run());
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../../tests/dw_qualify/dev_host_native.rs"]
mod dev_host_native;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprivileged_launcher_run_refuses() {
        assert_eq!(run(), 1);
    }
}
