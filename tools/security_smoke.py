#!/usr/bin/env python3
"""Start ONLY a disposable local instance with synthetic keys and no accounts.
Usage: python3 tools/security_smoke.py /absolute/path/to/kiro-rs
Never accepts a production URL, configuration, credentials or database.
"""
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

CLIENT = "synthetic-client-Q7x9Z2m4N6p8R1s3T5u0VwYz"
ADMIN = "synthetic-admin-B8n3C9v2M4a7S1d6F5g0HqJk"


def main():
    binary = str(Path(sys.argv[1]).resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="kiro-security-smoke-") as directory:
        root = Path(directory)
        config_path = root / "config.json"
        credentials_path = root / "credentials.json"
        credentials_path.write_text("[]")
        with socket.socket() as port_probe:
            port_probe.bind(("127.0.0.1", 0))
            port = port_probe.getsockname()[1]
        config = {"host": "127.0.0.1", "port": port, "apiKey": CLIENT,
                  "adminApiKey": ADMIN, "requestLogPath": str(root / "requests.sqlite3")}
        command = [binary, "-c", str(config_path), "--credentials", str(credentials_path)]
        for invalid in [dict(config, adminApiKey=CLIENT), dict(config, apiKey="weak")]:
            config_path.write_text(json.dumps(invalid))
            result = subprocess.run(command, cwd=root, capture_output=True, timeout=10)
            assert result.returncode != 0, "invalid configuration started"
            assert CLIENT.encode() not in result.stdout + result.stderr
            assert ADMIN.encode() not in result.stdout + result.stderr
        config_path.write_text(json.dumps(config))
        config_path.chmod(0o644)
        credentials_path.chmod(0o644)
        log = root / "process.log"
        with log.open("wb") as output:
            process = subprocess.Popen(command, cwd=root, stdout=output, stderr=output,
                                       env=dict(os.environ, RUST_LOG="info"))
            try:
                opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

                def call(path, key=None, method="GET", data=None, bearer=False):
                    headers = {"Content-Type": "application/json"}
                    if key:
                        headers["Authorization" if bearer else "x-api-key"] = "Bearer " + key if bearer else key
                    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}",
                        data=None if data is None else json.dumps(data).encode(), headers=headers, method=method)
                    try:
                        response = opener.open(request, timeout=3)
                    except urllib.error.HTTPError as error:
                        response = error
                    with response:
                        body = response.read()
                        return response.status, body, response.headers

                deadline = time.monotonic() + 15
                while True:
                    assert process.poll() is None, "disposable server exited during startup"
                    try:
                        assert call("/v1/models", CLIENT)[0] == 200
                        break
                    except (ConnectionError, urllib.error.URLError):
                        assert time.monotonic() < deadline, "disposable server did not listen"
                        time.sleep(0.05)
                status, html, headers = call("/admin")
                assert status == 200 and b'<html' in html.lower(), f"UI status {status}: {html[:80]!r}"
                assert "script-src 'self'" in headers["Content-Security-Policy"]
                assert call("/api/admin/credentials", CLIENT)[0] == 401
                assert call("/v1/models", ADMIN)[0] == 401
                status, body, _ = call("/api/admin/client-keys", ADMIN)
                assert status == 200
                revision = json.loads(body)["revision"]
                status, body, _ = call("/api/admin/client-keys", ADMIN, "POST", {"revision": revision})
                assert status == 200
                created = json.loads(body)
                replacement = created["key"]
                assert created["state"]["restartRequired"] is False
                for prefix in ["/v1", "/cc/v1"]:
                    assert call(prefix + "/models", replacement, bearer=True)[0] == 200
                fingerprint = hashlib.sha256(CLIENT.encode()).hexdigest()
                status, body, _ = call("/api/admin/client-keys/" + fingerprint, ADMIN,
                                       "DELETE", {"revision": created["state"]["revision"]})
                assert status == 200 and json.loads(body)["restartRequired"] is False
                for prefix in ["/v1", "/cc/v1"]:
                    for bearer in [False, True]:
                        assert call(prefix + "/models", CLIENT, bearer=bearer)[0] == 401
                        assert call(prefix + "/models", replacement, bearer=bearer)[0] == 200
                if os.name == "posix":
                    for path in [config_path, credentials_path, root / "requests.sqlite3"]:
                        assert path.stat().st_mode & 0o777 == 0o600
                for _ in range(22):
                    status, _, headers = call("/api/admin/credentials", "synthetic-wrong")
                assert status == 429 and headers["Retry-After"] == "60"
                assert headers["Cache-Control"] == "no-store"
            finally:
                process.terminate()
                process.wait(timeout=10)
        audit = log.read_text()
        assert "security_audit" in audit and "admin_request" in audit
        assert "admin_auth_failure" in audit
        for value in [CLIENT, ADMIN, replacement, "synthetic-wrong"]:
            assert value not in audit, "audit leaked a credential"
    print("PASS: startup policy, live rotation/revocation, route isolation, 0600 files, throttling, private responses and sanitized audit; no real accounts")


if __name__ == "__main__":
    main()
