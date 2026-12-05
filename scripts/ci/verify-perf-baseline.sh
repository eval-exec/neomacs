#!/usr/bin/env bash
# Fail-closed verifier for an immutable Neomacs performance baseline binary and
# its sibling portable dump against a committed manifest JSON.
#
# Usage:
#   scripts/ci/verify-perf-baseline.sh \
#     --manifest .github/perf-baselines/v0.0.21.json \
#     --env-var NEOMACS_PERF_V0021_BASELINE_EDITOR \
#     "$PERF_GUARD_BASELINE"

set -euo pipefail

manifest=""
required_profile=""
required_ref=""
required_rustc=""
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
env_var="NEOMACS_PERF_V0021_BASELINE_EDITOR"

require_opt_arg() {
  if [ "$2" -lt 2 ]; then
    echo "ERROR: option $1 requires a value" >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --require-profile) require_opt_arg "$1" "$#"; required_profile="$2"; shift 2 ;;
    --require-rustc) require_opt_arg "$1" "$#"; required_rustc="$2"; shift 2 ;;
    --require-ref) require_opt_arg "$1" "$#"; required_ref="$2"; shift 2 ;;
    --manifest)
      require_opt_arg "$1" "$#"
      manifest="$2"
      shift 2
      ;;
    --env-var)
      require_opt_arg "$1" "$#"
      env_var="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    -*)
      echo "ERROR: unknown option: $1" >&2
      exit 2
      ;;
    *)
      break
      ;;
  esac
done

if [ "$#" -gt 1 ]; then
  echo "ERROR: unexpected extra arguments: ${*:2}" >&2
  exit 2
fi

baseline_path="${1:-}"

if [ -z "$manifest" ]; then
  echo "ERROR: --manifest PATH is required" >&2
  exit 2
fi

if [ ! -f "$manifest" ]; then
  echo "ERROR: baseline manifest not found: $manifest" >&2
  exit 1
fi

if [ -z "$baseline_path" ]; then
  echo "ERROR: frozen baseline is required; set $env_var (or workflow input guard_baseline_editor) to the extracted baseline neomacs executable pinned in $manifest" >&2
  exit 1
fi

if [ ! -f "$baseline_path" ] || [ ! -x "$baseline_path" ]; then
  echo "ERROR: $env_var does not point to an executable file: $baseline_path" >&2
  exit 1
fi

python3 - "$manifest" "$baseline_path" "$env_var" "$required_profile" "$required_ref" "$script_dir" "$required_rustc" <<'PY'
import hashlib
import json
import os
import sys
import tempfile

manifest_path, baseline_path, env_var, required_profile, required_ref, script_dir, required_rustc = sys.argv[1:8]

with open(manifest_path, "r", encoding="utf-8") as fh:
    data = json.load(fh)

if data.get("schema_version") != 1:
    print(
        f"ERROR: unsupported baseline manifest schema_version={data.get('schema_version')!r} in {manifest_path}",
        file=sys.stderr,
    )
    sys.exit(1)

def check_hex64(label, value):
    if not isinstance(value, str) or len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
        print(f"ERROR: invalid {label} sha256 in {manifest_path}: {value!r}", file=sys.stderr)
        sys.exit(1)

def sha256_and_size(path):
    h = hashlib.sha256()
    size = 0
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size

release_asset_spec = data.get("release_asset") or {}
binary_spec = data.get("binary") or {}
pdump_spec = data.get("pdump") or {}
check_hex64("release_asset", release_asset_spec.get("sha256"))
check_hex64("binary", binary_spec.get("sha256"))
check_hex64("pdump", pdump_spec.get("sha256"))

for opt_field in ("build_profile", "rustc_version", "pgo_profile", "codegen_settings"):
    if opt_field in data and data[opt_field] is not None:
        val = data[opt_field]
        if not isinstance(val, str) or not val.strip():
            print(
                f"ERROR: {opt_field} must be a non-empty string when present in {manifest_path}: {val!r}",
                file=sys.stderr,
            )
            sys.exit(1)

if required_rustc and data.get("rustc_version") != required_rustc:
    raise SystemExit("ERROR: baseline toolchain differs; rebuild the shipping baseline with the current controlled toolchain")
if required_ref and data.get("git_commit") != required_ref:
    raise SystemExit("ERROR: baseline source ref differs from the required pinned commit")
if required_profile:
    if required_profile not in ("release", "dist") or data.get("build_profile") != required_profile:
        raise SystemExit(f"ERROR: shipping baseline requires an actual {required_profile} build; rebuild it rather than relabeling historical binaries")
    import importlib.util
    import subprocess
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("baseline_profile", os.path.join(script_dir, "perf-baseline-profile.py"))
    policy = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(policy)
    try:
        settings = json.loads(data["codegen_settings"])
        if settings["command"] != ["cargo", "xtask", "fresh-build", "--profile", required_profile]:
            raise ValueError(f"unexpected {required_profile} build command")
        validator = policy.validate_release_receipt if required_profile == "release" else policy.validate_dist_receipt
        validator(settings["build_source"], data["git_commit"])
    except (KeyError, TypeError, ValueError) as error:
        raise SystemExit(f"ERROR: invalid {required_profile} build-source receipt: {error}")

rel_pdump = pdump_spec.get("relative_to_binary")
if not isinstance(rel_pdump, str) or not rel_pdump or os.path.isabs(rel_pdump):
    print(
        f"ERROR: pdump.relative_to_binary must be a non-empty relative path in {manifest_path}: {rel_pdump!r}",
        file=sys.stderr,
    )
    sys.exit(1)

bin_real = os.path.realpath(baseline_path)
bin_sha, bin_size = sha256_and_size(bin_real)
exp_bin_sha = binary_spec["sha256"]
exp_bin_size = binary_spec.get("size_bytes")
if bin_size != exp_bin_size or bin_sha != exp_bin_sha:
    print(
        f"ERROR: {env_var} binary digest mismatch for {baseline_path} against {manifest_path}: "
        f"expected sha256={exp_bin_sha} size={exp_bin_size}, "
        f"observed sha256={bin_sha} size={bin_size}",
        file=sys.stderr,
    )
    sys.exit(1)

pdump_path = os.path.normpath(os.path.join(os.path.dirname(bin_real), rel_pdump))
if not os.path.isfile(pdump_path):
    print(
        f"ERROR: {env_var} sibling portable dump missing at {pdump_path} (expected by {manifest_path})",
        file=sys.stderr,
    )
    sys.exit(1)

pdump_sha, pdump_size = sha256_and_size(pdump_path)
exp_pdump_sha = pdump_spec["sha256"]
exp_pdump_size = pdump_spec.get("size_bytes")
if pdump_size != exp_pdump_size or pdump_sha != exp_pdump_sha:
    print(
        f"ERROR: {env_var} portable dump digest mismatch for {pdump_path} against {manifest_path}: "
        f"expected sha256={exp_pdump_sha} size={exp_pdump_size}, "
        f"observed sha256={pdump_sha} size={pdump_size}",
        file=sys.stderr,
    )
    sys.exit(1)

if required_profile:
    # Check the binary itself as well as manifest metadata. This does not
    # relabel old releases or historical dist compatibility builds.
    # An instrumented binary writes counters even for --version. Its admission
    # probe must not contaminate a training directory or the current checkout.
    with tempfile.TemporaryDirectory(prefix="neomacs-baseline-version-") as probe_dir:
        probe_env = dict(os.environ, LLVM_PROFILE_FILE=os.path.join(probe_dir, "version-%p.profraw"))
        version = subprocess.run([bin_real, "--version"], env=probe_env, check=True, capture_output=True, text=True, timeout=30).stdout
    try:
        policy.validate_source_proved_build_identity(version, required_profile)
    except ValueError as error:
        raise SystemExit(f"ERROR: invalid source-proved Build identity: {error}")

extra = []
if data.get("build_profile"):
    extra.append(f"profile={data['build_profile']}")
if data.get("pgo_profile"):
    extra.append(f"pgo={data['pgo_profile']}")
if data.get("rustc_version"):
    extra.append(f"rustc={data['rustc_version']!r}")
extra_str = (" " + " ".join(extra)) if extra else ""

print(
    f"baseline verified: version={data.get('version')} commit={data.get('git_commit')}{extra_str} "
    f"binary={bin_sha} ({bin_size} B) pdump={pdump_sha} ({pdump_size} B)"
)
PY
