#!/usr/bin/env python3
"""Prepare and attest the shipping profile in a disposable baseline checkout."""

import argparse
import hashlib
import json
from pathlib import Path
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
    if profile == "dist" and any(effective.get(k) != v for k, v in FAT_SETTINGS.items()):
        raise ValueError(f"dist baseline is not the required shipping fat profile: {effective}")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--ref", required=True)
    parser.add_argument("--profile", choices=["dist", "release"], default="dist")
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
