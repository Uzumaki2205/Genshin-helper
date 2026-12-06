#!/usr/bin/env python3
"""Bump and verify the canonical Genshin-Helper version across all repo targets.

Canonical source of truth: `extension/manifest.json` -> `"version"`.

Modes:
  python scripts/bump_version.py --check [--repo <root>]
      1. Reads `V` from `extension/manifest.json` (`X.Y.Z`).
      2. Verifies every registered target in `VERSION_TARGETS` matches `V`.
      3. Verifies workspace crate entries (`gh-*`) in `rust/Cargo.lock` match `V`.
      4. Scans tracked/untracked text files for unregistered/stray app-version
         literals (`v?5.8+`, `6+`, or `V`) outside `VERSION_TARGETS` spans and
         `STRAY_ALLOWLIST`, failing fast if any agent adds a new hardcoded
         version without using SSOT or registering it here.

  python scripts/bump_version.py <X.Y.Z> [--dry-run] [--no-lock] [--repo <root>]
      Updates all registered targets (preserving original CRLF/LF endings),
      syncs `rust/Cargo.lock` workspace versions via `cargo update -w --offline`
      (or direct lockfile patch fallback), and runs `--check`.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Callable


SEMVER_RE = re.compile(r"^\d+\.\d+\.\d+$")

# Matches app-series version strings (>= 5.8.0 or current major+) that must either be
# covered by `VERSION_TARGETS` spans or explicitly explained in `STRAY_ALLOWLIST`.
APP_SERIES_RE_TEMPLATE = r"(?<![0-9.])v?(?:5\.(?:[89]|\d{{2}})\.\d+|[6-9]\.\d+\.\d+|{cur_escaped})(?![0-9.])"


@dataclasses.dataclass(frozen=True)
class TargetRule:
    rel_path: str
    pattern: re.Pattern[str]
    expected_count: int
    build_suffix: str | None = None
    label: str = ""


def _build_targets() -> tuple[TargetRule, ...]:
    f_ms = re.MULTILINE | re.DOTALL
    return (
        TargetRule(
            "extension/manifest.json",
            re.compile(r'("version"\s*:\s*")(?P<ver>\d+\.\d+\.\d+)(")'),
            1,
            label="manifest.json version",
        ),
        TargetRule(
            "rust/Cargo.toml",
            re.compile(r'(^\[workspace\.package\]\s.*?^version\s*=\s*")(?P<ver>\d+\.\d+\.\d+)(")', f_ms),
            1,
            label="Cargo workspace.package.version",
        ),
        TargetRule(
            "rust/crates/gh-core/src/lib.rs",
            re.compile(r'(pub\s+const\s+APP_VERSION\s*:\s*&str\s*=\s*")(?P<ver>\d+\.\d+\.\d+)(";)'),
            1,
            label="gh_core::APP_VERSION",
        ),
        TargetRule(
            "rust/crates/gh-core/src/lib.rs",
            re.compile(r'(pub\s+const\s+SCRIPT_VERSION\s*:\s*&str\s*=\s*"v)(?P<ver>\d+\.\d+\.\d+)(";)'),
            1,
            label="gh_core::SCRIPT_VERSION",
        ),
        TargetRule(
            "rust/crates/gh-core/src/lib.rs",
            re.compile(r'(pub\s+const\s+HOST_VERSION\s*:\s*&str\s*=\s*")(?P<ver>\d+\.\d+\.\d+)(";)'),
            1,
            label="gh_core::HOST_VERSION",
        ),
        TargetRule(
            "installer/GenshinHelper.iss",
            re.compile(r'(#define\s+MyAppVersion\s+")(?P<ver>\d+\.\d+\.\d+)(")'),
            1,
            label="Inno Setup MyAppVersion",
        ),
        TargetRule(
            "extension/background.js",
            re.compile(r"(let\s+extVersion\s*=\s*')(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="background.js fallback extVersion",
        ),
        TargetRule(
            "extension/page_main.js",
            re.compile(r"(const\s+SCRIPT_VERSION\s*=\s*'v)(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="page_main.js SCRIPT_VERSION",
        ),
        TargetRule(
            "extension/page_main.js",
            re.compile(r"(const\s+SCRIPT_BUILD\s*=\s*')(?P<ver>\d+\.\d+\.\d+)((?:-r\d+)?';)"),
            1,
            build_suffix="-r1';",
            label="page_main.js SCRIPT_BUILD",
        ),
        TargetRule(
            "extension/provider_runtime.js",
            re.compile(r"(const\s+SCRIPT_VERSION\s*=\s*')(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="provider_runtime.js SCRIPT_VERSION",
        ),
        TargetRule(
            "extension/popup.html",
            re.compile(r'(<span class="btn-label">v)(?P<ver>\d+\.\d+\.\d+)(</span>)'),
            1,
            label="popup.html badge",
        ),
        TargetRule(
            "extension/popup.html",
            re.compile(r'(<code id="update-ver-current"[^>]*>v)(?P<ver>\d+\.\d+\.\d+)(</code>)'),
            1,
            label="popup.html update current",
        ),
        TargetRule(
            "extension/popup.html",
            re.compile(r'(<code id="update-ver-latest"[^>]*>v)(?P<ver>\d+\.\d+\.\d+)(</code>)'),
            1,
            label="popup.html update latest",
        ),
        TargetRule(
            "extension/popup.js",
            re.compile(r"(currentLastStatus\.version\)\s*:\s*')(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="popup.js footer fallback",
        ),
        TargetRule(
            "extension/popup.js",
            re.compile(r"(summary\.app_version\s*\|\|\s*')(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="popup.js report appVer",
        ),
        TargetRule(
            "extension/popup.js",
            re.compile(r"(let\s+extVer\s*=\s*')(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="popup.js report extVer",
        ),
        TargetRule(
            "extension/popup.js",
            re.compile(r"(\.getManifest\(\)\.version\)\s*\|\|\s*')(?P<ver>\d+\.\d+\.\d+)(';)"),
            1,
            label="popup.js report getManifest fallback",
        ),
        TargetRule(
            "extension/popup.js",
            re.compile(r"(\(currentLastStatus\s*&&\s*currentLastStatus\.version\)\s*\|\|\s*\r?\n\s*')(?P<ver>\d+\.\d+\.\d+)(')"),
            1,
            label="popup.js update modal curVer",
        ),
        TargetRule(
            "extension/README.md",
            re.compile(r"(# Genshin Helper — Browser Extension Control Center \(MV3, v)(?P<ver>\d+\.\d+\.\d+)(\))"),
            1,
            label="extension/README.md title",
        ),
        TargetRule(
            "PRODUCT.md",
            re.compile(r"(\*\*Genshin Helper\*\* \(`v)(?P<ver>\d+\.\d+\.\d+)(`\))"),
            1,
            label="PRODUCT.md brand version",
        ),
        TargetRule(
            "installer/install_extension.html",
            re.compile(
                r"(Browser Extension Setup \(v|Cài đặt Browser Extension \(v|Update Extension \(v|Cập nhật Extension \(v|"
                r"Updated to v|Đã cập nhật lên v|Updated v\{prev\} → v|Đã cập nhật v\{prev\} → v|"
                r"GenshinHelper-Firefox-v|switch to v|sẽ lên ngay v)(?P<ver>\d+\.\d+\.\d+)()"
            ),
            16,
            label="install_extension.html labels",
        ),
        TargetRule(
            "installer/install_extension.html",
            re.compile(r"(prevVersion !== ')(?P<ver>\d+\.\d+\.\d+)(')"),
            1,
            label="install_extension.html prevVersion guard",
        ),
        TargetRule(
            "installer/install_extension.html",
            re.compile(r"(data\.version \|\| ')(?P<ver>\d+\.\d+\.\d+)(')"),
            1,
            label="install_extension.html desktop version fallback",
        ),
        TargetRule(
            "README.md",
            re.compile(
                r'(badge/release-v|alt="Release v|alt="Genshin-Helper v|Download Setup v|'
                r"Key Features \(`v|GenshinHelper-Setup-v|GenshinHelper-Firefox-v|Default Hotkeys \(`v)"
                r"(?P<ver>\d+\.\d+\.\d+)()"
            ),
            9,
            label="README.md release references",
        ),
        TargetRule(
            "README.vi.md",
            re.compile(
                r'(badge/release-v|alt="Phiên bản v|alt="Demo Genshin-Helper v|Tải Bộ cài v|'
                r"Tính năng nổi bật \(`v|GenshinHelper-Setup-v|GenshinHelper-Firefox-v|Bảng phím tắt mặc định \(`v)"
                r"(?P<ver>\d+\.\d+\.\d+)()"
            ),
            9,
            label="README.vi.md release references",
        ),
    )


VERSION_TARGETS: tuple[TargetRule, ...] = _build_targets()

# Reviewed paths/patterns where static historical/mock version literals are intentional.
SKIP_SCAN_PATHS = {
    "AGENTS.md",
    "CLAUDE.md",
    "GEMINI.md",
    "docs/rust-migration-plan.md",
    "installer/firefox_updates.json",
    "rust/Cargo.lock",
    "scripts/bump_version.py",
}

SKIP_SCAN_PREFIXES = (".github/release-notes/",)

SKIP_SCAN_EXTS = {
    ".png", ".jpg", ".jpeg", ".webp", ".ico", ".gif", ".bmp",
    ".zip", ".xpi", ".exe", ".dll", ".pdb", ".npz", ".mp4", ".mkv", ".wav",
    ".lock", ".bin", ".icns",
}

# Synthetic update-checker/tray mock test versions (`v5.8.0`, `5.9.0`, `v6.0.0`) and pinned third-party tool versions.
STRAY_LINE_ALLOWLIST: dict[str, tuple[str, ...]] = {
    ".github/workflows/release.yml": ("choco install innosetup --version 6.7.1",),
    "rust/crates/gh-app/src/updater.rs": ("5.8.0", "5.9.0"),
    "rust/crates/gh-net/src/update_check.rs": ("v5.8.0", "v6.0.0"),
    "rust/crates/gh-win32/src/tray.rs": ("v5.8.0",),
}


def read_text_preserve_eol(path: Path) -> str:
    with path.open("r", encoding="utf-8", newline="") as fh:
        return fh.read()


def write_text_preserve_eol(path: Path, text: str) -> None:
    with path.open("w", encoding="utf-8", newline="") as fh:
        fh.write(text)


def read_canonical_version(repo_root: Path) -> str:
    manifest_path = repo_root / "extension" / "manifest.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"Missing manifest: {manifest_path}")
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    ver = str(data.get("version", "")).strip()
    if not SEMVER_RE.fullmatch(ver):
        raise ValueError(f"Invalid version in extension/manifest.json: {ver!r} (expected X.Y.Z)")
    return ver


def check_cargo_lock_workspace(repo_root: Path, expected_ver: str) -> list[str]:
    lock_path = repo_root / "rust" / "Cargo.lock"
    if not lock_path.is_file():
        return ["Missing rust/Cargo.lock"]
    raw = lock_path.read_text(encoding="utf-8")
    errors: list[str] = []
    block_re = re.compile(r'(?ms)^\[\[package\]\]\s*\nname = "(gh-[^"]+)"\s*\nversion = "([^"]+)"')
    found = 0
    for m in block_re.finditer(raw):
        found += 1
        pkg, ver = m.group(1), m.group(2)
        if ver != expected_ver:
            errors.append(f"rust/Cargo.lock package {pkg!r} has version {ver!r} != {expected_ver!r}")
    if found == 0:
        errors.append("No gh-* workspace packages found in rust/Cargo.lock")
    return errors


def _collect_repo_text_files(repo_root: Path) -> list[Path]:
    if (repo_root / ".git").exists():
        res = subprocess.run(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
        )
        if res.returncode == 0:
            out: list[Path] = []
            for rel in res.stdout.splitlines():
                rel_norm = rel.strip().replace("\\", "/")
                if not rel_norm or rel_norm in SKIP_SCAN_PATHS or rel_norm.startswith(SKIP_SCAN_PREFIXES):
                    continue
                p = repo_root / rel_norm
                if p.is_file() and p.suffix.lower() not in SKIP_SCAN_EXTS:
                    out.append(p)
            return out
    out = []
    for p in repo_root.rglob("*"):
        if not p.is_file():
            continue
        rel_norm = p.relative_to(repo_root).as_posix()
        if rel_norm.startswith((".git/", "dist/", "data/", "scratch/", ".venv/", "rust/target/")):
            continue
        if rel_norm in SKIP_SCAN_PATHS or rel_norm.startswith(SKIP_SCAN_PREFIXES) or p.suffix.lower() in SKIP_SCAN_EXTS:
            continue
        out.append(p)
    return out


def _covered_spans_by_file(repo_root: Path) -> tuple[dict[str, list[tuple[int, int]]], list[str]]:
    spans: dict[str, list[tuple[int, int]]] = {}
    errors: list[str] = []
    cache: dict[str, str] = {}
    for rule in VERSION_TARGETS:
        if rule.rel_path not in cache:
            p = repo_root / rule.rel_path
            if not p.is_file():
                errors.append(f"Missing target file: {rule.rel_path}")
                continue
            cache[rule.rel_path] = read_text_preserve_eol(p)
        text = cache[rule.rel_path]
        matches = list(rule.pattern.finditer(text))
        if len(matches) != rule.expected_count:
            errors.append(
                f"{rule.rel_path} ({rule.label}): expected {rule.expected_count} match(es), found {len(matches)}"
            )
        for m in matches:
            spans.setdefault(rule.rel_path, []).append(m.span("ver"))
    return spans, errors


def check_repo(repo_root: Path) -> tuple[str | None, list[str]]:
    errors: list[str] = []
    try:
        expected_ver = read_canonical_version(repo_root)
    except Exception as exc:
        return None, [str(exc)]

    covered_spans, span_errors = _covered_spans_by_file(repo_root)
    errors.extend(span_errors)

    # 1. Verify all registered target spans match canonical version V
    checked_cache: dict[str, str] = {}
    for rule in VERSION_TARGETS:
        p = repo_root / rule.rel_path
        if not p.is_file():
            continue
        text = checked_cache.setdefault(rule.rel_path, read_text_preserve_eol(p))
        for m in rule.pattern.finditer(text):
            got = m.group("ver")
            if got != expected_ver:
                line_no = text.count("\n", 0, m.start("ver")) + 1
                errors.append(
                    f"{rule.rel_path}:{line_no} ({rule.label}): version {got!r} != {expected_ver!r}"
                )

    # 2. Verify Cargo.lock workspace crate versions
    errors.extend(check_cargo_lock_workspace(repo_root, expected_ver))

    # 3. Anti-forget scanner for unregistered app-series versions (including new files!)
    scan_re = re.compile(APP_SERIES_RE_TEMPLATE.format(cur_escaped=re.escape(expected_ver)))
    for path in _collect_repo_text_files(repo_root):
        rel = path.relative_to(repo_root).as_posix()
        try:
            text = read_text_preserve_eol(path)
        except UnicodeDecodeError:
            continue
        file_spans = covered_spans.get(rel, [])
        allow_tokens = STRAY_LINE_ALLOWLIST.get(rel, ())
        for m in scan_re.finditer(text):
            s, e = m.span()
            if any(cs <= e and ce >= s for cs, ce in file_spans):
                continue
            line_start = text.rfind("\n", 0, s) + 1
            line_end = text.find("\n", e)
            if line_end == -1:
                line_end = len(text)
            line_text = text[line_start:line_end]
            if any(tok in line_text for tok in allow_tokens):
                continue
            line_no = text.count("\n", 0, s) + 1
            errors.append(
                f"Unregistered version literal {m.group(0)!r} at {rel}:{line_no} "
                f"(read from gh_core / manifest.json instead, or register in scripts/bump_version.py)"
            )

    return expected_ver, errors


def bump_repo(
    repo_root: Path,
    new_ver: str,
    *,
    dry_run: bool = False,
    update_lock: bool = True,
) -> tuple[list[str], list[str]]:
    if not SEMVER_RE.fullmatch(new_ver):
        return [], [f"Invalid target version {new_ver!r} (expected X.Y.Z)"]

    old_ver = read_canonical_version(repo_root)
    changed_files: list[str] = []
    errors: list[str] = []

    by_file: dict[str, list[TargetRule]] = {}
    for rule in VERSION_TARGETS:
        by_file.setdefault(rule.rel_path, []).append(rule)

    for rel_path, rules in by_file.items():
        path = repo_root / rel_path
        if not path.is_file():
            errors.append(f"Missing target file: {rel_path}")
            continue
        orig = read_text_preserve_eol(path)
        updated = orig
        for rule in rules:
            matches = list(rule.pattern.finditer(updated))
            if len(matches) != rule.expected_count:
                errors.append(
                    f"{rel_path} ({rule.label}): expected {rule.expected_count} match(es), found {len(matches)}"
                )
                continue

            def _repl(m: re.Match[str], r: TargetRule = rule) -> str:
                suffix = m.group(3)
                if r.build_suffix and old_ver != new_ver:
                    suffix = r.build_suffix
                return f"{m.group(1)}{new_ver}{suffix}"

            updated = rule.pattern.sub(_repl, updated)

        if updated != orig:
            changed_files.append(rel_path)
            if not dry_run:
                write_text_preserve_eol(path, updated)

    if errors:
        return changed_files, errors

    if not dry_run and update_lock:
        lock_path = repo_root / "rust" / "Cargo.lock"
        manifest_path = repo_root / "rust" / "Cargo.toml"
        cargo_res = subprocess.run(
            ["cargo", "update", "--workspace", "--offline", "--manifest-path", str(manifest_path)],
            cwd=repo_root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
        )
        if cargo_res.returncode != 0 and lock_path.is_file():
            raw_lock = read_text_preserve_eol(lock_path)
            patched_lock = re.sub(
                r'(?ms)(^\[\[package\]\]\s*\r?\nname = "gh-[^"]+"\s*\r?\nversion = ")([^"]+)(")',
                rf"\g<1>{new_ver}\g<3>",
                raw_lock,
            )
            if patched_lock != raw_lock:
                write_text_preserve_eol(lock_path, patched_lock)
                changed_files.append("rust/Cargo.lock")
        elif lock_path.is_file():
            changed_files.append("rust/Cargo.lock (cargo update -w)")

    if not dry_run:
        _, check_errors = check_repo(repo_root)
        errors.extend(check_errors)

    return changed_files, errors


def run_self_test(source_repo_root: Path) -> int:
    """Runs isolated pass + seeded-fault + bump roundtrip checks in a temp directory."""
    cur_ver = read_canonical_version(source_repo_root)
    rel_paths = sorted({r.rel_path for r in VERSION_TARGETS} | {"rust/Cargo.lock"})

    with tempfile.TemporaryDirectory(prefix="gh_bump_ver_test_") as td:
        tmp_root = Path(td)
        for rel in rel_paths:
            src = source_repo_root / rel
            dst = tmp_root / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)

        # 1. Clean snapshot passes check_repo
        got_ver, errs = check_repo(tmp_root)
        assert got_ver == cur_ver and not errs, f"clean snapshot failed: {errs}"

        # 2. Seeded mismatch in Cargo.toml must fail
        cargo_p = tmp_root / "rust" / "Cargo.toml"
        orig_cargo = read_text_preserve_eol(cargo_p)
        write_text_preserve_eol(cargo_p, orig_cargo.replace(f'version = "{cur_ver}"', 'version = "9.9.9"', 1))
        _, mismatch_errs = check_repo(tmp_root)
        assert mismatch_errs and any("rust/Cargo.toml" in e for e in mismatch_errs), (
            f"expected Cargo.toml mismatch failure, got: {mismatch_errs}"
        )
        write_text_preserve_eol(cargo_p, orig_cargo)

        # 3. Seeded unregistered version literal in a new file must fail
        rogue_p = tmp_root / "extension" / "unregistered_probe.js"
        write_text_preserve_eol(rogue_p, f"const UNREGISTERED = '{cur_ver}';\n")
        _, stray_errs = check_repo(tmp_root)
        assert stray_errs and any("unregistered_probe.js" in e for e in stray_errs), (
            f"expected unregistered literal failure, got: {stray_errs}"
        )
        rogue_p.unlink()

        # 4. Full bump roundtrip -> check passes, SCRIPT_BUILD resets -r1, CRLF preserved
        changed, bump_errs = bump_repo(tmp_root, "5.9.9", update_lock=True)
        assert not bump_errs and "extension/manifest.json" in changed, (
            f"bump failed: changed={changed} errs={bump_errs}"
        )
        assert "rust/Cargo.lock" in changed
        got_bumped, post_errs = check_repo(tmp_root)
        assert got_bumped == "5.9.9" and not post_errs, f"post-bump check failed: {post_errs}"
        pm_bytes = (tmp_root / "extension" / "page_main.js").read_bytes()
        assert b"\r\n" in pm_bytes and b"5.9.9-r1" in pm_bytes

    print("[version-sync] SELF-TEST PASS (clean, mismatch, stray-literal, bump-roundtrip)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify or bump Genshin-Helper version across all repo files.")
    parser.add_argument("version", nargs="?", help="New semantic version X.Y.Z to apply")
    parser.add_argument("--check", action="store_true", help="Verify version parity and scan for unregistered literals")
    parser.add_argument("--self-test", action="store_true", help="Run isolated temp-dir parity and seeded-fault tests")
    parser.add_argument("--dry-run", action="store_true", help="Show which files would be modified without writing")
    parser.add_argument("--no-lock", action="store_true", help="Skip updating rust/Cargo.lock")
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[1], help="Repository root")
    args = parser.parse_args(argv)

    repo_root = args.repo.resolve()

    if args.self_test:
        return run_self_test(repo_root)

    if args.check or not args.version:
        ver, errors = check_repo(repo_root)
        if errors:
            for err in errors:
                print(f"[version-sync] FAIL: {err}", file=sys.stderr)
            return 1
        print(f"[version-sync] v{ver}: all registered targets & repo scan verified cleanly")
        return 0

    changed, errors = bump_repo(
        repo_root,
        args.version.strip(),
        dry_run=args.dry_run,
        update_lock=not args.no_lock,
    )
    if errors:
        for err in errors:
            print(f"[version-sync] FAIL: {err}", file=sys.stderr)
        return 1
    mode = "DRY-RUN would update" if args.dry_run else "Updated"
    print(f"[version-sync] {mode} {len(changed)} file(s) to v{args.version.strip()}: {', '.join(changed)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
