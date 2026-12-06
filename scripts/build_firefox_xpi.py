#!/usr/bin/env python3
"""Build a Firefox-clean unsigned extension archive ready for AMO submission (`web-ext sign` / Developer Hub).

Leaves `extension/` untouched for Chromium (where `key` and `background.service_worker` are
required), strips Chromium-only manifest fields in the staged Firefox bundle, ensures required
`browser_specific_settings.gecko` metadata (`strict_min_version >= 140.0`, `data_collection_permissions`,
and optional `update_url` for self-hosted auto-updates), and packages a deterministic `.zip` archive.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import zipfile
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
DEFAULT_EXT_DIR = ROOT_DIR / "extension"
DEFAULT_UPDATE_URL = "https://raw.githubusercontent.com/tuanminh26596/Genshin-helper/main/installer/firefox_updates.json"
EXCLUDED_FILENAMES = {".DS_Store", "Thumbs.db", "desktop.ini"}
EXCLUDED_SUFFIXES = {".bak", ".orig", ".tmp", ".xpi", ".zip"}
FIXED_ZIP_TIME = (2026, 1, 1, 0, 0, 0)


def build_firefox_manifest(
    raw_manifest: dict,
    *,
    include_update_url: bool = True,
    update_url: str = DEFAULT_UPDATE_URL,
) -> dict:
    """Return a copy of `extension/manifest.json` cleaned for Firefox AMO validation."""
    mf = json.loads(json.dumps(raw_manifest))
    mf.pop("key", None)

    bg = mf.get("background")
    if isinstance(bg, dict):
        bg.pop("service_worker", None)
        scripts = bg.get("scripts")
        if not isinstance(scripts, list) or not scripts:
            raise ValueError("Firefox manifest requires non-empty background.scripts")

    bss = mf.setdefault("browser_specific_settings", {})
    gecko = bss.setdefault("gecko", {})
    if not gecko.get("id"):
        raise ValueError("browser_specific_settings.gecko.id is required")

    # data_collection_permissions requires Firefox 140+ (Desktop) and 142+ (Android).
    gecko["strict_min_version"] = _max_firefox_min_version(
        str(gecko.get("strict_min_version", "")), "140.0"
    )
    gecko.setdefault("data_collection_permissions", {"required": ["none"]})

    if include_update_url and update_url:
        gecko["update_url"] = update_url
    else:
        gecko.pop("update_url", None)

    gecko_android = bss.setdefault("gecko_android", {})
    gecko_android["strict_min_version"] = _max_firefox_min_version(
        str(gecko_android.get("strict_min_version", "")), "142.0"
    )
    return mf


def _parse_ver_tuple(ver: str) -> tuple[int, ...]:
    parts: list[int] = []
    for piece in ver.strip().split("."):
        digits = "".join(ch for ch in piece if ch.isdigit())
        if digits:
            parts.append(int(digits))
        else:
            break
    return tuple(parts)


def _max_firefox_min_version(current: str, floor: str) -> str:
    if not current:
        return floor
    return floor if _parse_ver_tuple(current) < _parse_ver_tuple(floor) else current


def iter_extension_files(ext_dir: Path) -> list[Path]:
    files: list[Path] = []
    for root, dirs, names in os.walk(ext_dir):
        dirs[:] = sorted(d for d in dirs if not d.startswith("."))
        for name in sorted(names):
            if name in EXCLUDED_FILENAMES or name.startswith("."):
                continue
            p = Path(root) / name
            if p.suffix.lower() in EXCLUDED_SUFFIXES:
                continue
            files.append(p)
    return sorted(files, key=lambda p: p.relative_to(ext_dir).as_posix())


def package_firefox_bundle(
    ext_dir: Path,
    out_zip: Path | None,
    *,
    stage_dir: Path | None = None,
    include_update_url: bool = True,
    update_url: str = DEFAULT_UPDATE_URL,
) -> tuple[Path, str, str]:
    """Write a Firefox-clean staged directory and deterministic `.zip` for AMO upload."""
    manifest_path = ext_dir / "manifest.json"
    raw_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    version = str(raw_manifest.get("version", "")).strip()
    if not version:
        raise ValueError("Missing version in extension/manifest.json")

    ff_manifest = build_firefox_manifest(
        raw_manifest,
        include_update_url=include_update_url,
        update_url=update_url,
    )
    ff_manifest_bytes = (json.dumps(ff_manifest, indent=2, ensure_ascii=False) + "\n").encode("utf-8")

    target_zip = out_zip or (
        ROOT_DIR / "dist" / "installer" / f"GenshinHelper-Firefox-v{version}-amo-upload.zip"
    )
    target_zip.parent.mkdir(parents=True, exist_ok=True)

    if stage_dir is not None:
        if stage_dir.exists():
            shutil.rmtree(stage_dir)
        stage_dir.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(target_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for src in iter_extension_files(ext_dir):
            rel = src.relative_to(ext_dir).as_posix()
            data = ff_manifest_bytes if rel == "manifest.json" else src.read_bytes()
            if stage_dir is not None:
                dest = stage_dir / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(data)
            zi = zipfile.ZipInfo(rel, date_time=FIXED_ZIP_TIME)
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.external_attr = 0o644 << 16
            zf.writestr(zi, data)

    digest = hashlib.sha256(target_zip.read_bytes()).hexdigest().lower()
    return target_zip, digest, version


def run_addons_linter(target: Path, *, self_hosted: bool) -> dict:
    npx_bin = shutil.which("npx.cmd") or shutil.which("npx") or shutil.which("npx.ps1")
    if not npx_bin:
        raise RuntimeError("npx was not found on PATH; Node.js is required to run addons-linter")
    cmd = [npx_bin, "--yes", "addons-linter@10.17.0", str(target), "--output", "json"]
    if self_hosted:
        cmd.append("--self-hosted")
    res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", check=False)
    try:
        report = json.loads(res.stdout)
    except json.JSONDecodeError as exc:
        raise RuntimeError(
            f"addons-linter failed to produce JSON (exit={res.returncode}):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
        ) from exc
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description="Build Firefox-clean extension archive for AMO.")
    parser.add_argument("--ext-dir", type=Path, default=DEFAULT_EXT_DIR)
    parser.add_argument("--out", type=Path, default=None, help="Output .zip path (defaults under dist/installer/)")
    parser.add_argument("--stage-dir", type=Path, default=None, help="Optional directory to write unpacked Firefox files")
    parser.add_argument("--no-update-url", action="store_true", help="Omit gecko.update_url from packaged manifest")
    parser.add_argument("--update-url", default=DEFAULT_UPDATE_URL)
    parser.add_argument("--lint", action="store_true", help="Run Mozilla addons-linter against the staged bundle")
    args = parser.parse_args()

    out_zip, digest, version = package_firefox_bundle(
        args.ext_dir,
        args.out,
        stage_dir=args.stage_dir,
        include_update_url=not args.no_update_url,
        update_url=args.update_url,
    )
    print(f"Firefox AMO upload package v{version}: {out_zip}")
    print(f"SHA-256: {digest}")

    if args.lint:
        report = run_addons_linter(out_zip, self_hosted=not args.no_update_url)
        summary = report.get("summary", {})
        print(
            f"addons-linter summary: errors={summary.get('errors', '?')}, "
            f"notices={summary.get('notices', '?')}, warnings={summary.get('warnings', '?')}"
        )
        if summary.get("errors", 0) or summary.get("notices", 0) or summary.get("warnings", 0):
            print(json.dumps(report, indent=2, ensure_ascii=False))
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
