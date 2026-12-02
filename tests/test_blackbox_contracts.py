"""Permanent Black-Box Contract Test Suite entrypoint for Genshin-Helper.

Supports both standard unittest discovery (serial, in-process):
    python -m unittest discover -s tests -p "test_blackbox_contracts.py" -v
and direct CLI execution with bounded per-class parallel worker processes:
    python tests/test_blackbox_contracts.py --server-exe ... --host-exe ... -v

Serial overrides:
    --serial / --workers 1 / GH_BLACKBOX_SERIAL=1 / GH_BLACKBOX_WORKERS=1
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import importlib
import io
import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any
import unittest

_THIS_DIR = Path(__file__).resolve().parent
_REPO_ROOT = _THIS_DIR.parent
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

if __name__ == "__main__":
    # Pre-seed GH_SERVER_EXE / GH_HOST_EXE before importing config.py so
    # TargetConfig.__post_init__ never spawns redundant `cargo metadata`
    # processes when paths are supplied on the CLI.
    _pre_parser = argparse.ArgumentParser(add_help=False)
    _pre_parser.add_argument("--server-exe", default=None)
    _pre_parser.add_argument("--host-exe", default=None)
    _pre_args, _ = _pre_parser.parse_known_args(sys.argv[1:])
    if _pre_args.server_exe:
        os.environ["GH_SERVER_EXE"] = str(Path(_pre_args.server_exe).expanduser().resolve())
    if _pre_args.host_exe:
        os.environ["GH_HOST_EXE"] = str(Path(_pre_args.host_exe).expanduser().resolve())

from tests.blackbox_contracts.config import configure, get_config

DEFAULT_WORKERS = 4
HARD_MAX_WORKERS = 6
_DEFAULT_CLASS_WEIGHT = 1.5

# Measured serial class wall times (seconds) for Longest-Processing-Time-First scheduling.
_CLASS_WEIGHT_HINTS: dict[str, float] = {
    "tests.blackbox_contracts.test_tier1_routes.TestTier1NativeHostAndShutdown": 4.838,
    "tests.blackbox_contracts.test_tier4_scenarios.TestTier4Scenarios": 4.508,
    "tests.blackbox_contracts.test_tier3_cross_feature.TestTier3CrossFeature": 1.973,
    "tests.blackbox_contracts.test_tier1_routes.TestTier1SyncRoutes": 1.349,
    "tests.blackbox_contracts.test_tier3_cross_feature.TestTier3PortTakeover": 1.224,
    "tests.blackbox_contracts.test_tier2_boundaries.TestTier2SyncBoundaries": 1.194,
    "tests.blackbox_contracts.test_tier2_boundaries.TestTier2NativeHostBoundaries": 1.074,
    "tests.blackbox_contracts.test_tier2_boundaries.TestTier2LanBoundaries": 0.691,
    "tests.blackbox_contracts.test_tier1_routes.TestTier1LanCompanionHappyPath": 0.676,
}

# Classes listed together in an entry share one worker process sequentially.
# Audit confirmed all 9 current classes use isolated temp dirs, free ports,
# and unique mutexes, so no conflict groups are currently required.
_CONFLICT_GROUPS: tuple[tuple[str, ...], ...] = ()


def load_tests(
    loader: unittest.TestLoader,
    tests: unittest.TestSuite,
    pattern: str | None,
) -> unittest.TestSuite:
    pkg_dir = _THIS_DIR / "blackbox_contracts"
    return loader.discover(start_dir=str(pkg_dir), pattern="test_*.py", top_level_dir=str(_REPO_ROOT))


def _env_truthy(name: str) -> bool:
    return os.environ.get(name, "").strip().lower() in ("1", "true", "yes", "on")


def _convert_select_pattern(pattern: str) -> str:
    return pattern if "*" in pattern else f"*{pattern}*"


def _build_cli_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Run Genshin-Helper Black-Box Contract Test Suite (stdlib-only).",
        add_help=False,
    )
    parser.add_argument("--server-exe", default=None, help="Path to GenshinHelper.exe")
    parser.add_argument("--host-exe", default=None, help="Path to GenshinHelperHost.exe")
    parser.add_argument(
        "--backend",
        choices=("auto", "rust"),
        default=None,
        help="Target backend override (default: rust)",
    )
    parser.add_argument(
        "--keep-sandbox",
        action="store_true",
        default=False,
        help="Preserve temporary sandbox directories after exit",
    )
    parser.add_argument(
        "--cold-host-launch",
        action="store_true",
        default=False,
        help="Enable Native Host cold start_server spawn test",
    )
    parser.add_argument(
        "--serial",
        action="store_true",
        default=False,
        help="Force serial in-process execution (also GH_BLACKBOX_SERIAL=1)",
    )
    parser.add_argument(
        "--workers",
        type=int,
        default=None,
        help=f"Max parallel worker processes (1..{HARD_MAX_WORKERS}, default: {DEFAULT_WORKERS}; also GH_BLACKBOX_WORKERS)",
    )
    parser.add_argument(
        "--_worker-classes",
        nargs="+",
        dest="worker_classes",
        default=None,
        help=argparse.SUPPRESS,
    )
    parser.add_argument(
        "--_worker-result",
        dest="worker_result",
        default=None,
        help=argparse.SUPPRESS,
    )
    return parser


def _build_unittest_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("-h", "--help", dest="help", action="store_true", default=False)
    parser.add_argument("-v", "--verbose", dest="verbosity", action="store_const", const=2)
    parser.add_argument("-q", "--quiet", dest="verbosity", action="store_const", const=0)
    parser.add_argument("--locals", dest="tb_locals", action="store_true", default=False)
    parser.add_argument("--durations", dest="durations", type=int, default=None, metavar="N")
    parser.add_argument("-f", "--failfast", dest="failfast", action="store_true", default=False)
    parser.add_argument("-c", "--catch", dest="catchbreak", action="store_true", default=False)
    parser.add_argument("-b", "--buffer", dest="buffer", action="store_true", default=False)
    parser.add_argument("-k", dest="test_name_patterns", action="append", default=[])
    parser.set_defaults(verbosity=1)
    return parser


def _parse_cli_and_configure(argv: list[str]) -> tuple[argparse.Namespace, list[str], list[str]]:
    parser = _build_cli_parser()
    args, remaining = parser.parse_known_args(argv)
    configure(
        server_exe=args.server_exe,
        host_exe=args.host_exe,
        backend=args.backend,
        keep_sandbox=True if args.keep_sandbox else None,
        allow_cold_host_launch=True if args.cold_host_launch else None,
    )
    forwarded_custom_args: list[str] = []
    if args.server_exe is not None:
        forwarded_custom_args.extend(["--server-exe", str(Path(args.server_exe).expanduser().resolve())])
    if args.host_exe is not None:
        forwarded_custom_args.extend(["--host-exe", str(Path(args.host_exe).expanduser().resolve())])
    if args.backend is not None:
        forwarded_custom_args.extend(["--backend", args.backend])
    if args.keep_sandbox:
        forwarded_custom_args.append("--keep-sandbox")
    if args.cold_host_launch:
        forwarded_custom_args.append("--cold-host-launch")
    return args, remaining, forwarded_custom_args


def _resolve_worker_count(cli_workers: int | None) -> int:
    if cli_workers is not None:
        if cli_workers < 1:
            print("error: --workers must be >= 1", file=sys.stderr)
            sys.exit(2)
        return min(cli_workers, HARD_MAX_WORKERS)
    raw_env = os.environ.get("GH_BLACKBOX_WORKERS", "").strip()
    if raw_env:
        try:
            env_workers = int(raw_env)
        except ValueError:
            print(f"error: invalid GH_BLACKBOX_WORKERS value: {raw_env!r}", file=sys.stderr)
            sys.exit(2)
        if env_workers < 1:
            print(f"error: GH_BLACKBOX_WORKERS must be >= 1, got {env_workers}", file=sys.stderr)
            sys.exit(2)
        return min(env_workers, HARD_MAX_WORKERS)
    return DEFAULT_WORKERS


def _print_help() -> None:
    print(
        f"""usage: {Path(__file__).name} [options] [unittest options]

Black-box contract options:
  --server-exe PATH     Path to GenshinHelper.exe
  --host-exe PATH       Path to GenshinHelperHost.exe
  --backend {{auto,rust}} Target backend override (default: rust)
  --keep-sandbox        Preserve temporary sandbox directories after exit
  --cold-host-launch    Enable Native Host cold start_server spawn test
  --serial              Force serial in-process execution (or set GH_BLACKBOX_SERIAL=1)
  --workers N           Max parallel worker processes (1..{HARD_MAX_WORKERS}, default: {DEFAULT_WORKERS};
                        or set GH_BLACKBOX_WORKERS=N)

Standard unittest options:
  -h, --help            Show this help message and exit
  -v, --verbose         Verbose output
  -q, --quiet           Quiet output
  --locals              Show local variables in tracebacks
  --durations N         Show the N slowest test cases (N=0 for all)
  -f, --failfast        Stop on first fail or error
  -c, --catch           Catch Ctrl-C and display results so far
  -b, --buffer          Buffer stdout and stderr during tests
  -k TESTNAMEPATTERNS   Only run tests which match the given substring"""
    )


def _collect_class_ids(suite: unittest.TestSuite) -> list[str]:
    seen: set[str] = set()
    ordered: list[str] = []

    def _walk(item: unittest.TestSuite | unittest.TestCase) -> None:
        if isinstance(item, unittest.TestSuite):
            for child in item:
                _walk(child)
        else:
            cls = type(item)
            qid = f"{cls.__module__}.{cls.__qualname__}"
            if qid not in seen:
                seen.add(qid)
                ordered.append(qid)

    _walk(suite)
    return ordered


def _discover_class_ids(test_name_patterns: list[str]) -> list[str]:
    loader = unittest.TestLoader()
    if test_name_patterns:
        loader.testNamePatterns = [_convert_select_pattern(p) for p in test_name_patterns]
    suite = load_tests(loader, unittest.TestSuite(), None)
    return _collect_class_ids(suite)


def _build_work_units(class_ids: list[str], workers: int) -> list[tuple[str, ...]]:
    class_set = set(class_ids)
    assigned: set[str] = set()
    atomic_items: list[tuple[str, ...]] = []

    for group in _CONFLICT_GROUPS:
        present = tuple(cid for cid in class_ids if cid in group and cid not in assigned)
        if present:
            atomic_items.append(present)
            assigned.update(present)

    for cid in class_ids:
        if cid in class_set and cid not in assigned:
            atomic_items.append((cid,))
            assigned.add(cid)

    def _item_weight(item: tuple[str, ...]) -> float:
        return sum(_CLASS_WEIGHT_HINTS.get(cid, _DEFAULT_CLASS_WEIGHT) for cid in item)

    atomic_items.sort(key=lambda item: (-_item_weight(item), item))
    if workers <= 1 or len(atomic_items) <= workers:
        return atomic_items

    # Longest-Processing-Time-First bin packing keeps worker process count <= workers
    # (default 4 instead of spawning 9 Python interpreter processes).
    bins: list[list[Any]] = [[0.0, []] for _ in range(workers)]
    for item in atomic_items:
        w = _item_weight(item)
        target_bin = min(bins, key=lambda b: (b[0], len(b[1])))
        target_bin[0] += w
        target_bin[1].extend(item)

    units = [tuple(b[1]) for b in bins if b[1]]
    units.sort(
        key=lambda unit: (
            -sum(_CLASS_WEIGHT_HINTS.get(cid, _DEFAULT_CLASS_WEIGHT) for cid in unit),
            unit,
        )
    )
    return units


class _StructuredTestResult(unittest.TextTestResult):
    """TextTestResult capturing ordered per-test events for deterministic aggregation."""

    def __init__(
        self,
        stream: Any,
        descriptions: bool,
        verbosity: int,
        *,
        durations: int | None = None,
    ) -> None:
        super().__init__(stream, descriptions, verbosity, durations=durations)
        self.events: list[dict[str, Any]] = []

    def addSubTest(self, test: unittest.TestCase, subtest: Any, err: Any) -> None:
        super().addSubTest(test, subtest, err)
        if err is not None:
            is_fail = issubclass(err[0], subtest.failureException)
            self.events.append(
                {
                    "desc": self.getDescription(subtest),
                    "status": "FAIL" if is_fail else "ERROR",
                    "char": "F" if is_fail else "E",
                    "reason": None,
                    "subtest": True,
                }
            )

    def addSuccess(self, test: unittest.TestCase) -> None:
        super().addSuccess(test)
        self.events.append(
            {"desc": self.getDescription(test), "status": "ok", "char": ".", "reason": None}
        )

    def addError(self, test: unittest.TestCase, err: Any) -> None:
        super().addError(test, err)
        self.events.append(
            {"desc": self.getDescription(test), "status": "ERROR", "char": "E", "reason": None}
        )

    def addFailure(self, test: unittest.TestCase, err: Any) -> None:
        super().addFailure(test, err)
        self.events.append(
            {"desc": self.getDescription(test), "status": "FAIL", "char": "F", "reason": None}
        )

    def addSkip(self, test: unittest.TestCase, reason: str) -> None:
        super().addSkip(test, reason)
        self.events.append(
            {"desc": self.getDescription(test), "status": "skipped", "char": "s", "reason": reason}
        )

    def addExpectedFailure(self, test: unittest.TestCase, err: Any) -> None:
        super().addExpectedFailure(test, err)
        self.events.append(
            {
                "desc": self.getDescription(test),
                "status": "expected failure",
                "char": "x",
                "reason": None,
            }
        )

    def addUnexpectedSuccess(self, test: unittest.TestCase) -> None:
        super().addUnexpectedSuccess(test)
        self.events.append(
            {
                "desc": self.getDescription(test),
                "status": "unexpected success",
                "char": "u",
                "reason": None,
            }
        )


def _import_test_class(class_qid: str) -> type[unittest.TestCase]:
    module_name, cls_name = class_qid.rsplit(".", 1)
    mod = importlib.import_module(module_name)
    cls = getattr(mod, cls_name)
    if not isinstance(cls, type) or not issubclass(cls, unittest.TestCase):
        raise TypeError(f"{class_qid!r} is not a unittest.TestCase subclass")
    return cls


def _run_worker(
    class_qids: list[str],
    result_path: Path,
    u_args: argparse.Namespace,
) -> int:
    all_ok = True
    stopped_early = False
    records: list[dict[str, Any]] = []

    for qid in class_qids:
        loader = unittest.TestLoader()
        if u_args.test_name_patterns:
            loader.testNamePatterns = [_convert_select_pattern(p) for p in u_args.test_name_patterns]
        cls = _import_test_class(qid)
        suite = loader.loadTestsFromTestCase(cls)
        sink = io.StringIO()
        runner = unittest.TextTestRunner(
            stream=sink,
            verbosity=u_args.verbosity,
            failfast=u_args.failfast,
            buffer=u_args.buffer,
            tb_locals=u_args.tb_locals,
            resultclass=_StructuredTestResult,
            durations=u_args.durations,
        )
        t0 = time.perf_counter()
        result = runner.run(suite)
        elapsed_s = time.perf_counter() - t0
        assert isinstance(result, _StructuredTestResult)

        rec = {
            "class_id": qid,
            "elapsed_s": elapsed_s,
            "tests_run": result.testsRun,
            "events": result.events,
            "failures": [[result.getDescription(t), err] for t, err in result.failures],
            "errors": [[result.getDescription(t), err] for t, err in result.errors],
            "skipped": [[result.getDescription(t), reason] for t, reason in result.skipped],
            "expected_failures": [
                [result.getDescription(t), err] for t, err in result.expectedFailures
            ],
            "unexpected_successes": [
                result.getDescription(t) for t in result.unexpectedSuccesses
            ],
            "durations": [[label, dur] for label, dur in getattr(result, "collectedDurations", [])],
        }
        records.append(rec)
        if not result.wasSuccessful():
            all_ok = False
            if u_args.failfast:
                stopped_early = True
                break

    result_path.parent.mkdir(parents=True, exist_ok=True)
    result_path.write_text(
        json.dumps({"classes": records, "stopped_early": stopped_early}, ensure_ascii=False),
        encoding="utf-8",
    )
    return 0 if all_ok else 1


def _terminate_process_tree(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    try:
        proc.terminate()
        proc.wait(timeout=1.5)
    except Exception:
        pass
    if proc.poll() is None and sys.platform == "win32":
        try:
            subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=5.0,
                creationflags=0x08000000,
                check=False,
            )
        except Exception:
            pass
    elif proc.poll() is None:
        try:
            proc.kill()
        except Exception:
            pass


def _run_parallel(
    class_ids: list[str],
    workers: int,
    forwarded_custom_args: list[str],
    remaining_args: list[str],
    u_args: argparse.Namespace,
) -> int:
    work_units = _build_work_units(class_ids, workers)
    pool_size = min(workers, len(work_units))
    slot_queue: queue.Queue[int] = queue.Queue()
    for slot in range(pool_size):
        slot_queue.put(slot)

    tmp_dir = Path(tempfile.mkdtemp(prefix="gh_bb_pool_"))
    cancel_remaining = threading.Event()
    active_lock = threading.Lock()
    active_procs: set[subprocess.Popen[str]] = set()
    class_records: dict[str, dict[str, Any]] = {}
    worker_io_notes: dict[str, tuple[str, str]] = {}

    def _run_unit(unit_idx: int, unit: tuple[str, ...]) -> None:
        if cancel_remaining.is_set():
            return
        slot = slot_queue.get()
        result_path = tmp_dir / f"unit_{unit_idx}.json"
        proc: subprocess.Popen[str] | None = None
        try:
            if cancel_remaining.is_set():
                return
            env = os.environ.copy()
            env["PYTHONUTF8"] = "1"
            env["PYTHONIOENCODING"] = "utf-8"
            env["GH_BLACKBOX_PORT_MOD"] = str(pool_size)
            env["GH_BLACKBOX_PORT_REM"] = str(slot)
            cfg = get_config()
            if cfg.server_exe is not None:
                env["GH_SERVER_EXE"] = str(cfg.server_exe)
            if cfg.host_exe is not None:
                env["GH_HOST_EXE"] = str(cfg.host_exe)
            cmd = [
                sys.executable,
                str(Path(__file__).resolve()),
                *forwarded_custom_args,
                "--_worker-classes",
                *unit,
                "--_worker-result",
                str(result_path),
                *remaining_args,
            ]
            t_unit0 = time.perf_counter()
            proc = subprocess.Popen(
                cmd,
                cwd=str(_REPO_ROOT),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            with active_lock:
                active_procs.add(proc)
            stdout_txt, stderr_txt = proc.communicate()
            unit_elapsed = time.perf_counter() - t_unit0
            rc = proc.returncode

            parsed_classes: dict[str, dict[str, Any]] = {}
            stopped_early = False
            parse_error: str | None = None
            if result_path.is_file():
                try:
                    payload = json.loads(result_path.read_text(encoding="utf-8"))
                    stopped_early = bool(payload.get("stopped_early", False))
                    for rec in payload.get("classes", []):
                        parsed_classes[rec["class_id"]] = rec
                except Exception as exc:
                    parse_error = f"Failed to parse worker result JSON ({result_path}): {exc}"
            else:
                parse_error = f"Worker exited with code {rc} without writing {result_path}"

            unit_has_recorded_issue = any(
                c["failures"] or c["errors"] or c["unexpected_successes"]
                for c in parsed_classes.values()
            )
            recorded_unit_io = False
            synthesized_unit_crash = False
            for cid in unit:
                if cid in parsed_classes:
                    rec = parsed_classes[cid]
                    class_records[cid] = rec
                    if not recorded_unit_io and (stdout_txt.strip() or stderr_txt.strip()):
                        worker_io_notes[cid] = (stdout_txt, stderr_txt)
                        recorded_unit_io = True
                    if rc != 0 and not unit_has_recorded_issue and not synthesized_unit_crash:
                        synthesized_unit_crash = True
                        rec["errors"].append([
                            cid,
                            f"Worker process exited with code {rc} without recorded failures.\n"
                            f"stdout:\n{stdout_txt}\nstderr:\n{stderr_txt}".strip(),
                        ])
                        rec["events"].append(
                            {"desc": cid, "status": "ERROR", "char": "E", "reason": None}
                        )
                    if u_args.failfast and (rec["failures"] or rec["errors"] or rec["unexpected_successes"]):
                        cancel_remaining.set()
                else:
                    if u_args.failfast and (stopped_early or (cancel_remaining.is_set() and rc == 0)):
                        continue
                    err_msg = parse_error or f"Worker exited with code {rc} before reporting {cid}"
                    if stdout_txt.strip() or stderr_txt.strip():
                        err_msg = f"{err_msg}\nstdout:\n{stdout_txt}\nstderr:\n{stderr_txt}".strip()
                    class_records[cid] = {
                        "class_id": cid,
                        "elapsed_s": unit_elapsed if len(unit) == 1 else 0.0,
                        "tests_run": 0,
                        "events": [{"desc": cid, "status": "ERROR", "char": "E", "reason": None}],
                        "failures": [],
                        "errors": [[cid, err_msg]],
                        "skipped": [],
                        "expected_failures": [],
                        "unexpected_successes": [],
                        "durations": [],
                    }
                    if u_args.failfast:
                        cancel_remaining.set()
        finally:
            if proc is not None:
                with active_lock:
                    active_procs.discard(proc)
            slot_queue.put(slot)

    wall_t0 = time.perf_counter()
    try:
        with ThreadPoolExecutor(max_workers=pool_size) as pool:
            futs = [pool.submit(_run_unit, idx, unit) for idx, unit in enumerate(work_units)]
            for fut in as_completed(futs):
                fut.result()
    except KeyboardInterrupt:
        cancel_remaining.set()
        with active_lock:
            live = list(active_procs)
        for p in live:
            _terminate_process_tree(p)
        print("\nInterrupted by user; worker processes terminated.", file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)
    wall_elapsed = time.perf_counter() - wall_t0

    # Aggregate in deterministic canonical discovery order.
    stream = sys.stderr
    verbosity = u_args.verbosity
    total_run = 0
    total_skipped = 0
    total_xfail = 0
    total_xpass: list[str] = []
    all_errors: list[tuple[str, str]] = []
    all_failures: list[tuple[str, str]] = []
    all_durations: list[tuple[str, float]] = []
    class_sum_s = 0.0
    per_class_rows: list[tuple[str, float, int, int, int, int]] = []

    for cid in class_ids:
        rec = class_records.get(cid)
        if rec is None:
            continue
        elapsed_s = float(rec["elapsed_s"])
        class_sum_s += elapsed_s
        n_run = int(rec["tests_run"])
        n_skip = len(rec["skipped"])
        n_fail = len(rec["failures"])
        n_err = len(rec["errors"])
        total_run += n_run
        total_skipped += n_skip
        total_xfail += len(rec["expected_failures"])
        total_xpass.extend(rec["unexpected_successes"])
        all_errors.extend((label, tb) for label, tb in rec["errors"])
        all_failures.extend((label, tb) for label, tb in rec["failures"])
        all_durations.extend((label, float(dur)) for label, dur in rec.get("durations", []))

        short_name = cid.rsplit(".", 1)[-1]
        per_class_rows.append((short_name, elapsed_s, n_run, n_skip, n_fail, n_err))

        io_pair = worker_io_notes.get(cid)
        if io_pair is not None and not any(rec["errors"]):
            out_s, err_s = io_pair
            if out_s.strip():
                sys.stdout.write(out_s if out_s.endswith("\n") else out_s + "\n")
                sys.stdout.flush()
            if err_s.strip():
                stream.write(err_s if err_s.endswith("\n") else err_s + "\n")

        if verbosity > 1:
            for ev in rec["events"]:
                prefix = "  " if ev.get("subtest") else ""
                if ev["status"] == "skipped":
                    stream.write(f"{prefix}{ev['desc']} ... skipped {ev['reason']!r}\n")
                else:
                    stream.write(f"{prefix}{ev['desc']} ... {ev['status']}\n")
        elif verbosity == 1:
            stream.write("".join(ev["char"] for ev in rec["events"]))

    if verbosity == 1 and total_run + len(all_errors) + len(all_failures) + total_skipped > 0:
        stream.write("\n")

    sep1 = "=" * 70
    sep2 = "-" * 70
    for label, tb in all_errors:
        stream.write(f"{sep1}\nERROR: {label}\n{sep2}\n{tb}\n")
    for label, tb in all_failures:
        stream.write(f"{sep1}\nFAIL: {label}\n{sep2}\n{tb}\n")
    if total_xpass:
        stream.write(f"{sep1}\n")
        for label in total_xpass:
            stream.write(f"UNEXPECTED SUCCESS: {label}\n")

    if u_args.durations is not None and all_durations:
        ls = sorted(all_durations, key=lambda item: item[1], reverse=True)
        if u_args.durations > 0:
            ls = ls[: u_args.durations]
        stream.write(f"Slowest test durations\n{sep2}\n")
        hidden = False
        for label, dur in ls:
            if verbosity < 2 and dur < 0.001:
                hidden = True
                continue
            stream.write(f"{dur:.3f}s     {label}\n")
        if hidden:
            stream.write("\n(durations < 0.001s were hidden; use -v to show these durations)\n")
        else:
            stream.write("\n")

    if per_class_rows:
        speedup = (class_sum_s / wall_elapsed) if wall_elapsed > 0 else 0.0
        stream.write(
            f"Per-class wall times (workers={pool_size}, sum={class_sum_s:.3f}s, "
            f"wall={wall_elapsed:.3f}s, speedup={speedup:.2f}x):\n"
        )
        for short_name, elapsed_s, n_run, n_skip, n_fail, n_err in per_class_rows:
            stream.write(
                f"  {elapsed_s:6.3f}s | run={n_run:2d} skip={n_skip} fail={n_fail} err={n_err} | {short_name}\n"
            )

    stream.write(f"{sep2}\n")
    noun = "test" if total_run == 1 else "tests"
    stream.write(f"Ran {total_run} {noun} in {wall_elapsed:.3f}s\n\n")

    was_successful = not all_failures and not all_errors and not total_xpass
    infos: list[str] = []
    if not was_successful:
        stream.write("FAILED")
        if all_failures:
            infos.append(f"failures={len(all_failures)}")
        if all_errors:
            infos.append(f"errors={len(all_errors)}")
    elif total_run == 0 and total_skipped == 0:
        stream.write("NO TESTS RAN")
    else:
        stream.write("OK")
    if total_skipped:
        infos.append(f"skipped={total_skipped}")
    if total_xfail:
        infos.append(f"expected failures={total_xfail}")
    if total_xpass:
        infos.append(f"unexpected successes={len(total_xpass)}")
    if infos:
        stream.write(f" ({', '.join(infos)})\n")
    else:
        stream.write("\n")
    stream.flush()

    if total_run == 0 and total_skipped == 0:
        return 5
    return 0 if was_successful else 1


def main() -> int:
    args, remaining_args, forwarded_custom_args = _parse_cli_and_configure(sys.argv[1:])
    u_args, extras = _build_unittest_parser().parse_known_args(remaining_args)

    if args.worker_classes is not None:
        if not args.worker_result:
            print("error: --_worker-result is required with --_worker-classes", file=sys.stderr)
            return 2
        return _run_worker(args.worker_classes, Path(args.worker_result), u_args)

    if u_args.help:
        _print_help()
        return 0

    workers = _resolve_worker_count(args.workers)
    force_serial = (
        bool(args.serial)
        or _env_truthy("GH_BLACKBOX_SERIAL")
        or workers == 1
        or bool(extras)
    )
    if force_serial:
        unittest.main(module="tests.test_blackbox_contracts", argv=[sys.argv[0], *remaining_args])
        return 0

    class_ids = _discover_class_ids(u_args.test_name_patterns)
    if not class_ids or any(cid.startswith("unittest.loader.") for cid in class_ids):
        unittest.main(module="tests.test_blackbox_contracts", argv=[sys.argv[0], *remaining_args])
        return 0

    return _run_parallel(class_ids, workers, forwarded_custom_args, remaining_args, u_args)


if __name__ == "__main__":
    sys.exit(main())
