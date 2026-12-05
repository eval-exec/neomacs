#!/usr/bin/env python3
"""Prepare and attest the shipping profile in a disposable baseline checkout."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import tomllib

HISTORICAL_REF = "7b3fa9d698ba41fdbabccd9bd3e547a0afa7164a"
HISTORICAL_CARGO_SHA = "a08f7bbaefcbd933e6aefe25cb374b16d5ec2ed28539ff4cbb8252ea53731733"
OVERLAY = b'\n# Explicit performance-baseline compatibility profile.\n[profile.dist]\ninherits = "release"\n'
HISTORICAL_CONFIG_SHA = "3c4e40227570debc832bbc8cd0d36954a557f2a13d63798dd0d76b20a59a3cf9"
HISTORICAL_RESULT_CARGO_SHA = "af67c8738a57864285ebca14302e0556c0adea5ffbac3f01b260f95bcee7e122"
FAT_SETTINGS = {"incremental": False, "opt-level": 3, "lto": "fat", "codegen-units": 1, "debug": False, "strip": "none"}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def prepare(source, commit, profile):
    cargo = source / "Cargo.toml"
    original = cargo.read_bytes()
    parsed = tomllib.loads(original.decode())
    profiles = parsed.get("profile", {})
    overlay = b""
    if profile == "dist" and "dist" not in profiles:
        if commit != HISTORICAL_REF or sha(original) != HISTORICAL_CARGO_SHA:
            raise ValueError("ref has no dist profile; only the exact pinned v0.0.21 Cargo.toml supports the recorded compatibility overlay")
        overlay = OVERLAY
        parsed = tomllib.loads((original + overlay).decode())
        profiles = parsed["profile"]
    selected = profiles.get(profile)
    if selected is None:
        raise ValueError(f"missing profile.{profile}")
    effective = {"incremental": False, "opt-level": 3, "debug": False, "strip": "none", "lto": False, "codegen-units": 16}
    lineage = []

    def inherit(name):
        if name in lineage:
            raise ValueError("cyclic profile inheritance")
        lineage.append(name)
        table = profiles[name]
        if parent := table.get("inherits"):
            inherit(parent)
        effective.update({k: v for k, v in table.items() if k not in ("inherits", "package", "build-override")})

    inherit(profile)
    if effective.get("lto") is True:
        effective["lto"] = "fat"
    if profile in ("dist", "release") and any(effective.get(k) != v for k, v in FAT_SETTINGS.items()):
        raise ValueError(f"{profile} baseline is not the required shipping fat profile: {effective}")
    result = original + overlay
    config = source / ".cargo/config.toml"
    receipt = {
        "schema_version": 1,
        "base_commit": commit,
        "build_profile": profile,
        "original_cargo_sha256": sha(original),
        "overlay_utf8": overlay.decode(),
        "overlay_sha256": sha(overlay),
        "result_cargo_sha256": sha(result),
        "effective_profile": effective,
        "cargo_config_sha256": sha(config.read_bytes()) if config.exists() else None,
    }
    if profile == "dist":
        validate_dist_receipt(receipt, commit)
    elif profile == "release":
        validate_release_receipt(receipt, commit)
    # Validation is complete before the disposable checkout is changed.
    if overlay:
        cargo.write_bytes(result)
    return receipt


def validate_dist_receipt(receipt, commit):
    if not isinstance(receipt, dict):
        raise ValueError("missing dist build-source receipt")
    if receipt.get("schema_version") != 1 or receipt.get("base_commit") != commit or receipt.get("build_profile") != "dist":
        raise ValueError("dist build-source receipt identity mismatch")
    if any(receipt.get("effective_profile", {}).get(k) != v for k, v in FAT_SETTINGS.items()):
        raise ValueError("dist build-source receipt does not describe shipping fat settings")
    overlay = receipt.get("overlay_utf8", "").encode()
    if receipt.get("overlay_sha256") != sha(overlay):
        raise ValueError("dist overlay digest mismatch")
    if commit == HISTORICAL_REF:
        if receipt.get("cargo_config_sha256") != HISTORICAL_CONFIG_SHA or overlay != OVERLAY or receipt.get("original_cargo_sha256") != HISTORICAL_CARGO_SHA or receipt.get("result_cargo_sha256") != HISTORICAL_RESULT_CARGO_SHA:
            raise ValueError("historical dist compatibility receipt differs from the exact pinned overlay")
    elif overlay or receipt.get("original_cargo_sha256") != receipt.get("result_cargo_sha256"):
        raise ValueError("unexpected compatibility overlay for this ref")


def validate_release_receipt(receipt, commit):
    """Require an actual shipping release build; never relabel a dist receipt."""
    if not isinstance(receipt, dict):
        raise ValueError("missing release build-source receipt")
    if receipt.get("schema_version") != 1 or receipt.get("base_commit") != commit or receipt.get("build_profile") != "release":
        raise ValueError("release build-source receipt identity mismatch")
    if any(receipt.get("effective_profile", {}).get(k) != v for k, v in FAT_SETTINGS.items()):
        raise ValueError("release build-source receipt does not describe shipping fat settings")
    original = receipt.get("original_cargo_sha256")
    if not isinstance(original, str) or len(original) != 64 or any(c not in "0123456789abcdef" for c in original):
        raise ValueError("invalid release source Cargo.toml digest")
    if receipt.get("overlay_utf8") != "" or receipt.get("overlay_sha256") != sha(b"") or receipt.get("result_cargo_sha256") != original:
        raise ValueError("release baseline must use the original source profile without an overlay")
    if commit == HISTORICAL_REF and (original != HISTORICAL_CARGO_SHA or receipt.get("cargo_config_sha256") != HISTORICAL_CONFIG_SHA):
        raise ValueError("historical release receipt differs from the exact pinned source")


def validate_source_proved_build_identity(version, profile):
    """Call only after validating the matching source/codegen receipt.

    That proof disambiguates historical non-epoch release/dist names. An
    explicit epoch still has to describe the new shipping profile semantics.
    """
    lines = [line for line in version.splitlines() if line.startswith("Build: ")]
    if len(lines) != 1:
        raise ValueError("expected exactly one Build identity line")
    if "[profile-generate]" in lines[0]:
        raise ValueError("PGO profile-generation instrumentation cannot be shipped or measured")
    match = re.fullmatch(r"Build: (\S+)(?: \(profile-epoch ([0-9]+)\))? for (\S+)(?: .*)?", lines[0])
    if match is None or match[1] != profile:
        raise ValueError(f"executable does not report the selected {profile} Build identity")
    if match[2] is not None:
        epoch = match[2].lstrip("0") or "0"
        if len(epoch) > 20 or (len(epoch) == 20 and epoch > "18446744073709551615"):
            raise ValueError("Build profile epoch exceeds u64")
        if int(epoch) < 2:
            raise ValueError("historical profile epoch can denote the fast release profile; shipping requires epoch >= 2")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--ref", required=True)
    parser.add_argument("--profile", choices=["release", "dist"], default="release",
                        help="shipping release (default), or explicit historical dist reconstruction")
    parser.add_argument("--receipt", type=Path, required=True)
    args = parser.parse_args()
    try:
        receipt = prepare(args.source, args.ref, args.profile)
    except (OSError, ValueError, KeyError) as error:
        parser.exit(2, f"ERROR: {error}\n")
    with args.receipt.open("x") as stream:
        json.dump(receipt, stream, indent=2)
        stream.write("\n")


if __name__ == "__main__":
    main()
