#!/usr/bin/env python3
"""Materialize every pinned neomacs-test-fonts asset without compiling Rust.

Reads all URLs, archive SHA-256s, member paths, and per-file SHA-256s directly
from `crates/neomacs-test-fonts/src/lib.rs` and `layout_fonts.rs`, writing the
exact cache paths that `neomacs-test-fonts` expects under
`NEOMACS_FONT_FIXTURE_CACHE` (or XDG / HOME / workspace `tmp/font-fixtures`).

- `--print-cache-key` prints a deterministic 64-hex SHA-256 over every pinned
  output path and its expected SHA-256, so GitHub Actions `actions/cache`
  rolls automatically whenever any font pin changes.
- Already-cached files whose SHA-256 matches are left untouched; only missing
  or mismatched outputs trigger downloads (deduplicated per archive URL).
- Transient network/HTTP errors (5xx, 408, 429, timeouts, resets, incomplete
  reads) are retried with exponential backoff. Permanent 4xx errors and hash
  mismatches fail closed immediately.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import gzip
import hashlib
from http.client import IncompleteRead, RemoteDisconnected
import io
import os
from pathlib import Path
import re
import socket
import sys
import tarfile
import tempfile
import time
from typing import Callable
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
import zipfile

LIB_SOURCE = Path("crates/neomacs-test-fonts/src/lib.rs")
LAYOUT_SOURCE = Path("crates/neomacs-test-fonts/src/layout_fonts.rs")

DEFAULT_FILE_LIMIT = 32 * 1024 * 1024
DEFAULT_ARCHIVE_LIMIT = 256 * 1024 * 1024
IO_TIMEOUT_SECONDS = 60
RETRY_BACKOFF_SECONDS = (2, 5, 15, 30)
# archive.ubuntu.com answers 403 to urllib's default User-Agent
# ("Python-urllib/x.y") and 200 to any other agent.
USER_AGENT = "neomacs-font-fixtures"

SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
STRING_CONST_RE = re.compile(
    r"""\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&str\s*=\s*"([^"\\\r\n]*)"\s*;""",
    re.DOTALL,
)
PAIR_ARRAY_RE = re.compile(
    r"""\bconst\s+(UBUNTU_FONTS|DEJAVU_FONTS)\s*:\s*\[\(\s*&str\s*,\s*&str\s*\)\s*;\s*4\]\s*=\s*\[(.*?)\]\s*;""",
    re.DOTALL,
)
PAIR_RE = re.compile(r"""\(\s*"([^"\\\r\n]*)"\s*,\s*"([0-9a-f]{64})"\s*,?\s*\)""")
ARCHIVED_FONTS_BLOCK_RE = re.compile(
    r"""\bconst\s+ARCHIVED_FONTS\s*:\s*\[ArchivedFont\s*;\s*\d+\]\s*=\s*\[(.*?)\]\s*;""",
    re.DOTALL,
)
ARCHIVED_FONT_RE = re.compile(
    r"""ArchivedFont\s*\{\s*name:\s*"([^"\\\r\n]+)"\s*,\s*sha256:\s*"([0-9a-f]{64})"\s*,?\s*\}""",
    re.DOTALL,
)
PREPARE_PINNED_FILE_RE = re.compile(
    r"""prepare_pinned_file\s*\(\s*"([^"\\\r\n]+)"\s*,\s*"([^"\\\r\n]+)"\s*,\s*"([0-9a-f]{64})"\s*,?\s*\)""",
    re.DOTALL,
)
PINNED_ZIP_FN_RE = re.compile(
    r"""pub\s+fn\s+[a-z0-9_]+\s*\(\)\s*->\s*&'static\s+\w+\s*\{(.*?)\n\}""",
    re.DOTALL,
)
PINNED_ZIP_CONST_RE = re.compile(
    r"""const\s+ARCHIVE\s*:\s*PinnedZip\s*=\s*PinnedZip\s*\{\s*"""
    r"""name:\s*"([^"\\\r\n]+)"\s*,\s*"""
    r"""url:\s*"([^"\\\r\n]+)"\s*,\s*"""
    r"""sha256:\s*"([0-9a-f]{64})"\s*,\s*"""
    r"""prefix:\s*"([^"\\\r\n]*)"\s*,\s*"""
    r"""download_limit:\s*ArchiveByteLimit\s*\(\s*(\d+)\s*\*\s*1024\s*\*\s*1024\s*\)\s*,?\s*\}""",
    re.DOTALL,
)
PLEMOL_BLOCK_RE = re.compile(
    r"""fn\s+prepare_plemol_jp_in\b(.*?)\n\}""",
    re.DOTALL,
)
FREE_SERIF_BLOCK_RE = re.compile(
    r"""pub\(crate\)\s+fn\s+prepare_free_serif_in\b(.*?)\n\}""",
    re.DOTALL,
)
PLEMOL_PINNED_CALL_RE = re.compile(
    r"""pinned_file_with_limit\s*\(\s*"([^"\\\r\n]+)"\s*,\s*"([^"\\\r\n]+)"\s*,\s*ZIP_SHA\s*,\s*(\d+)\s*\*\s*1024\s*\*\s*1024\s*,?\s*\)""",
    re.DOTALL,
)

LIB_SINGLE_FILE_PREFIXES = (
    "WOFF2_COLLECTION",
    "NOTO_COLOR_EMOJI",
    "NOTO_COLOR_EMOJI_COLRV1",
    "NABLA",
    "MPLUS_1_CODE_THIN",
    "NOTO_SANS_MONO_VARIABLE",
    "NOTO_SANS_ARABIC_VARIABLE",
    "NOTO_SERIF_VARIABLE",
    "NOTO_SANS_HEBREW_VARIABLE",
)


class PinError(ValueError):
    """The font pin source or a downloaded byte string does not match."""


@dataclass(frozen=True)
class SingleFilePin:
    cache_rel: str
    url: str
    sha256: str
    limit: int = DEFAULT_FILE_LIMIT


@dataclass(frozen=True)
class ArchiveMemberPin:
    member_path: str
    cache_rel: str
    sha256: str


@dataclass(frozen=True)
class ArchivePin:
    kind: str  # "tar.gz" or "zip"
    label: str
    url: str
    sha256: str
    limit: int
    members: tuple[ArchiveMemberPin, ...]
    gzip_copy: tuple[str, str] | None = None  # (source_cache_rel, gzip_cache_rel)
    fallback_urls: tuple[str, ...] = ()


@dataclass(frozen=True)
class FontPinManifest:
    single_files: tuple[SingleFilePin, ...]
    archives: tuple[ArchivePin, ...]

    def output_files(self) -> tuple[tuple[str, str], ...]:
        """All (cache_rel, sha256) pairs for SHA-verified font files."""
        items: list[tuple[str, str]] = [
            (pin.cache_rel, pin.sha256) for pin in self.single_files
        ]
        for archive in self.archives:
            for member in archive.members:
                items.append((member.cache_rel, member.sha256))
        return tuple(sorted(items))

    def cache_key(self) -> str:
        lines = "".join(f"{rel} {digest}\n" for rel, digest in self.output_files())
        return hashlib.sha256(lines.encode("utf-8")).hexdigest()


def strip_rust_comments(source: str) -> str:
    """Drop full-line // comments while preserving https:// inside string literals."""
    return "\n".join(
        line for line in source.splitlines() if not line.lstrip().startswith("//")
    )


def _validate_rel_path(rel: str, label: str) -> None:
    if not rel or rel.startswith("/") or "\\" in rel:
        raise PinError(f"{label}: invalid relative path {rel!r}")
    parts = Path(rel).parts
    if not parts or any(part in ("", ".", "..") for part in parts):
        raise PinError(f"{label}: unsafe relative path {rel!r}")


def _validate_sha(digest: str, label: str) -> None:
    if SHA256_RE.fullmatch(digest) is None:
        raise PinError(f"{label}: invalid SHA-256 {digest!r}")


def _validate_url(url: str, label: str) -> None:
    if not url.startswith("https://") or " " in url:
        raise PinError(f"{label}: must be an https URL without spaces, got {url!r}")


def _parse_top_level_consts(source: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for name, value in STRING_CONST_RE.findall(source):
        # Ignore function-local constants like ENTRY/FONT_NAME/FONT_SHA/ZIP_SHA
        # that are parsed from their dedicated function blocks below.
        if name in ("ENTRY", "FONT_NAME", "FONT_SHA", "ZIP_SHA"):
            continue
        if name in values:
            raise PinError(f"duplicate font pin const {name}")
        values[name] = value
    return values


def _require_const(consts: dict[str, str], name: str) -> str:
    if name not in consts:
        raise PinError(f"missing font pin const {name}")
    return consts[name]


def _parse_face_array(source: str, name: str) -> tuple[tuple[str, str], ...]:
    found = [body for arr_name, body in PAIR_ARRAY_RE.findall(source) if arr_name == name]
    if len(found) != 1:
        raise PinError(f"{name} must be one 4-element (&str, &str) array")
    pairs = tuple(PAIR_RE.findall(found[0]))
    if len(pairs) != 4:
        raise PinError(f"{name} must list exactly four faces, found {len(pairs)}")
    for face_name, digest in pairs:
        _validate_rel_path(face_name, f"{name}/{face_name}")
        _validate_sha(digest, f"{name}/{face_name}")
    return pairs


def load_manifest(workspace: Path) -> FontPinManifest:
    lib_text = strip_rust_comments((workspace / LIB_SOURCE).read_text(encoding="utf-8"))
    layout_text = strip_rust_comments((workspace / LAYOUT_SOURCE).read_text(encoding="utf-8"))
    consts = _parse_top_level_consts(lib_text)

    single_files: list[SingleFilePin] = []
    archives: list[ArchivePin] = []

    # 1. lib.rs single-file pins
    for prefix in LIB_SINGLE_FILE_PREFIXES:
        name = _require_const(consts, f"{prefix}_NAME")
        url = _require_const(consts, f"{prefix}_URL")
        sha = _require_const(consts, f"{prefix}_SHA256")
        _validate_rel_path(name, prefix)
        _validate_url(url, prefix)
        _validate_sha(sha, prefix)
        single_files.append(SingleFilePin(cache_rel=name, url=url, sha256=sha))

    # 2. layout_fonts.rs single-file pins
    layout_singles = PREPARE_PINNED_FILE_RE.findall(layout_text)
    if not layout_singles:
        raise PinError("no prepare_pinned_file calls found in layout_fonts.rs")
    for name, url, sha in layout_singles:
        _validate_rel_path(name, name)
        _validate_url(url, name)
        _validate_sha(sha, name)
        single_files.append(SingleFilePin(cache_rel=name, url=url, sha256=sha))

    # 3. Spleen tar.gz (lib.rs)
    spleen_release = _require_const(consts, "RELEASE_NAME")
    spleen_url = _require_const(consts, "RELEASE_URL")
    spleen_sha = _require_const(consts, "RELEASE_SHA256")
    _validate_url(spleen_url, "RELEASE_URL")
    _validate_sha(spleen_sha, "RELEASE_SHA256")
    spleen_blocks = ARCHIVED_FONTS_BLOCK_RE.findall(lib_text)
    if len(spleen_blocks) != 1:
        raise PinError("ARCHIVED_FONTS must appear once in lib.rs")
    spleen_fonts = ARCHIVED_FONT_RE.findall(spleen_blocks[0])
    if len(spleen_fonts) != 5:
        raise PinError(f"ARCHIVED_FONTS must have 5 entries, found {len(spleen_fonts)}")
    spleen_members = []
    for fname, fsha in spleen_fonts:
        _validate_rel_path(fname, fname)
        _validate_sha(fsha, fname)
        spleen_members.append(
            ArchiveMemberPin(
                member_path=f"{spleen_release}/{fname}",
                cache_rel=f"{spleen_release}/{fname}",
                sha256=fsha,
            )
        )
    archives.append(
        ArchivePin(
            kind="tar.gz",
            label=spleen_release,
            url=spleen_url,
            sha256=spleen_sha,
            limit=DEFAULT_FILE_LIMIT,
            members=tuple(spleen_members),
            gzip_copy=(
                f"{spleen_release}/spleen-8x16.pcf",
                f"{spleen_release}/spleen-8x16.pcf.gz",
            ),
        )
    )

    # 4. FreeSerif zip (lib.rs)
    freefont_url = _require_const(consts, "FREEFONT_ARCHIVE_URL")
    freefont_fallback_url = _require_const(consts, "FREEFONT_ARCHIVE_FALLBACK_URL")
    freefont_sha = _require_const(consts, "FREEFONT_ARCHIVE_SHA256")
    free_serif_name = _require_const(consts, "FREE_SERIF_NAME")
    free_serif_sha = _require_const(consts, "FREE_SERIF_SHA256")
    _validate_url(freefont_url, "FREEFONT_ARCHIVE_URL")
    _validate_url(freefont_fallback_url, "FREEFONT_ARCHIVE_FALLBACK_URL")
    _validate_sha(freefont_sha, "FREEFONT_ARCHIVE_SHA256")
    _validate_rel_path(free_serif_name, "FREE_SERIF_NAME")
    _validate_sha(free_serif_sha, "FREE_SERIF_SHA256")
    free_serif_block = FREE_SERIF_BLOCK_RE.search(lib_text)
    if free_serif_block is None:
        raise PinError("prepare_free_serif_in block not found in lib.rs")
    free_serif_consts = dict(STRING_CONST_RE.findall(free_serif_block.group(1)))
    free_serif_entry = _require_const(free_serif_consts, "ENTRY")
    archives.append(
        ArchivePin(
            kind="zip",
            label="freefont-ttf-20120503",
            url=freefont_url,
            sha256=freefont_sha,
            limit=16 * 1024 * 1024,
            members=(
                ArchiveMemberPin(
                    member_path=free_serif_entry,
                    cache_rel=free_serif_name,
                    sha256=free_serif_sha,
                ),
            ),
            fallback_urls=(freefont_fallback_url,),
        )
    )

    # 5. Desktop Ubuntu tar.gz + DejaVu zip (lib.rs)
    ubuntu_release = _require_const(consts, "UBUNTU_FONTS_RELEASE")
    ubuntu_url = _require_const(consts, "UBUNTU_FONTS_ARCHIVE_URL")
    ubuntu_sha = _require_const(consts, "UBUNTU_FONTS_ARCHIVE_SHA256")
    _validate_url(ubuntu_url, "UBUNTU_FONTS_ARCHIVE_URL")
    _validate_sha(ubuntu_sha, "UBUNTU_FONTS_ARCHIVE_SHA256")
    ubuntu_faces = _parse_face_array(lib_text, "UBUNTU_FONTS")
    archives.append(
        ArchivePin(
            kind="tar.gz",
            label=ubuntu_release,
            url=ubuntu_url,
            sha256=ubuntu_sha,
            limit=64 * 1024 * 1024,
            members=tuple(
                ArchiveMemberPin(
                    member_path=f"{ubuntu_release}/{fname}",
                    cache_rel=f"desktop-fonts/{fname}",
                    sha256=fsha,
                )
                for fname, fsha in ubuntu_faces
            ),
        )
    )

    dejavu_release = _require_const(consts, "DEJAVU_FONTS_RELEASE")
    dejavu_url = _require_const(consts, "DEJAVU_FONTS_ARCHIVE_URL")
    dejavu_sha = _require_const(consts, "DEJAVU_FONTS_ARCHIVE_SHA256")
    _validate_url(dejavu_url, "DEJAVU_FONTS_ARCHIVE_URL")
    _validate_sha(dejavu_sha, "DEJAVU_FONTS_ARCHIVE_SHA256")
    dejavu_faces = _parse_face_array(lib_text, "DEJAVU_FONTS")
    archives.append(
        ArchivePin(
            kind="zip",
            label=f"desktop-{dejavu_release}",
            url=dejavu_url,
            sha256=dejavu_sha,
            limit=64 * 1024 * 1024,
            members=tuple(
                ArchiveMemberPin(
                    member_path=f"{dejavu_release}/ttf/{fname}",
                    cache_rel=f"desktop-fonts/{fname}",
                    sha256=fsha,
                )
                for fname, fsha in dejavu_faces
            ),
        )
    )

    # 6. LXGW WenKai Nerd tar.gz (lib.rs)
    lxgw_release = _require_const(consts, "LXGW_NERD_RELEASE")
    lxgw_url = _require_const(consts, "LXGW_NERD_ARCHIVE_URL")
    lxgw_sha = _require_const(consts, "LXGW_NERD_ARCHIVE_SHA256")
    lxgw_regular = _require_const(consts, "LXGW_NERD_REGULAR")
    lxgw_regular_sha = _require_const(consts, "LXGW_NERD_REGULAR_SHA256")
    _validate_url(lxgw_url, "LXGW_NERD_ARCHIVE_URL")
    _validate_sha(lxgw_sha, "LXGW_NERD_ARCHIVE_SHA256")
    _validate_rel_path(lxgw_regular, "LXGW_NERD_REGULAR")
    _validate_sha(lxgw_regular_sha, "LXGW_NERD_REGULAR_SHA256")
    archives.append(
        ArchivePin(
            kind="tar.gz",
            label=lxgw_release,
            url=lxgw_url,
            sha256=lxgw_sha,
            limit=128 * 1024 * 1024,
            members=(
                ArchiveMemberPin(
                    member_path=f"{lxgw_release}/{lxgw_regular}",
                    cache_rel=f"{lxgw_release}/{lxgw_regular}",
                    sha256=lxgw_regular_sha,
                ),
            ),
        )
    )

    # 7. PlemolJP zip (lib.rs)
    plemol_block = PLEMOL_BLOCK_RE.search(lib_text)
    if plemol_block is None:
        raise PinError("prepare_plemol_jp_in block not found in lib.rs")
    plemol_body = plemol_block.group(1)
    plemol_consts = dict(STRING_CONST_RE.findall(plemol_body))
    plemol_name = _require_const(plemol_consts, "FONT_NAME")
    plemol_font_sha = _require_const(plemol_consts, "FONT_SHA")
    plemol_zip_sha = _require_const(plemol_consts, "ZIP_SHA")
    plemol_entry = _require_const(plemol_consts, "ENTRY")
    plemol_call = PLEMOL_PINNED_CALL_RE.search(plemol_body)
    if plemol_call is None:
        raise PinError("pinned_file_with_limit call not found in prepare_plemol_jp_in")
    plemol_zip_name, plemol_url, plemol_mib = plemol_call.groups()
    _validate_rel_path(plemol_name, "plemol")
    _validate_url(plemol_url, "plemol")
    _validate_sha(plemol_font_sha, "plemol font")
    _validate_sha(plemol_zip_sha, "plemol zip")
    archives.append(
        ArchivePin(
            kind="zip",
            label=plemol_zip_name,
            url=plemol_url,
            sha256=plemol_zip_sha,
            limit=int(plemol_mib) * 1024 * 1024,
            members=(
                ArchiveMemberPin(
                    member_path=plemol_entry,
                    cache_rel=plemol_name,
                    sha256=plemol_font_sha,
                ),
            ),
        )
    )

    # 8. PinnedZip archives in layout_fonts.rs (dejavu_2_37, ubuntu_0_83, iosevka_33_2_9)
    zip_blocks_found = 0
    for fn_match in PINNED_ZIP_FN_RE.finditer(layout_text):
        body = fn_match.group(1)
        zip_match = PINNED_ZIP_CONST_RE.search(body)
        if zip_match is None:
            continue
        zip_blocks_found += 1
        arch_name, arch_url, arch_sha, arch_prefix, arch_mib = zip_match.groups()
        _validate_rel_path(arch_name, arch_name)
        _validate_url(arch_url, arch_name)
        _validate_sha(arch_sha, arch_name)
        fonts = ARCHIVED_FONT_RE.findall(body)
        if not fonts:
            raise PinError(f"PinnedZip {arch_name} has no ArchivedFont entries")
        members = []
        for fname, fsha in fonts:
            _validate_rel_path(fname, f"{arch_name}/{fname}")
            _validate_sha(fsha, f"{arch_name}/{fname}")
            member_path = f"{arch_prefix}/{fname}" if arch_prefix else fname
            members.append(
                ArchiveMemberPin(
                    member_path=member_path,
                    cache_rel=f"{arch_name}-{fname}",
                    sha256=fsha,
                )
            )
        archives.append(
            ArchivePin(
                kind="zip",
                label=arch_name,
                url=arch_url,
                sha256=arch_sha,
                limit=int(arch_mib) * 1024 * 1024,
                members=tuple(members),
            )
        )
    if zip_blocks_found != 3:
        raise PinError(
            f"expected 3 PinnedZip archives in layout_fonts.rs, found {zip_blocks_found}"
        )

    manifest = FontPinManifest(
        single_files=tuple(single_files),
        archives=tuple(archives),
    )
    # Check for duplicate output paths with conflicting hashes.
    seen: dict[str, str] = {}
    for rel, digest in manifest.output_files():
        if rel in seen and seen[rel] != digest:
            raise PinError(f"conflicting SHA-256 for {rel}")
        seen[rel] = digest
    return manifest


def cache_root(workspace: Path) -> Path:
    """Same resolution order as `neomacs_test_fonts::font_fixture_cache_root`."""
    explicit = os.environ.get("NEOMACS_FONT_FIXTURE_CACHE", "")
    if explicit:
        return Path(explicit)
    xdg = os.environ.get("XDG_CACHE_HOME", "")
    if xdg:
        return Path(xdg) / "neomacs" / "font-fixtures"
    home = os.environ.get("HOME", "")
    if home:
        return Path(home) / ".cache" / "neomacs" / "font-fixtures"
    return workspace / "tmp" / "font-fixtures"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def file_matches(path: Path, digest: str) -> bool:
    try:
        data = path.read_bytes()
    except OSError:
        return False
    return sha256_bytes(data) == digest


def gzip_matches(gzip_path: Path, source_path: Path) -> bool:
    try:
        expected = source_path.read_bytes()
        with gzip.open(gzip_path, "rb") as stream:
            actual = stream.read()
    except OSError:
        return False
    return actual == expected


def all_match(root: Path, manifest: FontPinManifest) -> bool:
    if not all(file_matches(root / rel, digest) for rel, digest in manifest.output_files()):
        return False
    for archive in manifest.archives:
        if archive.gzip_copy is not None:
            src_rel, gz_rel = archive.gzip_copy
            if not gzip_matches(root / gz_rel, root / src_rel):
                return False
    return True


def is_transient_fetch_error(error: BaseException) -> bool:
    if isinstance(error, HTTPError):
        return error.code in (408, 429) or 500 <= error.code < 600
    return isinstance(
        error,
        (URLError, TimeoutError, socket.timeout, IncompleteRead, RemoteDisconnected, OSError),
    )


def fetch_bytes(
    url: str,
    limit: int,
    fetch: Callable[[str], bytes] | None = None,
    *,
    retry_backoff: tuple[float, ...] = RETRY_BACKOFF_SECONDS,
    sleep: Callable[[float], None] = time.sleep,
) -> bytes:
    """Download `url` with bounded retries on transient network/HTTP errors."""
    attempts = len(retry_backoff) + 1
    last_error: BaseException | None = None
    for attempt in range(attempts):
        try:
            if fetch is not None:
                data = fetch(url)
            else:
                request = Request(url, headers={"User-Agent": USER_AGENT})
                with urlopen(request, timeout=IO_TIMEOUT_SECONDS) as response:
                    data = response.read(limit + 1)
            if not isinstance(data, (bytes, bytearray)):
                raise PinError(f"url={url}: download did not return bytes")
            payload = bytes(data)
            if len(payload) > limit:
                raise PinError(f"url={url}: download exceeds {limit}-byte limit")
            return payload
        except PinError:
            raise
        except BaseException as error:
            last_error = error
            if attempt + 1 >= attempts or not is_transient_fetch_error(error):
                raise PinError(
                    f"url={url} after {attempt + 1}/{attempts} attempt(s): {error}"
                ) from error
            delay = retry_backoff[attempt]
            print(
                f"retrying font fixture fetch ({attempt + 1}/{attempts}) url={url}: {error}; sleeping {delay}s",
                file=sys.stderr,
                flush=True,
            )
            sleep(delay)
    raise PinError(f"url={url}: {last_error}")


def require_sha(data: bytes, digest: str, label: str) -> None:
    actual = sha256_bytes(data)
    if actual != digest:
        raise PinError(f"{label}: SHA-256 {actual}, expected {digest}")


def write_atomic(destination: Path, data: bytes) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            dir=destination.parent,
            prefix=f".{destination.name}.",
            suffix=".partial",
            delete=False,
        ) as stream:
            temporary = Path(stream.name)
            stream.write(data)
        os.replace(temporary, destination)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def write_verified(destination: Path, data: bytes, digest: str) -> None:
    require_sha(data, digest, str(destination))
    write_atomic(destination, data)


def ensure_gzip_copy(source: Path, destination: Path) -> None:
    if gzip_matches(destination, source):
        return
    payload = source.read_bytes()
    buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=buf, compresslevel=9, mtime=0) as gz:
        gz.write(payload)
    write_atomic(destination, buf.getvalue())
    if not gzip_matches(destination, source):
        raise PinError(f"{destination}: generated gzip did not expand back to {source}")


def _extract_tar_members(data: bytes, wanted: set[str]) -> dict[str, bytes]:
    found: dict[str, bytes] = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for entry in archive:
            if not entry.isfile() or entry.name not in wanted:
                continue
            extracted = archive.extractfile(entry)
            if extracted is None:
                continue
            payload = extracted.read(DEFAULT_FILE_LIMIT + 1)
            if len(payload) > DEFAULT_FILE_LIMIT:
                raise PinError(f"{entry.name}: exceeds {DEFAULT_FILE_LIMIT}-byte member limit")
            found[entry.name] = payload
    return found


def _extract_zip_members(data: bytes, wanted: set[str]) -> dict[str, bytes]:
    found: dict[str, bytes] = {}
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        for member in wanted:
            try:
                info = archive.getinfo(member)
            except KeyError as error:
                raise PinError(f"archive is missing {member}") from error
            if info.file_size > DEFAULT_FILE_LIMIT:
                raise PinError(f"{member}: exceeds {DEFAULT_FILE_LIMIT}-byte member limit")
            with archive.open(info) as entry:
                payload = entry.read(DEFAULT_FILE_LIMIT + 1)
            if len(payload) > DEFAULT_FILE_LIMIT:
                raise PinError(f"{member}: exceeds {DEFAULT_FILE_LIMIT}-byte member limit")
            found[member] = payload
    return found


def provision(
    workspace: Path,
    manifest: FontPinManifest,
    fetch: Callable[[str], bytes] | None = None,
    *,
    retry_backoff: tuple[float, ...] = RETRY_BACKOFF_SECONDS,
    sleep: Callable[[float], None] = time.sleep,
) -> Path:
    root = cache_root(workspace)
    if all_match(root, manifest):
        return root

    # 1. Provision missing single-file pins.
    for pin in manifest.single_files:
        destination = root / pin.cache_rel
        if file_matches(destination, pin.sha256):
            continue
        data = fetch_bytes(
            pin.url,
            pin.limit,
            fetch,
            retry_backoff=retry_backoff,
            sleep=sleep,
        )
        write_verified(destination, data, pin.sha256)

    # 2. Provision missing archive members, deduplicating archive downloads by (url, sha256).
    downloaded_archives: dict[tuple[str, str], bytes] = {}
    for archive in manifest.archives:
        missing_members = [
            member
            for member in archive.members
            if not file_matches(root / member.cache_rel, member.sha256)
        ]
        if missing_members:
            key = (archive.url, archive.sha256)
            raw = downloaded_archives.get(key)
            if raw is None:
                urls = (archive.url, *archive.fallback_urls)
                last_error: Exception | None = None
                for candidate_url in urls:
                    try:
                        candidate_bytes = fetch_bytes(
                            candidate_url,
                            archive.limit,
                            fetch,
                            retry_backoff=retry_backoff,
                            sleep=sleep,
                        )
                        require_sha(candidate_bytes, archive.sha256, archive.label)
                        raw = candidate_bytes
                        break
                    except PinError as error:
                        last_error = error
                if raw is None:
                    assert last_error is not None
                    raise last_error
                downloaded_archives[key] = raw
            wanted = {member.member_path for member in missing_members}
            if archive.kind == "tar.gz":
                extracted = _extract_tar_members(raw, wanted)
            elif archive.kind == "zip":
                extracted = _extract_zip_members(raw, wanted)
            else:
                raise PinError(f"unsupported archive kind {archive.kind!r}")
            for member in missing_members:
                payload = extracted.get(member.member_path)
                if payload is None:
                    raise PinError(f"{archive.label}: archive is missing {member.member_path}")
                write_verified(root / member.cache_rel, payload, member.sha256)
        if archive.gzip_copy is not None:
            src_rel, gz_rel = archive.gzip_copy
            ensure_gzip_copy(root / src_rel, root / gz_rel)

    if not all_match(root, manifest):
        raise PinError(f"font fixture cache at {root} is still incomplete after provisioning")
    return root


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workspace", type=Path, required=True)
    parser.add_argument(
        "--print-cache-key",
        action="store_true",
        help="print the SHA-256 pin cache key and exit without downloading",
    )
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="fail closed if the cache is incomplete without downloading",
    )
    args = parser.parse_args(argv)
    workspace = args.workspace.resolve()
    try:
        manifest = load_manifest(workspace)
        if args.print_cache_key:
            print(manifest.cache_key())
            return 0
        if args.verify_only:
            root = cache_root(workspace)
            if not all_match(root, manifest):
                missing = [
                    rel
                    for rel, digest in manifest.output_files()
                    if not file_matches(root / rel, digest)
                ]
                print(
                    f"FIXTURE-MISSING: cache={root} missing_count={len(missing)} sample={missing[:5]}",
                    file=sys.stderr,
                )
                return 1
            print(
                f"verified font fixture cache {root} ({len(manifest.output_files())} files) key={manifest.cache_key()}"
            )
            return 0
        root = provision(workspace, manifest)
    except (OSError, PinError, tarfile.TarError, zipfile.BadZipFile) as error:
        print(f"FIXTURE-FETCH: workspace={workspace}: {error}", file=sys.stderr)
        return 1
    print(
        f"verified font fixture cache {root} ({len(manifest.output_files())} files) key={manifest.cache_key()}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
