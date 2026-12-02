//! Computes a build-time source/asset fingerprint (`GH_QA_CODE_SHA256`) for `gh-sim qa` caching.
//!
//! Normalizes ONLY crate version literals (`[workspace.package]` in `Cargo.toml`, `gh-*` crate
//! versions in `Cargo.lock`, and `APP_VERSION`/`SCRIPT_VERSION`/`HOST_VERSION` in `gh-core`) plus
//! ignores `gh-app/build.rs` commit/version stamping so non-QA commits and version bumps reuse
//! passing `qa` cache entries while any real Rust/CV/asset edit deterministically invalidates them.

#[path = "../gh-core/src/sha256.rs"]
#[allow(dead_code)]
mod sha256;

use sha256::Sha256;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn emit_rerun_path(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
}

fn collect_dir_files(
    root: &Path,
    repo_root: &Path,
    out: &mut Vec<(String, PathBuf)>,
    dirs_seen: &mut BTreeSet<PathBuf>,
) {
    if !root.is_dir() {
        return;
    }
    if dirs_seen.insert(root.to_path_buf()) {
        emit_rerun_path(root);
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "target" || name == ".git" {
            continue;
        }
        if p.is_dir() {
            collect_dir_files(&p, repo_root, out, dirs_seen);
        } else if p.is_file() {
            let rel = p
                .strip_prefix(repo_root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, p));
        }
    }
}

fn normalize_workspace_cargo_toml(raw: &str) -> Vec<u8> {
    let mut out = String::with_capacity(raw.len());
    let mut in_ws_pkg = false;
    for line in raw.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_ws_pkg = trimmed == "[workspace.package]";
        }
        if in_ws_pkg && trimmed.starts_with("version = \"") {
            out.push_str("version = \"<workspace>\"\n");
        } else {
            out.push_str(line);
        }
    }
    out.into_bytes()
}

fn normalize_cargo_lock(raw: &str) -> Vec<u8> {
    let mut out = String::with_capacity(raw.len());
    let mut in_gh_pkg = false;
    for line in raw.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            in_gh_pkg = false;
        } else if trimmed.starts_with("name = \"gh-") {
            in_gh_pkg = true;
        } else if in_gh_pkg && trimmed.starts_with("version = \"") {
            out.push_str("version = \"<workspace>\"\n");
            continue;
        }
        out.push_str(line);
    }
    out.into_bytes()
}

fn is_version_const_line(trimmed: &str) -> Option<&'static str> {
    for (prefix, norm) in [
        (
            "pub const APP_VERSION: &str = \"",
            "pub const APP_VERSION: &str = \"<ver>\";\n",
        ),
        (
            "pub const SCRIPT_VERSION: &str = \"",
            "pub const SCRIPT_VERSION: &str = \"<ver>\";\n",
        ),
        (
            "pub const HOST_VERSION: &str = \"",
            "pub const HOST_VERSION: &str = \"<ver>\";\n",
        ),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && let Some(end) = rest.find("\";")
            && end + 2 == rest.len()
        {
            return Some(norm);
        }
    }
    None
}

fn normalize_gh_core_lib(raw: &str) -> Vec<u8> {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        if let Some(norm) = is_version_const_line(line.trim()) {
            out.push_str(norm);
        } else {
            out.push_str(line);
        }
    }
    out.into_bytes()
}

fn hash_qa_sources(manifest_dir: &Path) -> String {
    let rust_dir = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(manifest_dir);
    let repo_root = rust_dir.parent().unwrap_or(rust_dir);

    let mut hasher = Sha256::new();
    for key in ["PROFILE", "OPT_LEVEL", "DEBUG", "TARGET"] {
        let val = std::env::var(key).unwrap_or_default();
        hasher.update(key.as_bytes());
        hasher.update(b"=");
        hasher.update(val.as_bytes());
        hasher.update(b"\n");
    }

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut dirs_seen = BTreeSet::new();

    for top_file in [rust_dir.join("Cargo.toml"), rust_dir.join("Cargo.lock")] {
        if top_file.is_file() {
            let rel = top_file
                .strip_prefix(repo_root)
                .unwrap_or(&top_file)
                .to_string_lossy()
                .replace('\\', "/");
            files.push((rel, top_file));
        }
    }

    collect_dir_files(&repo_root.join("assets"), repo_root, &mut files, &mut dirs_seen);

    for krate in [
        "gh-core",
        "gh-cv",
        "gh-win32",
        "gh-hud",
        "gh-net",
        "gh-app",
        "gh-sim",
    ] {
        let kdir = rust_dir.join("crates").join(krate);
        if dirs_seen.insert(kdir.clone()) {
            emit_rerun_path(&kdir);
        }
        for sub in ["Cargo.toml", "build.rs"] {
            if krate == "gh-app" && sub == "build.rs" {
                continue;
            }
            let fp = kdir.join(sub);
            if fp.is_file() {
                let rel = fp
                    .strip_prefix(repo_root)
                    .unwrap_or(&fp)
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((rel, fp));
            }
        }
        collect_dir_files(&kdir.join("src"), repo_root, &mut files, &mut dirs_seen);
    }

    files.retain(|(rel, _)| {
        !rel.starts_with("assets/icons/")
            && !matches!(
                rel.as_str(),
                "rust/crates/gh-sim/src/frames.rs" | "rust/crates/gh-sim/src/web_bench.rs"
            )
    });
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.dedup_by(|a, b| a.0 == b.0);

    for (rel, path) in &files {
        emit_rerun_path(path);
        hasher.update(b"FILE:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let bytes = fs::read(path).unwrap_or_default();
        match rel.as_str() {
            "rust/Cargo.toml" => {
                let norm = normalize_workspace_cargo_toml(&String::from_utf8_lossy(&bytes));
                hasher.update(&norm);
            }
            "rust/Cargo.lock" => {
                let norm = normalize_cargo_lock(&String::from_utf8_lossy(&bytes));
                hasher.update(&norm);
            }
            "rust/crates/gh-core/src/lib.rs" => {
                let norm = normalize_gh_core_lib(&String::from_utf8_lossy(&bytes));
                hasher.update(&norm);
            }
            _ => hasher.update(&bytes),
        }
        hasher.update(b"\n");
    }

    hasher.finalize_hex()
}

fn hash_cv_src_tree(manifest_dir: &Path) -> String {
    let rust_dir = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(manifest_dir);
    let repo_root = rust_dir.parent().unwrap_or(rust_dir);
    let cv_src_dir = rust_dir.join("crates").join("gh-cv").join("src");

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut dirs_seen = BTreeSet::new();
    collect_dir_files(&cv_src_dir, repo_root, &mut files, &mut dirs_seen);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.dedup_by(|a, b| a.0 == b.0);

    let mut hasher = Sha256::new();
    for (rel, path) in &files {
        emit_rerun_path(path);
        hasher.update(b"FILE:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let bytes = fs::read(path).unwrap_or_default();
        hasher.update(&bytes);
        hasher.update(b"\n");
    }
    hasher.finalize_hex()
}

fn main() {
    println!("cargo:rerun-if-env-changed=PROFILE");
    println!("cargo:rerun-if-env-changed=OPT_LEVEL");
    println!("cargo:rerun-if-env-changed=DEBUG");
    println!("cargo:rerun-if-env-changed=TARGET");

    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let digest = hash_qa_sources(&manifest_dir);
    println!("cargo:rustc-env=GH_QA_CODE_SHA256={digest}");
    let cv_digest = hash_cv_src_tree(&manifest_dir);
    println!("cargo:rustc-env=GH_CV_SRC_SHA256={cv_digest}");
}
