// Build stamping per ADR-019 Phase 1 (crabjar specs/ADRs/ADR-019): embed git
// SHA (+ dirty marker) and UTC build date so deployed daemons identify
// themselves in startup logs. Informational — builds outside a git checkout
// fall back to "unknown" rather than failing.
use std::process::Command;

fn main() {
    let run = |prog: &str, args: &[&str]| -> Option<String> {
        Command::new(prog)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };

    let sha = match run("git", &["rev-parse", "HEAD"]) {
        Some(sha) => match run("git", &["status", "--porcelain"]) {
            Some(status) if !status.is_empty() => format!("{sha}-dirty"),
            _ => sha,
        },
        None => "unknown".to_string(),
    };
    let date =
        run("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=RIOD_GIT_SHA={sha}");
    println!("cargo:rustc-env=RIOD_BUILD_DATE={date}");
    // Re-stamp when the checked-out commit changes. The dirty marker can lag
    // between HEAD/index events; it is informational, not a correctness input.
    println!("cargo:rerun-if-changed=.git/HEAD");
}