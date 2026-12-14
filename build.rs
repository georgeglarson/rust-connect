//! Stamp the build with its git sha (vk #973). The installed daemon trailed
//! main for six days once and three days again in the same month; each
//! time it was caught by comparing file mtimes. `rust-connect --version`
//! and `GET /api/v1/health` report `RC_GIT_SHA` so a lint can compare the
//! running binary to `origin/main`. Falls back to "unknown" outside a git
//! checkout (a source tarball, a vendored build).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;

#[path = "src/l10n/po.rs"]
mod po;

/// `po/*.po` as `src/l10n/mod.rs` includes them.
fn translations() {
    println!("cargo:rerun-if-changed=po");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets it"));
    let files = std::fs::read_dir("po").expect("po/ is there");
    let mut files: Vec<_> = files.map(|file| file.expect("is read").path()).collect();
    files.retain(|file| file.extension().is_some_and(|is| is == "po"));
    files.sort();
    let mut all = "pub static ALL: &[(&str, &[u8])] = &[\n".to_string();
    for file in files {
        println!("cargo:rerun-if-changed={}", file.display());
        let language = file.file_stem().expect("has one").to_string_lossy();
        let text = std::fs::read_to_string(&file).expect("is text");
        let texts = po::parse(&text).unwrap_or_else(|e| panic!("{}, {e}", file.display()));
        let texts: BTreeMap<_, _> = texts.into_iter().collect();
        let json = serde_json::to_vec(&texts).expect("is JSON");
        let best = flate2::Compression::best();
        let mut packed = flate2::write::DeflateEncoder::new(Vec::new(), best);
        packed.write_all(&json).expect("is packed");
        let to = out.join(format!("{language}.texts"));
        std::fs::write(&to, packed.finish().expect("is packed")).expect("is written");
        writeln!(all, "    ({language:?}, include_bytes!({to:?})),").expect("is written");
    }
    all.push_str("];\n");
    std::fs::write(out.join("texts.rs"), all).expect("is written");
}

fn main() {
    translations();
    let sha = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let dirty = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);
    println!("cargo:rustc-env=RC_GIT_SHA={sha}");
    println!(
        "cargo:rustc-env=RC_GIT_DIRTY={}",
        if dirty { "1" } else { "0" }
    );
    // Re-stamp when HEAD moves (branch switch, commit, rebase).
    println!("cargo:rerun-if-changed=.git/HEAD");
    if let Ok(head) = std::fs::read_to_string(".git/HEAD") {
        if let Some(reference) = head.strip_prefix("ref: ") {
            println!("cargo:rerun-if-changed=.git/{}", reference.trim());
        }
    }
}
