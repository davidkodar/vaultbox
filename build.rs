use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    // No timestamp or local paths in the binary: identical source has a stable label.
    let root = env::var("CARGO_MANIFEST_DIR").expect("Cargo supplies the source directory");
    env::set_current_dir(&root).expect("Source directory is accessible");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    // A source archive may sit inside another repository. Never attribute that
    // enclosing repository's commit to Vaultbox.
    let own_repository = git(&["rev-parse", "--show-toplevel"])
        .is_some_and(|p| Path::new(&p).canonicalize().ok() == Path::new(&root).canonicalize().ok());
    let mut revision = "unknown".to_owned();
    let mut state = "source archive";
    if own_repository {
        for name in ["HEAD", "index", "packed-refs"] {
            if let Some(path) = git(&["rev-parse", "--git-path", name])
                && Path::new(&path).exists()
            {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        if let Some(reference) = git(&["symbolic-ref", "-q", "HEAD"])
            && let Some(path) = git(&["rev-parse", "--git-path", &reference])
        {
            println!("cargo:rerun-if-changed={path}");
        }
        if let Some(paths) = git(&["ls-files"]) {
            for path in paths.lines() {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        if let Some(hash) = git(&["rev-parse", "--verify", "HEAD"])
            && hash.len() >= 12
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            revision = hash[..12].to_owned();
        }
        state = match git(&["status", "--porcelain", "--untracked-files=normal"]) {
            Some(status) if status.is_empty() => "clean",
            Some(_) => "modified source",
            None => "source state unknown",
        };
    }
    println!("cargo:rustc-env=VAULTBOX_REVISION={revision}");
    println!("cargo:rustc-env=VAULTBOX_SOURCE_STATE={state}");
}
