# SPDX-License-Identifier: GPL-3.0-only

"""Exercise the production entry point through a disposable SSH fixture and Chromium."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen


ROOT = Path(__file__).resolve().parents[2]
CLIENT = ROOT / "proofs/i18n-web"
ORIGIN = "http://127.0.0.1:8080"
OWNER = {"tenant_id": f"{1:032x}", "user_id": f"{1:032x}"}
PASSWORD = b"disposable-fixture-password"
INPUT = "disposable browser session"


def wait_healthy():
    for _ in range(100):
        try:
            with urlopen(ORIGIN + "/healthz", timeout=1) as response:
                if response.status == 200:
                    return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError("Web service health deadline")


def profile_list(token):
    query = Request(ORIGIN + "/api/v1/connections", headers={"Authorization": "Bearer " + token})
    with urlopen(query, timeout=5) as response:
        return json.load(response)


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=12)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=3)
            raise


def run(args, folder, address, fingerprint):
    owner_token, other_token, coworker_token = (secrets.token_hex(32) for _ in range(3))
    passphrase = secrets.token_hex(32)
    principals = [
        (OWNER, owner_token),
        ({**OWNER, "tenant_id": f"{2:032x}"}, other_token),
        ({**OWNER, "user_id": f"{2:032x}"}, coworker_token),
    ]
    accounts = [{**owner, "token_sha256": hashlib.sha256(token.encode()).hexdigest()}
                for owner, token in principals]
    (folder / "principals.json").write_text(json.dumps(accounts))
    (folder / "passphrase").write_text(passphrase)
    host, port = address.split(":")
    (folder / "ssh.json").write_text(json.dumps({
        **OWNER, "id": f"{1:032x}", "name": "Fixture SSH", "host": host, "port": int(port),
        "username": "fixture", "fingerprint": fingerprint,
    }))
    container = f"termera-web-{secrets.token_hex(5)}"
    env = dict(os.environ, TERMERA_WEB_BIND="127.0.0.1:8080", TERMERA_WEB_ORIGIN=ORIGIN)
    settings = {
        "TERMERA_WEB_DATA_DIR": "state",
        "TERMERA_WEB_PRINCIPALS_FILE": "principals.json",
        "TERMERA_WEB_VAULT_PASSPHRASE_FILE": "passphrase",
    }
    if args.image:
        command = ["docker", "run", "--rm", "--network", "host", "--read-only", "--cap-drop", "ALL",
                   "--security-opt", "no-new-privileges", "--user", f"{os.getuid()}:{os.getgid()}",
                   "--mount", f"type=bind,source={folder},target=/test"]
        for key, value in settings.items():
            command.extend(["--env", f"{key}=/test/{value}"])
        command.extend(["--env", "TERMERA_WEB_BIND", "--env", "TERMERA_WEB_ORIGIN"])
        provision = [*command, "--interactive", args.image, "provision-ssh", "/test/ssh.json"]
        serve = [*command, "--name", container, args.image]
    else:
        env.update({key: str(folder / value) for key, value in settings.items()})
        env["TERMERA_WEB_BUNDLE"] = str(CLIENT / "dist")
        provision = [args.binary, "provision-ssh", str(folder / "ssh.json")]
        serve = [args.binary]

    subprocess.run(provision, input=PASSWORD, env=env, check=True, timeout=20)
    duplicates = subprocess.run(provision, input=PASSWORD, env=env, capture_output=True, timeout=20)
    assert duplicates.returncode != 0
    assert b"Conflict" in duplicates.stderr
    [entry] = (folder / "state/vault").glob("*_*_*.age")
    assert PASSWORD not in entry.read_bytes()

    browser_env = dict(
        env, TERMERA_WEB_E2E_TOKEN=owner_token, TERMERA_WEB_E2E_OTHER_TOKEN=other_token,
        TERMERA_WEB_E2E_COWORKER_TOKEN=coworker_token, TERMERA_WEB_E2E_URL=ORIGIN,
    )
    for verify_browser in (True, False):
        with tempfile.TemporaryFile() as log:
            server = subprocess.Popen(serve, env=env, stdout=log, stderr=log)
            try:
                wait_healthy()
                if args.image:
                    for _ in range(12):
                        health = subprocess.check_output(
                            ["docker", "inspect", "--format", "{{.State.Health.Status}}", container],
                            text=True, timeout=3,
                        ).strip()
                        if health == "healthy":
                            break
                        time.sleep(1)
                    assert health == "healthy"
                assert [item["name"] for item in profile_list(owner_token)] == ["Fixture SSH"]
                assert profile_list(other_token) == profile_list(coworker_token) == []
                if verify_browser:
                    test = subprocess.run(
                        ["node_modules/.bin/playwright", "test", "--config", "playwright.service.config.js"],
                        cwd=CLIENT, env=browser_env, capture_output=True, text=True, timeout=55,
                    )
                    output = test.stdout + test.stderr
                    for secret in (owner_token, other_token, coworker_token):
                        output = output.replace(secret, "[redacted]")
                    print(output, end="")
                    test.check_returncode()
            finally:
                if args.image:
                    subprocess.run(["docker", "stop", "--timeout", "12", container], timeout=20, check=True)
                    server.wait(timeout=5)
                else:
                    stop(server)
            assert server.returncode == 0
            log.seek(0)
            contents = log.read().decode()
            for secret in (owner_token, other_token, coworker_token, passphrase, PASSWORD.decode(), INPUT):
                assert secret not in contents
            if verify_browser:
                events = [json.loads(line) for line in contents.splitlines() if line.startswith("{")]
                assert {"auth", "session.open", "stream.attach", "stream.detach", "session.close"} <= {
                    event["event"] for event in events
                }
                assert any(event["event"] == "stream.attach" and event["outcome"] == "not_found" for event in events)
    print("Scoped provisioning, encrypted storage, audit redaction, restart and SIGTERM passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--binary")
    mode.add_argument("--image")
    args = parser.parse_args()
    fixture = subprocess.Popen([args.fixture], stdout=subprocess.PIPE, text=True)
    try:
        if not select.select([fixture.stdout], [], [], 5)[0]:
            raise RuntimeError("SSH fixture startup deadline")
        address, fingerprint = fixture.stdout.readline().split()
        with tempfile.TemporaryDirectory(prefix="termera-service-") as tmp:
            run(args, Path(tmp), address, fingerprint)
    finally:
        stop(fixture)


if __name__ == "__main__":
    main()
