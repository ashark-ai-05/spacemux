#!/bin/sh
# Headless smoke test in an isolated daemon. Requires Python 3.
# Usage: cargo build && sh scripts/smoke.sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ -z "${SPACEMUX_BIN:-}" ]; then
  SPACEMUX_BIN="$root/target/debug/spacemux"
fi
export SPACEMUX_BIN

exec python3 - "$root" <<'PY'
import json
import os
import subprocess
import sys
import tempfile
import time

root = sys.argv[1]
binary = os.environ["SPACEMUX_BIN"]

with tempfile.TemporaryDirectory(prefix="smx-smoke-", dir=None if os.name == "nt" else "/tmp") as tmp:
    env = dict(os.environ)
    env["SPACEMUX_SOCKET"] = os.path.join(tmp, "s.sock")
    env["SPACEMUX_HOME"] = os.path.join(tmp, "home")
    daemon = subprocess.Popen(
        [binary, "daemon"], env=env, cwd=root,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
    )

    def cli(*args):
        out = subprocess.run(
            [binary, *args], env=env, cwd=root, text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=15,
        )
        if out.returncode:
            raise RuntimeError(f"{args}: {out.stderr}")
        return json.loads(out.stdout)

    def rpc(method, **params):
        return cli("rpc", json.dumps({"method": method, "params": params}))

    try:
        deadline = time.time() + 10
        while True:
            try:
                rpc("ping")
                break
            except RuntimeError:
                if daemon.poll() is not None or time.time() > deadline:
                    raise RuntimeError("daemon did not start")
                time.sleep(0.05)

        cli("new-session", "work")
        cli("-s", "work", "split", "--vertical")
        cli("-s", "work", "split", "--horizontal")
        command = "Write-Output ('smoke-' + 'pty-ok')" if os.name == "nt" else "printf 'smoke-%s\\n' pty-ok"
        cli("-s", "work", "send-keys", "--submit", command)
        deadline = time.time() + 10
        while True:
            text = rpc("capture", session="work", scrollback=True)["text"]
            if "smoke-pty-ok" in text:
                break
            if time.time() > deadline:
                raise RuntimeError(f"did not see PTY output: {text}")
            time.sleep(0.1)
        print("session, splits and PTY: ok")

        snap = cli("-s", "work", "snapshot", "demo")
        with open(snap["path"], encoding="utf-8") as f:
            saved = json.load(f)
        assert saved["format"] == "spacemux-snapshot-v1"
        assert any("smoke-pty-ok" in p["scrollback"] for p in saved["panes"])
        print("snapshot with scrollback: ok")

        rpc("attach", session="work")
        cli("-s", "work", "detach")
        assert rpc("status", session="work")["detached"] is True
        frame = rpc("attach", session="work")
        assert frame["attached"] == 1
        assert len(frame["panes"]) == 3
        rendered = rpc("frame", session="work")
        assert any("smoke-pty-ok" in "\n".join(p["lines"]) for p in rendered["panes"])
        print("detach and reattach: ok")

        cli("-s", "work", "component", "run", "clock")
        applied = cli("layout", "apply", os.path.join(root, "examples", "layouts", "dev.toml"))
        assert applied["session"] == "dev"
        restored = cli("restore", "demo", "--into", "work-restored")
        assert restored["panes"] == 3
        print("components, layout and restore: ok")
        print("smoke test finished")
    finally:
        if daemon.poll() is None:
            try:
                rpc("shutdown")
                daemon.wait(timeout=3)
            except Exception:
                daemon.kill()
                daemon.wait()
PY
