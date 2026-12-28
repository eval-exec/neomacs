"""Hermetic cache/provisioning contracts; network access is always mocked."""

import contextlib
import errno
import hashlib
from http.client import HTTPResponse, IncompleteRead, RemoteDisconnected
import importlib.util
import io
import os
from pathlib import Path
import socket
import ssl
import sys
import tempfile
import unittest
from unittest import mock
from urllib.error import HTTPError, URLError

WORKSPACE = Path(__file__).resolve().parents[3]
SCRIPT = WORKSPACE / "scripts/ci/prefetch-image-fixtures.py"
SPEC = importlib.util.spec_from_file_location("prefetch_image_fixtures", SCRIPT)
provisioner = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = provisioner
SPEC.loader.exec_module(provisioner)


class ImageFixtureTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.workspace = Path(self.temporary.name)
        self.data = b"mock pinned image bytes"
        self.pin = provisioner.Pin(
            "mock-image.xpm",
            "1" * 40,
            "https://fixtures.invalid/" + "1" * 40 + "/image.xpm",
            hashlib.sha256(self.data).hexdigest(),
        )
        self.source = (
            "//! Ordinary Rust pin declarations, including rustfmt's wrapped digest.\n"
            f'pub const NYAN_MODE_NAME: &str = "{self.pin.name}";\n'
            f'pub const NYAN_MODE_COMMIT: &str = "{self.pin.commit}";\n'
            f'pub const NYAN_MODE_URL: &str = "{self.pin.url}";\n'
            f'pub const NYAN_MODE_SHA256: &str =\n    "{self.pin.sha256}";\n'
        )
        self.cache = self.workspace / "tmp/pinned-fixtures"
        self.destination = self.cache / self.pin.sha256 / self.pin.name
        env_guard = mock.patch.dict(os.environ, {}, clear=False)
        env_guard.start()
        for key in ("NEOMACS_PINNED_FIXTURE_CACHE", "XDG_CACHE_HOME", "HOME"):
            os.environ.pop(key, None)
        self.addCleanup(env_guard.stop)
        guard = mock.patch.object(
            provisioner,
            "urlopen",
            side_effect=AssertionError("live unit-test network forbidden"),
        )
        guard.start()
        self.addCleanup(guard.stop)
        sleep_guard = mock.patch.object(
            provisioner.time,
            "sleep",
            side_effect=AssertionError("real unit-test backoff forbidden"),
        )
        sleep_guard.start()
        self.addCleanup(sleep_guard.stop)

    def seed(self, data):
        self.destination.parent.mkdir(parents=True, exist_ok=True)
        self.destination.write_bytes(data)

    def cache_entries(self):
        if not self.cache.exists():
            return []
        return [
            entry for entry in self.cache.iterdir() if not entry.name.endswith(".lock")
        ]

    def test_parser_reads_actual_shared_rust_pin_without_python_or_yaml_copy(self):
        pin = provisioner.read_pin(WORKSPACE)
        self.assertEqual(len(pin.sha256), 64)
        self.assertIn(pin.commit, pin.url)
        for path in [
            SCRIPT,
            WORKSPACE / ".github/workflows/test-suite.yml",
            WORKSPACE / ".github/workflows/tests-unit.yml",
            WORKSPACE / ".github/workflows/tests-gui.yml",
        ]:
            self.assertNotIn(pin.url, path.read_text())
            self.assertNotIn(pin.sha256, path.read_text())
        self.assertEqual(provisioner.parse_pin(self.source), self.pin)
        self.assertEqual(
            provisioner.parse_pin(
                '// pub const NYAN_MODE_NAME: &str = "fake";\n' + self.source
            ),
            self.pin,
        )

    def test_parser_rejects_missing_duplicate_or_nonliteral_declarations(self):
        bad_sources = [
            self.source.replace(
                f'pub const NYAN_MODE_NAME: &str = "{self.pin.name}";', ""
            ),
            self.source + f'pub const NYAN_MODE_NAME: &str = "{self.pin.name}";',
            self.source.replace(f'"{self.pin.name}"', 'concat!("mock", ".xpm")'),
            self.source.replace(f'"{self.pin.name}"', '"../outside.xpm"'),
            self.source.replace(self.pin.sha256, "not-a-sha256"),
            self.source + 'pub const EXTRA: &str = "unrecognized";',
            "/*\n" + self.source + "\n*/",
        ]
        for source in bad_sources:
            with self.subTest(source=source), self.assertRaises(ValueError):
                provisioner.parse_pin(source)

    def test_verified_hit_needs_no_fetch_or_replacement(self):
        self.seed(self.data)
        fetch = mock.Mock(side_effect=AssertionError("cache hit must not fetch"))
        with mock.patch.object(provisioner.os, "replace") as replace:
            self.assertEqual(
                provisioner.prefetch(self.workspace, self.pin, fetch), self.destination
            )
        fetch.assert_not_called()
        replace.assert_not_called()
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_missing_entry_is_fetched_verified_and_published_in_live_workspace(self):
        fetch = mock.Mock(return_value=self.data)
        self.assertEqual(
            provisioner.prefetch(self.workspace, self.pin, fetch), self.destination
        )
        fetch.assert_called_once_with(self.pin.url)
        self.assertEqual(self.destination.read_bytes(), self.data)
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_corrupt_entry_is_replaced_only_after_verified_temporary_write(self):
        self.seed(b"corrupt")
        real_replace = provisioner.os.replace

        def observe(source, destination):
            self.assertEqual(self.destination.read_bytes(), b"corrupt")
            self.assertEqual(Path(source).parent.parent, self.cache)
            self.assertEqual(Path(source).name, self.pin.name)
            self.assertEqual(Path(source).read_bytes(), self.data)
            real_replace(source, destination)

        with mock.patch.object(
            provisioner.os, "replace", side_effect=observe
        ) as replace:
            provisioner.prefetch(
                self.workspace, self.pin, mock.Mock(return_value=self.data)
            )
        replace.assert_called_once()
        self.assertEqual(self.destination.read_bytes(), self.data)
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_hash_failure_never_publishes_or_damages_existing_cache(self):
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            provisioner.prefetch(
                self.workspace, self.pin, mock.Mock(return_value=b"wrong response")
            )
        self.assertEqual(self.cache_entries(), [])
        self.assertFalse(self.destination.parent.exists())
        self.seed(b"existing corrupt cache")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            provisioner.prefetch(
                self.workspace, self.pin, mock.Mock(return_value=b"wrong response")
            )
        self.assertEqual(self.destination.read_bytes(), b"existing corrupt cache")
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_replace_failure_keeps_destination_and_cleans_temporary_file(self):
        self.seed(b"existing corrupt cache")
        with mock.patch.object(
            provisioner.os, "replace", side_effect=OSError("replace refused")
        ):
            with self.assertRaisesRegex(OSError, "replace refused"):
                provisioner.prefetch(
                    self.workspace, self.pin, mock.Mock(return_value=self.data)
                )
        self.assertEqual(self.destination.read_bytes(), b"existing corrupt cache")
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_fetch_failure_keeps_full_diagnostic_and_existing_bytes(self):
        self.seed(b"existing corrupt cache")
        diagnostic = "TLS read failed: detailed upstream cause"
        with self.assertRaises(ValueError) as error:
            provisioner.prefetch(
                self.workspace, self.pin, mock.Mock(side_effect=OSError(diagnostic))
            )
        self.assertIn(diagnostic, str(error.exception))
        self.assertIn(self.pin.url, str(error.exception))
        self.assertIn(self.pin.sha256, str(error.exception))
        self.assertEqual(self.destination.read_bytes(), b"existing corrupt cache")

    def test_download_and_injected_fetch_enforce_size_limit(self):
        with mock.patch.object(provisioner, "MAX_BYTES", 4):
            with mock.patch.object(
                provisioner, "urlopen", return_value=io.BytesIO(b"12345")
            ) as opened:
                with self.assertRaisesRegex(ValueError, "byte limit"):
                    provisioner.fetch_bytes(self.pin.url)
                opened.assert_called_once_with(
                    self.pin.url, timeout=provisioner.IO_TIMEOUT_SECONDS
                )
            with self.assertRaisesRegex(ValueError, "byte limit"):
                provisioner.prefetch(
                    self.workspace, self.pin, mock.Mock(return_value=b"12345")
                )
        self.assertEqual(self.cache_entries(), [])
        self.assertFalse(self.destination.parent.exists())

    def test_download_reads_complete_verified_candidate_bytes(self):
        with mock.patch.object(
            provisioner, "urlopen", return_value=io.BytesIO(self.data)
        ) as opened:
            self.assertEqual(provisioner.fetch_bytes(self.pin.url), self.data)
        opened.assert_called_once_with(
            self.pin.url, timeout=provisioner.IO_TIMEOUT_SECONDS
        )

    def test_transient_network_failures_recover_on_fourth_attempt_with_backoff(self):
        failures = [
            ssl.SSLEOFError(8, "unexpected eof while reading"),
            ConnectionResetError("connection reset by peer"),
            TimeoutError("connection timed out"),
        ]
        with (
            mock.patch.object(
                provisioner, "urlopen", side_effect=[*failures, io.BytesIO(self.data)]
            ) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            self.assertEqual(provisioner.fetch_bytes(self.pin.url), self.data)
        self.assertEqual(opened.call_count, 4)
        self.assertEqual(
            sleep.call_args_list, [mock.call(2), mock.call(5), mock.call(15)]
        )

    def test_http_5xx_and_wrapped_transport_errors_retry(self):
        error_body = io.BytesIO(b"server error")
        failures = [
            HTTPError(self.pin.url, 500, "server failed", None, error_body),
            HTTPError(self.pin.url, 503, "service unavailable", None, None),
            URLError(ssl.SSLEOFError(8, "unexpected eof while reading")),
            URLError("TLS connect error: unexpected eof while reading"),
            URLError(TimeoutError("timed out")),
            URLError(OSError(errno.ENETUNREACH, "network unavailable")),
            URLError(socket.gaierror(socket.EAI_AGAIN, "DNS temporarily unavailable")),
            RemoteDisconnected("remote end closed connection without response"),
        ]
        for failure in failures:
            with (
                self.subTest(failure=failure),
                mock.patch.object(
                    provisioner, "urlopen", side_effect=[failure, io.BytesIO(self.data)]
                ) as opened,
                mock.patch.object(provisioner.time, "sleep") as sleep,
                contextlib.redirect_stderr(io.StringIO()),
            ):
                self.assertEqual(provisioner.fetch_bytes(self.pin.url), self.data)
                self.assertEqual(opened.call_count, 2)
                sleep.assert_called_once_with(2)
        self.assertTrue(error_body.closed)

    def test_all_http_4xx_certificates_and_unknown_failures_stop_without_retry(self):
        failures = [
            HTTPError(self.pin.url, status, "connection reset timed out", None, None)
            for status in (400, 401, 403, 404, 408, 429, 499)
        ] + [
            URLError(URLError(ssl.SSLCertVerificationError(1, "timed out"))),
            URLError("certificate verify failed; connection reset"),
            ssl.SSLError("unknown TLS protocol failure"),
            OSError("unknown failure"),
            PermissionError("permission denied"),
        ]
        for failure in failures:
            with (
                self.subTest(failure=failure),
                mock.patch.object(
                    provisioner, "urlopen", side_effect=failure
                ) as opened,
                mock.patch.object(provisioner.time, "sleep") as sleep,
            ):
                with self.assertRaises(type(failure)) as error:
                    provisioner.fetch_bytes(self.pin.url)
                self.assertIs(error.exception, failure)
                opened.assert_called_once()
                sleep.assert_not_called()

    def test_retry_exhaustion_preserves_four_causes_and_existing_cache(self):
        self.seed(b"existing corrupt cache")
        failures = [
            ConnectionResetError(f"connection reset cause {n}") for n in range(4)
        ]
        with (
            mock.patch.object(provisioner, "urlopen", side_effect=failures) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            with self.assertRaises(ValueError) as error:
                provisioner.prefetch(self.workspace, self.pin)
        diagnostic = str(error.exception)
        self.assertIn("failed after 4 attempts", diagnostic)
        for n in range(4):
            self.assertIn(f"attempt {n + 1}: connection reset cause {n}", diagnostic)
        self.assertIn(self.pin.url, diagnostic)
        self.assertIn(self.pin.sha256, diagnostic)
        self.assertEqual(opened.call_count, 4)
        self.assertEqual(
            sleep.call_args_list, [mock.call(2), mock.call(5), mock.call(15)]
        )
        self.assertEqual(self.destination.read_bytes(), b"existing corrupt cache")
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_permanent_failure_after_transient_does_not_spend_remaining_attempts(self):
        permanent = HTTPError(self.pin.url, 404, "not found", None, None)
        with (
            mock.patch.object(
                provisioner,
                "urlopen",
                side_effect=[TimeoutError("timed out"), permanent],
            ) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            with self.assertRaises(HTTPError) as error:
                provisioner.fetch_bytes(self.pin.url)
        self.assertIs(error.exception, permanent)
        self.assertEqual(opened.call_count, 2)
        sleep.assert_called_once_with(2)

    def test_partial_response_is_closed_and_discarded_before_retry(self):
        response = mock.MagicMock()
        response.__enter__.return_value = response
        response.read1.side_effect = [
            b"discard partial bytes",
            IncompleteRead(b"x", 10),
        ]
        with (
            mock.patch.object(
                provisioner, "urlopen", side_effect=[response, io.BytesIO(self.data)]
            ) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            self.assertEqual(
                provisioner.prefetch(self.workspace, self.pin), self.destination
            )
        self.assertEqual(self.destination.read_bytes(), self.data)
        response.__exit__.assert_called_once()
        self.assertEqual(opened.call_count, 2)
        sleep.assert_called_once_with(2)

    def test_truncated_content_length_response_retries_instead_of_hash_failure(self):
        socket = mock.Mock()
        socket.makefile.return_value = io.BytesIO(
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort"
        )
        response = HTTPResponse(socket)
        response.begin()
        with (
            mock.patch.object(
                provisioner, "urlopen", side_effect=[response, io.BytesIO(self.data)]
            ) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            self.assertEqual(
                provisioner.prefetch(self.workspace, self.pin), self.destination
            )
        self.assertTrue(response.isclosed())
        self.assertEqual(self.destination.read_bytes(), self.data)
        self.assertEqual(opened.call_count, 2)
        sleep.assert_called_once_with(2)

    def test_hash_mismatch_is_not_retried_and_cache_hit_never_fetches_or_sleeps(self):
        socket = mock.Mock()
        socket.makefile.return_value = io.BytesIO(
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nwrong image"
        )
        complete_response = HTTPResponse(socket)
        complete_response.begin()
        with (
            mock.patch.object(
                provisioner, "urlopen", return_value=complete_response
            ) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
        ):
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                provisioner.prefetch(self.workspace, self.pin)
            opened.assert_called_once()
            sleep.assert_not_called()
            self.assertEqual(self.cache_entries(), [])
            self.assertFalse(self.destination.parent.exists())
        self.seed(self.data)
        with (
            mock.patch.object(provisioner, "urlopen") as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
        ):
            self.assertEqual(
                provisioner.prefetch(self.workspace, self.pin), self.destination
            )
            opened.assert_not_called()
            sleep.assert_not_called()

    def test_retry_attempts_share_original_budget_including_backoff(self):
        with (
            mock.patch.object(
                provisioner, "urlopen", side_effect=TimeoutError("timed out")
            ) as opened,
            mock.patch.object(provisioner.time, "sleep") as sleep,
            mock.patch.object(
                provisioner.time,
                "monotonic",
                side_effect=[0, provisioner.DOWNLOAD_BUDGET_SECONDS + 1],
            ),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            with self.assertRaisesRegex(TimeoutError, "budget"):
                provisioner.fetch_bytes(self.pin.url)
        opened.assert_called_once()
        sleep.assert_called_once_with(2)

    def test_download_budget_is_checked_without_real_network_or_waiting(self):
        with mock.patch.object(
            provisioner, "urlopen", return_value=io.BytesIO(self.data)
        ):
            with mock.patch.object(
                provisioner.time,
                "monotonic",
                side_effect=[0, provisioner.DOWNLOAD_BUDGET_SECONDS + 1],
            ):
                with self.assertRaisesRegex(TimeoutError, "budget"):
                    provisioner.fetch_bytes(self.pin.url)

    def test_download_budget_also_rejects_a_read_that_finishes_late(self):
        with mock.patch.object(
            provisioner, "urlopen", return_value=io.BytesIO(self.data)
        ):
            with mock.patch.object(
                provisioner.time,
                "monotonic",
                side_effect=[0, 0, provisioner.DOWNLOAD_BUDGET_SECONDS + 1],
            ):
                with self.assertRaisesRegex(TimeoutError, "budget"):
                    provisioner.fetch_bytes(self.pin.url)

    def test_workspace_option_selects_pin_source_and_cache(self):
        source_path = self.workspace / provisioner.PIN_SOURCE
        source_path.parent.mkdir(parents=True)
        source_path.write_text(self.source)
        self.seed(self.data)
        with contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(provisioner.main(["--workspace", str(self.workspace)]), 0)
        self.assertIn(str(self.destination), output.getvalue())
        self.assertIn(self.pin.sha256, output.getvalue())

    def test_cache_root_prefers_explicit_then_xdg_then_home_then_workspace(self):
        with mock.patch.dict(
            os.environ,
            {
                "NEOMACS_PINNED_FIXTURE_CACHE": "/shared/pinned",
                "XDG_CACHE_HOME": "/xdg",
                "HOME": "/home/tester",
            },
            clear=False,
        ):
            self.assertEqual(
                provisioner.cache_root(self.workspace), Path("/shared/pinned")
            )
        with mock.patch.dict(
            os.environ,
            {
                "NEOMACS_PINNED_FIXTURE_CACHE": "",
                "XDG_CACHE_HOME": "/xdg",
                "HOME": "/home/tester",
            },
            clear=False,
        ):
            self.assertEqual(
                provisioner.cache_root(self.workspace),
                Path("/xdg/neomacs/pinned-fixtures"),
            )
        with mock.patch.dict(
            os.environ,
            {
                "NEOMACS_PINNED_FIXTURE_CACHE": "",
                "XDG_CACHE_HOME": "",
                "HOME": "/home/tester",
            },
            clear=False,
        ):
            self.assertEqual(
                provisioner.cache_root(self.workspace),
                Path("/home/tester/.cache/neomacs/pinned-fixtures"),
            )
        with mock.patch.dict(
            os.environ,
            {
                "NEOMACS_PINNED_FIXTURE_CACHE": "",
                "XDG_CACHE_HOME": "relative/xdg",
                "HOME": "/home/tester",
            },
            clear=False,
        ):
            self.assertEqual(
                provisioner.cache_root(self.workspace),
                Path("/home/tester/.cache/neomacs/pinned-fixtures"),
            )
        with mock.patch.dict(
            os.environ,
            {
                "NEOMACS_PINNED_FIXTURE_CACHE": "",
                "XDG_CACHE_HOME": "relative/xdg",
                "HOME": "",
            },
            clear=False,
        ):
            self.assertEqual(
                provisioner.cache_root(self.workspace),
                self.workspace / "tmp/pinned-fixtures",
            )
        self.assertEqual(
            provisioner.cache_root(self.workspace),
            self.workspace / "tmp/pinned-fixtures",
        )

    def test_fresh_publish_renames_staging_directory_atomically_and_cleans_up_on_error(
        self,
    ):
        real_rename = provisioner.os.rename

        def observe(source, target):
            self.assertEqual(Path(source).parent, self.cache)
            self.assertTrue(Path(source).name.startswith(".stage-"))
            self.assertEqual(Path(target), self.destination.parent)
            self.assertFalse(Path(target).exists())
            self.assertEqual((Path(source) / self.pin.name).read_bytes(), self.data)
            real_rename(source, target)

        with mock.patch.object(
            provisioner.os, "rename", side_effect=observe
        ) as rename:
            self.assertEqual(
                provisioner.prefetch(
                    self.workspace, self.pin, mock.Mock(return_value=self.data)
                ),
                self.destination,
            )
        rename.assert_called_once()
        self.assertEqual(self.cache_entries(), [self.destination.parent])

        # A rename failure on a fresh entry cleans up the staging directory.
        second_data = b"second pinned image"
        second_pin = provisioner.Pin(
            self.pin.name,
            "2" * 40,
            "https://fixtures.invalid/" + "2" * 40 + "/image.xpm",
            hashlib.sha256(second_data).hexdigest(),
        )
        with mock.patch.object(
            provisioner.os, "rename", side_effect=OSError("rename refused")
        ):
            with self.assertRaisesRegex(OSError, "rename refused"):
                provisioner.prefetch(
                    self.workspace, second_pin, mock.Mock(return_value=second_data)
                )
        self.assertEqual(self.cache_entries(), [self.destination.parent])

    def test_rename_collision_falls_back_to_atomic_file_replace(self):
        real_replace = provisioner.os.replace

        def simulate_concurrent_dir_creation(source, target):
            Path(target).mkdir(parents=True, exist_ok=True)
            raise PermissionError(errno.EACCES, "directory already created")

        with (
            mock.patch.object(
                provisioner.os, "rename", side_effect=simulate_concurrent_dir_creation
            ) as rename,
            mock.patch.object(
                provisioner.os, "replace", side_effect=real_replace
            ) as replace,
        ):
            result = provisioner.prefetch(
                self.workspace, self.pin, mock.Mock(return_value=self.data)
            )
        self.assertEqual(result, self.destination)
        self.assertEqual(self.destination.read_bytes(), self.data)
        rename.assert_called_once()
        replace.assert_called_once()
        self.assertEqual(self.cache_entries(), [self.destination.parent])
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_lock_rechecks_entry_populated_while_waiting(self):
        real_pin_lock = provisioner.pin_lock

        @contextlib.contextmanager
        def populate_while_waiting(root, sha256):
            with real_pin_lock(root, sha256):
                self.seed(self.data)
                yield

        fetch = mock.Mock(
            side_effect=AssertionError("re-check under lock must skip fetch")
        )
        with mock.patch.object(
            provisioner, "pin_lock", side_effect=populate_while_waiting
        ):
            self.assertEqual(
                provisioner.prefetch(self.workspace, self.pin, fetch), self.destination
            )
        fetch.assert_not_called()
        self.assertTrue((self.cache / f".{self.pin.sha256}.lock").is_file())

    def test_stray_regular_file_at_hash_path_is_replaced_cleanly(self):
        self.cache.mkdir(parents=True, exist_ok=True)
        self.destination.parent.write_bytes(b"stray regular file")
        self.assertTrue(self.destination.parent.is_file())
        result = provisioner.prefetch(
            self.workspace, self.pin, mock.Mock(return_value=self.data)
        )
        self.assertEqual(result, self.destination)
        self.assertTrue(self.destination.parent.is_dir())
        self.assertEqual(self.destination.read_bytes(), self.data)
        self.assertEqual(self.cache_entries(), [self.destination.parent])

    def test_published_hash_directory_inherits_umask_instead_of_0700(self):
        if os.name != "posix":
            return
        self.cache.mkdir(parents=True, exist_ok=True)
        reference = self.cache / "umask-reference"
        os.mkdir(reference, 0o777)
        expected_mode = reference.stat().st_mode & 0o777
        reference.rmdir()

        provisioner.prefetch(
            self.workspace, self.pin, mock.Mock(return_value=self.data)
        )
        actual_mode = self.destination.parent.stat().st_mode & 0o777
        self.assertEqual(actual_mode, expected_mode)

    def test_stray_symlinks_are_replaced_without_touching_symlink_target(self):
        if os.name != "posix":
            return
        self.cache.mkdir(parents=True, exist_ok=True)
        external = self.workspace / "external-target"
        external.mkdir()
        (external / "keep.txt").write_bytes(b"do not touch")

        os.symlink(external, self.destination.parent)
        result = provisioner.prefetch(
            self.workspace, self.pin, mock.Mock(return_value=self.data)
        )
        self.assertEqual(result, self.destination)
        self.assertTrue(provisioner.is_real_dir(self.destination.parent))
        self.assertEqual(self.destination.read_bytes(), self.data)
        self.assertEqual((external / "keep.txt").read_bytes(), b"do not touch")
        self.assertFalse((external / self.pin.name).exists())

        second_data = b"dangling symlink replacement"
        second_pin = provisioner.Pin(
            self.pin.name,
            "2" * 40,
            "https://fixtures.invalid/" + "2" * 40 + "/image.xpm",
            hashlib.sha256(second_data).hexdigest(),
        )
        dangling = self.cache / second_pin.sha256
        os.symlink(self.workspace / "does-not-exist", dangling)
        result_b = provisioner.prefetch(
            self.workspace, second_pin, mock.Mock(return_value=second_data)
        )
        self.assertTrue(provisioner.is_real_dir(dangling))
        self.assertEqual(result_b.read_bytes(), second_data)

    def test_post_rename_retry_unlinks_raced_symlink_without_following_it(self):
        if os.name != "posix":
            return
        external = self.workspace / "external-target"
        external.mkdir()
        (external / "keep.txt").write_bytes(b"untouched")

        real_rename = provisioner.os.rename
        attempts = []

        def race_then_rename(source, target):
            attempts.append((Path(source), Path(target)))
            if len(attempts) == 1:
                os.symlink(external, target)
                raise OSError(errno.ENOTDIR, "raced symlink-to-dir")
            real_rename(source, target)

        with (
            mock.patch.object(provisioner.os, "rename", side_effect=race_then_rename),
            mock.patch.object(
                provisioner.os,
                "replace",
                side_effect=AssertionError("must not follow raced symlink"),
            ),
        ):
            result = provisioner.prefetch(
                self.workspace, self.pin, mock.Mock(return_value=self.data)
            )
        self.assertEqual(result, self.destination)
        self.assertEqual(len(attempts), 2)
        self.assertTrue(provisioner.is_real_dir(self.destination.parent))
        self.assertEqual(self.destination.read_bytes(), self.data)
        self.assertEqual((external / "keep.txt").read_bytes(), b"untouched")
        self.assertFalse((external / self.pin.name).exists())
        self.assertEqual(self.cache_entries(), [self.destination.parent])

    def test_read_path_refuses_symlinks_even_with_matching_bytes_or_subdir_entry(self):
        if os.name != "posix":
            return
        self.cache.mkdir(parents=True, exist_ok=True)
        external = self.workspace / "external-target"
        external.mkdir()

        # Case 1: <cache>/<sha256> -> external/ where external/<name> holds
        # exact matching bytes. entry_matches must return False and prefetch
        # must fetch and replace the symlink with a real directory + real file.
        external_match = external / self.pin.name
        external_match.write_bytes(self.data)
        os.symlink(external, self.destination.parent)
        self.assertFalse(provisioner.entry_matches(self.destination, self.pin.sha256))
        fetch = mock.Mock(return_value=self.data)
        result = provisioner.prefetch(self.workspace, self.pin, fetch)
        fetch.assert_called_once_with(self.pin.url)
        self.assertEqual(result, self.destination)
        self.assertTrue(provisioner.is_real_dir(self.destination.parent))
        self.assertTrue(provisioner.is_real_file(self.destination))
        self.assertEqual(external_match.read_bytes(), self.data)

        # Case 2: <cache>/<sha_b> -> external_sub/ where external_sub/<name> is
        # a subdirectory. entry_matches must return False (not raise
        # IsADirectoryError) and prefetch must replace the symlink cleanly.
        data_b = b"fixture replacing symlink-to-subdir-entry"
        pin_b = provisioner.Pin(
            self.pin.name,
            "2" * 40,
            "https://fixtures.invalid/" + "2" * 40 + "/image.xpm",
            hashlib.sha256(data_b).hexdigest(),
        )
        external_sub = self.workspace / "external-sub"
        (external_sub / pin_b.name).mkdir(parents=True)
        dest_b = self.cache / pin_b.sha256 / pin_b.name
        os.symlink(external_sub, dest_b.parent)
        self.assertFalse(provisioner.entry_matches(dest_b, pin_b.sha256))
        result_b = provisioner.prefetch(
            self.workspace, pin_b, mock.Mock(return_value=data_b)
        )
        self.assertEqual(result_b, dest_b)
        self.assertTrue(provisioner.is_real_dir(dest_b.parent))
        self.assertTrue(provisioner.is_real_file(dest_b))
        self.assertTrue((external_sub / pin_b.name).is_dir())

        # Case 3: <cache>/<sha_c> is a real dir, but <cache>/<sha_c>/<name> is a
        # symlink pointing to an external file with matching bytes.
        data_c = b"symlinked file entry payload"
        pin_c = provisioner.Pin(
            self.pin.name,
            "3" * 40,
            "https://fixtures.invalid/" + "3" * 40 + "/image.xpm",
            hashlib.sha256(data_c).hexdigest(),
        )
        external_c = external / "matching-c.xpm"
        external_c.write_bytes(data_c)
        dest_c = self.cache / pin_c.sha256 / pin_c.name
        dest_c.parent.mkdir(parents=True)
        os.symlink(external_c, dest_c)
        self.assertFalse(provisioner.entry_matches(dest_c, pin_c.sha256))
        fetch_c = mock.Mock(return_value=data_c)
        result_c = provisioner.prefetch(self.workspace, pin_c, fetch_c)
        fetch_c.assert_called_once_with(pin_c.url)
        self.assertEqual(result_c, dest_c)
        self.assertTrue(provisioner.is_real_file(dest_c))
        self.assertEqual(external_c.read_bytes(), data_c)

    def test_remove_stray_non_dir_uses_rmdir_fallback_for_windows_dir_symlink(self):
        fake_lstat = mock.Mock(st_mode=provisioner.stat.S_IFLNK | 0o777)
        target = self.cache / self.pin.sha256
        with (
            mock.patch.object(provisioner.os, "name", "nt"),
            mock.patch.object(provisioner.os, "lstat", return_value=fake_lstat),
            mock.patch.object(
                provisioner.os, "unlink", side_effect=PermissionError(errno.EACCES, "denied")
            ) as unlink,
            mock.patch.object(provisioner.os, "rmdir") as rmdir,
        ):
            self.assertTrue(provisioner.remove_stray_non_dir(target))
        unlink.assert_called_once_with(target)
        rmdir.assert_called_once_with(target)

    def test_remove_stray_non_dir_reraises_permission_error_for_windows_regular_file(
        self,
    ):
        fake_lstat = mock.Mock(st_mode=provisioner.stat.S_IFREG | 0o644)
        target = self.cache / self.pin.sha256
        with (
            mock.patch.object(provisioner.os, "name", "nt"),
            mock.patch.object(provisioner.os, "lstat", return_value=fake_lstat),
            mock.patch.object(
                provisioner.os,
                "unlink",
                side_effect=PermissionError(errno.EACCES, "denied"),
            ) as unlink,
            mock.patch.object(provisioner.os, "rmdir") as rmdir,
        ):
            with self.assertRaises(PermissionError):
                provisioner.remove_stray_non_dir(target)
        unlink.assert_called_once_with(target)
        rmdir.assert_not_called()

    def test_single_lstat_helpers_never_call_stat(self):
        self.seed(self.data)
        stray = self.cache / ("0" * 64)
        stray.write_bytes(b"stray")
        with mock.patch.object(
            provisioner.os,
            "stat",
            side_effect=AssertionError("lstat helpers must never call os.stat"),
        ):
            self.assertTrue(provisioner.is_real_dir(self.destination.parent))
            self.assertTrue(provisioner.is_real_file(self.destination))
            self.assertTrue(provisioner.entry_matches(self.destination, self.pin.sha256))
            self.assertTrue(provisioner.remove_stray_non_dir(stray))
            self.assertFalse(provisioner.is_real_dir(stray))

    def test_entry_matches_treats_unsearchable_hash_dir_as_miss(self):
        if os.name != "posix" or os.geteuid() == 0:
            return
        self.seed(self.data)
        os.chmod(self.destination.parent, 0o000)
        try:
            self.assertFalse(
                provisioner.entry_matches(self.destination, self.pin.sha256)
            )
        finally:
            os.chmod(self.destination.parent, 0o755)

    def test_distinct_revisions_for_same_filename_coexist_in_shared_cache(self):
        rev_b_data = b"revision b image bytes"
        pin_b = provisioner.Pin(
            self.pin.name,
            "2" * 40,
            "https://fixtures.invalid/" + "2" * 40 + "/image.xpm",
            hashlib.sha256(rev_b_data).hexdigest(),
        )
        dest_a = provisioner.prefetch(
            self.workspace, self.pin, mock.Mock(return_value=self.data)
        )
        dest_b = provisioner.prefetch(
            self.workspace, pin_b, mock.Mock(return_value=rev_b_data)
        )
        self.assertNotEqual(dest_a, dest_b)
        self.assertEqual(dest_a.read_bytes(), self.data)
        self.assertEqual(dest_b.read_bytes(), rev_b_data)

    def test_two_worktrees_share_hash_keyed_entry_without_refetch(self):
        wt_a = self.workspace / "wt-a"
        wt_b = self.workspace / "wt-b"
        shared_xdg = self.workspace / "shared-xdg"
        for wt in (wt_a, wt_b):
            pin_file = wt / provisioner.PIN_SOURCE
            pin_file.parent.mkdir(parents=True)
            pin_file.write_text(self.source)

        expected_shared = (
            shared_xdg / "neomacs/pinned-fixtures" / self.pin.sha256 / self.pin.name
        )
        with mock.patch.dict(
            os.environ, {"XDG_CACHE_HOME": str(shared_xdg)}, clear=False
        ):
            with (
                mock.patch.object(
                    provisioner, "urlopen", return_value=io.BytesIO(self.data)
                ) as opened,
                contextlib.redirect_stdout(io.StringIO()) as out_a,
            ):
                self.assertEqual(provisioner.main(["--workspace", str(wt_a)]), 0)
            opened.assert_called_once()
            self.assertIn(str(expected_shared), out_a.getvalue())

            # Second worktree hits the exact same entry with urlopen forbidden.
            with contextlib.redirect_stdout(io.StringIO()) as out_b:
                self.assertEqual(provisioner.main(["--workspace", str(wt_b)]), 0)
            self.assertIn(str(expected_shared), out_b.getvalue())
            self.assertFalse((wt_a / "tmp").exists())
            self.assertFalse((wt_b / "tmp").exists())

    def test_display_archive_prepares_live_remap_before_nextest(self):
        workflow = (WORKSPACE / ".github/workflows/tests-unit.yml").read_text()
        display = workflow.split("  linux-display:", 1)[1].split("  linux-tooling:", 1)[0]
        preparation = 'python3 scripts/ci/prefetch-image-fixtures.py --workspace "$GITHUB_WORKSPACE"'
        self.assertLess(
            display.index(preparation), display.index("- name: Run display stack tests")
        )
        self.assertIn('--workspace-remap "$GITHUB_WORKSPACE"', display)
        self.assertIn('--extract-to "$TMPDIR/nextest"', display)


if __name__ == "__main__":
    unittest.main()
