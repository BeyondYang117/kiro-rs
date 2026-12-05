#!/usr/bin/env python3
"""Validate an image in a disposable, network-isolated container with synthetic data.
Usage: python3 tools/security_docker_smoke.py kiro-rs:security-review-20261205
No production volumes, account credentials, network or published ports are used.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid

CLIENT = "synthetic-client-Q7x9Z2m4N6p8R1s3T5u0VwYz"
ADMIN = "synthetic-admin-B8n3C9v2M4a7S1d6F5g0HqJk"


def docker(*args, check=True):
    return subprocess.run(["docker", *args], capture_output=True, text=True, check=check, timeout=30)


def main():
    tag = sys.argv[1]
    name = "kiro-security-smoke-" + uuid.uuid4().hex[:12]
    with tempfile.TemporaryDirectory(prefix="kiro-container-smoke-") as directory:
        root = Path(directory)
        (root / "config.json").write_text(json.dumps({"host": "127.0.0.1", "port": 8990,
            "apiKey": CLIENT, "adminApiKey": ADMIN, "requestLogPath": "/app/config/requests.sqlite3"}))
        (root / "credentials.json").write_text("[]")
        docker("create", "--name", name, "--network", "none", tag)
        try:
            for filename in ["config.json", "credentials.json"]:
                docker("cp", str(root / filename), name + ":/app/config/" + filename)
            docker("start", name)
            deadline = time.monotonic() + 20
            while True:
                response = docker("exec", name, "wget", "-q", "-O", "-", "http://127.0.0.1:8990/admin", check=False)
                if response.returncode == 0:
                    assert "<html" in response.stdout.lower()
                    break
                assert time.monotonic() < deadline, "isolated container did not serve embedded UI"
                time.sleep(0.1)
            for prefix in ["/v1", "/cc/v1"]:
                path = "http://127.0.0.1:8990" + prefix + "/models"
                valid = docker("exec", name, "wget", "-q", "-O", "-", "--header=x-api-key:" + CLIENT, path)
                assert json.loads(valid.stdout)["data"]
                invalid = docker("exec", name, "wget", "-S", "-O", "/dev/null", "--header=x-api-key:" + ADMIN, path, check=False)
                assert invalid.returncode != 0 and "401" in invalid.stderr
            modes = docker("exec", name, "stat", "-c", "%a", "/app/config/config.json", "/app/config/credentials.json", "/app/config/requests.sqlite3").stdout.split()
            assert modes == ["600", "600", "600"]
            logs = docker("logs", name).stdout
            assert CLIENT not in logs and ADMIN not in logs
            image = json.loads(docker("image", "inspect", tag).stdout)[0]
            print("PASS: isolated Docker startup, embedded UI, both API groups, admin/client isolation and private files")
            print("Image:", image["Id"], "architecture:", image["Architecture"])
        finally:
            docker("rm", "-f", "-v", name)


if __name__ == "__main__":
    main()
