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
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import Request, urlopen


ROOT = Path(__file__).resolve().parents[2]
CLIENT = ROOT / "proofs/i18n-web"
ORIGIN = "http://127.0.0.1:8080"
PUBLIC = "https://127.0.0.1:8443"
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


class ModelEndpoint(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        self.connection.settimeout(4)
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 16384:
                raise ValueError()
            data = json.loads(self.rfile.read(size))
            expected = [{"role": "user", "content": "Review the fixture"}]
            if (self.path != "/v1/chat/completions" or
                    self.headers.get("Authorization") != "Bearer " + self.server.credential or
                    data.get("model") != "fixture-second" or data.get("messages") != expected or
                    data.get("tools") or data.get("stream") is not True):
                raise ValueError()
        except (OSError, ValueError, AttributeError):
            self.send_error(400)
            self.server.rejected.set()
            return
        self.server.accepted.append(1)
        frames = []
        for part, finish in [("Reviewed\n", None), ("Fixture complete", "stop")]:
            frame = {"choices": [{"index": 0, "delta": {"content": part}, "finish_reason": finish}]}
            frames.append("data: " + json.dumps(frame) + "\n\n")
        body = ("".join(frames) + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def run(args, folder, address, fingerprint, model):
    owner_token, other_token, coworker_token = (secrets.token_hex(32) for _ in range(3))
    passphrase = secrets.token_hex(32)
    principals = [
        (OWNER, owner_token),
        ({**OWNER, "tenant_id": f"{2:032x}"}, other_token),
        ({**OWNER, "user_id": f"{2:032x}"}, coworker_token),
    ]
    accounts = [{**owner, "token_sha256": hashlib.sha256(token.encode()).hexdigest()}
                for owner, token in principals]
    accounts[2]["admin"] = True
    expired = secrets.token_hex(32)
    accounts.append({**OWNER, "user_id": f"{3:032x}", "expires_at": 1,
                     "token_sha256": hashlib.sha256(expired.encode()).hexdigest()})
    (folder / "principals.json").write_text(json.dumps(accounts))
    (folder / "passphrase").write_text(passphrase)
    (folder / "model-key").write_text(model.credential)
    (folder / "model-key").chmod(0o600)
    host, port = address.split(":")
    (folder / "ssh.json").write_text(json.dumps({
        **OWNER, "id": f"{1:032x}", "name": "Fixture SSH", "host": host, "port": int(port),
        "username": "fixture", "fingerprint": fingerprint,
    }))
    container = f"termera-web-{secrets.token_hex(5)}"
    env = dict(os.environ, TERMERA_WEB_BIND="127.0.0.1:8080", TERMERA_WEB_ORIGIN=PUBLIC)
    env.pop("TERMERA_AI_MODEL", None)
    env.update(TERMERA_AI_PROVIDER="openai",
               TERMERA_AI_ENDPOINT=f"http://127.0.0.1:{model.server_port}/v1",
               TERMERA_AI_MODELS="fixture-first,fixture-second")
    settings = {
        "TERMERA_AI_CREDENTIAL_FILE": "model-key",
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
        command.extend(["--env", "TERMERA_WEB_BIND", "--env", "TERMERA_WEB_ORIGIN",
                        "--env", "TERMERA_AI_PROVIDER", "--env", "TERMERA_AI_MODELS", "--env", "TERMERA_AI_ENDPOINT"])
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
        TERMERA_WEB_E2E_COWORKER_TOKEN=coworker_token, TERMERA_WEB_E2E_URL=PUBLIC,
        TERMERA_WEB_E2E_EXPIRED=expired,
    )
    for verify_browser in (True, False):
        if not verify_browser:
            manifest = json.loads((folder / "ssh.json").read_text())
            manifest.update(tenant_id=f"{2:032x}", id=f"{2:032x}", name="Untrusted",
                            fingerprint="SHA256:" + "A" * 43)
            (folder / "ssh.json").write_text(json.dumps(manifest))
            subprocess.run(provision, input=PASSWORD, env=env, check=True, timeout=20)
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
                assert profile_list(coworker_token) == []
                if verify_browser:
                    assert profile_list(other_token) == []
                selection = "--grep-invert" if verify_browser else "--grep"
                test = subprocess.run(
                    ["node_modules/.bin/playwright", "test", "--config", "playwright.service.config.js",
                     selection, "post-restart"],
                    cwd=CLIENT, env=browser_env, capture_output=True, text=True, timeout=150,
                )
                output = test.stdout + test.stderr
                for secret in (expired, owner_token, other_token, coworker_token, model.credential):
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
            for secret in (expired, owner_token, other_token, coworker_token, passphrase, PASSWORD.decode(), INPUT, model.credential, "Review the fixture"):
                assert secret not in contents
            if verify_browser:
                events = [json.loads(line) for line in contents.splitlines() if line.startswith("{")]
                assert {"auth", "session.open", "stream.attach", "stream.detach", "session.close"} <= {
                    event["event"] for event in events
                }
                assert any(event["event"] == "stream.attach" and event["outcome"] == "not_found" for event in events)
    print("Scoped provisioning, encrypted storage, audit redaction, restart and SIGTERM passed")


def reverse_proxy(path):
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                    "-subj", "/CN=localhost", "-keyout", "key", "-out", "cert"],
                   cwd=path, check=True, capture_output=True, timeout=10)
    (path / "nginx.conf").write_text("""
pid nginx.pid;
error_log error.log;
events {}
http {
    access_log off;
    client_body_temp_path client;
    proxy_temp_path proxy;
    fastcgi_temp_path fastcgi;
    uwsgi_temp_path uwsgi;
    scgi_temp_path scgi;
    server {
        listen 127.0.0.1:8443 ssl;
        ssl_certificate cert;
        ssl_certificate_key key;
        client_max_body_size 5m;
        location / {
            proxy_http_version 1.1;
            proxy_set_header Upgrade $http_upgrade;
            proxy_set_header Connection "upgrade";
            proxy_set_header Host $http_host;
            proxy_buffering off;
            proxy_request_buffering off;
            proxy_pass http://127.0.0.1:8080;
        }
    }
}
""")
    return subprocess.Popen(["nginx", "-p", str(path) + "/", "-c", str(path / "nginx.conf"),
                             "-e", "stderr", "-g", "daemon off;"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--binary")
    mode.add_argument("--image")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="termera-proxy-") as tmp:
        path = Path(tmp)
        (path / "remote").mkdir()
        program = path / "sftp"
        program.write_text("""#!/bin/sh
if test -e "$2/../pause"; then
    touch "$2/../started"
    while test -e "$2/../pause"; do sleep 0.02; done
fi
exec /usr/lib/openssh/sftp-server "$@"
""")
        program.chmod(0o700)
        os.environ.update(TERMERA_FIXTURE_PROGRAM=str(program), TERMERA_FIXTURE_ROOT=str(path / "remote"))
        proxy = reverse_proxy(path)
        try:
            exercise(args)
        finally:
            stop(proxy)


def exercise(args):
    fixture = subprocess.Popen([args.fixture], stdout=subprocess.PIPE, text=True)
    try:
        if not select.select([fixture.stdout], [], [], 5)[0]:
            raise RuntimeError("SSH fixture startup deadline")
        address, fingerprint = fixture.stdout.readline().split()
        with tempfile.TemporaryDirectory(prefix="termera-service-") as tmp:
            with ThreadingHTTPServer(("127.0.0.1", 0), ModelEndpoint) as model:
                model.credential = secrets.token_hex(32)
                model.accepted = []
                model.rejected = threading.Event()
                thread = threading.Thread(target=model.serve_forever, daemon=True)
                thread.start()
                try:
                    run(args, Path(tmp), address, fingerprint, model)
                    assert len(model.accepted) == 1 and not model.rejected.is_set()
                finally:
                    model.shutdown()
                    thread.join(timeout=5)
    finally:
        stop(fixture)


if __name__ == "__main__":
    main()
