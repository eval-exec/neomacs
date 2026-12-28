#!/usr/bin/env python3
"""Process-level contracts for the oracle zygote owner nextest setup script."""

from __future__ import annotations

import contextlib
import errno
import importlib.util
import io
import json
import os
from pathlib import Path
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock


WRAPPER = Path(__file__).resolve().parents[2] / "oracle-zygote-owner.py"

# The fake service owns a real socket and exits gracefully on SIGTERM. Its
# receipt lives in the test's outer TemporaryDirectory, so it remains readable
# after the owner has removed its own socket directory.
SERVICE = r'''
import json, os, signal, socket, sys
import stat, threading
endpoint, receipt = sys.argv[1:3]
listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
listener.bind(endpoint)
listener.listen()
def stop(_signum, _frame):
    listener.close()
    os.unlink(endpoint)
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
def lifeline():
    # The owner holds the write end; end of file means the owner is gone.
    sys.stdin.buffer.read()
    os.kill(os.getpid(), signal.SIGTERM)
threading.Thread(target=lifeline, daemon=True).start()
with open(receipt, "w") as output:
    json.dump({"pid": os.getpid(),
               "stdin_is_pipe": stat.S_ISFIFO(os.fstat(0).st_mode),
               "watch": os.environ.get("NEOMACS_ZYGOTE_WATCH_PID"),
               "log_file": os.environ.get("NEOMACS_LOG_FILE"),
               "args": [os.fsencode(x).hex() for x in sys.argv[3:]]}, output)
while True:
    signal.pause()
'''

CLIENT = r'''
import concurrent.futures, json, os, socket, struct, sys, time
owner = os.environ["NEOVM_ORACLE_ZYGOTE_OWNER"]
root = os.path.dirname(owner)
endpoint = os.path.join(root, "base.sock")
receipt = sys.argv[1]
service = SERVICE_SOURCE
def string(value):
    value = os.fsencode(value)
    return struct.pack("<I", len(value)) + value
def exchange(magic, payload):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(4)
        connection.connect(owner)
        connection.sendall(magic + struct.pack("<I", len(payload)) + payload)
        response = b""
        while True:
            part = connection.recv(4096)
            if not part:
                break
            response += part
    return response
def start(path=endpoint, args=None):
    if args is None:
        args = ["-c", service, path, receipt, "two words", os.fsdecode(b"\xff")]
    environment = dict(os.environb)
    environment[b"NEOMACS_LOG_FILE"] = b"must-not-reach-service"
    payload = string(path) + string(sys.executable) + string(os.getcwd())
    payload += struct.pack("<I", len(args)) + b"".join(string(x) for x in args)
    payload += struct.pack("<I", len(environment))
    payload += b"".join(string(k) + string(v) for k, v in environment.items())
    return exchange(b"NVZO", payload)
def query(path=endpoint):
    return exchange(b"NVZQ", string(path))
def ready():
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        if os.path.exists(receipt):
            try:
                with open(receipt) as source:
                    return json.load(source)
            except json.JSONDecodeError:
                pass
        time.sleep(0.01)
    raise AssertionError("fake service did not publish readiness")
def report(**extra):
    print(json.dumps({"owner": owner, **extra}), flush=True)
def owner_pid():
    with open(os.environ["NEOVM_ORACLE_ZYGOTE_OWNER_LOG"]) as source:
        return json.loads(source.readline().removeprefix("ORACLE_ZYGOTE_OWNER "))["pid"]
'''.replace("SERVICE_SOURCE", repr(SERVICE))

# Stands in for cargo-nextest: a shell runs the setup script as its child,
# vouching for itself by PID, then runs the client with the exported
# environment. The owner must outlive the script and stop when this shell
# exits. (A process merely named cargo-nextest cannot be made portably: macOS
# kills a copied system binary, and its python3 and sh are shims that
# re-execute another binary.)
FAKE_NEXTEST = r"""
owner_script=$1; env_file=$2; client=$3; shift 3
NEOVM_ORACLE_ZYGOTE_OWNER_PARENT_PID=$$ NEXTEST_ENV=$env_file NEXTEST_RUN_ID=test-run \
  "$PYTHON" "$owner_script"
status=$?
[ "$status" -eq 0 ] || exit $((100 + status))
set -a; . "$env_file"; set +a
"$PYTHON" -c "$client" "$@"
exit $?
"""


def pool_environment(**settings: str) -> dict[str, str]:
    """This process's environment plus SETTINGS, with the pool enabled: an
    inherited NEOVM_ORACLE_ZYGOTE=0 would make the setup script exit early."""
    environment = dict(os.environ, **settings)
    environment.pop("NEOVM_ORACLE_ZYGOTE", None)
    return environment


@contextlib.contextmanager
def preserved_stop_handlers():
    """Restore this process's SIGINT and SIGTERM handlers on exit:
    `run_owner` installs the owner's own, which only record a stop."""
    handlers = {signum: signal.getsignal(signum)
                for signum in (signal.SIGINT, signal.SIGTERM)}
    try:
        yield
    finally:
        for signum, handler in handlers.items():
            signal.signal(signum, handler)


def fake_nextest(directory: Path, script: str, *args: str) -> list[str]:
    """The argv that runs SCRIPT as the stand-in for cargo-nextest."""
    del directory
    return ["/bin/sh", "-c", script, "cargo-nextest", *args]


def read_events(log: Path, deadline: float) -> list[dict]:
    """The owner's events, once it has written its finished event."""
    while True:
        events = []
        if log.exists():
            events = [json.loads(line.removeprefix("ORACLE_ZYGOTE_OWNER "))
                      for line in log.read_text().splitlines()
                      if line.startswith("ORACLE_ZYGOTE_OWNER ")]
        if events and events[-1]["event"] == "finished":
            return events
        if time.monotonic() >= deadline:
            raise AssertionError(f"owner did not finish: {events}")
        time.sleep(0.02)


@unittest.skipUnless(os.name == "posix", "owner uses portable Unix sockets and wait")
class OracleZygoteOwnerTests(unittest.TestCase):
    def setUp(self):
        self.stop_handlers = {signum: signal.getsignal(signum)
                              for signum in (signal.SIGINT, signal.SIGTERM)}

    def tearDown(self):
        # A test that runs the owner in this process must hand the runner its
        # own stop handlers back, or the runner stops answering Ctrl-C.
        changed = {signum: handler for signum, handler in self.stop_handlers.items()
                   if signal.getsignal(signum) != handler}
        for signum, handler in changed.items():
            signal.signal(signum, handler)
        self.assertEqual(changed, {}, "test left the runner's stop handlers replaced")

    def load_owner_module(self, name: str):
        spec = importlib.util.spec_from_file_location(name, WRAPPER)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        return module

    def test_a_failed_start_removes_the_owner_directory(self):
        module = self.load_owner_module("oracle_zygote_owner_failed_start")
        made = []
        real_mkdtemp = module.tempfile.mkdtemp

        def recording_mkdtemp(*args, **kwargs):
            made.append(real_mkdtemp(*args, **kwargs))
            return made[-1]

        failing_steps = [
            ("selector", mock.patch.object(module.selectors, "DefaultSelector",
                                           side_effect=OSError("no selector"))),
            ("socket", mock.patch.object(module.socket, "socket",
                                         side_effect=OSError("no socket"))),
        ]
        for step, failure in failing_steps:
            with self.subTest(step=step):
                made.clear()
                with mock.patch.object(module.tempfile, "mkdtemp", recording_mkdtemp), failure:
                    with self.assertRaises(OSError):
                        module.RunOwner()
                self.assertEqual(len(made), 1)
                self.assertFalse(os.path.exists(made[0]), made[0])

        # A failure after the owner started, while it detaches its stdio.
        made.clear()
        ready_read, ready_write = os.pipe()
        try:
            with preserved_stop_handlers(), \
                    mock.patch.object(module.tempfile, "mkdtemp", recording_mkdtemp), \
                    mock.patch.object(module.os, "setsid"), \
                    mock.patch.object(module, "detach_stdio",
                                      side_effect=OSError("no log")):
                self.assertEqual(module.run_owner(os.getpid(), ready_write, None), 1)
            with os.fdopen(ready_read, "rb") as reply:
                ready_read = None
                self.assertTrue(reply.read().startswith(b"ERR "))
        finally:
            if ready_read is not None:
                os.close(ready_read)
        self.assertEqual(len(made), 1)
        self.assertFalse(os.path.exists(made[0]), made[0])

    def test_a_stop_signal_during_startup_still_removes_the_owner_directory(self):
        module = self.load_owner_module("oracle_zygote_owner_startup_signal")
        made = []
        real_mkdtemp = module.tempfile.mkdtemp
        real_owner = module.RunOwner

        def recording_mkdtemp(*args, **kwargs):
            made.append(real_mkdtemp(*args, **kwargs))
            return made[-1]

        def owner_interrupted_while_starting():
            owner = real_owner()
            # SIGTERM arrives after the directory exists, before serving.
            os.kill(os.getpid(), signal.SIGTERM)
            return owner

        log = io.StringIO()
        ready_read, ready_write = os.pipe()
        try:
            with preserved_stop_handlers(), \
                    mock.patch.object(module.tempfile, "mkdtemp", recording_mkdtemp), \
                    mock.patch.object(module.os, "setsid"), \
                    mock.patch.object(module, "RunOwner", owner_interrupted_while_starting), \
                    mock.patch.object(module, "detach_stdio", return_value=log):
                status = module.run_owner(os.getpid(), ready_write, None)
            with os.fdopen(ready_read, "rb") as reply:
                ready_read = None
                self.assertTrue(reply.read().startswith(b"OK "))
        finally:
            if ready_read is not None:
                os.close(ready_read)
        self.assertEqual(status, 0)
        self.assertEqual(len(made), 1)
        self.assertFalse(os.path.exists(made[0]), made[0])
        finished = [json.loads(line.split(" ", 1)[1]) for line in log.getvalue().splitlines()
                    if '"finished"' in line]
        self.assertEqual([event["reason"] for event in finished],
                         [f"signal {signal.SIGTERM}"])

    def test_accept_errors_preserve_the_listener_and_service_next_client(self):
        spec = importlib.util.spec_from_file_location("oracle_zygote_owner", WRAPPER)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        owner = module.RunOwner()
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                client.settimeout(1)
                client.connect(owner.endpoint)
                listener = owner.listener
                failures = [OSError(errno.EMFILE, "Too many open files"),
                            BlockingIOError(errno.EAGAIN, "Try again")]

                def accept_after_errors():
                    if failures:
                        raise failures.pop(0)
                    return listener.accept()

                diagnostics = io.StringIO()
                with mock.patch.object(owner, "listener", mock.Mock(wraps=listener)) as proxy:
                    proxy.accept.side_effect = accept_after_errors
                    with contextlib.redirect_stderr(diagnostics):
                        for _ in range(3):
                            owner.tick()
                self.assertEqual(len(owner.clients), 1)
                self.assertIn("Too many open files", diagnostics.getvalue())
                endpoint = os.path.join(owner.root, b"base.sock")
                payload = struct.pack("<I", len(endpoint)) + endpoint
                client.sendall(b"NVZQ" + struct.pack("<I", len(payload)) + payload)
                for _ in range(3):
                    owner.tick()
                self.assertTrue(client.recv(4096).startswith(b"\1no tracked zygote"))
        finally:
            owner.shutdown()
        self.assertFalse(os.path.exists(owner.root))

    def test_withdrawn_live_service_is_reaped_before_replacement(self):
        import time

        spec = importlib.util.spec_from_file_location("oracle_zygote_owner_idle", WRAPPER)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        owner = module.RunOwner()
        old = None
        with tempfile.TemporaryDirectory(prefix="owner-withdrawn-") as work:
            work = Path(work)
            ready = work / "ready"
            withdraw = work / "withdraw"
            withdrawn = work / "withdrawn"
            release = work / "release"
            finished = work / "finished"
            service = r'''
import os, signal, socket, sys, time
from pathlib import Path
endpoint, work = sys.argv[1], Path(sys.argv[2])
first = not (work / "finished").exists()
listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
listener.bind(endpoint)
listener.listen()
def stop(_signal, _frame):
    listener.close()
    if os.path.lexists(endpoint):
        os.unlink(endpoint)
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
(work / "ready").write_text(str(os.getpid()))
if first:
    while not (work / "withdraw").exists():
        time.sleep(0.01)
    listener.close()
    os.unlink(endpoint)
    (work / "withdrawn").write_text("socket withdrawn; accepted work still draining")
    while not (work / "release").exists():
        time.sleep(0.01)
    # Model final old-generation cleanup: a premature replacement loses its socket.
    if os.path.lexists(endpoint):
        os.unlink(endpoint)
    (work / "finished").write_text("accepted work finished naturally")
    sys.exit(0)
while True:
    signal.pause()
'''
            endpoint = os.path.join(owner.root, b"base.sock")
            def string(value):
                value = os.fsencode(value)
                return struct.pack("<I", len(value)) + value
            args = ["-c", service, os.fsdecode(endpoint), str(work)]
            environment = dict(os.environb)
            payload = string(endpoint) + string(sys.executable) + string(work)
            payload += struct.pack("<I", len(args)) + b"".join(string(x) for x in args)
            payload += struct.pack("<I", len(environment))
            payload += b"".join(string(k) + string(v) for k, v in environment.items())
            def until(predicate):
                deadline = time.monotonic() + 4
                while not predicate():
                    self.assertLess(time.monotonic(), deadline, "fake service barrier timed out")
                    owner.tick()
            try:
                owner.request(payload)
                old = owner.services[endpoint]
                until(lambda: ready.exists())
                # This direct setup call bypasses the wire ACK. Establish the
                # same observed publication before withdrawing the ready child.
                owner.query(string(endpoint))
                withdraw.touch()
                until(lambda: withdrawn.exists())
                self.assertIsNone(old.poll())
                self.assertFalse(os.path.lexists(endpoint))
                # Deliver the complete NVZO synchronously while the old child is
                # provably alive and its socket provably absent. No timing sleep
                # decides whether the broken owner has accepted this request.
                with contextlib.ExitStack() as sockets:
                    caller, broker = socket.socketpair()
                    sockets.enter_context(caller)
                    caller.settimeout(4)
                    broker.setblocking(False)
                    client = module.Client(broker, time.monotonic() + module.CLIENT_TIMEOUT)
                    owner.clients[broker.fileno()] = client
                    owner.selector.register(broker, module.selectors.EVENT_READ, client)
                    caller.sendall(b"NVZO" + struct.pack("<I", len(payload)) + payload)
                    owner.service_client(client)
                    self.assertIsNone(client.response,
                                      "withdrawn live child was acknowledged as reusable")
                    self.assertEqual(owner.counts["reused"], 0)
                    self.assertEqual(owner.counts["spawned"], 1)
                    self.assertIsNone(old.poll(), "accepted work was terminated")
                    release.touch()
                    until(lambda: owner.services[endpoint] is not old)
                    replacement = owner.services[endpoint]
                    self.assertEqual(old.returncode, 0)
                    self.assertIn(old, owner.reaped_children)
                    self.assertTrue(finished.exists())
                    self.assertEqual(owner.counts["reaped"], 1)
                    self.assertEqual(owner.counts["terminated"], 0)
                    until(lambda: ready.exists() and ready.read_text() == str(replacement.pid)
                          and os.path.exists(endpoint))
                    until(lambda: client.connection.fileno() == -1)
                    self.assertEqual(caller.recv(4096), b"\0")
                    self.assertIsNone(replacement.poll())
            finally:
                release.touch()
                if old is not None:
                    with contextlib.suppress(subprocess.TimeoutExpired):
                        old.wait(timeout=4)
                owner.shutdown()
        self.assertFalse(os.path.exists(owner.root))
        self.assertEqual(owner.counts["spawned"], owner.counts["reaped"])
        self.assertEqual(owner.counts["killed"], 0)
        self.assertEqual(owner.cleanup_errors, [])

    def test_partial_frames_and_parsed_readiness_have_separate_deadlines(self):
        spec = importlib.util.spec_from_file_location("oracle_zygote_owner_budget", WRAPPER)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        owner = module.RunOwner()
        children = []

        def fake_child():
            child = mock.Mock()
            child.args = [os.fsencode(sys.executable)]
            child.pid = 12345 + len(children)
            child.poll.return_value = None
            child.wait.return_value = 0
            children.append(child)
            return child

        starting = fake_child()
        endpoint = os.path.join(owner.root, b"base.sock")
        def string(value):
            value = os.fsencode(value)
            return struct.pack("<I", len(value)) + value
        payload = string(endpoint) + string(sys.executable) + string(owner.root)
        payload += struct.pack("<II", 0, 0)  # no argv tail or environment entries
        frame = b"NVZO" + struct.pack("<I", len(payload)) + payload

        with contextlib.ExitStack() as resources:
            try:
                with mock.patch.object(module.time, "monotonic", return_value=100.0) as clock, \
                     mock.patch.object(module.subprocess, "Popen", return_value=starting), \
                     mock.patch.object(owner.selector, "select", return_value=[]):
                    def deliver(data, read_time=None):
                        caller, broker = socket.socketpair()
                        resources.enter_context(caller)
                        caller.settimeout(1)
                        broker.setblocking(False)
                        client = module.Client(broker, clock() + module.CLIENT_TIMEOUT)
                        owner.clients[broker.fileno()] = client
                        owner.selector.register(broker, module.selectors.EVENT_READ, client)
                        caller.sendall(data)
                        if read_time is not None:
                            clock.return_value = read_time
                        owner.service_client(client)
                        return caller, client

                    self.assertEqual(module.CLIENT_TIMEOUT, 5.0)
                    self.assertEqual(module.STARTUP_WAIT_TIMEOUT, 15.0)
                    caller, client = deliver(frame)
                    self.assertIsNone(client.response)
                    self.assertEqual(client.deadline, 115.0)
                    clock.return_value = 105.1
                    owner.tick()
                    self.assertIsNone(client.response, "parsed startup used the partial-frame budget")
                    self.assertIn(client.connection.fileno(), owner.clients)
                    self.assertEqual(owner.counts["partial_timeouts"], 0)
                    clock.return_value = 115.0
                    owner.tick()
                    self.assertTrue(bytes(client.response).startswith(b"\4"))
                    self.assertIsNone(client.pending_spawn)
                    owner.service_client(client)
                    self.assertTrue(caller.recv(4096).startswith(b"\4"))
                    self.assertEqual(owner.counts["partial_timeouts"], 0)
                    starting.terminate.assert_not_called()

                    clock.return_value = 200.0
                    partial_caller, partial = deliver(b"NV")
                    self.assertEqual(partial.deadline, 205.0)
                    clock.return_value = 205.0
                    owner.tick()
                    self.assertEqual(partial_caller.recv(4096), b"")
                    self.assertEqual(owner.counts["partial_timeouts"], 1)

                    # Even ready completion bytes cannot revive an expired
                    # admission or trigger its request/startup side effects.
                    clock.return_value = 250.0
                    with mock.patch.object(owner, "request", wraps=owner.request) as request:
                        late_caller, late = deliver(frame, read_time=255.1)
                        request.assert_not_called()
                    self.assertEqual(late.connection.fileno(), -1)
                    self.assertNotIn(late.connection.fileno(), owner.clients)
                    self.assertEqual(owner.counts["partial_timeouts"], 2)

                    # A published old generation, and a replacement waiting
                    # after that old generation, both retain retirement context.
                    for replace_old in (False, True):
                        phase_start = 300.0 + 100.0 * int(replace_old)
                        clock.return_value = phase_start
                        old = owner.services[endpoint]
                        old.poll.return_value = None
                        owner.published_children.add(old)
                        retiring_caller, retiring = deliver(frame)
                        self.assertIs(retiring.retiring_generation, old)
                        self.assertEqual(retiring.deadline, phase_start + 15.0)
                        if replace_old:
                            old.poll.return_value = 0
                            owner.poll_service(old)
                            replacement = fake_child()
                            owner.counts["spawned"] += 1  # injected replacement generation
                            owner.services[endpoint] = replacement
                            retiring.service_generation = replacement
                            retiring.spawned_generation = replacement
                        clock.return_value = phase_start + 15.0
                        owner.tick()
                        self.assertTrue(bytes(retiring.response).startswith(b"\2"))
                        owner.service_client(retiring)
                        self.assertTrue(retiring_caller.recv(4096).startswith(b"\2"))
                        self.assertEqual(owner.counts["partial_timeouts"], 2)
                    for child in children:
                        child.terminate.assert_not_called()
                        child.kill.assert_not_called()
            finally:
                # These are in-process fake handles; no service is spawned.
                for child in children:
                    child.poll.return_value = 0
                owner.shutdown()
        self.assertFalse(os.path.exists(owner.root))
        self.assertEqual(owner.cleanup_errors, [])

    def run_case(self, case: str, expected_rc: int = 0, reason="nextest-exited"):
        with tempfile.TemporaryDirectory(prefix="owner-test-") as directory:
            directory = Path(directory)
            receipt = directory / "service.json"
            log = directory / "owner.log"
            env_file = directory / "nextest.env"
            env_file.touch()
            environment = pool_environment(NEOVM_ORACLE_ZYGOTE_OWNER_LOG=str(log),
                                           PYTHON=sys.executable)
            process = subprocess.Popen(
                fake_nextest(directory, FAKE_NEXTEST, str(WRAPPER), str(env_file),
                             CLIENT + "\n" + case, str(receipt)),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                env=environment,
            )
            try:
                stdout, stderr = process.communicate(timeout=20)
            except subprocess.TimeoutExpired:
                process.kill()
                process.communicate()
                self.fail("fake nextest did not finish within the contract deadline")
            self.assertEqual(process.returncode, expected_rc, stderr)
            # The owner stops on its own once nextest has exited.
            reports = read_events(log, time.monotonic() + 15)
            self.assertEqual([x["event"] for x in reports], ["started", "finished"], stderr)
            started, finished = reports
            self.assertEqual(started["nextest_pid"], process.pid)
            self.assertEqual(started["run_id"], "test-run")
            self.assertEqual(finished["reason"], reason)
            self.assertTrue(finished["directory_removed"], stderr)
            self.assertFalse(Path(started["socket"]).parent.exists())
            self.assertEqual(finished["cleanup_errors"], [], stderr)
            self.assertEqual(finished["spawned"], finished["reaped"], stderr)
            self.assertEqual(finished["killed"], 0, stderr)
            self.assertIn(f"NEOVM_ORACLE_ZYGOTE_OWNER={started['socket']}\n",
                          env_file.read_text())
            value = json.loads(stdout)
            if "service" in value:
                with self.assertRaises(ProcessLookupError):
                    os.kill(value["service"]["pid"], 0)
                self.assertTrue(value["service"]["stdin_is_pipe"])
                self.assertIsNone(value["service"]["watch"])
                self.assertIsNone(value["service"]["log_file"])
                self.assertEqual(value["service"]["args"], [b"two words".hex(), "ff"])
                self.assertEqual(receipt.stat().st_mode & 0o777, 0o644)
            return value, finished

    def test_owner_outlives_the_script_and_stops_when_nextest_exits(self):
        _, finished = self.run_case('''
assert start() == b"\\0"
service_info = ready()
assert query() == b"\\0"
report(service=service_info)
''')
        self.assertEqual(finished["spawned"], 1)
        self.assertEqual(finished["terminated"], 1)

    def test_failing_run_still_reaps_its_service(self):
        _, finished = self.run_case('''
assert start() == b"\\0"
report(service=ready())
sys.exit(7)
''', expected_rc=7)
        self.assertEqual(finished["terminated"], 1)

    def test_partial_client_does_not_block_concurrent_reuse(self):
        _, finished = self.run_case('''
partial = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
partial.connect(owner)
partial.sendall(b"NV")
with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
    responses = list(pool.map(lambda _: start(), range(8)))
assert responses == [b"\\0"] * 8, responses
report(service=ready())
partial.close()
''')
        self.assertEqual(finished["spawned"], 1)
        self.assertEqual(finished["reused"], 7)

    def test_signal_to_owner_still_reaps_service_before_returning(self):
        _, finished = self.run_case('''
import signal
assert start() == b"\\0"
report(service=ready())
pid = owner_pid()
os.kill(pid, signal.SIGTERM)
deadline = time.monotonic() + 10
while os.path.exists(owner):
    assert time.monotonic() < deadline, "owner kept its socket after SIGTERM"
    time.sleep(0.02)
''', reason=f"signal {signal.SIGTERM}")
        self.assertEqual(finished["terminated"], 1)

    def test_a_killed_owner_still_ends_its_services(self):
        with tempfile.TemporaryDirectory(prefix="owner-test-") as directory:
            directory = Path(directory)
            receipt = directory / "service.json"
            log = directory / "owner.log"
            env_file = directory / "nextest.env"
            env_file.touch()
            case = '''
import signal
assert start() == b"\\0"
info = ready()
# Watch for the service's exit itself, opened while the owner still lives:
# once orphaned, the service may stay a zombie until its new parent reaps
# it, so a vanishing PID is not the signal.
import select
if hasattr(os, "pidfd_open"):
    service_exit = os.pidfd_open(info["pid"])
    def exited(timeout):
        return bool(select.select([service_exit], [], [], timeout)[0])
else:
    service_exit = select.kqueue()
    service_exit.control([select.kevent(
        info["pid"], filter=select.KQ_FILTER_PROC,
        flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
        fflags=select.KQ_NOTE_EXIT)], 0, 0)
    def exited(timeout):
        return bool(service_exit.control(None, 1, timeout))
os.kill(owner_pid(), signal.SIGKILL)
assert exited(10), "service outlived its killed owner"
report(service=info)
'''
            process = subprocess.run(
                fake_nextest(directory, FAKE_NEXTEST, str(WRAPPER), str(env_file),
                             CLIENT + "\n" + case, str(receipt)),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=30,
                env=pool_environment(NEOVM_ORACLE_ZYGOTE_OWNER_LOG=str(log),
                                     PYTHON=sys.executable),
            )
            self.assertEqual(process.returncode, 0, process.stderr)
            socket_dir = Path(json.loads(process.stdout)["owner"]).parent
            # SIGKILL ran no cleanup; this test removes what the owner left.
            subprocess.run(["rm", "-rf", str(socket_dir)], check=False)

    def test_setup_script_refuses_a_parent_that_is_not_nextest(self):
        with tempfile.TemporaryDirectory(prefix="owner-test-") as directory:
            env_file = Path(directory) / "nextest.env"
            env_file.touch()
            process = subprocess.run(
                [sys.executable, str(WRAPPER)], stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, text=True, timeout=10,
                env=pool_environment(NEXTEST_ENV=str(env_file), NEXTEST_RUN_ID="r"),
            )
            self.assertEqual(process.returncode, 2, process.stderr)
            self.assertIn("not cargo-nextest", process.stderr)
            self.assertEqual(env_file.read_text(), "")

    def test_setup_script_exports_nothing_when_the_pool_is_disabled(self):
        with tempfile.TemporaryDirectory(prefix="owner-test-") as directory:
            env_file = Path(directory) / "nextest.env"
            env_file.touch()
            process = subprocess.run(
                [sys.executable, str(WRAPPER)], stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, text=True, timeout=10,
                env=dict(os.environ, NEXTEST_ENV=str(env_file), NEXTEST_RUN_ID="r",
                         NEOVM_ORACLE_ZYGOTE="0"),
            )
            self.assertEqual(process.returncode, 0, process.stderr)
            self.assertEqual(env_file.read_text(), "")

    def test_outside_endpoint_and_oversized_frame_never_spawn(self):
        _, finished = self.run_case('''
outside = os.path.join(os.path.dirname(receipt), "outside.sock")
assert start(outside).startswith(b"\\1")
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
    connection.settimeout(4)
    connection.connect(owner)
    connection.sendall(b"NVZO" + struct.pack("<I", 16 * 1024 * 1024 + 1))
    assert connection.recv(4096).startswith(b"\\1")
assert not os.path.exists(outside)
assert query().startswith(b"\\1")
report()
''')
        self.assertEqual(finished["spawned"], 0)
        self.assertEqual(finished["rejected"], 3)

    def test_initial_ack_waits_for_publication_without_restarting_starting_child(self):
        _, finished = self.run_case('''
service = service.replace("import json, os, signal, socket, sys",
                          "import json, os, signal, socket, sys, time")
service = service.replace("listener.bind(endpoint)", """
with open(receipt + ".starting", "w") as output:
    output.write(str(os.getpid()))
while not os.path.exists(receipt + ".publish"):
    time.sleep(0.01)
listener.bind(endpoint)
""")
with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
    pending = pool.submit(start)
    deadline = time.monotonic() + 3
    while True:
        try:
            with open(receipt + ".starting") as source:
                starting_pid = int(source.read())
            break
        except (FileNotFoundError, ValueError):
            assert time.monotonic() < deadline, "starting barrier timed out"
            time.sleep(0.01)
    assert not pending.done(), "initial ACK did not wait for the owned socket"
    assert query() == b"\\0", "a live starting child was treated as retired"
    os.kill(starting_pid, 0)
    with open(receipt + ".publish", "w") as output:
        output.write("publish now")
    assert pending.result(timeout=4) == b"\\0"
info = ready()
assert info["pid"] == starting_pid, "starting child was replaced"
report(service=info)
''')
        self.assertEqual(finished["spawned"], 1)
        self.assertEqual(finished["reused"], 0)
        self.assertEqual(finished["terminated"], 1)

    def test_post_ack_withdrawal_reports_retirement_then_restarts_after_reap(self):
        _, finished = self.run_case('''
import signal
service = service.replace("import json, os, signal, socket, sys",
                          "import json, os, signal, socket, sys, time")
service = service.replace("def stop(_signum, _frame):", """
def withdraw(_signum, _frame):
    listener.close()
    os.unlink(endpoint)
    with open(receipt + ".withdrawn", "w") as output:
        output.write("accepted work is still draining")
    while not os.path.exists(receipt + ".release"):
        time.sleep(0.01)
    # Final old-generation cleanup would destroy a premature successor.
    if os.path.lexists(endpoint):
        os.unlink(endpoint)
    sys.exit(0)
def stop(_signum, _frame):
""")
service = service.replace("signal.signal(signal.SIGTERM, stop)",
    "signal.signal(signal.SIGTERM, stop)\\nsignal.signal(signal.SIGUSR1, withdraw)")
assert start() == b"\\0"
first = ready()
# The initial success ACK established publication; no later query or reuse
# needs to happen before withdrawal in order to classify this as retirement.
os.kill(first["pid"], signal.SIGUSR1)
deadline = time.monotonic() + 3
while not os.path.exists(receipt + ".withdrawn"):
    assert time.monotonic() < deadline, "withdrawal barrier timed out"
    time.sleep(0.01)
assert not os.path.lexists(endpoint)
os.kill(first["pid"], 0)
try:
    response = query()
    assert response.startswith(b"\\2"), response
    assert b"retiring" in response, response
    os.kill(first["pid"], 0)  # query must neither kill nor spawn a replacement
finally:
    # Preserve accepted work even when this is the expected pre-fix RED.
    with open(receipt + ".release", "w") as output:
        output.write("accepted work finished")
    deadline = time.monotonic() + 3
    while True:
        query()  # poll/wait the old direct child; never spawn from a query
        try:
            os.kill(first["pid"], 0)
        except ProcessLookupError:
            break
        assert time.monotonic() < deadline, "old service did not retire naturally"
        time.sleep(0.01)
assert start() == b"\\0"
deadline = time.monotonic() + 3
while True:
    second = ready()
    if second["pid"] != first["pid"]:
        break
    assert time.monotonic() < deadline, "replacement receipt did not change generation"
    time.sleep(0.01)
try:
    os.kill(first["pid"], 0)
except ProcessLookupError:
    pass
else:
    raise AssertionError("old generation remained before replacement ACK")
assert os.path.exists(endpoint)
assert query() == b"\\0"
report(service=second)
''')
        self.assertEqual(finished["spawned"], 2)
        self.assertEqual(finished["reaped"], 2)
        self.assertEqual(finished["reused"], 0)
        self.assertEqual(finished["terminated"], 1)
        self.assertGreaterEqual(finished["retired"], 1)

    def test_status_detects_startup_failure_and_start_can_retry(self):
        _, finished = self.run_case('''
for attempt in range(2):
    # NVZO now acknowledges publication, not merely Popen creation. A child
    # that exits before publishing returns its explicit startup-failure status.
    started = time.monotonic()
    response = start(args=["-c", "import sys; sys.exit(17)"])
    assert response.startswith(b"\\3"), response
    assert b"status 17" in response, response
    assert time.monotonic() - started < 3, "startup failure waited for readiness timeout"
    deadline = time.monotonic() + 3
    while True:
        response = query()
        if response.startswith(b"\\1"):
            assert b"status 17" in response, response
            break
        assert time.monotonic() < deadline, "failed child looked alive for three seconds"
        time.sleep(0.02)
report()
''')
        self.assertEqual(finished["spawned"], 2)
        self.assertEqual(finished["reaped"], 2)


if __name__ == "__main__":
    unittest.main()
