# Cove held-open stream: local prototype

This carrier durably stages unsigned Cove records on the Mac and hands them to the work profile through plain `aoe send`. It supports every tool and structured target that AoE routes. It does not capture panes or parse input widgets.

Immediately before each attempt, the receiver checks the exact full recipient ID in `AOE_NO_AUTOSTART=1 aoe --no-autostart -p work-headroom-ledger list --json`. The matching row must have that exact profile. Unknown and non-work recipients receive a durable NACK; host hints never authorize delivery. The send uses `--exact --no-revive --stdin`, without `--require-idle`, so AoE's normal draft refusal remains in effect.

Exit-zero `Sent`, `Steered into` and `Queued` output means **delivered to the AoE CLI handoff**, not model reading, execution or pane provenance. The exact successful stdout is retained only in the private delivered ledger row. A strictly recognized draft, busy, not-running or not-idle refusal returns the record to pending with persistent per-record exponential backoff from 5 to 300 seconds. Initial pending records have no cooldown. Timeouts, HTTP 500, mutation-unknown errors and all unclear results remain uncertain, block that recipient and are never automatically observed or retried. A person must reconcile them privately.

The owner accepts the same residual human-input race as today's Mac sends: a person may start typing between the check and the send. This is not an atomic editor guarantee.

## Files and transport

The two standalone executables use Python 3 standard library facilities on POSIX hosts. Cove's production `serve` requires Linux inotify through `ctypes`. Mac reconnects over one outbound SSH child; nothing listens on the Mac. The launchd plist contains the entire fixed SSH argument vector literally. Network input cannot select a command, host or executable.

The wire uses a four-byte unsigned big-endian byte length followed by UTF-8 JSON, at most 65,536 bytes. Frame types are `HELLO`, `OUT`, `FETCHED`, `NACK` and `BYE`. Records are version 0 with kind `aoe-pane-send`, a ULID minted once by `post`, a claimed sender, recipient, body and creation time. SHA-256 covers canonical JSON for replay identity; it is not sender authentication. This is pane-send transport, not pi-ic, signed mail or an authority tier.

Cove assigns sequence numbers under its publication lock and retains every record. Its inotify watch starts before the first scan. Record publication, ledger updates and directory renames are fsynced. A matching `FETCHED` moves a record to `sent/`; a lost acknowledgement replays the still-unacknowledged `out/` file even below the peer cursor. A NACK retains the file in `out/` without automatically offering it again, including a late NACK after FETCHED.

Mac persists the record and ledger disposition before FETCHED. Pane delivery is a separate state machine. An identical replay only acknowledges the existing record. Conflicts are retained and block the cursor; gaps are staged but not delivered. The delivery engine journals uncertainty before an external side effect, enforces at most 10 attempts per recipient in a rolling 60 seconds, retaining completion-time slots for successes and refusals and blocks a recipient behind unresolved uncertainty. Production uses exact IDs, the fixed work profile, stdin input, no autostart and no revival. Newlines or bodies over 500 characters become file pointers; every submitted line starts with the unverified Cove prefix and includes a stable message identifier.

## Storage and status

Both hosts use `~/.local/state/aoe-cove-stream/cove/`. Cove owns `out/` and `sent/`; Mac owns `in/`, `conflict/` and `delivered/`. Ledger, cursor, stop gate and status metadata stay with that state. New staging directories are 0700 and files 0600. Unsafe existing permissions and user-owned symlink paths are refused, not repaired. A receiver persistence failure stops its owning runner rather than letting a reconnect acknowledge incomplete memory state. A new process reconstructs orphan records only when the ledger is complete. Torn ledgers remain intact for a person; they are not truncated.

After an authorized installation, Cove's installed executable is `/data/home/jws/aoe-spikes/bin/aoe-cove-stream-cove`; Mac's is `/Users/jws/.local/bin/aoe-cove-stream-mac`. Each has a strictly read-only `status` command: no directories, files or locks are created, no mutating recovery is run and no NACK-held files are moved. An absent root reports uninitialized, disconnected and zero counts/cursor; malformed or partial state fails closed rather than reporting a drain. Existing state is read under its existing read-only publication lock. `connected` requires a valid HELLO plus an observed active serve lock; orderly disconnect clears it, and stale metadata alone cannot claim a connection. Status works while serving. Reverse application-record count is zero because Mac-to-Cove messages remain outside this one-way carrier.

Do not put secrets in messages. Messages are retained plaintext. Do not copy bodies, pane captures, staging files or credentials into Git or reports. Do not blindly repeat `post` after an unknown outcome; first reconcile the original record privately. Never reset sequence, cursor or deduplication history to clear a queue.

## Local tests

From the **AoE repository root**:

```sh
/usr/bin/python3 -B -m unittest discover -s scripts/aoe-cove-stream/tests -p 'test_*.py' -v
```

Tests use private temporary roots, fake `aoe` on PATH and actual framed pipe loops. The 1,000-record case uses one persistent fake-AoE process to avoid thousands of process startups; a separate case executes the fake CLI per request. Synthetic clocks exercise the rate cap without waiting minutes. They cover reconnect after lost FETCHED, conflicts, gaps, refusals, pointers, slash prefixes, uncertain outcomes, publication fences, writer stopping and active status reads.

No deployment, SSH connection, launchd load, real recipient or native harness is used. Linux inotify, live SSH, blackholed connections, sleep/wake, Tailscale reconnection and the owner round trip remain unqualified by these local tests. The fixed SSH vector includes `-o ServerAliveInterval=15 -o ServerAliveCountMax=4`; tests verify those literal arguments but do not qualify live failure detection.

## Drain-first retirement and rollback

These are future operator instructions, not deployment permission.

1. Run Cove's installed `stop-writer` command. Its stop gate shares the publication lock, survives restart, refuses later posts and reports the final published sequence. Repeating the command preserves the original stop receipt. Keep `serve` and the Mac agent running to drain existing records.
2. Wait for the actual Cove outbox, Mac pending count and Mac uncertain count all to reach zero. NACK-held files, conflicts or unavailable recipients require an explicit disposition; never delete records or force input to manufacture zero.
3. Record and reconcile the final contiguous Mac and Cove cursors with the stopped writer's final sequence. Retain the counts and fresh observation evidence. A cursor mismatch or stale/uncertain observation is a hold.
4. Only then unload `net.crasiak.aoe-cove-stream` and verify its selected runner and SSH child exited. Archive its plist outside `/Users/jws/Library/LaunchAgents/` to prevent login reload.
5. Remove the Cove executable from its live path by moving it into a dated archive. Archive the complete staging namespace on both hosts, including ledger, cursor, stop gate, metadata and every retained record. Preserve permissions, hashes and recovery locations; delete no data.
6. Report the final cursor and archival/unload receipts. Ordinary rollback uses the same ordering. If a fault makes draining unsafe or impossible, hold and obtain deputy incident instructions; this runbook grants no emergency exception to drain-before-unload.

Until Ledger's D3 key lands, the `cove` alias key could do more than stream. Reusing the alias is not equivalent to a dedicated forced-command key.
