"""Hermetic contracts for the unified neomacs-test-fonts CI cache provisioner."""

import gzip
import hashlib
import importlib.util
import io
import os
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock
from urllib.error import HTTPError, URLError

WORKSPACE = Path(__file__).resolve().parents[3]
SCRIPT = WORKSPACE / "scripts/ci/prefetch-font-fixtures.py"
SPEC = importlib.util.spec_from_file_location("prefetch_font_fixtures", SCRIPT)
provisioner = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = provisioner
SPEC.loader.exec_module(provisioner)

# Key pinned hashes cross-checked against crates/neomacs-test-fonts/src/lib.rs.
ARABIC_SHA = "63111b5b2e074dd48cc67692e0a2726d86ee94c1c37fe8598257b7b4e87e869e"
MPLUS_THIN_SHA = "730c24ad92d46ef913d92dd2ffcd41a535609604b8213d8326292d2664ffd107"
DESKTOP_SHA = {
    "UbuntuMono[wght].ttf": "fbf1e748836994f730e602f7dcf2525564d6d78aa336080cbb73af909d0e08ee",
    "UbuntuMono-Italic[wght].ttf": "4148a3a8e6a702da461992047bcc07179f1eed12a3020384be754d015240678a",
    "Ubuntu[wdth,wght].ttf": "28c4c189a44803b1986fd16074187034dc6d94ad35f5e87de13dd0e786b70b73",
    "Ubuntu-Italic[wdth,wght].ttf": "f5689f6ae7f16f7ede2012702abd605ac1afa03c950713523b9953d600937975",
    "DejaVuSansMono.ttf": "b4a6c3e4faab8773f4ff761d56451646409f29abedd68f05d38c2df667d3c582",
    "DejaVuSansMono-Bold.ttf": "bce60f1b4421acd9ea51ba6623d7024ecbe6817a953e3654df62a5e6bdf8f769",
    "DejaVuSans.ttf": "7da195a74c55bef988d0d48f9508bd5d849425c1770dba5d7bfc6ce9ed848954",
    "DejaVuSans-Bold.ttf": "e6476c1b80502924294eed40894c5b18e06c181444ca953e5334262df9c27724",
}


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def gzip_tar(members: dict[str, bytes]) -> bytes:
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w:gz") as archive:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return stream.getvalue()


def zip_bytes(members: dict[str, bytes]) -> bytes:
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        for name, data in members.items():
            archive.writestr(name, data)
    return stream.getvalue()


def synthetic_manifest():
    direct_bytes = b"direct-font-bytes"
    tar_member_a = b"tar-face-a"
    tar_member_b = b"tar-face-b"
    pcf_bytes = b"spleen-pcf-payload"
    tar_payload = gzip_tar(
        {
            "pkg/face-a.ttf": tar_member_a,
            "pkg/face-b.ttf": tar_member_b,
            "pkg/spleen.pcf": pcf_bytes,
        }
    )
    zip_member = b"zip-face-c"
    zip_payload = zip_bytes({"ttf/face-c.ttf": zip_member})
    manifest = provisioner.FontPinManifest(
        single_files=(
            provisioner.SingleFilePin(
                cache_rel="direct.ttf",
                url="https://fonts.example/direct.ttf",
                sha256=digest(direct_bytes),
                limit=1024,
            ),
        ),
        archives=(
            provisioner.ArchivePin(
                label="tar-pack",
                url="https://fonts.example/pack.tar.gz",
                sha256=digest(tar_payload),
                kind="tar.gz",
                limit=4096,
                members=(
                    provisioner.ArchiveMemberPin(
                        member_path="pkg/face-a.ttf",
                        cache_rel="desktop-fonts/face-a.ttf",
                        sha256=digest(tar_member_a),
                    ),
                    provisioner.ArchiveMemberPin(
                        member_path="pkg/face-b.ttf",
                        cache_rel="desktop-fonts/face-b.ttf",
                        sha256=digest(tar_member_b),
                    ),
                    provisioner.ArchiveMemberPin(
                        member_path="pkg/spleen.pcf",
                        cache_rel="spleen/spleen.pcf",
                        sha256=digest(pcf_bytes),
                    ),
                ),
                gzip_copy=("spleen/spleen.pcf", "spleen/spleen.pcf.gz"),
            ),
            provisioner.ArchivePin(
                label="zip-pack",
                url="https://fonts.example/pack.zip",
                sha256=digest(zip_payload),
                kind="zip",
                limit=4096,
                members=(
                    provisioner.ArchiveMemberPin(
                        member_path="ttf/face-c.ttf",
                        cache_rel="desktop-fonts/face-c.ttf",
                        sha256=digest(zip_member),
                    ),
                ),
            ),
        ),
    )
    return manifest, {
        "https://fonts.example/direct.ttf": direct_bytes,
        "https://fonts.example/pack.tar.gz": tar_payload,
        "https://fonts.example/pack.zip": zip_payload,
    }


class FontFixtureProvisionerTests(unittest.TestCase):
    def test_real_workspace_manifest_covers_all_pinned_fixtures(self):
        manifest = provisioner.load_manifest(WORKSPACE)
        files = dict(manifest.output_files())
        self.assertGreaterEqual(len(files), 60)
        self.assertEqual(files["NotoSansArabic-variable.ttf"], ARABIC_SHA)
        self.assertEqual(files["MPLUS1Code-Thin.ttf"], MPLUS_THIN_SHA)
        for name, expected in DESKTOP_SHA.items():
            self.assertEqual(files[f"desktop-fonts/{name}"], expected)
        # Representative entries from both lib.rs and layout_fonts.rs.
        for rel in (
            "spleen-2.2.0/spleen-8x16.bdf",
            "spleen-2.2.0/spleen-8x16.otb",
            "spleen-2.2.0/spleen-8x16.pcf",
            "spleen-2.2.0/spleen-8x16.woff",
            "w3c-roundtrip-collection-order-001.woff2",
            "noto-color-emoji-2.051.ttf",
            "noto-color-emoji-colrv1.ttf",
            "nabla.ttf",
            "NotoSansCJK-VF-2.004.otf.ttc",
            "lxgw-wenkai-nerd-1.522/LXGWWenKaiNerdFont-Regular.ttf",
            "dejavu-2.37.zip-DejaVuSansMono.ttf",
            "ubuntu-0.83.zip-UbuntuMono-R.ttf",
            "PkgTTF-Iosevka-33.2.9.zip-Iosevka-Regular.ttf",
            "JetBrainsMono-Regular-2.304.otf",
            "JetBrainsMonoNerdFont-Regular-3.4.0.ttf",
            "SymbolsNerdFontMono-Regular-3.4.0.ttf",
            "Hack-Regular-3.003.ttf",
            "PlemolJPConsoleNF-Regular-v3.1.0.ttf",
            "FreeSerif-20120503.ttf",
        ):
            self.assertIn(rel, files, f"missing expected pinned fixture {rel}")
        # Derived gzip copy of spleen PCF must also be registered.
        self.assertTrue(
            any(
                archive.gzip_copy
                == ("spleen-2.2.0/spleen-8x16.pcf", "spleen-2.2.0/spleen-8x16.pcf.gz")
                for archive in manifest.archives
            )
        )
        key = manifest.cache_key()
        self.assertEqual(len(key), 64)
        self.assertEqual(key, manifest.cache_key())

    def test_partial_cache_fetches_only_missing_entries_and_creates_gzip_copy(self):
        manifest, payloads = synthetic_manifest()
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        cache = root / "cache"
        os.environ["NEOMACS_FONT_FIXTURE_CACHE"] = str(cache)
        self.addCleanup(os.environ.pop, "NEOMACS_FONT_FIXTURE_CACHE", None)

        # Pre-populate the direct file and the zip member, leaving tar-pack incomplete.
        cache.mkdir(parents=True)
        (cache / "direct.ttf").write_bytes(payloads["https://fonts.example/direct.ttf"])
        (cache / "desktop-fonts").mkdir(parents=True)
        (cache / "desktop-fonts/face-c.ttf").write_bytes(b"zip-face-c")
        (cache / "desktop-fonts/face-a.ttf").write_bytes(b"tar-face-a")
        # face-b.ttf and spleen.pcf are missing.
        self.assertFalse(provisioner.all_match(cache, manifest))

        calls = []

        def fetch(url):
            calls.append(url)
            return payloads[url]

        provisioner.provision(root, manifest, fetch=fetch, retry_backoff=(), sleep=lambda _: None)
        # Only the missing tar.gz archive should be downloaded.
        self.assertEqual(calls, ["https://fonts.example/pack.tar.gz"])
        self.assertTrue(provisioner.all_match(cache, manifest))
        gz_path = cache / "spleen/spleen.pcf.gz"
        self.assertTrue(gz_path.is_file())
        self.assertEqual(gzip.decompress(gz_path.read_bytes()), b"spleen-pcf-payload")

        # Subsequent run must perform zero downloads.
        def fail_fetch(_url):
            raise AssertionError("complete cache must not download")

        provisioner.provision(root, manifest, fetch=fail_fetch)

    def test_transient_fetch_errors_retry_and_404_fails_immediately(self):
        url = "https://fonts.example/font.ttf"
        sleeps = []

        class Response:
            def read(self, _limit):
                return b"font-bytes"

            def __enter__(self):
                return self

            def __exit__(self, *_args):
                return False

        attempts = [0]

        def flaky_urlopen(request, timeout=None):
            attempts[0] += 1
            if attempts[0] == 1:
                raise HTTPError(url, 503, "Service Unavailable", hdrs=None, fp=None)
            if attempts[0] == 2:
                raise URLError("reset by peer")
            return Response()

        with mock.patch.object(provisioner, "urlopen", flaky_urlopen):
            data = provisioner.fetch_bytes(
                url,
                64,
                retry_backoff=(1.0, 2.0),
                sleep=sleeps.append,
            )
        self.assertEqual(data, b"font-bytes")
        self.assertEqual(attempts[0], 3)
        self.assertEqual(sleeps, [1.0, 2.0])

        # HTTP 404 is non-retryable and names the URL + status.
        sleeps.clear()
        with mock.patch.object(
            provisioner,
            "urlopen",
            side_effect=HTTPError(url, 404, "Not Found", hdrs=None, fp=None),
        ):
            with self.assertRaises(provisioner.PinError) as caught:
                provisioner.fetch_bytes(
                    url,
                    64,
                    retry_backoff=(1.0, 2.0),
                    sleep=sleeps.append,
                )
        self.assertEqual(sleeps, [])
        self.assertIn(f"url={url}", str(caught.exception))
        self.assertIn("404", str(caught.exception))

    def test_fetch_sends_non_urllib_user_agent(self):
        seen = []

        class Response:
            def read(self, _limit):
                return b"font"

            def __enter__(self):
                return self

            def __exit__(self, *_args):
                return False

        def urlopen(request, timeout=None):
            seen.append((request, timeout))
            return Response()

        with mock.patch.object(provisioner, "urlopen", urlopen):
            data = provisioner.fetch_bytes(
                "https://example.invalid/font.tar.gz",
                64,
                retry_backoff=(),
                sleep=lambda _: None,
            )
        self.assertEqual(data, b"font")
        agent = seen[0][0].get_header("User-agent")
        self.assertEqual(agent, "neomacs-font-fixtures")
        self.assertNotIn("Python-urllib", agent)

    def test_verify_only_fails_closed_on_missing_cache(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        cache = Path(temporary.name) / "empty-cache"
        os.environ["NEOMACS_FONT_FIXTURE_CACHE"] = str(cache)
        self.addCleanup(os.environ.pop, "NEOMACS_FONT_FIXTURE_CACHE", None)
        rc = provisioner.main(["--workspace", str(WORKSPACE), "--verify-only"])
        self.assertEqual(rc, 1)

    def test_archive_fallback_mirror_used_when_primary_fails(self):
        member_bytes = b"freefont-serif-bytes"
        archive_bytes = zip_bytes({"freefont-20120503/FreeSerif.ttf": member_bytes})
        manifest = provisioner.FontPinManifest(
            single_files=(),
            archives=(
                provisioner.ArchivePin(
                    kind="zip",
                    label="freefont-ttf-20120503",
                    url="https://ftpmirror.gnu.org/gnu/freefont/freefont-ttf-20120503.zip",
                    sha256=digest(archive_bytes),
                    limit=4096,
                    members=(
                        provisioner.ArchiveMemberPin(
                            member_path="freefont-20120503/FreeSerif.ttf",
                            cache_rel="FreeSerif-20120503.ttf",
                            sha256=digest(member_bytes),
                        ),
                    ),
                    fallback_urls=(
                        "https://ftp.gnu.org/gnu/freefont/freefont-ttf-20120503.zip",
                    ),
                ),
            ),
        )
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        cache = root / "cache"
        os.environ["NEOMACS_FONT_FIXTURE_CACHE"] = str(cache)
        self.addCleanup(os.environ.pop, "NEOMACS_FONT_FIXTURE_CACHE", None)
        calls = []

        def fetch(url):
            calls.append(url)
            if "ftpmirror.gnu.org" in url:
                raise provisioner.PinError(f"primary mirror down: url={url}")
            return archive_bytes

        provisioner.provision(root, manifest, fetch=fetch, retry_backoff=(), sleep=lambda _: None)
        self.assertEqual(
            calls,
            [
                "https://ftpmirror.gnu.org/gnu/freefont/freefont-ttf-20120503.zip",
                "https://ftp.gnu.org/gnu/freefont/freefont-ttf-20120503.zip",
            ],
        )
        self.assertTrue(provisioner.all_match(cache, manifest))

        # Real workspace manifest must wire both ftpmirror.gnu.org and ftp.gnu.org.
        real = provisioner.load_manifest(WORKSPACE)
        freefont = [a for a in real.archives if a.label == "freefont-ttf-20120503"]
        self.assertEqual(len(freefont), 1)
        self.assertIn("ftpmirror.gnu.org", freefont[0].url)
        self.assertTrue(any("ftp.gnu.org" in u for u in freefont[0].fallback_urls))

    def test_composite_action_and_workflows_wire_offline_font_cache(self):
        action = (WORKSPACE / ".github/actions/setup-font-fixtures/action.yml").read_text()
        self.assertIn("scripts/ci/prefetch-font-fixtures.py --workspace", action)
        self.assertIn("actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9", action)
        self.assertIn("NEOMACS_FONT_FIXTURE_CACHE=", action)
        self.assertIn("NEOMACS_FONT_FIXTURE_OFFLINE=1", action)

        test_suite = (WORKSPACE / ".github/workflows/test-suite.yml").read_text()
        self.assertIn("\n          - neomacs-display-tests\n", test_suite)
        display = test_suite.split("  neomacs-display-tests:", 1)[1].split(
            "  neomacs-prefix-face-tui-parity:", 1
        )[0]
        self.assertLess(
            display.index("uses: ./.github/actions/setup-font-fixtures"),
            display.index("- name: Run display stack tests"),
        )
        gui = test_suite.split("  neomacs-gui-tests:", 1)[1].split(
            "  neomacs-tui-tests:", 1
        )[0] if "  neomacs-tui-tests:" in test_suite.split("  neomacs-gui-tests:", 1)[1] else test_suite.split("  neomacs-gui-tests:", 1)[1]
        self.assertLess(
            gui.index("uses: ./.github/actions/setup-font-fixtures"),
            gui.index("- name: Run real GUI tests"),
        )
        melpa = test_suite.split("  neomacs-melpa-tests:", 1)[1].split(
            "  neomacs-display-tests:", 1
        )[0]
        self.assertLess(
            melpa.index("uses: ./.github/actions/setup-font-fixtures"),
            melpa.index("- name: Run deterministic package ecosystem compatibility tests"),
        )
        self.assertIn(
            "github.event.inputs.job == 'neomacs-display-tests'",
            test_suite.split("  neomacs-test-runtime:", 1)[1].split("  neomacs-display-tests:", 1)[0],
        )
        archive = test_suite.split("  neomacs-workspace-test-archive:", 1)[1].split(
            "  neomacs-test-runtime:", 1
        )[0]
        self.assertIn("github.event.inputs.job == 'neomacs-display-tests'", archive)

        build_gate = (WORKSPACE / ".github/workflows/build-gate.yml").read_text()
        self.assertLess(
            build_gate.index("uses: ./.github/actions/setup-font-fixtures"),
            build_gate.index("- name: Test CoreText Thin-only font matching"),
        )

        gui_macos = (WORKSPACE / ".github/workflows/gui-tests-macos.yml").read_text()
        self.assertLess(
            gui_macos.index("uses: ./.github/actions/setup-font-fixtures"),
            gui_macos.index("- name: Run the scenario-tier GUI tests"),
        )

        linux_wf = (WORKSPACE / ".github/workflows/linux.yml").read_text()
        self.assertLess(
            linux_wf.index("uses: ./.github/actions/setup-font-fixtures"),
            linux_wf.index("- name: Run melpa package tests for neomacs"),
        )


if __name__ == "__main__":
    unittest.main()
