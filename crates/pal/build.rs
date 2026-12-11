//! Embeds the git revision in `pal --version` (`PAL_GIT_REV`). Builds outside a git checkout
//! (source tarballs) get `unknown`; `PAL_GIT_REV` in the environment overrides it.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PAL_GIT_REV");
    let rev = std::env::var("PAL_GIT_REV")
        .ok()
        .filter(|r| !r.is_empty())
        .or_else(git_rev)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=PAL_GIT_REV={rev}");
}

fn git_rev() -> Option<String> {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    let top = run(&manifest, &["rev-parse", "--show-toplevel"])?;
    // Rebuild when HEAD moves (checkout, commit). No dirty flag: edits to the working tree
    // do not rerun this script, so it would go stale.
    let git_dir = run(&manifest, &["rev-parse", "--absolute-git-dir"])?;
    println!(
        "cargo:rerun-if-changed={}",
        Path::new(&git_dir).join("HEAD").display()
    );
    if let Some(head_ref) = run(&manifest, &["symbolic-ref", "-q", "HEAD"]) {
        let p = Path::new(&git_dir).join(head_ref);
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    run(&top, &["rev-parse", "--short=10", "HEAD"])
}

fn run(dir: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}
