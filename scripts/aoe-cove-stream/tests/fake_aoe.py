#!/usr/bin/env python3
"""Synthetic AoE process. Never invokes a real AoE binary."""
import json
import os
from pathlib import Path
import sys

ROOT = Path(os.environ["FAKE_AOE_ROOT"])
PROFILE = "work-headroom-ledger"


def dispatch(argv, body):
    assert argv[:3] == ["--no-autostart", "-p", PROFILE]
    assert os.environ.get("AOE_NO_AUTOSTART") == "1"
    args = argv[3:]
    state = json.loads((ROOT / "state.json").read_text())
    recipient = state["recipient"]
    mode = state.get("mode", "ready")
    row = {"id": recipient, "title": "synthetic", "profile": PROFILE, "state": "live", "tool": "pi"}
    if args == ["list", "--json"]:
        result = [] if mode in {"unknown", "personal"} else [row]
    elif args == ["session", "show", recipient, "--json"]:
        result = {**row, "agent_session_id": state.get("conversation", "synthetic-conversation"), "launch_identity": {"agent": "pi", "account": "work", "launcher": "ledger", "profile": "synthetic"}}
    elif args == ["session", "capture", recipient, "--json", "--strip-ansi", "--lines", "200"]:
        history = (ROOT / "sends.jsonl").read_text() if (ROOT / "sends.jsonl").exists() else ""
        sent = [json.loads(line) for line in history.splitlines()]
        text = "\n".join(sent)
        editor = ">"
        footer = ""
        if mode == "draft":
            editor = "> synthetic unsent draft"
        elif mode == "dialog":
            footer = "\n╭─ ask_user synthetic ─╮"
        elif mode == "unsent" and len(sent) > state.get("baseline", 0):
            text = ""
            editor = "> " + sent[-1]
        elif mode == "absent":
            text = ""
        result = {"id": recipient, "title": "synthetic", "tool": "pi", "status": "idle", "content": text + "\n──────\n" + editor + "\n──────" + footer, "lines": 200}
        if mode == "structured":
            return 0, json.dumps(result), "Structured session: no pane"
    elif args == ["send", recipient, "--exact", "--require-idle", "--no-revive", "--stdin"]:
        assert body is not None and "\n" not in body and body.startswith("[from Cove ")
        assert body not in argv
        assert mode not in {"draft", "dialog", "structured", "unknown", "personal"}
        with (ROOT / "sends.jsonl").open("a") as stream:
            stream.write(json.dumps(body) + "\n")
        if mode == "fail-after-send":
            return 1, "", "synthetic failure"
        return 0, "Sent message to 'synthetic'\n", ""
    else:
        raise AssertionError("unexpected synthetic command")
    return 0, json.dumps(result), ""


if os.environ.get("FAKE_AOE_PERSIST") == "1":
    for raw in sys.stdin:
        request = json.loads(raw)
        code, stdout, stderr = dispatch(request["argv"], request["body"])
        print(json.dumps({"code": code, "stdout": stdout, "stderr": stderr}), flush=True)
else:
    code, stdout, stderr = dispatch(sys.argv[1:], sys.stdin.read() if "--stdin" in sys.argv else None)
    sys.stdout.write(stdout)
    sys.stderr.write(stderr)
    sys.exit(code)
