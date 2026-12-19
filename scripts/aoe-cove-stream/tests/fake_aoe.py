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
    assert "capture" not in args and "--require-idle" not in args
    state = json.loads((ROOT / "state.json").read_text())
    recipient = state["recipient"]
    mode = state.get("mode", "ready")
    row = {"id": recipient, "title": "synthetic", "profile": "personal" if mode == "personal" else PROFILE, "state": "live", "tool": state.get("tool", "pi"), "view": state.get("view", "terminal")}
    if args == ["list", "--json"]:
        return 0, json.dumps([] if mode == "unknown" else [row]), ""
    assert args == ["send", recipient, "--exact", "--no-revive", "--stdin"]
    assert body is not None and "\n" not in body and body.startswith("[from Cove ")
    assert body not in argv
    assert mode not in {"unknown", "personal"}
    with (ROOT / "attempts.jsonl").open("a") as stream:
        stream.write(json.dumps(body) + "\n")
    refusal = {
        "draft": f"Someone has typed text into {recipient}'s input box and not sent it. Send or clear it in the terminal, then retry.",
        "busy": "Verified idle agent unavailable; retain or copy feedback and retry when ready",
        "notidle": "Verified idle agent unavailable; retain or copy feedback and retry when ready",
        "notrunning": f"Session is not running. Start it first with: aoe session start {recipient}",
    }
    if mode in refusal:
        return 1, "", "Error: " + refusal[mode] + "\n"
    with (ROOT / "sends.jsonl").open("a") as stream:
        stream.write(json.dumps(body) + "\n")
    if mode in {"fail-after-send", "http500", "mixed-busy-500", "mutation-unknown", "unknown-result", "timeout"}:
        return 1, "", {
            "fail-after-send": "synthetic failure",
            "http500": "HTTP 500",
            "mixed-busy-500": "HTTP 500: Verified idle agent unavailable; retain or copy feedback and retry when ready",
            "mutation-unknown": "Someone has typed text into busy input; mutation outcome may be unknown",
            "unknown-result": "unrecognized response",
            "timeout": "synthetic timeout",
        }[mode]
    return 0, state.get("verb", "Sent") + " message to 'synthetic'\n", ""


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
