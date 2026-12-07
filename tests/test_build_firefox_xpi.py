#!/usr/bin/env python3
"""Offline unit tests for AMO API v5 signed-XPI fetching in scripts/build_firefox_xpi.py."""

from __future__ import annotations

import base64
import hashlib
import hmac
import http.server
import io
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
import zipfile
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT_DIR / "scripts"))

import build_firefox_xpi as fx  # noqa: E402


def _make_sample_xpi() -> tuple[bytes, str]:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("manifest.json", '{"manifest_version":3,"name":"Test","version":"1.2.3"}\n')
    data = buf.getvalue()
    return data, hashlib.sha256(data).hexdigest().lower()


def _b64url_decode(part: str) -> bytes:
    pad = "=" * (-len(part) % 4)
    return base64.urlsafe_b64decode(part + pad)


class TestBuildFirefoxXpiAmoFetch(unittest.TestCase):
    def test_make_amo_jwt_hs256_claims_and_signature(self) -> None:
        token = fx.make_amo_jwt("user:12345:678", "super-secret-value", now=1_700_000_000, ttl=90)
        parts = token.split(".")
        self.assertEqual(len(parts), 3)
        header = json.loads(_b64url_decode(parts[0]))
        payload = json.loads(_b64url_decode(parts[1]))
        self.assertEqual(header, {"alg": "HS256", "typ": "JWT"})
        self.assertEqual(payload["iss"], "user:12345:678")
        self.assertEqual(payload["iat"], 1_700_000_000)
        self.assertEqual(payload["exp"], 1_700_000_090)
        self.assertTrue(payload["jti"])
        expected_sig = hmac.new(
            b"super-secret-value", f"{parts[0]}.{parts[1]}".encode("ascii"), hashlib.sha256
        ).digest()
        self.assertEqual(_b64url_decode(parts[2]), expected_sig)

    def _start_mock_amo_and_cdn(self, state: dict):
        class CdnHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                state["cdn_auth_headers"].append(self.headers.get("Authorization"))
                body = state["xpi_bytes"]
                self.send_response(200)
                self.send_header("Content-Type", "application/x-xpinstall")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):  # noqa: A002
                return

        cdn_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), CdnHandler)
        cdn_port = cdn_srv.server_address[1]

        class AmoHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                auth = self.headers.get("Authorization", "")
                if not auth.startswith("JWT "):
                    self.send_response(401)
                    self.end_headers()
                    return
                if self.path.startswith("/api/v5/addons/addon/") and "/versions/" in self.path:
                    payload = json.dumps({"results": state["versions"], "next": None}).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                    return
                if self.path == "/download/signed.xpi":
                    self.send_response(302)
                    self.send_header("Location", f"http://127.0.0.1:{cdn_port}/cdn/signed.xpi")
                    self.end_headers()
                    return
                self.send_response(404)
                self.end_headers()

            def log_message(self, format, *args):  # noqa: A002
                return

        amo_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), AmoHandler)
        amo_port = amo_srv.server_address[1]
        for srv in (cdn_srv, amo_srv):
            t = threading.Thread(target=srv.serve_forever, daemon=True)
            t.start()
        return amo_srv, amo_port, cdn_srv, cdn_port

    def test_fetch_approved_strips_auth_on_cross_origin_redirect_and_verifies_hash(self) -> None:
        xpi_bytes, xpi_sha = _make_sample_xpi()
        state = {"xpi_bytes": xpi_bytes, "cdn_auth_headers": [], "versions": []}
        amo_srv, amo_port, cdn_srv, _ = self._start_mock_amo_and_cdn(state)
        try:
            api_base = f"http://127.0.0.1:{amo_port}"
            state["versions"] = [
                {
                    "version": "1.2.3",
                    "file": {
                        "status": "public",
                        "url": f"{api_base}/download/signed.xpi",
                        "hash": f"sha256:{xpi_sha}",
                    },
                }
            ]
            with tempfile.TemporaryDirectory() as td:
                out_xpi = Path(td) / "GenshinHelper-Firefox-v1.2.3.xpi"
                res_state, got_sha = fx.fetch_amo_signed_xpi(
                    "genshin-helper@tuanminh26596.github.io",
                    "1.2.3",
                    out_xpi,
                    "user:1:2",
                    "secret-key",
                    api_base=api_base,
                )
                self.assertEqual(res_state, "downloaded")
                self.assertEqual(got_sha, xpi_sha)
                self.assertEqual(out_xpi.read_bytes(), xpi_bytes)
                self.assertEqual(state["cdn_auth_headers"], [None])
        finally:
            amo_srv.shutdown()
            amo_srv.server_close()
            cdn_srv.shutdown()
            cdn_srv.server_close()

    def test_fetch_digest_mismatch_raises_and_writes_nothing(self) -> None:
        xpi_bytes, _ = _make_sample_xpi()
        state = {"xpi_bytes": xpi_bytes, "cdn_auth_headers": [], "versions": []}
        amo_srv, amo_port, cdn_srv, _ = self._start_mock_amo_and_cdn(state)
        try:
            api_base = f"http://127.0.0.1:{amo_port}"
            state["versions"] = [
                {
                    "version": "1.2.3",
                    "file": {
                        "status": "public",
                        "url": f"{api_base}/download/signed.xpi",
                        "hash": "sha256:" + ("0" * 64),
                    },
                }
            ]
            with tempfile.TemporaryDirectory() as td:
                out_xpi = Path(td) / "bad.xpi"
                with self.assertRaises(RuntimeError):
                    fx.fetch_amo_signed_xpi(
                        "genshin-helper@tuanminh26596.github.io",
                        "1.2.3",
                        out_xpi,
                        "user:1:2",
                        "secret-key",
                        api_base=api_base,
                    )
                self.assertFalse(out_xpi.exists())
        finally:
            amo_srv.shutdown()
            amo_srv.server_close()
            cdn_srv.shutdown()
            cdn_srv.server_close()

    def test_cli_exit_codes_for_pending_and_not_found(self) -> None:
        xpi_bytes, xpi_sha = _make_sample_xpi()
        state = {
            "xpi_bytes": xpi_bytes,
            "cdn_auth_headers": [],
            "versions": [
                {
                    "version": "1.2.3",
                    "file": {"status": "unreviewed", "url": "", "hash": f"sha256:{xpi_sha}"},
                }
            ],
        }
        amo_srv, amo_port, cdn_srv, _ = self._start_mock_amo_and_cdn(state)
        try:
            with tempfile.TemporaryDirectory() as td:
                ext_dir = Path(td) / "ext"
                ext_dir.mkdir()
                (ext_dir / "manifest.json").write_text(
                    json.dumps(
                        {
                            "version": "1.2.3",
                            "browser_specific_settings": {
                                "gecko": {"id": "genshin-helper@tuanminh26596.github.io"}
                            },
                        }
                    ),
                    encoding="utf-8",
                )
                env = dict(os.environ)
                env["WEB_EXT_API_KEY"] = "user:1:2"
                env["WEB_EXT_API_SECRET"] = "secret-key"

                out_pending = subprocess.run(
                    [
                        sys.executable,
                        str(ROOT_DIR / "scripts" / "build_firefox_xpi.py"),
                        "--ext-dir",
                        str(ext_dir),
                        "--fetch-amo-signed",
                        str(Path(td) / "out.xpi"),
                        "--amo-api-base",
                        f"http://127.0.0.1:{amo_port}",
                    ],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(out_pending.returncode, 2, out_pending.stdout + out_pending.stderr)

                state["versions"] = []
                out_missing = subprocess.run(
                    [
                        sys.executable,
                        str(ROOT_DIR / "scripts" / "build_firefox_xpi.py"),
                        "--ext-dir",
                        str(ext_dir),
                        "--fetch-amo-signed",
                        str(Path(td) / "out.xpi"),
                        "--amo-api-base",
                        f"http://127.0.0.1:{amo_port}",
                    ],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(out_missing.returncode, 3, out_missing.stdout + out_missing.stderr)
        finally:
            amo_srv.shutdown()
            amo_srv.server_close()
            cdn_srv.shutdown()
            cdn_srv.server_close()


if __name__ == "__main__":
    unittest.main()
