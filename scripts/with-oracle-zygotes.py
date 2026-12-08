#!/usr/bin/env python3
"""Own shared oracle zygotes for one command, normally cargo nextest.

Usage: python3 scripts/with-oracle-zygotes.py -- cargo nextest run ...

The command receives NEOVM_ORACLE_ZYGOTE_OWNER, a private short Unix socket.
Clients request lazy starts using NVZO + u32le payload size, then byte strings
for endpoint/program/cwd, argc + arguments, and envc + key/value pairs. Byte
strings have u32le lengths; arguments exclude program. NVZO byte 0 means an
owned socket was observed; readiness waiting is nonblocking in the broker.
Byte 1 is a protocol/broker error, byte 2 is a previously published service
retiring/retired, and byte 3 is an owned child exiting before publication;
byte 4 is an unpublished startup readiness timeout (not permanent failure);
nonzero replies carry a UTF-8 reason and close. NVZQ uses the same header and
one endpoint byte string; it queries the tracked generation without spawning. Environment bytes
and argument boundaries survive
transport unchanged, except the owner's WATCH_PID and removal of LOG_FILE.

All services are direct children. On command completion or a handled signal,
this owner terminates and waits for them before removing its directory and
exiting. No Linux subreaper or /proc lookup is required. SIGKILL, host failure,
or interpreter abort cannot run cleanup; WATCH_PID is only a crash fallback,
not a substitute for this owner's normal wait/cleanup contract.
"""

from __future__ import annotations

import json
import os
import selectors
import signal
import socket
import stat
import struct
import subprocess
import sys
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
        self.directory = tempfile.TemporaryDirectory(prefix="nvo-", dir="/tmp")
        # /tmp is commonly an alias for /private/tmp on macOS. Publish the
        # canonical spelling so containment checks use one native path.
        self.root = os.path.realpath(os.fsencode(self.directory.name))
        self.endpoint = os.path.join(self.root, b"owner.sock")
        self.selector = selectors.DefaultSelector()
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.clients: dict[int, Client] = {}
        self.services: dict[bytes, subprocess.Popen] = {}
        self.reaped_children: set[subprocess.Popen] = set()
        self.published_children: set[subprocess.Popen] = set()
        self.counts = dict(spawned=0, reused=0, reaped=0, terminated=0,
                           killed=0, rejected=0, retired=0, partial_timeouts=0)
        self.cleanup_errors: list[str] = []
        try:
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
            self.listener.close()
            self.selector.close()
            self.directory.cleanup()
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
        environment[b"NEOMACS_ZYGOTE_WATCH_PID"] = str(os.getpid()).encode("ascii")
        environment.pop(b"NEOMACS_LOG_FILE", None)
        child = subprocess.Popen(
            [program, *args], cwd=cwd, env=environment,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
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
            self.directory.cleanup()
        except OSError as error:
            self.cleanup_errors.append(f"remove owner directory: {error}")


def main(argv: list[str]) -> int:
    if argv[:1] == ["--"]:
        argv = argv[1:]
    if not argv:
        print("usage: with-oracle-zygotes.py [--] COMMAND [ARG ...]", file=sys.stderr)
        return 2
    owner = RunOwner()
    command = None
    received_signal = None
    forwarded_signal = None
    signal_time = None

    def request_stop(signum, _frame):
        nonlocal received_signal
        received_signal = signum

    previous = {s: signal.signal(s, request_stop) for s in (signal.SIGINT, signal.SIGTERM)}
    result = 1
    print("ORACLE_ZYGOTE_OWNER " + json.dumps({
        "event": "started", "pid": os.getpid(), "socket": os.fsdecode(owner.endpoint),
    }, sort_keys=True), file=sys.stderr, flush=True)
    try:
        environment = os.environ.copy()
        environment["NEOVM_ORACLE_ZYGOTE_OWNER"] = os.fsdecode(owner.endpoint)
        # Forward a signal once to the owned command. A separate session
        # prevents a terminal/group signal from reaching nextest twice.
        command = subprocess.Popen(argv, env=environment, start_new_session=True)
        while command.poll() is None:
            if received_signal is not None and forwarded_signal is None:
                command.send_signal(received_signal)
                forwarded_signal = received_signal
                signal_time = time.monotonic()
            if signal_time is not None and time.monotonic() - signal_time >= SHUTDOWN_TIMEOUT:
                command.kill()
                owner.cleanup_errors.append("wrapped command exceeded signal shutdown deadline")
                break
            owner.tick()
        result = command.wait()
        if result < 0:
            result = 128 - result
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"oracle zygote owner: {error}", file=sys.stderr)
        if command is not None and command.poll() is None:
            command.terminate()
            try:
                command.wait(timeout=SHUTDOWN_TIMEOUT)
            except subprocess.TimeoutExpired:
                command.kill()
                command.wait()
    finally:
        owner.shutdown()
        for signum, handler in previous.items():
            signal.signal(signum, handler)
        print("ORACLE_ZYGOTE_OWNER " + json.dumps({
            "event": "finished", "pid": os.getpid(), "command_rc": result,
            **owner.counts, "cleanup_errors": owner.cleanup_errors,
            "directory_removed": not os.path.lexists(owner.root),
        }, sort_keys=True), file=sys.stderr, flush=True)
    return result if result != 0 else (1 if owner.cleanup_errors else 0)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
