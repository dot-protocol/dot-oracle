#!/usr/bin/env python3
"""Record a real dotOracle quickstart as an asciicast v2 file.

Every command is really run in a throwaway HOME; only the typing is simulated.
The throwaway HOME path is shown as ~ (what a shell prompt would show).
Usage: make_cast.py <throwaway-home> <out.cast>
"""
import json
import os
import shutil
import subprocess
import sys
import time

COLS, ROWS = 92, 26
TYPE_S = 0.028      # per typed character
AFTER_TYPE_S = 0.35  # pause before Enter takes effect
AFTER_OUT_S = 1.1    # pause after output so it can be read
URL = "https://github.com/dot-protocol/dot-oracle/releases/latest/download/install.sh"

STEPS = [
    f"curl -fsSL {URL} -o install.sh && sh install.sh",
    'export PATH="$HOME/.local/bin:$PATH" ORACLE_HOME="$HOME/.oracle-server"',
    "oracle init --owner you",
    "oracle serve &",
    "oracle seat add agent",
    "ox setup --url http://127.0.0.1:8900 --handle agent"
    ' --token-file "$ORACLE_HOME/keys/agent.token" --key "$ORACLE_HOME/keys/agent.key"',
    "ox doctor",
    'ox remember --kind decision "We chose SQLite: one file, no daemon, easy to back up."',
    'ox recall "sqlite"',
]


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    home, out = os.path.realpath(sys.argv[1]), sys.argv[2]
    if os.path.exists(home):
        shutil.rmtree(home)
    os.makedirs(home)
    env = {
        "HOME": home,
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "TERM": "xterm-256color",
        "LANG": "en_US.UTF-8",
    }
    t = 0.5
    events = []

    def emit(text: str) -> None:
        events.append([round(t, 3), "o", text.replace("\n", "\r\n")])

    def shown(text: str) -> str:
        return text.replace(home, "~").replace("/private~", "~")

    server = None
    try:
        for cmd in STEPS:
            emit("\x1b[1;32m$\x1b[0m ")
            for ch in cmd:
                t += TYPE_S
                emit(ch)
            t += AFTER_TYPE_S
            emit("\n")
            if cmd == "oracle serve &":
                server = subprocess.Popen(
                    ["sh", "-c", 'exec "$HOME/.local/bin/oracle" serve'],
                    cwd=home, env={**env, "ORACLE_HOME": f"{home}/.oracle-server"},
                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
                line = server.stdout.readline()  # "oracle 0.1.0 listening on ..."
                emit(f"[1] {server.pid}\n" + shown(line))
                t += AFTER_OUT_S
                continue
            # Each step runs in one shell holding the exports a reader's shell would hold.
            # The installer runs before the export, exactly as a reader's first command would.
            prelude = "" if cmd is STEPS[0] else STEPS[1] + "; "
            started = time.monotonic()
            res = subprocess.run(["sh", "-c", prelude + cmd], cwd=home, env=env,
                                 capture_output=True, text=True, timeout=120)
            took = time.monotonic() - started
            output = shown(res.stdout + res.stderr)
            if res.returncode != 0:
                print(f"step failed ({res.returncode}): {cmd}\n{output}", file=sys.stderr)
                return 1
            t += min(took, 2.0)
            emit(output)
            t += AFTER_OUT_S
        t += 1.5
        emit("")
    finally:
        if server is not None:
            server.terminate()
            server.wait(timeout=10)

    with open(out, "w", encoding="utf-8") as f:
        f.write(json.dumps({"version": 2, "width": COLS, "height": ROWS,
                            "env": {"TERM": "xterm-256color", "SHELL": "/bin/sh"}}) + "\n")
        for ev in events:
            f.write(json.dumps(ev) + "\n")
    print(f"wrote {out}: {len(events)} events, {t:.1f} s", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
