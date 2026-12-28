#!/usr/bin/env python3
"""Own the shared oracle zygotes of one cargo-nextest run.

This is a nextest setup script (`[scripts.setup.oracle-zygote-owner]` in
.config/nextest.toml). Its parent is the cargo-nextest process. It opens an
exit watch on that process (pidfd_open on Linux, kqueue EVFILT_PROC
NOTE_EXIT on macOS) while nextest is blocked waiting for it, so the watch
names that process and no other. It then starts the run owner in a child
that leaves nextest's session and stdio, writes NEOVM_ORACLE_ZYGOTE_OWNER to
$NEXTEST_ENV, and exits. The owner lives until cargo-nextest exits: it has
no idle timeout, and no other process tells it to stop.

Clients request lazy starts using NVZO + u32le payload size, then byte strings
for endpoint/program/cwd, argc + arguments, and envc + key/value pairs. Byte
strings have u32le lengths; arguments exclude program. NVZO byte 0 means an
owned socket was observed; readiness waiting is nonblocking in the broker.
Byte 1 is a protocol/broker error, byte 2 is a previously published service
retiring/retired, and byte 3 is an owned child exiting before publication;
byte 4 is an unpublished startup readiness timeout (not permanent failure);
nonzero replies carry a UTF-8 reason and close. NVZQ uses the same header and
one endpoint byte string; it queries the tracked generation without spawning.
Environment bytes and argument boundaries survive transport unchanged, except
the removal of NEOMACS_LOG_FILE.

All services are direct children. Each gets a pipe on stdin whose write end
only the owner holds: a zygote stops when it reads end of file there, so it
cannot outlive the owner even if the owner is killed. When nextest exits, or
on SIGTERM or SIGINT, the owner terminates and waits for every service before
it removes its directory and exits.

NEOVM_ORACLE_ZYGOTE=0 (or off, false, no) disables the pool: the script then
exports nothing and the tests run each oracle form in its own process.
NEOVM_ORACLE_ZYGOTE_OWNER_LOG names a file that receives the owner's JSON
started and finished events; without it they go to /dev/null.
NEOVM_ORACLE_ZYGOTE_OWNER_PARENT_PID is for this script's own tests: a
parent that is not cargo-nextest vouches for itself with its PID.
"""

from __future__ import annotations

import json
import os
import select
import selectors
import signal
import socket
import stat
import struct
import subprocess
import sys
import shutil
import tempfile
import time
from dataclasses import dataclass, field


MAX_PAYLOAD = 16 * 1024 * 1024
MAX_ITEMS = 65536
MAX_CLIENTS = 64
CLIENT_TIMEOUT = 5.0
# Match Rust oracle_zygote.rs STARTUP_WAIT_TIMEOUT. Partial frames stay at 5s.
STARTUP_WAIT_TIMEOUT = 15.0
SHUTDOWN_TIMEOUT = 10.0


class ProtocolError(ValueError):
    pass


class RetiredService(ProtocolError):
    pass


class StartupFailure(ProtocolError):
    pass


class StartupTimeout(ProtocolError):
    pass


class Reader:
    def __init__(self, payload: bytes):
        self.payload = payload
        self.offset = 0

    def number(self) -> int:
        if self.offset + 4 > len(self.payload):
            raise ProtocolError("truncated integer")
        value = struct.unpack_from("<I", self.payload, self.offset)[0]
        self.offset += 4
        return value

    def string(self) -> bytes:
        size = self.number()
        end = self.offset + size
        if end > len(self.payload):
            raise ProtocolError("truncated byte string")
        value = self.payload[self.offset:end]
        self.offset = end
        if b"\0" in value:
            raise ProtocolError("NUL in process argument or environment")
        return value

    def count(self) -> int:
        count = self.number()
        if count > MAX_ITEMS:
            raise ProtocolError("too many arguments or environment entries")
        return count


@dataclass
class Client:
    connection: socket.socket
    deadline: float
    received: bytearray = field(default_factory=bytearray)
    expected: int | None = None
    magic: bytes | None = None
    response: bytearray | None = None
    pending_spawn: bytes | None = None
    service_generation: subprocess.Popen | None = None
    spawned_generation: subprocess.Popen | None = None
    retiring_generation: subprocess.Popen | None = None


class RunOwner:
    def __init__(self):
        # mkdtemp, not TemporaryDirectory: its at-exit finalizer would run in
        # the setup script as well as in the owner.
        # Every step after it runs inside the try below, so a failure removes
        # the directory again.
        # Under /tmp rather than $TMPDIR (a long /var/folders path on macOS):
        # every service socket must lie inside this directory (see
        # `validate_endpoint`), and a socket path must fit macOS's 104-byte sun_path.
        self.directory = tempfile.mkdtemp(prefix="nvo-", dir="/tmp")
        self.selector: selectors.BaseSelector | None = None
        self.listener: socket.socket | None = None
        self.clients: dict[int, Client] = {}
        self.services: dict[bytes, subprocess.Popen] = {}
        self.reaped_children: set[subprocess.Popen] = set()
        self.published_children: set[subprocess.Popen] = set()
        self.counts = dict(spawned=0, reused=0, reaped=0, terminated=0,
                           killed=0, rejected=0, retired=0, partial_timeouts=0)
        self.cleanup_errors: list[str] = []
        try:
            # /tmp is commonly an alias for /private/tmp on macOS. Publish the
            # canonical spelling so containment checks use one native path.
            self.root = os.path.realpath(os.fsencode(self.directory))
            self.endpoint = os.path.join(self.root, b"owner.sock")
            self.selector = selectors.DefaultSelector()
            self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            metadata = os.lstat(self.root)
            if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
                raise RuntimeError("owner directory is not owned by this user")
            if stat.S_IMODE(metadata.st_mode) != 0o700:
                raise RuntimeError("owner directory must have mode 0700")
            self.listener.bind(self.endpoint)
            self.listener.listen(MAX_CLIENTS)
            self.listener.setblocking(False)
            self.selector.register(self.listener, selectors.EVENT_READ, None)
        except BaseException:
            if self.listener is not None:
                self.listener.close()
            if self.selector is not None:
                self.selector.close()
            shutil.rmtree(self.directory)
            raise

    def close_client(self, client: Client) -> None:
        fd = client.connection.fileno()
        try:
            self.selector.unregister(client.connection)
        except KeyError:
            pass
        self.clients.pop(fd, None)
        client.connection.close()

    def reply(self, client: Client, error: Exception | None = None) -> None:
        if error is not None:
            retired = isinstance(error, RetiredService)
            self.counts["retired" if retired else "rejected"] += 1
            if retired:
                status = b"\2"
            elif isinstance(error, StartupFailure):
                status = b"\3"
            elif isinstance(error, StartupTimeout):
                status = b"\4"
            else:
                status = b"\1"
            client.response = bytearray(status + str(error).encode("utf-8", "replace")[:2048])
        else:
            client.response = bytearray(b"\0")
        self.selector.modify(client.connection, selectors.EVENT_WRITE, client)

    @staticmethod
    def verify_peer(connection: socket.socket) -> None:
        if hasattr(socket, "SO_PEERCRED"):
            credentials = connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            _, uid, _ = struct.unpack("3i", credentials)
            if uid != os.geteuid():
                raise ProtocolError("owner peer has a different uid")
        elif hasattr(connection, "getpeereid"):
            uid, _ = connection.getpeereid()
            if uid != os.geteuid():
                raise ProtocolError("owner peer has a different uid")
        # The non-symlink, uid-owned 0700 directory is the portable baseline.

    def accept(self) -> None:
        try:
            connection, _ = self.listener.accept()
        except BlockingIOError:
            return
        except OSError as error:
            print(f"oracle zygote owner: accept: {error}", file=sys.stderr, flush=True)
            return
        connection.setblocking(False)
        client = Client(connection, time.monotonic() + CLIENT_TIMEOUT)
        if len(self.clients) >= MAX_CLIENTS:
            connection.close()
            self.counts["rejected"] += 1
            return
        self.clients[connection.fileno()] = client
        self.selector.register(connection, selectors.EVENT_READ, client)
        try:
            self.verify_peer(connection)
        except (OSError, ProtocolError) as error:
            self.reply(client, error)

    def validate_endpoint(self, endpoint: bytes) -> None:
        if not os.path.isabs(endpoint) or b".." in endpoint.split(b"/"):
            raise ProtocolError("zygote endpoint must be an absolute owned descendant")
        if os.path.commonpath([self.root, os.path.realpath(endpoint)]) != self.root:
            raise ProtocolError("zygote endpoint escapes owner directory")
        if endpoint in (self.root, self.endpoint):
            raise ProtocolError("zygote endpoint collides with owner control path")
        if not os.path.isdir(os.path.dirname(endpoint)):
            raise ProtocolError("zygote endpoint parent does not exist")
        try:
            metadata = os.lstat(endpoint)
        except FileNotFoundError:
            return
        if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid():
            raise ProtocolError("existing zygote endpoint is not an owned socket")

    def request(self, payload: bytes, client: Client | None = None) -> bool:
        reader = Reader(payload)
        endpoint, program, cwd = reader.string(), reader.string(), reader.string()
        args = [reader.string() for _ in range(reader.count())]
        environment = {}
        for _ in range(reader.count()):
            key, value = reader.string(), reader.string()
            if not key or b"=" in key or key in environment:
                raise ProtocolError("invalid or duplicate environment key")
            environment[key] = value
        if reader.offset != len(payload):
            raise ProtocolError("trailing request bytes")
        self.validate_endpoint(endpoint)
        child = self.services.get(endpoint)
        if child is not None:
            status = self.poll_service(child)
            if status is None:
                if child.args != [program, *args]:
                    raise ProtocolError("endpoint already belongs to a different launch")
                if client is not None:
                    client.service_generation = child
                if not os.path.lexists(endpoint):
                    if client is not None and child in self.published_children:
                        client.retiring_generation = child
                    # Starting and idle-withdrawn children are indistinguishable
                    # from absence alone. Wait asynchronously for publication or
                    # natural reap; never interrupt accepted old-generation work.
                    return False
                self.published_children.add(child)
                if client is None or client.spawned_generation is not child:
                    self.counts["reused"] += 1
                return True
            if (client is not None and client.service_generation is child
                    and child not in self.published_children):
                raise StartupFailure(f"owned zygote exited with status {status}")
            if client is not None and child in self.published_children:
                client.retiring_generation = child
            del self.services[endpoint]
            # Only reclaim a socket for a service this owner actually spawned.
            if os.path.lexists(endpoint):
                os.unlink(endpoint)
        elif os.path.lexists(endpoint):
            raise ProtocolError("refusing an endpoint without an owned child handle")
        environment.pop(b"NEOMACS_LOG_FILE", None)
        # stdin is the service's lifeline: only this owner holds the write end.
        child = subprocess.Popen(
            [program, *args], cwd=cwd, env=environment,
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True, umask=0o022,
        )
        self.services[endpoint] = child
        self.counts["spawned"] += 1
        if client is not None:
            client.service_generation = child
            client.spawned_generation = child
        # Even the initial success ACK means an owned socket was observed.
        # Keep servicing other profiles and partial clients while it starts.
        return False

    def record_reaped(self, child: subprocess.Popen) -> None:
        close_lifeline(child)
        if child not in self.reaped_children:
            self.reaped_children.add(child)
            self.counts["reaped"] += 1

    def poll_service(self, child: subprocess.Popen) -> int | None:
        status = child.poll()
        if status is not None:
            self.record_reaped(child)
        return status

    def query(self, payload: bytes) -> None:
        reader = Reader(payload)
        endpoint = reader.string()
        if reader.offset != len(payload):
            raise ProtocolError("trailing query bytes")
        self.validate_endpoint(endpoint)
        child = self.services.get(endpoint)
        if child is None:
            raise ProtocolError("no tracked zygote for endpoint")
        status = self.poll_service(child)
        if child in self.published_children:
            if status is not None:
                raise RetiredService(f"published zygote exited with status {status}")
            if not os.path.lexists(endpoint):
                raise RetiredService("published zygote withdrew its socket and is retiring")
        if status is not None:
            raise ProtocolError(f"owned zygote exited with status {status}")
        if os.path.lexists(endpoint):
            self.published_children.add(child)

    def service_client(self, client: Client) -> None:
        try:
            if client.response is not None:
                sent = client.connection.send(client.response)
                del client.response[:sent]
                if not client.response:
                    self.close_client(client)
                return
            if (client.pending_spawn is None
                    and time.monotonic() >= client.deadline):
                # Ready bytes must not promote an already expired partial frame
                # into a new startup budget before tick's deadline sweep.
                self.counts["partial_timeouts"] += 1
                self.close_client(client)
                return
            data = client.connection.recv(65536)
            if not data:
                self.close_client(client)
                return
            if client.pending_spawn is not None:
                raise ProtocolError("trailing deferred request bytes")
            client.received.extend(data)
            if client.expected is None and len(client.received) >= 8:
                client.magic = bytes(client.received[:4])
                if client.magic not in (b"NVZO", b"NVZQ"):
                    raise ProtocolError("invalid owner request magic")
                size = struct.unpack_from("<I", client.received, 4)[0]
                if size > MAX_PAYLOAD:
                    raise ProtocolError("owner request exceeds size limit")
                client.expected = 8 + size
            if client.expected is not None and len(client.received) >= client.expected:
                if len(client.received) != client.expected:
                    raise ProtocolError("trailing frame bytes")
                if client.magic == b"NVZO":
                    payload = bytes(client.received[8:])
                    if not self.request(payload, client):
                        client.pending_spawn = payload
                        # A complete NVZO starts its own readiness budget; do
                        # not spend the five-second partial-frame deadline here.
                        # This is set once, never refreshed by pending retries.
                        client.deadline = time.monotonic() + STARTUP_WAIT_TIMEOUT
                        return
                else:
                    self.query(bytes(client.received[8:]))
                self.reply(client)
        except BlockingIOError:
            return
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            if client.response is None:
                self.reply(client, error)
            else:
                self.close_client(client)

    def tick(self) -> None:
        for key, _ in self.selector.select(0.05):
            if key.data is None:
                self.accept()
            else:
                self.service_client(key.data)
        self.tick_deadlines()

    def tick_deadlines(self) -> None:
        now = time.monotonic()
        for client in list(self.clients.values()):
            if now >= client.deadline:
                if client.pending_spawn is not None:
                    child = client.service_generation
                    status = self.poll_service(child) if child is not None else None
                    if (status is not None and child not in self.published_children):
                        error = StartupFailure(f"owned zygote exited with status {status}")
                    elif (client.retiring_generation is not None
                          or child in self.published_children):
                        error = RetiredService("published zygote retirement readiness wait timed out")
                    else:
                        error = StartupTimeout("owned zygote did not publish within its readiness budget")
                    client.pending_spawn = None
                    self.reply(client, error)
                    # Bounded response-write grace; this does not renew startup.
                    client.deadline = now + CLIENT_TIMEOUT
                else:
                    self.counts["partial_timeouts"] += 1
                    self.close_client(client)
            elif client.pending_spawn is not None:
                try:
                    if self.request(client.pending_spawn, client):
                        client.pending_spawn = None
                        self.reply(client)
                except (OSError, ValueError, subprocess.SubprocessError) as error:
                    client.pending_spawn = None
                    self.reply(client, error)

    def shutdown(self) -> None:
        self.selector.unregister(self.listener)
        self.listener.close()
        for client in list(self.clients.values()):
            self.close_client(client)
        self.selector.close()
        for child in self.services.values():
            try:
                if self.poll_service(child) is None:
                    child.terminate()
                    self.counts["terminated"] += 1
            except OSError as error:
                self.cleanup_errors.append(f"terminate owned pid {child.pid}: {error}")
        deadline = time.monotonic() + SHUTDOWN_TIMEOUT
        for child in self.services.values():
            try:
                try:
                    child.wait(timeout=max(0.0, deadline - time.monotonic()))
                except subprocess.TimeoutExpired:
                    child.kill()
                    self.counts["killed"] += 1
                    self.cleanup_errors.append(f"owned pid {child.pid} exceeded shutdown deadline")
                    child.wait()
                self.record_reaped(child)
            except OSError as error:
                self.cleanup_errors.append(f"wait owned pid {child.pid}: {error}")
        self.services.clear()
        try:
            shutil.rmtree(self.directory)
        except OSError as error:
            self.cleanup_errors.append(f"remove owner directory: {error}")


def close_lifeline(child: subprocess.Popen) -> None:
    """Close this owner's end of CHILD's stdin pipe; the service then stops."""
    if child.stdin is not None and not child.stdin.closed:
        try:
            child.stdin.close()
        except OSError:
            pass


NEXTEST_EXECUTABLE = "cargo-nextest"


def process_name(pid: int) -> str:
    """The name PID was executed as: /proc comm on Linux, ps comm elsewhere."""
    try:
        with open(f"/proc/{pid}/comm", encoding="utf-8") as source:
            return source.read().strip()
    except OSError:
        pass
    result = subprocess.run(["ps", "-o", "comm=", "-p", str(pid)],
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            text=True, check=False)
    return os.path.basename(result.stdout.strip())


class ExitWatch:
    """A readable descriptor that becomes ready when PID exits.

    It is opened from a handle to the process, not by polling its PID: a
    pidfd on Linux, a kqueue with EVFILT_PROC NOTE_EXIT on macOS."""

    def __init__(self, pid: int):
        self.pid = pid
        self._kqueue = None
        if hasattr(os, "pidfd_open"):
            self.fd = os.pidfd_open(pid)
        elif hasattr(select, "kqueue"):
            self._kqueue = select.kqueue()
            event = select.kevent(pid, filter=select.KQ_FILTER_PROC,
                                  flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
                                  fflags=select.KQ_NOTE_EXIT)
            # Registering fails with ESRCH when PID has already exited.
            self._kqueue.control([event], 0, 0)
            self.fd = self._kqueue.fileno()
        else:
            raise OSError("no process exit watch on this platform")

    def close(self) -> None:
        if self._kqueue is not None:
            self._kqueue.close()
        else:
            os.close(self.fd)


def disabled(setting: str | None) -> bool:
    return setting in ("0", "off", "false", "no")


def catch_stop_signals() -> list[int]:
    """Record SIGINT and SIGTERM in the returned list instead of dying. The
    owner installs this before it creates anything, so a stop that arrives
    while it starts still reaches the cleanup in `serve`."""
    stop: list[int] = []

    def request_stop(signum, _frame):
        stop.append(signum)

    for signum in (signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, request_stop)
    return stop


def serve(owner: RunOwner, watch: ExitWatch, log, stop: list[int]) -> None:
    """Run OWNER until the watched nextest exits or a stop signal arrives,
    as recorded in STOP by `catch_stop_signals`."""
    owner.selector.register(watch.fd, selectors.EVENT_READ, "nextest-exit")
    reason = "nextest-exited"
    try:
        while True:
            if stop:
                reason = f"signal {stop[0]}"
                break
            ready = owner.selector.select(0.05)
            if any(key.data == "nextest-exit" for key, _ in ready):
                break
            for key, _ in ready:
                if key.data is None:
                    owner.accept()
                elif key.data != "nextest-exit":
                    owner.service_client(key.data)
            owner.tick_deadlines()
    finally:
        try:
            owner.selector.unregister(watch.fd)
        except (KeyError, ValueError, OSError):
            pass
        watch.close()
        owner.shutdown()
        print("ORACLE_ZYGOTE_OWNER " + json.dumps({
            "event": "finished", "pid": os.getpid(), "reason": reason,
            **owner.counts, "cleanup_errors": owner.cleanup_errors,
            "directory_removed": not os.path.lexists(owner.root),
        }, sort_keys=True), file=log, flush=True)


def detach_stdio(log_path: str | None):
    """Leave nextest's stdio, so nextest sees no leaked handle, and return the
    event log stream."""
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    os.close(null)
    if log_path:
        return open(log_path, "a", encoding="utf-8")
    return open(os.devnull, "w", encoding="utf-8")


def main(argv: list[str]) -> int:
    if argv:
        print("usage: oracle-zygote-owner.py (run by nextest as a setup script)",
              file=sys.stderr)
        return 2
    env_file = os.environ.get("NEXTEST_ENV")
    if not env_file or not os.environ.get("NEXTEST_RUN_ID"):
        print("oracle zygote owner: not run as a nextest setup script "
              "(NEXTEST_ENV and NEXTEST_RUN_ID are unset)", file=sys.stderr)
        return 2
    if disabled(os.environ.get("NEOVM_ORACLE_ZYGOTE")):
        return 0
    nextest = os.getppid()
    # This script's own tests stand in for nextest with a shell, which
    # vouches for itself by PID: a process name cannot be faked portably.
    vouched = os.environ.get("NEOVM_ORACLE_ZYGOTE_OWNER_PARENT_PID")
    if vouched is not None:
        if vouched != str(nextest):
            print(f"oracle zygote owner: parent {nextest} is not the vouched "
                  f"process {vouched}", file=sys.stderr)
            return 2
    else:
        name = process_name(nextest)
        if name != NEXTEST_EXECUTABLE:
            print(f"oracle zygote owner: parent {nextest} is {name!r}, "
                  f"not {NEXTEST_EXECUTABLE}", file=sys.stderr)
            return 2
    log_path = os.environ.get("NEOVM_ORACLE_ZYGOTE_OWNER_LOG")
    ready_read, ready_write = os.pipe()
    pid = os.fork()
    if pid == 0:
        os.close(ready_read)
        os._exit(run_owner(nextest, ready_write, log_path))
    os.close(ready_write)
    reply = b""
    while True:
        part = os.read(ready_read, 4096)
        if not part:
            break
        reply += part
    os.close(ready_read)
    if not reply.startswith(b"OK "):
        os.waitpid(pid, 0)
        print("oracle zygote owner: the owner did not start: "
              + reply.decode("utf-8", "replace"), file=sys.stderr)
        return 1
    with open(env_file, "a", encoding="utf-8") as exports:
        exports.write("NEOVM_ORACLE_ZYGOTE_OWNER=" + reply[3:].decode("utf-8") + "\n")
    return 0


def run_owner(nextest: int, ready_write: int, log_path: str | None) -> int:
    """The forked owner. A kqueue does not survive fork, so the exit watch
    and the owner's selector are made here. The setup script, and so
    nextest, waits for READY_WRITE to close: nextest is alive while the
    watch opens, so the watch names it and no other process."""
    stop = catch_stop_signals()
    watch: ExitWatch | None = None
    owner: RunOwner | None = None
    try:
        os.setsid()
        watch = ExitWatch(nextest)
        owner = RunOwner()
        log = detach_stdio(log_path)
    except BaseException as error:
        if owner is not None:
            # No service has started yet; this closes the listener and
            # removes the directory.
            owner.shutdown()
        if watch is not None:
            watch.close()
        os.write(ready_write, f"ERR {error}".encode("utf-8", "replace"))
        os.close(ready_write)
        return 1
    print("ORACLE_ZYGOTE_OWNER " + json.dumps({
        "event": "started", "pid": os.getpid(), "nextest_pid": nextest,
        "run_id": os.environ.get("NEXTEST_RUN_ID"),
        "socket": os.fsdecode(owner.endpoint),
    }, sort_keys=True), file=log, flush=True)
    os.write(ready_write, b"OK " + owner.endpoint)
    os.close(ready_write)
    serve(owner, watch, log, stop)
    return 0 if not owner.cleanup_errors else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
