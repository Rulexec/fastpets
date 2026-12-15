//! Workspace helper tasks, so that `cargo xtask check` (and the
//! `cargo check-all` alias) runs the full local check suite:
//!
//! 1. `cargo fmt --all -- --check`
//! 2. `cargo clippy --all-targets -- -D warnings`
//! 3. `cargo test --workspace`
//!
//! Each step runs with the workspace root as the working directory; the
//! first failing step is forwarded with its exit code.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let task = std::env::args().nth(1).unwrap_or_default();
    let root = workspace_root();
    match task.as_str() {
        "check" => check(&root),
        other => {
            eprintln!("usage: cargo xtask <task>");
            eprintln!("tasks:");
            eprintln!("  check   fmt --check + clippy -D warnings + test --workspace");
            if !other.is_empty() {
                eprintln!("unknown task: {other}");
            }
            std::process::exit(2);
        }
    }
}

fn check(root: &Path) -> ! {
    run(root, &["fmt", "--all", "--", "--check"]);
    run(root, &["clippy", "--all-targets", "--", "-D", "warnings"]);
    run(root, &["test", "--workspace"]);
    std::process::exit(0);
}

/// Run `cargo <args>` in `root`, forwarding the exit status on failure.
fn run(root: &Path, args: &[&str]) {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(&cargo)
        .args(args)
        .current_dir(root)
        .status()
        .unwrap_or_else(|e| panic!("failed to spawn `cargo {args:?}`: {e}"));
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}

/// The workspace root is two levels above this crate's manifest dir
/// (`<root>/crates/xtask`).
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("CARGO_MANIFEST_DIR should be <root>/crates/xtask")
        .to_path_buf()
}

/// Smoke test: crate identity and workspace-root discovery are stable.
#[cfg(test)]
mod tests {
    use super::workspace_root;

    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "xtask");
    }

    #[test]
    fn workspace_root_points_at_root_cargo_toml() {
        assert!(workspace_root().join("Cargo.toml").is_file());
    }
}
