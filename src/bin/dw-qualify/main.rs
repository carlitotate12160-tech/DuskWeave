//! Opt-in operator checks, separate from campaign processes. Standard library only
//! for link checking so CI can compile this entrypoint directly with rustc; Cargo
//! `--features operator-tooling` enables public release packaging/verification.
#![forbid(unsafe_code)]
mod links;
mod markdown;
#[cfg(all(feature = "operator-tooling", target_os = "linux"))]
mod public_release;

use std::path::Path;
use std::process::ExitCode;

fn run_check_links(root: &Path) -> ExitCode {
    match links::check(root) {
        Ok(report) => {
            println!("OK relative links: {}", report.ok);
            println!("Broken relative links: {}", report.broken.len());
            println!("Broken anchors: {}", report.bad_anchor.len());
            println!("External links (not fetched): {}", report.external);
            for issue in report.broken.iter().chain(&report.bad_anchor) {
                println!("  {issue}");
            }
            ExitCode::from(u8::from(
                !report.broken.is_empty() || !report.bad_anchor.is_empty(),
            ))
        }
        Err(_) => {
            eprintln!("link_check_io_failed");
            ExitCode::from(2)
        }
    }
}

#[cfg(all(feature = "operator-tooling", target_os = "linux"))]
fn dispatch_operator(cmd: &str, rest: &[&str]) -> Option<ExitCode> {
    match cmd {
        "public-release" => Some(public_release::run(rest)),
        "dev-deploy" => Some(public_release::run_dev_deploy(rest)),
        _ => None,
    }
}

#[cfg(all(feature = "operator-tooling", not(target_os = "linux")))]
fn dispatch_operator(cmd: &str, _rest: &[&str]) -> Option<ExitCode> {
    if matches!(cmd, "public-release" | "dev-deploy") {
        println!("{{\"status\":\"REFUSED\",\"reason\":\"unsupported_platform\"}}");
        Some(ExitCode::from(1))
    } else {
        None
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parts: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["check-links", "--root", root] = parts.as_slice() {
        return run_check_links(Path::new(root));
    }
    #[cfg(feature = "operator-tooling")]
    if let Some((&cmd, rest)) = parts.split_first()
        && let Some(code) = dispatch_operator(cmd, rest)
    {
        return code;
    }
    eprintln!("usage: dw-qualify check-links --root DIRECTORY");
    #[cfg(feature = "operator-tooling")]
    eprintln!(
        "       dw-qualify public-release <package|verify|prepare-deployment|reconcile-deployment|candidate-bridge> ..."
    );
    #[cfg(feature = "operator-tooling")]
    eprintln!(
        "       dw-qualify dev-deploy <--input REQUEST_FILE | --inspect --operation-id UUID>"
    );
    ExitCode::from(2)
}

#[cfg(test)]
#[path = "../../../tests/dw_qualify/links.rs"]
mod tests;
