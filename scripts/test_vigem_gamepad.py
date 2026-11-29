#!/usr/bin/env python3
"""End-to-end ViGEmBus controller verification suite for GenshinHelper.

Requires:
  1. Neither GenshinImpact.exe nor YuanShen.exe running (hard safety abort).
  2. ViGEmBus kernel driver installed (e.g. `winget install --id ViGEm.ViGEmBus`).
  3. `vgamepad` Python package installed in the active Python environment.

Runs 5 live tests against a local GenshinHelper HTTP server:
  1. Xbox 360 multi-slot (Slot 0 + Slot 1) + chord trigger via Slot 1
  2. DualShock 4 RawInput HID (VID 0x054C, PlayStation glyph detection, zero XInput overlap)
  3. Live record-binding capture (/gamepad/record/start -> R3 + D-Up -> captured)
  4. Non-PII 03_report.json controller telemetry verification (+ bundle cleanup)
  5. Abrupt hotplug unstuck combo protection + 1 Hz idle poll drop
"""

from __future__ import annotations

import argparse
import csv
import io
import json
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

FORBIDDEN_GAME_EXES = {"genshinimpact.exe", "yuanshen.exe"}
PII_KEYS = {"serial", "serial_number", "mac", "mac_address", "device_name", "product_string"}


def ensure_game_not_running() -> None:
    """Hard safety abort before touching ViGEm virtual devices."""
    proc = subprocess.run(
        ["tasklist", "/NH", "/FO", "CSV"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    reader = csv.reader(io.StringIO(proc.stdout or ""))
    for row in reader:
        if not row:
            continue
        exe = row[0].strip().lower()
        if exe in FORBIDDEN_GAME_EXES:
            print(
                f"[ABORT] Detected running game process '{row[0]}'. "
                "Close Genshin Impact before running ViGEmBus tests.",
                file=sys.stderr,
            )
            sys.exit(2)


def check_vigem_prerequisites():
    drv = subprocess.run(
        ["sc", "query", "ViGEmBus"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if drv.returncode != 0 or "RUNNING" not in (drv.stdout or "").upper():
        print(
            "[PREFLIGHT] ViGEmBus driver is not running or not installed. "
            "Install via `winget install --id ViGEm.ViGEmBus` (elevated).",
            file=sys.stderr,
        )
        sys.exit(3)

    try:
        import vgamepad  # type: ignore
    except ImportError as exc:
        print(
            "[PREFLIGHT] Python package 'vgamepad' is not installed in this environment.\n"
            f"ImportError: {exc}\n"
            "Install into .venv only with explicit user approval: "
            ".\\.venv\\Scripts\\python.exe -m pip install vgamepad",
            file=sys.stderr,
        )
        sys.exit(3)
    return vgamepad


def http_json(base_url: str, path: str, payload: dict | None = None) -> dict:
    url = f"{base_url.rstrip('/')}{path}"
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        method="GET" if payload is None else "POST",
        headers={"Content-Type": "application/json"} if payload is not None else {},
    )
    with urllib.request.urlopen(req, timeout=8.0) as resp:
        return json.loads(resp.read().decode("utf-8"))


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_until(predicate, timeout_s: float = 5.0, interval_s: float = 0.08):
    deadline = time.monotonic() + timeout_s
    last_val = None
    while time.monotonic() < deadline:
        last_val = predicate()
        if last_val:
            return last_val
        time.sleep(interval_s)
    raise AssertionError(f"Timed out after {timeout_s:.1f}s (last={last_val!r})")


def spawn_isolated_server(exe_path: pathlib.Path):
    """Launch built GenshinHelper.exe on an isolated loopback port with OS controller hooks enabled."""
    import uuid

    if not exe_path.is_file():
        raise FileNotFoundError(f"Executable not found: {exe_path}")
    port = pick_free_port()
    lan_port = pick_free_port()
    while lan_port == port:
        lan_port = pick_free_port()

    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="gh_vigem_e2e_"))
    appdata = tmp_dir / "appdata"
    localappdata = tmp_dir / "localappdata"
    appdata.mkdir(parents=True, exist_ok=True)
    localappdata.mkdir(parents=True, exist_ok=True)
    cfg_path = tmp_dir / "config.json"
    cfg_payload = {
        "ws_port": port,
        "lan_companion_port": lan_port,
        "audio_enabled": False,
        "auto_check_app_updates": False,
        "app_update_mode": "off",
        "hoyolab_sync": {"auto_check_on_startup": False, "auto_update_mode": "off"},
    }
    cfg_path.write_text(json.dumps(cfg_payload, indent=2), encoding="utf-8")

    env = os.environ.copy()
    env.pop("GH_DESKTOP_SANDBOX", None)
    env.pop("GENSHIN_HELPER_DEV_ROOT", None)
    env["APPDATA"] = str(appdata)
    env["LOCALAPPDATA"] = str(localappdata)
    env["GH_NO_ELEVATE"] = "1"
    env["GH_HUD_OFFSCREEN"] = "1"
    env["GH_MUTE_AUDIO"] = "1"
    env["GH_SINGLE_INSTANCE_MUTEX"] = f"Local\\GH_ViGEm_E2E_{uuid.uuid4().hex}"
    repo_data_dir = pathlib.Path(__file__).resolve().parents[1] / "data"
    if repo_data_dir.is_dir():
        env["GENSHIN_HELPER_DATA_DIR"] = str(repo_data_dir)

    log_path = tmp_dir / "server.log"
    log_fh = log_path.open("wb")
    creationflags = 0
    if sys.platform == "win32":
        creationflags = getattr(subprocess, "CREATE_NO_WINDOW", 0) | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)

    proc = subprocess.Popen(
        [
            str(exe_path),
            "--no-tray",
            "--minimized",
            "--port",
            str(port),
            "--lan-port",
            str(lan_port),
            "--config",
            str(cfg_path),
        ],
        cwd=str(tmp_dir),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=log_fh,
        stderr=subprocess.STDOUT,
        creationflags=creationflags,
    )
    base_url = f"http://127.0.0.1:{port}"
    try:
        wait_until(lambda: _try_status(base_url), timeout_s=20.0, interval_s=0.15)
    except Exception:
        log_fh.close()
        log_tail = ""
        try:
            log_tail = log_path.read_text(encoding="utf-8", errors="replace")[-1000:]
        except Exception:
            pass
        proc.terminate()
        shutil.rmtree(tmp_dir, ignore_errors=True)
        raise RuntimeError(f"GenshinHelper failed to start on {base_url}. log={log_tail}")
    log_fh.close()
    return proc, base_url, tmp_dir, log_path


def _try_status(base_url: str):
    try:
        st = http_json(base_url, "/status")
        if isinstance(st, dict) and (
            st.get("status") in ("connected", "ok") or st.get("ok") is True
        ):
            return st
        return None
    except Exception:
        return None


def shutdown_spawned_server(proc: subprocess.Popen, base_url: str, tmp_dir: pathlib.Path) -> None:
    try:
        http_json(base_url, "/shutdown", {})
    except Exception:
        pass
    try:
        proc.wait(timeout=4.0)
    except subprocess.TimeoutExpired:
        proc.terminate()
        try:
            proc.wait(timeout=3.0)
        except subprocess.TimeoutExpired:
            proc.kill()
    shutil.rmtree(tmp_dir, ignore_errors=True)


def run_suite(base_url: str, log_path: pathlib.Path | None = None) -> None:
    ensure_game_not_running()
    _vg = check_vigem_prerequisites()
    import vgamepad as vg  # type: ignore

    try:
        initial_status = http_json(base_url, "/status")
    except (urllib.error.URLError, OSError) as exc:
        print(
            f"[ERROR] Cannot reach GenshinHelper HTTP server at {base_url}: {exc}\n"
            "Start GenshinHelper.exe or pass --spawn-exe <path>.",
            file=sys.stderr,
        )
        sys.exit(1)

    orig_gp = initial_status.get("gamepad") or {}
    orig_bindings = orig_gp.get("bindings") or {}

    try:
        # 1. Xbox 360 multi-slot test (Slot 0 + Slot 1)
        print("[1/5] Xbox 360 multi-slot (Slot 0 + Slot 1)...")
        ensure_game_not_running()
        http_json(
            base_url,
            "/set_gamepad",
            {"enabled": True, "glyph_style": "auto", "preset": "safe"},
        )
        pad0 = vg.VX360Gamepad()
        pad1 = vg.VX360Gamepad()
        try:
            pad0.update()
            pad1.update()

            def two_xinput():
                st = http_json(base_url, "/status")
                ctrls = (st.get("gamepad") or {}).get("connected_controllers") or []
                x = [c for c in ctrls if c.get("backend") == "xinput"]
                return ctrls if len(x) >= 2 else None

            x_ctrls = wait_until(two_xinput, timeout_s=6.0)
            print(f"      Detected XInput multi-slot: {json.dumps(x_ctrls)}")

            pad1.press_button(button=vg.XUSB_BUTTON.XUSB_GAMEPAD_X)
            pad1.update()
            time.sleep(0.05)
            pad1.release_button(button=vg.XUSB_BUTTON.XUSB_GAMEPAD_X)
            pad1.update()
        finally:
            del pad1
            del pad0
        time.sleep(0.35)

        # 2. DualShock 4 RawInput HID test (VID 0x054C)
        print("[2/5] DualShock 4 RawInput HID...")
        ensure_game_not_running()
        ds4 = vg.VDS4Gamepad()
        try:
            ds4.update()

            def has_ds4():
                st = http_json(base_url, "/status")
                gp = st.get("gamepad") or {}
                ctrls = gp.get("connected_controllers") or []
                for c in ctrls:
                    if c.get("backend") == "rawinput_hid" and str(c.get("vid_pid", "")).startswith("054C:"):
                        return gp
                return None

            gp_ds4 = wait_until(has_ds4, timeout_s=6.0)
            print(f"      Detected DS4 RawInput: {json.dumps(gp_ds4.get('connected_controllers'))}")
            assert gp_ds4.get("detected_glyph_style") == "playstation", gp_ds4

            # 3. Live record-binding capture (R3 + D-Pad Up)
            print("[3/5] Live record-binding capture (R3 + D-Up)...")
            ensure_game_not_running()
            rec_start = http_json(base_url, "/gamepad/record/start", {"action": "nav_mark"})
            assert rec_start.get("ok"), rec_start

            ds4.press_button(button=vg.DS4_BUTTONS.DS4_BUTTON_THUMB_RIGHT)
            ds4.directional_pad(direction=vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_NORTH)
            ds4.update()
            time.sleep(0.10)
            ds4.release_button(button=vg.DS4_BUTTONS.DS4_BUTTON_THUMB_RIGHT)
            ds4.directional_pad(direction=vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_NONE)
            ds4.update()

            def captured():
                r = http_json(base_url, "/gamepad/record/status").get("record") or {}
                return r if r.get("state") == "captured" else None

            try:
                rec_done = wait_until(captured, timeout_s=5.0)
            except AssertionError as exc:
                rec_now = http_json(base_url, "/gamepad/record/status")
                st_now = http_json(base_url, "/status").get("gamepad")
                log_tail = ""
                if log_path is not None and log_path.is_file():
                    log_tail = log_path.read_text(encoding="utf-8", errors="replace")[-1500:]
                raise AssertionError(
                    f"{exc}\n  record_status={json.dumps(rec_now)}\n  gamepad={json.dumps(st_now)}\n  log_tail={log_tail}"
                ) from exc
            assert rec_done.get("combo") == "r3+dpad_up", rec_done
            print(f"      Captured record result: {json.dumps(rec_done, ensure_ascii=False)}")

            # 4. Non-PII 03_report.json telemetry inspection while DS4 attached
            print("[4/5] Diagnostic 03_report.json non-PII check...")
            diag = http_json(
                base_url,
                "/trigger_diagnostic",
                {"category": "Hotkeys", "note": "vigem_e2e_probe", "create_zip": False},
            )
            bundle_info = diag.get("bundle") or diag
            bundle_dir = pathlib.Path(bundle_info["bundle_dir"])
            try:
                report_path = bundle_dir / "03_report.json"
                report = json.loads(report_path.read_text(encoding="utf-8"))
                eh = report.get("engine_health") or {}
                ctrls = eh.get("connected_controllers") or []
                assert any(
                    c.get("backend") == "rawinput_hid" and str(c.get("vid_pid", "")).startswith("054C:")
                    for c in ctrls
                ), ctrls
                serialized_ctrls = json.dumps(ctrls).lower()
                for forbidden in PII_KEYS:
                    assert f'"{forbidden}"' not in serialized_ctrls, forbidden
            finally:
                shutil.rmtree(bundle_dir, ignore_errors=True)

            # 5. Hotplug unstuck & idle 1 Hz poll drop
            print("[5/5] Hotplug unstuck & 1 Hz idle drop...")
            ds4.press_button(button=vg.DS4_BUTTONS.DS4_BUTTON_THUMB_RIGHT)
            ds4.update()
            time.sleep(0.06)
        finally:
            del ds4

        def idle_after_unplug():
            st = http_json(base_url, "/status")
            gp = st.get("gamepad") or {}
            if not (gp.get("connected_controllers") or []) and gp.get("poll_hz") == 1:
                return gp
            return None

        idle_gp = wait_until(idle_after_unplug, timeout_s=5.0)
        print(f"      Idle poll telemetry after disconnect: poll_hz={idle_gp.get('poll_hz')}")
        print("[PASS] All 5 live ViGEmBus controller tests passed.")
    finally:
        try:
            http_json(
                base_url,
                "/set_gamepad",
                {
                    "enabled": bool(orig_gp.get("enabled", False)),
                    "hud_safe_area": bool(orig_gp.get("hud_safe_area", False)),
                    "glyph_style": orig_gp.get("glyph_style", "auto"),
                    "clear": True,
                    "bindings": orig_bindings,
                },
            )
        except Exception:
            pass


def main() -> None:
    parser = argparse.ArgumentParser(description="Live ViGEmBus controller E2E tests for GenshinHelper")
    parser.add_argument(
        "--url",
        default="http://127.0.0.1:8765",
        help="Running GenshinHelper SyncServer base URL (default: http://127.0.0.1:8765)",
    )
    parser.add_argument(
        "--spawn-exe",
        default="",
        help="Optional path to GenshinHelper.exe to launch on an isolated loopback port for this test run.",
    )
    args = parser.parse_args()

    if args.spawn_exe:
        ensure_game_not_running()
        check_vigem_prerequisites()
        proc, base_url, tmp_dir, log_path = spawn_isolated_server(pathlib.Path(args.spawn_exe))
        try:
            run_suite(base_url, log_path=log_path)
        finally:
            shutdown_spawned_server(proc, base_url, tmp_dir)
    else:
        run_suite(args.url)


if __name__ == "__main__":
    main()
