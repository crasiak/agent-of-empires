"""Local synthetic spool, framing, pipe transport and fake-AoE regression tests."""
import concurrent.futures
import contextlib
import copy
import io
import json
import os
from pathlib import Path
import plistlib
import queue
import re
import selectors
import time
import struct
import subprocess
import sys
import tempfile
import threading
import types
import unittest
from unittest import mock

BASE = Path(__file__).resolve().parents[1]


def module(name):
    path = BASE / name
    result = types.ModuleType(name)
    exec(compile(path.read_bytes(), str(path), "exec"), result.__dict__)
    return result


C = module("aoe-cove-stream-cove")
M = module("aoe-cove-stream-mac")
SENDER = "a" * 16
RECIPIENT = "b" * 16


class Clock:
    def __init__(self):
        self.now = 1800000000.0

    def __call__(self):
        return self.now

    def advance(self, seconds):
        self.now += seconds


class PersistentAoE(M.AoE):
    """Use a real fake-aoe PATH process with a pipe RPC to avoid 8,000 startups."""
    def __init__(self, clock=None):
        super().__init__()
        self.clock = clock
        self.child = subprocess.Popen([self.binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env={**self.env, "FAKE_AOE_PERSIST": "1"})

    def command(self, args, data=None):
        request = {"argv": ["--no-autostart", "-p", M.PROFILE, *args], "body": data.decode() if data is not None else None}
        self.child.stdin.write(json.dumps(request) + "\n")
        self.child.stdin.flush()
        raw = self.child.stdout.readline()
        if not raw:
            raise AssertionError("synthetic aoe exited unexpectedly")
        response = json.loads(raw)
        return subprocess.CompletedProcess(args, response["code"], response["stdout"].encode(), response["stderr"].encode())

    def send(self, recipient, line):
        result = super().send(recipient, line)
        if self.clock:
            self.clock.advance(6.01)
        return result

    def close(self):
        self.child.stdin.close()
        self.child.wait(timeout=10)
        self.child.stdout.close()
        error = self.child.stderr.read()
        self.child.stderr.close()
        if self.child.returncode:
            raise AssertionError("synthetic aoe failed: " + error)


class Done(Exception):
    pass


class Tests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="aoe-cove-stream-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.fake = self.root / "fake"
        self.fake.mkdir()
        binary = self.fake / "aoe"
        binary.write_bytes((BASE / "tests/fake_aoe.py").read_bytes())
        binary.chmod(0o700)
        self.env = mock.patch.dict(os.environ, {"PATH": str(self.fake) + os.pathsep + os.environ.get("PATH", ""), "FAKE_AOE_ROOT": str(self.fake), "AOE_DAEMON_URL": ""})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.mode("ready")
        self.clock = Clock()
        self.cove = C.Cove(self.root / "cove")
        self.mac = M.Mac(self.root / "mac", clock=self.clock)

    def mode(self, mode, **kwargs):
        (self.fake / "state.json").write_text(json.dumps({"recipient": RECIPIENT, "mode": mode, **kwargs}))

    def attempts(self):
        path = self.fake / "attempts.jsonl"
        return len(path.read_text().splitlines()) if path.exists() else 0

    def aoe(self, advance=False):
        fake = PersistentAoE(self.clock if advance else None)
        self.addCleanup(fake.close)
        return fake

    def sends(self):
        path = self.fake / "sends.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def post(self, body="synthetic", recipient=RECIPIENT):
        key = self.cove.post(recipient, SENDER, body)
        return {"type": "OUT", **C.load_json(self.cove.root / "out" / C.filename(key["seq"], key["id"]))}

    def stage(self, body="synthetic"):
        frame = self.post(body)
        response = self.mac.receive(frame)
        self.assertEqual(response[0]["type"], "FETCHED")
        return frame

    def pipe_stream(self, count, aoe=None, live_post=None):
        """Run the actual two serve loops on pipes with an injected event watcher."""
        cr, mw = os.pipe()
        mr, cw = os.pipe()
        wr, ww = os.pipe()
        errors = queue.Queue()
        completed = threading.Event()
        delivered = threading.Event()
        fetched = threading.Event()
        handshake = threading.Event()
        original = self.mac.tick_delivery
        original_event = self.mac.event

        def observe_event(row):
            original_event(row)
            if row.get("state") == "checkpoint":
                if live_post:
                    self.assertEqual(row["highest"], 0)
                handshake.set()

        self.mac.event = observe_event
        self.addCleanup(setattr, self.mac, "event", original_event)

        def tick(adapter):
            result = original(adapter)
            with self.mac.mutex:
                if not result and isinstance(adapter, PersistentAoE) and adapter.clock and any(item["state"] == "pending" for item in self.mac.items.values()):
                    self.clock.advance(60)
                if sum(item["state"] == "delivered" for item in self.mac.items.values()) == count:
                    delivered.set()
            return result

        self.mac.tick_delivery = tick
        adapter = aoe or self.aoe(advance=True)

        def cove_run():
            try:
                self.cove.serve(cr, cw, watcher=wr)
            except BaseException as error:
                errors.put(error)
            finally:
                os.close(cr)
                os.close(cw)

        def mac_run():
            try:
                with self.mac.delivery_worker(adapter):
                    self.mac.serve(mr, mw, adapter, interval=0.001)
            except Done:
                pass
            except BaseException as error:
                errors.put(error)
            finally:
                os.close(mr)
                os.close(mw)
                completed.set()

        real_append = C.append

        def observe_append(root, row):
            real_append(root, row)
            if row.get("state") == "fetched" and row.get("seq") == count:
                fetched.set()

        patcher = mock.patch.object(C, "append", observe_append)
        patcher.start()
        self.addCleanup(patcher.stop)
        threads = [threading.Thread(target=cove_run, daemon=True), threading.Thread(target=mac_run, daemon=True)]
        for thread in threads:
            thread.start()
        if live_post:
            self.assertTrue(handshake.wait(5), "initial empty stream checkpoint missing")
            live_post()
            os.write(ww, b"published")
        finished = delivered.wait(180)
        receipts_finished = fetched.wait(10) if finished else False
        os.write(cw, M.encode({"type": "BYE"}))
        self.assertTrue(completed.wait(10), "pipe stream exit deadline exceeded")
        for thread in threads:
            thread.join(5)
            self.assertFalse(thread.is_alive(), "serve loop did not exit after peer EOF")
        os.close(wr)
        os.close(ww)
        patcher.stop()
        self.mac.tick_delivery = original
        self.assertTrue(receipts_finished, "FETCHED did not drain source outbox")
        self.assertTrue(finished, f"pipe stream delivery deadline exceeded; cursor={self.mac.cursor}; worker_error={self.mac.worker_error!r}")
        if not errors.empty():
            raise errors.get()

    def test_delivery_real_subprocess_and_live_wakeup(self):
        # Execute the production backend against the fake CLI per request.
        self.pipe_stream(1, M.AoE(), live_post=lambda: self.post("synthetic delivery"))
        self.assertEqual(len(self.sends()), 1)
        self.assertEqual(self.mac.items[1]["state"], "delivered")

    def test_disconnect_after_durable_stage_before_fetched_replay_once(self):
        frame = self.stage()
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.assertEqual(self.mac.receive(frame)[0]["type"], "FETCHED")
        adapter = self.aoe()
        self.mac.tick_delivery(adapter)
        self.mac.receive(frame)
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 1)
        self.assertEqual(self.mac.cursor, 1)

    def test_conflicting_body_seq_id_and_moved_id_block(self):
        first = self.stage()
        for change in ("body", "id", "seq"):
            with self.subTest(change=change):
                other = copy.deepcopy(first)
                if change == "body":
                    other["record"]["body"] = "different synthetic"
                elif change == "id":
                    other["record"]["id"] = C.mint_ulid()
                else:
                    other["seq"] = 2
                self.assertEqual(self.mac.receive(other)[0]["type"], "NACK")
        self.assertEqual(self.mac.cursor, 0)
        self.mac.tick_delivery(self.aoe())
        self.assertEqual(self.sends(), [])
        recovered = M.Mac(self.mac.root, clock=self.clock)
        self.assertEqual(recovered.cursor, 0)
        self.assertEqual(len(list((self.mac.root / "conflict").glob("*.json"))), 3)

    def test_gap_3_before_2_staged_not_delivered(self):
        one, two, three = [self.post(str(i)) for i in range(3)]
        self.mac.receive(one)
        self.mac.receive(three)
        adapter = self.aoe()
        self.mac.tick_delivery(adapter)
        self.mac.tick_delivery(adapter)
        self.assertEqual(self.mac.cursor, 1)
        self.assertEqual(len(self.sends()), 1)
        self.mac.receive(two)
        self.assertEqual(self.mac.cursor, 3)
        self.mac.tick_delivery(adapter)
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 3)

    def test_unknown_and_personal_refused_nack_durable(self):
        for mode in ("unknown", "personal"):
            with self.subTest(mode=mode):
                self.mode(mode)
                self.stage(mode)
                self.mac.tick_delivery(self.aoe())
        self.assertEqual(self.sends(), [])
        self.assertEqual(self.mac.status()["nack"], 2)
        self.assertEqual(M.Mac(self.mac.root).status()["nack"], 2)

    def test_multiline_long_pointers_and_leading_slash(self):
        for body in ("synthetic\nsecond", "x" * 501, "/synthetic"):
            self.stage(body)
        adapter = self.aoe()
        for _ in range(3):
            self.mac.tick_delivery(adapter)
        lines = self.sends()
        self.assertEqual(len(lines), 3)
        self.assertTrue(all(line.startswith(f"[from Cove {SENDER}, unverified] ") and "\n" not in line for line in lines))
        self.assertIn("message file: ", lines[0])
        self.assertIn("message file: ", lines[1])
        self.assertTrue(lines[2].endswith(" /synthetic"))
        self.assertEqual(len(list((self.mac.root / "delivered").glob("*.json"))), 2)

    def test_rate_cap_persists_across_restart(self):
        for _ in range(11):
            self.stage()
        adapter = self.aoe()
        for _ in range(11):
            self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 10)
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 10)
        self.clock.advance(60)
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 11)

    def test_1000_records_over_actual_stream_none_lost_or_duplicated(self):
        for _ in range(1000):
            self.post("same synthetic body")
        self.pipe_stream(1000)
        lines = self.sends()
        self.assertEqual(len(lines), 1000)
        self.assertEqual(len(set(lines)), 1000)
        self.assertEqual(self.mac.cursor, 1000)
        self.assertTrue(all(item["state"] == "delivered" for item in self.mac.items.values()))
        self.assertEqual(len(self.mac.items), 1000)
        self.assertEqual(list((self.cove.root / "out").glob("*.json")), [])

    def test_all_tools_and_structured_successes_persist_exact_stdout(self):
        for tool, verb in (("pi", "Sent"), ("claude", "Steered into"), ("codex", "Queued")):
            with self.subTest(tool=tool, verb=verb):
                self.mode("ready", tool=tool, verb=verb, view="structured")
                self.stage()
                self.mac.tick_delivery(self.aoe())
                row = M.ledger_read(self.mac.root)[-1]
                self.assertEqual(row["state"], "delivered")
                self.assertEqual(row["stdout"], verb + " message to 'synthetic'\n")
                self.assertNotIn("stdout", self.mac.status())

    def test_refusals_backoff_survives_restart_and_caps_at_300(self):
        for mode in ("draft", "busy", "notrunning", "notidle"):
            with self.subTest(mode=mode):
                self.mac = M.Mac(self.root / ("refusal-" + mode), clock=self.clock)
                frame = self.post(mode)
                frame["seq"] = 1
                self.mac.receive(frame)
                self.mode(mode)
                adapter = self.aoe()
                for delay in (5, 10, 20, 40, 80, 160, 300, 300):
                    before = self.attempts()
                    self.assertTrue(self.mac.tick_delivery(adapter))
                    item = self.mac.items[1]
                    self.assertEqual(item["state"], "pending")
                    self.assertEqual(item["retry_at"], self.clock() + delay)
                    self.mac = M.Mac(self.mac.root, clock=self.clock)
                    self.mac.tick_delivery(adapter)
                    self.assertEqual(self.attempts(), before + 1)
                    self.clock.advance(delay)
                self.mode("ready")
                self.mac.tick_delivery(adapter)
                self.assertEqual(self.mac.items[1]["state"], "delivered")

    def test_uncertain_never_retried_across_replay_and_restart(self):
        for mode in ("fail-after-send", "http500", "mixed-busy-500", "mutation-unknown", "unknown-result", "timeout"):
            with self.subTest(mode=mode):
                self.mac = M.Mac(self.root / ("mac-" + mode), clock=self.clock)
                frame = self.post(mode)
                frame["seq"] = 1
                self.mac.receive(frame)
                self.mode(mode)
                adapter = self.aoe()
                before = len(self.sends())
                self.mac.tick_delivery(adapter)
                self.assertEqual(self.mac.items[1]["state"], "uncertain")
                self.mode("ready")
                self.clock.advance(10000)
                self.mac = M.Mac(self.mac.root, clock=self.clock)
                self.mac.receive(frame)
                self.mac.tick_delivery(adapter)
                self.assertEqual(len(self.sends()), before + 1)
                self.assertEqual(self.mac.status()["uncertain_records"], [{"seq": 1, "id": frame["record"]["id"], "recipient": RECIPIENT}])

    def test_outcome_classifier_requires_complete_unambiguous_output(self):
        adapter = M.AoE()
        busy = "Verified idle agent unavailable; retain or copy feedback and retry when ready"
        cases = [
            (1, "", busy, "pending"),
            (1, "", "Error: " + busy + "\n", "pending"),
            (1, "", busy + "\nHTTP 500", "uncertain"),
            (1, "", "HTTP 500\n" + busy, "uncertain"),
            (1, "", busy + "; mutation outcome may be unknown", "uncertain"),
            (1, "ambiguous stdout", busy, "uncertain"),
            (0, "", busy, "uncertain"),
            (0, "Sent message to 'synthetic'\n", "warning", "uncertain"),
            (0, "Sent message to 'synthetic'\nextra", "", "uncertain"),
            (0, "unrecognized success", "", "uncertain"),
            (1, "Sent message to 'synthetic'\n", "", "uncertain"),
        ]
        for code, stdout, stderr, expected in cases:
            with self.subTest(code=code, stdout=stdout, stderr=stderr):
                result = subprocess.CompletedProcess([], code, stdout.encode(), stderr.encode())
                with mock.patch.object(adapter, "command", return_value=result):
                    self.assertEqual(adapter.send(RECIPIENT, "synthetic")[0], expected)

    def test_real_command_timeout_is_uncertain(self):
        self.stage()
        adapter = M.AoE()
        original = subprocess.run
        def run(argv, **kwargs):
            if "send" in argv:
                raise subprocess.TimeoutExpired(argv, 130)
            return original(argv, **kwargs)
        with mock.patch.object(M.subprocess, "run", side_effect=run):
            self.mac.tick_delivery(adapter)
        self.assertEqual(self.mac.items[1]["state"], "uncertain")
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.mac.tick_delivery(adapter)
        self.assertEqual(self.attempts(), 0)

    def test_attempt_fsync_precedes_side_effect_and_crash_does_not_retry(self):
        self.stage()
        adapter = self.aoe()
        original = adapter.send

        def interrupted(recipient, line):
            on_disk = M.ledger_read(self.mac.root)
            self.assertEqual(on_disk[-1]["state"], "uncertain")
            self.assertEqual(on_disk[-1]["recipient"], recipient)
            original(recipient, line)
            raise Done()

        adapter.send = interrupted
        with self.assertRaises(Done):
            self.mac.tick_delivery(adapter)
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        adapter.send = original
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 1)
        self.assertEqual(self.mac.status()["uncertain"], 1)

    def test_orphan_record_and_corrupt_cursor_recover_torn_ledger_preserved(self):
        frame = self.post()
        key = M.identity(frame["seq"], frame["record"])
        M.atomic(self.mac.root / "in" / M.filename(key["seq"], key["id"]), M.canonical({"seq": frame["seq"], "record": frame["record"]}))
        (self.mac.root / "cursor.json").write_bytes(b"interrupted")
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.assertEqual(self.mac.cursor, 1)
        self.assertEqual(self.mac.items[1]["state"], "pending")
        path = self.mac.root / "ledger.jsonl"
        with path.open("ab") as stream:
            stream.write(b'{"state":')
        before = path.read_bytes()
        with self.assertRaises(M.Stop):
            M.Mac(self.mac.root)
        self.assertEqual(path.read_bytes(), before)

    def test_stop_writer_gate_restart_and_concurrent_publication_no_gaps(self):
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            keys = list(pool.map(lambda i: C.Cove(self.cove.root).post(RECIPIENT, SENDER, str(i)), range(40)))
        self.assertEqual(sorted(key["seq"] for key in keys), list(range(1, 41)))
        marker = self.cove.stop_writer()
        self.assertEqual(marker["highest_seq"], 40)
        before = (self.cove.root / "writers-stopped.json").read_bytes()
        with self.assertRaises(C.Stop):
            C.Cove(self.cove.root).post(RECIPIENT, SENDER, "refused synthetic")
        self.assertEqual(len(self.cove.records()), 40)
        result = subprocess.run([sys.executable, str(BASE / "aoe-cove-stream-cove"), "--root", str(self.cove.root), "stop-writer"], capture_output=True)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout), marker)
        self.assertEqual((self.cove.root / "writers-stopped.json").read_bytes(), before)
        self.assertTrue(self.cove.status()["writer_stopped"])
        # The gate does not prevent the same serve loop draining prior records.
        self.pipe_stream(40)

    def test_interrupted_post_publication_reuses_unpublished_seq(self):
        original = C.atomic

        def interrupt(path, data):
            if path.parent.name == "out":
                # Simulate the durable temporary file left before publication.
                (path.parent / ".writing-synthetic-crash").write_bytes(data)
                raise Done()
            return original(path, data)

        with mock.patch.object(C, "atomic", interrupt):
            with self.assertRaises(Done):
                self.post()
        frame = self.post()
        self.assertEqual(frame["seq"], 1)
        self.assertTrue((self.cove.root / "out/.writing-synthetic-crash").exists())

    def test_frame_bounds_types_fragmentation_and_body_validation(self):
        raw = C.encode({"type": "BYE"})
        decoder = M.Decoder()
        self.assertEqual(decoder.feed(raw[:3]), [])
        self.assertEqual(decoder.feed(raw[3:]), [{"type": "BYE"}])
        invalid_payloads = [b"{}", b'{"type":"BYE","type":"NACK"}', b'{"type":"BYE"}'.decode().encode("utf-16"), b'{"type":"OUT","record":' + b"[" * 2000 + b"0" + b"]" * 2000 + b"}"]
        frames = [struct.pack(">I", 65537), struct.pack(">I", 0)]
        frames.extend(struct.pack(">I", len(payload)) + payload for payload in invalid_payloads)
        for codec in (C, M):
            for data in frames:
                with self.subTest(codec=codec.__name__, size=len(data)):
                    with self.assertRaises(codec.Stop):
                        codec.Decoder().feed(data)
        with self.assertRaises(C.Stop):
            C.encode({"type": "OUT", "body": "x" * 65536})
        for body in ("\t", "\r", "\x1b", "\x7f", "é" * 8193):
            with self.assertRaises(C.Stop):
                self.cove.post(RECIPIENT, SENDER, body)
        with self.assertRaises(C.Stop):
            self.cove.post("../escape", SENDER, "synthetic")

    def test_singleton_modes_permissions_and_remote_endpoint_refusal(self):
        with M.locked(self.mac.root, "runner.lock", nonblocking=True):
            with self.assertRaises(M.Stop):
                with M.locked(self.mac.root, "runner.lock", nonblocking=True):
                    pass
        self.stage()
        for folder in (self.mac.root, self.mac.root / "in", self.cove.root / "out"):
            self.assertEqual(folder.stat().st_mode & 0o777, 0o700)
        for path in (self.mac.root / "ledger.jsonl", self.mac.root / "cursor.json", next((self.mac.root / "in").glob("*.json"))):
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        with mock.patch.dict(os.environ, {"AOE_DAEMON_URL": "https://synthetic.invalid"}):
            with self.assertRaises(M.Stop):
                M.AoE()

    @staticmethod
    def read_frame(fd):
        deadline = time.monotonic() + 10
        def exact(count):
            result = bytearray()
            with selectors.DefaultSelector() as selector:
                selector.register(fd, selectors.EVENT_READ)
                while len(result) < count:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        raise AssertionError("frame deadline exceeded")
                    raw = os.read(fd, count - len(result))
                    if not raw:
                        raise AssertionError("unexpected pipe EOF")
                    result.extend(raw)
            return bytes(result)
        size = struct.unpack(">I", exact(4))[0]
        return json.loads(exact(size))

    def scripted_cove(self, script):
        def exchange(readfd, writefd, receive, tick, initial, **kwargs):
            receive({"type": "HELLO", "v": 0, "host": "yakyak", "cursor": 0})
            script(receive, tick)
        with mock.patch.object(C, "exchange", exchange):
            self.cove.serve(0, 1, watcher=0)

    def test_source_sent_witness_recovers_cursor_and_preserves_gap(self):
        self.post()
        real_append = C.append
        def crash(root, row):
            if row.get("state") == "fetched":
                raise Done()
            real_append(root, row)
        def script(receive, tick):
            frame = tick()[0]
            key = C.identity(frame["seq"], frame["record"])
            receive({"type": "FETCHED", **key})
        with mock.patch.object(C, "append", crash):
            with self.assertRaises(Done):
                self.scripted_cove(script)
        self.cove = C.Cove(self.cove.root)
        self.assertEqual(self.cove.status()["durable_cursor"], 1)
        self.assertEqual(self.cove.status()["waiting_cove_to_mac"], 0)
        self.post()
        third = self.post()
        name = C.filename(third["seq"], third["record"]["id"])
        os.replace(self.cove.root / "out" / name, self.cove.root / "sent" / name)
        C.syncdir(self.cove.root / "out")
        C.syncdir(self.cove.root / "sent")
        self.assertEqual(C.Cove(self.cove.root).status()["durable_cursor"], 1)

    def test_late_nack_after_fetched_cut_restart_retained_never_reoffered(self):
        self.post()
        real_replace = C.os.replace
        def crash(source, target):
            if source.parent.name == "sent" and target.parent.name == "out":
                raise Done()
            real_replace(source, target)
        def script(receive, tick):
            frame = tick()[0]
            key = C.identity(frame["seq"], frame["record"])
            receive({"type": "FETCHED", **key})
            receive({"type": "NACK", "seq": key["seq"], "id": key["id"], "reason": "recipient-refused"})
        with mock.patch.object(C.os, "replace", crash):
            with self.assertRaises(Done):
                self.scripted_cove(script)
        self.cove = C.Cove(self.cove.root)
        self.assertEqual(len(list((self.cove.root / "out").glob("*.json"))), 1)
        self.assertEqual(self.cove.status()["nack"], 1)
        self.scripted_cove(lambda receive, tick: self.assertEqual(tick(), []))

    def test_slow_send_completion_rate_is_durable_and_uncertain_blocks_recipient(self):
        for _ in range(11):
            self.stage()
        adapter = self.aoe()
        original = adapter.send
        delayed = False
        def slow(recipient, line):
            nonlocal delayed
            if not delayed:
                delayed = True
                self.clock.advance(61)
            return original(recipient, line)
        adapter.send = slow
        for _ in range(11):
            self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 10)
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 10)
        self.clock.advance(60)
        self.mode("fail-after-send")
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 11)
        self.stage("must wait behind unknown completion")
        self.clock.advance(10000)
        self.mode("ready")
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.mac.tick_delivery(adapter)
        self.assertEqual(len(self.sends()), 11)

    def test_status_works_while_runner_lock_held_and_production_does_not_capture(self):
        self.stage()
        production = M.AoE()
        with mock.patch.object(production, "command", wraps=production.command) as commands:
            self.mac.tick_delivery(production)
        self.assertEqual([call.args[0] for call in commands.call_args_list], [["list", "--json"], ["send", RECIPIENT, "--exact", "--no-revive", "--stdin"]])
        self.assertFalse(hasattr(production, "capture"))
        self.assertEqual(self.mac.items[1]["state"], "delivered")
        with M.locked(self.mac.root, "runner.lock", nonblocking=True):
            result = self.cli_status("mac", self.mac.root)
        self.assertEqual(result["delivery_mode"], "aoe-cli-handoff")
        self.assertFalse(result["connected"])

    def cli_status(self, side, root):
        result = subprocess.run([sys.executable, "-B", str(BASE / ("aoe-cove-stream-" + side)), "--root", str(root), "status"], capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_status_default_root_uses_synthetic_home_without_writing(self):
        home = self.root / "synthetic-home"
        home.mkdir(mode=0o700)
        for side in ("mac", "cove"):
            result = subprocess.run([sys.executable, "-B", str(BASE / ("aoe-cove-stream-" + side)), "status"], capture_output=True, env={**os.environ, "HOME": str(home)})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(json.loads(result.stdout)["initialized"])
            self.assertEqual(list(home.iterdir()), [])

    def test_readonly_status_fresh_partial_poisoned_and_nack_no_recovery(self):
        for side in ("cove", "mac"):
            root = self.root / ("absent-" + side) / "state"
            result = self.cli_status(side, root)
            self.assertFalse(result["initialized"])
            self.assertFalse(result["connected"])
            self.assertEqual(result["durable_cursor"], 0)
            self.assertFalse(root.parent.exists())
            root.mkdir(parents=True, mode=0o700)
            before = list(root.iterdir())
            result = subprocess.run([sys.executable, "-B", str(BASE / ("aoe-cove-stream-" + side)), "--root", str(root), "status"], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(list(root.iterdir()), before)
        frame = self.stage()
        key = M.identity(frame["seq"], frame["record"])
        source = self.cove.root / "out" / C.filename(key["seq"], key["id"])
        sent = self.cove.root / "sent" / source.name
        os.replace(source, sent)
        C.append(self.cove.root, {**key, "state": "nack", "at": self.clock()})
        before = {str(p): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        self.assertEqual(self.cli_status("cove", self.cove.root)["nack"], 1)
        self.cli_status("mac", self.mac.root)
        after = {str(p): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        self.assertEqual(before, after)
        self.assertTrue(sent.exists())
        with (self.mac.root / "ledger.jsonl").open("ab") as stream:
            stream.write(b'{"state":')
        before = (self.mac.root / "ledger.jsonl").read_bytes()
        with self.assertRaises(M.Stop):
            M.read_status(self.mac.root)
        self.assertEqual((self.mac.root / "ledger.jsonl").read_bytes(), before)

    def test_status_before_during_after_valid_hello_and_stale_metadata(self):
        for side, obj, codec in (("mac", self.mac, M), ("cove", self.cove, C)):
            with self.subTest(side=side):
                self.assertFalse(self.cli_status(side, obj.root)["connected"])
                readfd, peerwrite = os.pipe()
                peerread, writefd = os.pipe()
                wr, ww = os.pipe()
                errors = []
                connected = threading.Event()
                real_atomic = codec.atomic
                def atomic(path, data):
                    real_atomic(path, data)
                    if path.name in {"status.json", "connection.json"} and json.loads(data).get("connected"):
                        connected.set()
                def run():
                    try:
                        if side == "mac":
                            obj.serve(readfd, writefd, self.aoe(), interval=0.01)
                        else:
                            obj.serve(readfd, writefd, watcher=wr)
                    except BaseException as error:
                        errors.append(error)
                    finally:
                        os.close(readfd)
                        os.close(writefd)
                with mock.patch.object(codec, "atomic", side_effect=atomic):
                    thread = threading.Thread(target=run)
                    thread.start()
                    try:
                        self.assertEqual(self.read_frame(peerread)["type"], "HELLO")
                        self.assertFalse(self.cli_status(side, obj.root)["connected"])
                        hello = {"type": "HELLO", "v": 0, "host": "cove", "highest_staged_seq": 0} if side == "mac" else {"type": "HELLO", "v": 0, "host": "yakyak", "cursor": 0}
                        os.write(peerwrite, codec.encode(hello))
                        self.assertTrue(connected.wait(10))
                        self.assertTrue(self.cli_status(side, obj.root)["connected"])
                    finally:
                        os.write(peerwrite, codec.encode({"type": "BYE"}))
                        thread.join(10)
                        for fd in (peerwrite, peerread, wr, ww):
                            os.close(fd)
                self.assertFalse(thread.is_alive())
                self.assertEqual(errors, [])
                self.assertFalse(self.cli_status(side, obj.root)["connected"])
                if side == "mac":
                    value = M.load_json(obj.root / "status.json")
                    value["connected"] = True
                    M.atomic(obj.root / "status.json", M.canonical(value))
                else:
                    C.atomic(obj.root / "connection.json", C.canonical({"connected": True}))
                self.assertFalse(self.cli_status(side, obj.root)["connected"])

    def test_refusals_count_toward_persistent_rate_cap(self):
        self.stage()
        adapter = self.aoe()
        # Distinct pending records avoid exponential backoff hiding the rate cap.
        for _ in range(10):
            self.stage()
        self.mode("busy")
        for _ in range(11):
            self.mac.tick_delivery(adapter)
        self.assertEqual(self.attempts(), 10)
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.mac.tick_delivery(adapter)
        self.assertEqual(self.attempts(), 10)
        self.clock.advance(60)
        self.mac.tick_delivery(adapter)
        self.assertEqual(self.attempts(), 11)

    def test_fetched_flushes_while_delivery_is_causally_blocked(self):
        frame = self.post()
        readfd, peerwrite = os.pipe()
        peerread, writefd = os.pipe()
        entered, release = threading.Event(), threading.Event()
        adapter = self.aoe()
        original = adapter.ready
        def blocked(recipient):
            entered.set()
            if not release.wait(10):
                raise AssertionError("blocked readiness deadline")
            return original(recipient)
        adapter.ready = blocked
        errors = []
        def run():
            try:
                with self.mac.delivery_worker(adapter):
                    self.mac.serve(readfd, writefd, adapter, interval=0.01)
            except BaseException as error:
                errors.append(error)
            finally:
                os.close(readfd)
                os.close(writefd)
        thread = threading.Thread(target=run)
        thread.start()
        try:
            self.assertEqual(self.read_frame(peerread)["type"], "HELLO")
            os.write(peerwrite, M.encode({"type": "HELLO", "v": 0, "host": "cove", "highest_staged_seq": 1}) + M.encode(frame))
            self.assertTrue(entered.wait(10))
            self.assertEqual(self.read_frame(peerread)["type"], "FETCHED")
            self.assertFalse(release.is_set())
            self.assertEqual(self.sends(), [])
        finally:
            release.set()
            os.write(peerwrite, M.encode({"type": "BYE"}))
            thread.join(10)
            os.close(peerwrite)
            os.close(peerread)
        self.assertFalse(thread.is_alive())
        self.assertEqual(errors, [])

    def test_real_pipe_cut_before_fetched_then_reconnect_empties_outbox(self):
        self.post()
        cr, mw = os.pipe()
        mr, cw = os.pipe()
        wr, ww = os.pipe()
        errors = []
        original = self.mac.receive
        def cut(frame):
            original(frame)
            raise Done()
        self.mac.receive = cut
        def cove_run():
            try:
                self.cove.serve(cr, cw, watcher=wr)
            except BaseException as error:
                errors.append(error)
            finally:
                os.close(cr)
                os.close(cw)
        def mac_run():
            try:
                self.mac.serve(mr, mw, self.aoe(), interval=0.01)
            except Done:
                pass
            except BaseException as error:
                errors.append(error)
            finally:
                os.close(mr)
                os.close(mw)
        threads = [threading.Thread(target=cove_run), threading.Thread(target=mac_run)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(10)
            self.assertFalse(thread.is_alive())
        os.close(wr)
        os.close(ww)
        self.assertEqual(errors, [])
        self.assertEqual(self.mac.cursor, 1)
        self.assertEqual(len(list((self.cove.root / "out").glob("*.json"))), 1)
        self.mac = M.Mac(self.mac.root, clock=self.clock)
        self.pipe_stream(1)
        self.assertEqual(len(self.sends()), 1)
        self.assertEqual(list((self.cove.root / "out").glob("*.json")), [])

    def test_private_paths_no_symlinks_controls_or_permission_repairs(self):
        unsafe = self.root / "unsafe"
        unsafe.mkdir(mode=0o755)
        with self.assertRaises(M.Stop):
            M.Mac(unsafe)
        self.assertEqual(unsafe.stat().st_mode & 0o777, 0o755)
        linked = self.root / "linked"
        linked.symlink_to(self.mac.root, target_is_directory=True)
        with self.assertRaises(M.Stop):
            M.Mac(linked)
        with self.assertRaises(M.Stop):
            M.Mac(self.root / "bad\nroot")
        parent = self.root / "aoe-cove-stream"
        parent.mkdir(mode=0o755)
        with self.assertRaises(C.Stop):
            C.Cove(parent / "cove")
        nested = self.root / "private/new/cove"
        C.Cove(nested)
        for path in (nested, nested.parent, nested.parent.parent):
            self.assertEqual(path.stat().st_mode & 0o777, 0o700)
        self.stage("synthetic\u2028separator")
        self.mac.tick_delivery(self.aoe())
        self.assertIn("message file: ", self.sends()[0])

    def test_publication_lock_fences_stream_scan_before_directory_fsync(self):
        published = threading.Event()
        release = threading.Event()
        attempted = threading.Event()
        contention = queue.Queue()
        scanned = threading.Event()
        errors = queue.Queue()
        real_syncdir = C.syncdir
        real_locked = C.locked

        def syncdir(path):
            if path == self.cove.root / "out" and threading.current_thread().name == "publisher":
                published.set()
                if not release.wait(5):
                    raise AssertionError("publication barrier deadline")
            real_syncdir(path)

        @contextlib.contextmanager
        def locked(root, *args, **kwargs):
            if threading.current_thread().name == "stream" and not release.is_set():
                try:
                    with real_locked(root, nonblocking=True):
                        pass
                except C.Stop as error:
                    if str(error) != "runner-already-active":
                        raise
                    outcome = "contended"
                else:
                    outcome = "acquired"
                contention.put(outcome)
                attempted.set()
                if outcome != "contended":
                    raise AssertionError("reader did not encounter the publication lock")
            with real_locked(root, *args, **kwargs):
                yield

        def exchange(readfd, writefd, receive, tick, initial, **kwargs):
            scanned.set()
            receive({"type": "HELLO", "v": 0, "host": "yakyak", "cursor": 0})
            self.assertEqual(tick()[0]["seq"], 1)

        def run(action):
            try:
                action()
            except BaseException as error:
                errors.put(error)

        with mock.patch.object(C, "syncdir", syncdir), mock.patch.object(C, "locked", locked), mock.patch.object(C, "exchange", exchange):
            publisher = threading.Thread(target=run, args=(self.post,), name="publisher")
            stream = threading.Thread(target=run, args=(lambda: self.cove.serve(0, 1, watcher=0),), name="stream")
            publisher.start()
            try:
                self.assertTrue(published.wait(5))
                stream.start()
                self.assertTrue(attempted.wait(5))
                self.assertEqual(contention.get_nowait(), "contended")
                self.assertFalse(scanned.is_set())
            finally:
                release.set()
                publisher.join(10)
                if stream.ident is not None:
                    stream.join(10)
            self.assertFalse(publisher.is_alive())
            self.assertFalse(stream.is_alive())
            self.assertTrue(scanned.is_set())
        if not errors.empty():
            raise errors.get()

    def test_failed_pending_write_poisoned_until_new_process_recovery(self):
        for mode in ("unwritten", "torn"):
            with self.subTest(mode=mode):
                self.mac = M.Mac(self.root / ("failed-" + mode), clock=self.clock)
                frame = self.post(mode)
                frame["seq"] = 1
                real_append = M.append

                def fail(root, row):
                    if row.get("state") == "pending":
                        if mode == "torn":
                            fd = os.open(root / "ledger.jsonl", os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
                            with os.fdopen(fd, "wb") as stream:
                                stream.write(b'{"state":')
                                stream.flush()
                                os.fsync(stream.fileno())
                            M.syncdir(root)
                        raise OSError("synthetic pending write failure")
                    real_append(root, row)

                with mock.patch.object(M, "append", side_effect=fail) as append:
                    with self.assertRaises(M.StorageFailure):
                        self.mac.receive(frame)
                    with self.assertRaises(M.StorageFailure):
                        self.mac.receive(frame)
                    self.assertEqual(append.call_count, 1)
                with self.assertRaises(M.StorageFailure):
                    self.mac.receive(frame)
                with self.assertRaises(M.StorageFailure):
                    self.mac.status()
                self.assertEqual(len(list((self.mac.root / "in").glob("*.json"))), 1)
                if mode == "torn":
                    ledger = self.mac.root / "ledger.jsonl"
                    before = ledger.read_bytes()
                    with self.assertRaises(M.Stop):
                        M.Mac(self.mac.root, clock=self.clock)
                    self.assertEqual(ledger.read_bytes(), before)
                else:
                    self.mac = M.Mac(self.mac.root, clock=self.clock)
                    self.assertEqual(self.mac.status()["pending"], 1)
                    self.assertEqual(self.mac.cursor, 1)
                    self.assertEqual(self.mac.receive(frame)[0]["type"], "FETCHED")
        self.assertEqual(self.sends(), [])

    def test_storage_failure_is_not_a_recoverable_network_cut(self):
        frame = self.post()
        child = mock.Mock()
        child.stdin.fileno.return_value = 10
        child.stdout.fileno.return_value = 11
        child.poll.return_value = 0
        with mock.patch.object(M.subprocess, "Popen", return_value=child) as popen, mock.patch.object(self.mac, "serve", side_effect=lambda *args: self.mac.receive(frame)), mock.patch.object(M, "append", side_effect=OSError("synthetic disk failure")), mock.patch.object(M.time, "sleep") as delay:
            with self.assertRaises(M.StorageFailure):
                M.run_connections(self.mac, object())
        self.assertEqual(popen.call_count, 1)
        delay.assert_not_called()
        child.stdin.close.assert_called_once()
        child.stdout.close.assert_called_once()
        self.assertTrue(self.mac.storage_failed)

    def test_uncontacted_peer_is_not_reported_caught_up(self):
        self.assertEqual(self.mac.status()["catchup"], "incomplete")
        self.assertIsNone(self.mac.status()["catchup_checkpoint"])

    def test_reconnect_driver_fixed_command_and_bounded_backoff(self):
        for healthy_attempt, expected in ((None, [5, 10, 20, 40, 80, 160, 300, 300]), (4, [5, 10, 20, 5, 10, 20, 40, 80])):
            with self.subTest(healthy_attempt=healthy_attempt):
                delays = []
                attempts = []
                child = mock.Mock()
                child.stdin.fileno.return_value = 10
                child.stdout.fileno.return_value = 11
                child.poll.return_value = 0

                def serve(*args):
                    attempts.append(1)
                    if len(attempts) == healthy_attempt:
                        self.clock.advance(61)
                        self.mac.event({"state": "exchange"})
                    else:
                        self.clock.advance(1)

                def delay(seconds):
                    delays.append(seconds)
                    if len(delays) == len(expected):
                        raise Done()

                with mock.patch.object(M.subprocess, "Popen", return_value=child) as popen, mock.patch.object(self.mac, "serve", side_effect=serve), mock.patch.object(M.time, "monotonic", side_effect=self.clock), mock.patch.object(M.time, "sleep", side_effect=delay):
                    with self.assertRaises(Done):
                        M.run_connections(self.mac, object())
                self.assertEqual(delays, expected)
                self.assertEqual(popen.call_count, len(expected))
                for call in popen.call_args_list:
                    self.assertEqual(call.args[0], M.SSH)
                    self.assertEqual(call.kwargs, {"stdin": subprocess.PIPE, "stdout": subprocess.PIPE, "stderr": subprocess.DEVNULL})
                self.assertEqual(child.stdin.close.call_count, len(expected))
                self.assertEqual(child.stdout.close.call_count, len(expected))

    def test_plist_syntax_and_exact_ssh_command(self):
        with (BASE / "net.crasiak.aoe-cove-stream.plist").open("rb") as stream:
            plist = plistlib.load(stream)
        args = plist["ProgramArguments"]
        self.assertEqual(args[args.index("--") + 1:], M.SSH)
        self.assertEqual(plist["Label"], "net.crasiak.aoe-cove-stream")
        self.assertEqual(args[args.index("ServerAliveInterval=15") - 1], "-o")
        self.assertEqual(args[args.index("ServerAliveCountMax=4") - 1], "-o")


if __name__ == "__main__":
    unittest.main()
