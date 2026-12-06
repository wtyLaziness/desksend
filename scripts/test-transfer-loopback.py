import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import ssl
import subprocess
import tempfile
import time
from urllib.parse import urlencode

parser = argparse.ArgumentParser()
parser.add_argument("--cli", default="./target/release/localsend-cli")
parser.add_argument("--checksum-retry", action="store_true")
args = parser.parse_args()
cli = args.cli

def wait_for(receiver, log, predicate, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        output = log.read_text(encoding="utf-8", errors="replace")
        if match := predicate(output):
            return match
        if receiver.poll() is not None:
            raise RuntimeError(f"Receiver exited with {receiver.returncode}")
        time.sleep(0.1)
    raise TimeoutError(f"Receiver condition not met within {timeout}s")

def verify_checksum_retries(receiver, log, dest, port, identity):
    context = ssl.create_default_context(cafile=str(identity))
    context.check_hostname = False
    context.load_cert_chain(identity)
    payload = b"verified body"
    wrong = b"modified body"

    def post(path, body, content_type):
        conn = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)
        try:
            conn.request("POST", "/api/localsend/v2/" + path, body, {"Content-Type": content_type})
            response = conn.getresponse()
            return response.status, response.read()
        finally:
            conn.close()

    files = {
        file_id: {"id": file_id, "fileName": file_id + ".txt", "fileType": "text/plain",
                  "size": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
        for file_id in ("retried", "exhausted")
    }
    info = {"alias": "retry fixture", "version": "2.2", "fingerprint": "fixture",
            "port": port, "protocol": "https"}
    status, body = post("prepare-upload", json.dumps({"info": info, "files": files}), "application/json")
    assert status == 200, (status, body)
    session = json.loads(body)

    def upload(file_id, data):
        query = urlencode({"sessionId": session["sessionId"], "fileId": file_id,
                           "token": session["files"][file_id]})
        return post("upload?" + query, data, "application/octet-stream")[0]

    assert upload("retried", wrong) == 422
    assert upload("retried", payload) == 200
    for _ in range(3):
        assert upload("exhausted", wrong) == 422

    end = f"RECEIVE_SESSION_FINISHED:{session['sessionId']}"
    output = wait_for(receiver, log, lambda output: output if end in output.splitlines() else None, 15)
    records = output.splitlines()
    success = f"RECEIVED_FILE_HEX:{str(dest / 'retried.txt').encode('utf-8').hex()}"
    assert records.count(success) == 1, records
    errors = [line for line in records if line.startswith("RECEIVE_FILE_FAILED:")]
    assert len(errors) == 1 and "exhausted.txt" in errors[0], records
    assert records.index(success) < records.index(end) and records.index(errors[0]) < records.index(end), records
    assert (dest / "retried.txt").read_bytes() == payload
    assert not (dest / "exhausted.txt").exists()

def transfer(root, files, authenticated=False, hex_paths=False, checksum_retry=False):
    root.mkdir()
    dest = root / "received"
    dest.mkdir()
    rx_log = root / "receiver.log"
    tx_log = root / "sender.log"
    rx_env = dict(os.environ, XDG_CONFIG_HOME=str(root / "rx-config"))
    tx_env = dict(os.environ, XDG_CONFIG_HOME=str(root / "tx-config"))
    rx_args = [cli, "--port", "0", "--destination", str(dest),
               "receive", "--auto-accept-from", "127.0.0.1"]
    if checksum_retry:
        rx_args.append("--received-paths-hex")
    tx_args = [cli, "--port", "0", "send"]
    sender_input = None
    token = "e2e-secret-token-1234"
    if authenticated:
        rx_args.append("--auth-stdin")
        tx_args.extend(["--pin-stdin", "--paths-stdin"])
        paths = [str(path) for path in files]
        if hex_paths:
            rx_args.append("--received-paths-hex")
            tx_args.extend(["--paths-stdin-hex", "--cancel-stdin"])
            paths = [path.encode("utf-8").hex() for path in paths]
        sender_input = "\n".join([token, *paths]) + ("\n\n" if hex_paths else "\n")
    else:
        tx_args.extend(map(str, files))

    total = sum(path.stat().st_size for path in files)
    with rx_log.open("w", encoding="utf-8") as output:
        receiver = subprocess.Popen(
            rx_args, env=rx_env, text=True, stdout=output,
            stderr=subprocess.STDOUT,
            stdin=subprocess.PIPE if authenticated else subprocess.DEVNULL,
        )
        try:
            ready = wait_for(
                receiver, rx_log,
                lambda log: re.search(r"^LOCALSEND_RECEIVER_READY port=([1-9]\d*) ", log, re.MULTILINE),
                30,
            )
            if checksum_retry:
                identity = root / "rx-config" / "localsend-cli" / "identity.pem"
                verify_checksum_retries(receiver, rx_log, dest, int(ready.group(1)), identity)
                return
            tx_args[4:4] = ["--to", f"127.0.0.1:{ready.group(1)}"]
            if authenticated:
                receiver.stdin.write(f"GRANT {token}\n")
                receiver.stdin.flush()
            with tx_log.open("w", encoding="utf-8") as sender_output:
                subprocess.run(
                    tx_args, env=tx_env, input=sender_input, text=True,
                    stdout=sender_output, stderr=subprocess.STDOUT,
                    timeout=120, check=True,
                )
            if f"SEND_PROGRESS:{total}:{total}" not in tx_log.read_text(encoding="utf-8"):
                raise AssertionError("Missing final send byte progress")
            wait_for(
                receiver, rx_log,
                lambda log: re.search(rf"RECEIVE_PROGRESS:[^:\n]+:{total}:{total}(?:\n|$)", log),
                15,
            )
            if hex_paths:
                expected_records = {f"RECEIVED_FILE_HEX:{str(dest / p.name).encode('utf-8').hex()}" for p in files}
                wait_for(receiver, rx_log, lambda log: expected_records.issubset(log.splitlines()), 15)
            for path in files:
                expected = path.read_bytes()
                actual = (dest / path.name).read_bytes()
                if hashlib.sha256(expected).digest() != hashlib.sha256(actual).digest() or expected != actual:
                    raise AssertionError(f"Received content mismatch for {path.name}")
        finally:
            if receiver.poll() is None:
                receiver.terminate()
            try:
                receiver.wait(timeout=5)
            except subprocess.TimeoutExpired:
                receiver.kill()
                receiver.wait(timeout=5)
            if receiver.stdin is not None:
                receiver.stdin.close()
            for log in (rx_log, tx_log):
                if log.exists():
                    print(f"--- {log.name} ---", flush=True)
                    print(log.read_text(encoding="utf-8", errors="replace"), flush=True)

with tempfile.TemporaryDirectory(prefix="localsend-e2e-") as tmp:
    root = Path(tmp)
    files = [root / "first.txt", root / "second.txt", root / "large.bin"]
    files[0].write_text("hello from desksend", encoding="utf-8")
    files[1].write_text("second file 12345", encoding="utf-8")
    files[2].write_bytes(bytes(range(256)) * (32 * 1024 * 1024 // 256))
    transfer(root / "plain", files)
    transfer(root / "authenticated", files[:2], authenticated=True)
    special = root / "line\r\nbreak.txt"
    special.write_bytes(b"line-break path")
    transfer(root / "hex-paths", [special], authenticated=True, hex_paths=True)
    if args.checksum_retry:
        transfer(root / "checksum-retry", [], checksum_retry=True)
