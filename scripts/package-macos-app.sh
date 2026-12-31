#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/package-macos-app.sh [--skip-build] [--no-smoke] [--icon PATH]

Build and package NEO Emacs as a complete macOS .app bundle inside `.dmg`,
`.zip`, and `.tar.gz` distribution containers.

The binary auto-detects the .app bundle layout via the
Resources/neomacs/ path (see load.rs:runtime_project_root) and its dump image
via Contents/MacOS/libexec, GNU's ns_applibexecdir (see path_exec.rs).

Options:
  --skip-build    Reuse target/release artifacts (or NEOMACS_RELEASE_DIR).
  --no-smoke      Do not smoke-test the packaged app.
  --icon PATH     Use a custom `.icns` file instead of rendering the canonical
                  window icon (applied to both the `.app` bundle and DMG).

Environment:
  NEOMACS_RELEASE_DIR
           Directory containing the executable and matching dump to package;
           defaults to target/release. An override selects an existing profile directory.
  MACOS_APP_ONLY
           If set to "1", produce only the .app directory without creating
           distribution containers. NO_DMG=1 remains a deprecated alias.
  MACOS_DISTRIBUTION_MODE
           `adhoc` or `developer-id`. If unset, the mode is derived from the
           signing/notary variables; incomplete combinations are rejected.
  MACOS_SIGNING_IDENTITY
           Developer ID Application identity used to sign nested code, the
           app, and the DMG. Local builds fall back to ad-hoc app signing.
  MACOS_NOTARY_KEY_PATH, MACOS_NOTARY_KEY_ID, MACOS_NOTARY_ISSUER_ID
           App Store Connect API key used to notarize/staple the app and DMG.

Output:
  dist/neomacs-{version}-{aarch64|x86_64}-apple-darwin.dmg
  dist/neomacs-{version}-{aarch64|x86_64}-apple-darwin.zip
  dist/neomacs-{version}-{aarch64|x86_64}-apple-darwin.tar.gz
  dist/neomacs.app
USAGE
}

skip_build=0
smoke=1
custom_icon=""
custom_icon_stage=""

cleanup_staged_icon() {
  if [[ -n "$custom_icon_stage" ]]; then
    rm -f "$custom_icon_stage"
  fi
}

while (($#)); do
  case "$1" in
    --skip-build)
      skip_build=1
      shift
      ;;
    --no-smoke)
      smoke=0
      shift
      ;;
    --icon)
      if (($# < 2)) || [[ -z "$2" ]]; then
        echo "--icon requires a path to a .icns file" >&2
        usage >&2
        exit 2
      fi
      custom_icon="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -n "$custom_icon" ]]; then
  # Prefix relative paths with `./` so leading-dash filenames (e.g. `-brand.icns`)
  # are never interpreted as flags by dirname/basename.
  [[ "$custom_icon" == /* ]] || custom_icon="./$custom_icon"
  if [[ ! -f "$custom_icon" || ! -r "$custom_icon" ]]; then
    echo "custom icon not found or not readable: $custom_icon" >&2
    exit 2
  fi
  custom_icon="$(cd "$(dirname "$custom_icon")" && pwd)/$(basename "$custom_icon")"
  if [[ "$(LC_ALL=C od -An -N4 -tx1 "$custom_icon" | tr -d ' \n')" != "69636e73" ]]; then
    echo "custom icon is not a valid .icns file (missing 'icns' header): $custom_icon" >&2
    exit 2
  fi
  # Stage the custom icon outside $app_bundle before packaging deletes the old
  # bundle, so `--icon dist/neomacs.app/Contents/Resources/neomacs.icns` works.
  # Normalize to an absolute path before `cd "$repo_root"` in case TMPDIR is relative.
  custom_icon_stage="$(mktemp "${TMPDIR:-/tmp}/neomacs-custom-icon.XXXXXX")"
  [[ "$custom_icon_stage" == /* ]] || custom_icon_stage="./$custom_icon_stage"
  custom_icon_stage="$(cd "$(dirname "$custom_icon_stage")" && pwd)/$(basename "$custom_icon_stage")"
  trap cleanup_staged_icon EXIT
  cp "$custom_icon" "$custom_icon_stage"
fi

get_version() {
  local v
  v="$(git describe --tags --abbrev=0 2>/dev/null)" && echo "${v#v}" && return
  v="$(git rev-parse --short=12 HEAD 2>/dev/null)" && echo "$v" && return
  echo "0.0.0-dev"
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

# shellcheck source=./scripts/lib/archlib.sh
source "$repo_root/scripts/lib/archlib.sh"
# shellcheck source=./scripts/lib/info-manuals.sh
source "$repo_root/scripts/lib/info-manuals.sh"
# shellcheck source=./scripts/lib/build-identity.sh
source "$repo_root/scripts/lib/build-identity.sh"
# shellcheck source=./scripts/lib/macos-tarball.sh
source "$repo_root/scripts/lib/macos-tarball.sh"

dist_dir="$repo_root/dist"
version="$(get_version)"
product_name="NEO Emacs"
app_bundle_name="neomacs"
app_bundle="$dist_dir/$app_bundle_name.app"
# The artifact triple names the architecture this machine's binaries were
# built for -- each release job compiles natively, so the host reports it.
# vendor-macos-runtime.sh thins bundle images against the same value (its
# MACOS_BUNDLE_ARCH default is uname -m too), so the asset name and the
# bundle contents always describe one architecture.
case "$(uname -m)" in
  arm64) artifact_triple=aarch64-apple-darwin ;;
  x86_64) artifact_triple=x86_64-apple-darwin ;;
  *)
    echo "unsupported macOS build architecture: $(uname -m)" >&2
    exit 1
    ;;
esac
artifact_stem="neomacs-${version}-${artifact_triple}"
dmg="$dist_dir/$artifact_stem.dmg"
zip="$dist_dir/$artifact_stem.zip"
tarball="$dist_dir/$artifact_stem.tar.gz"

notary_values=(
  "${MACOS_NOTARY_KEY_PATH:-}"
  "${MACOS_NOTARY_KEY_ID:-}"
  "${MACOS_NOTARY_ISSUER_ID:-}"
)
notary_values_present=0
for value in "${notary_values[@]}"; do
  [[ -n "$value" ]] && notary_values_present=$((notary_values_present + 1))
done

distribution_mode="${MACOS_DISTRIBUTION_MODE:-}"
if [[ -z "$distribution_mode" ]]; then
  if [[ -z "${MACOS_SIGNING_IDENTITY:-}" ]] && ((notary_values_present == 0)); then
    distribution_mode=adhoc
  elif [[ -n "${MACOS_SIGNING_IDENTITY:-}" ]] && ((notary_values_present == 3)); then
    distribution_mode=developer-id
  else
    echo "cannot derive macOS distribution mode from incomplete credentials" >&2
    exit 1
  fi
fi

case "$distribution_mode" in
  adhoc)
    if [[ -n "${MACOS_SIGNING_IDENTITY:-}" ]] || ((notary_values_present != 0)); then
      echo "adhoc mode does not accept Developer ID or notary credentials" >&2
      exit 1
    fi
    ;;
  developer-id)
    if [[ -z "${MACOS_SIGNING_IDENTITY:-}" ]] || ((notary_values_present != 3)); then
      echo "developer-id mode requires a signing identity and all three notary values" >&2
      exit 1
    fi
    ;;
  *)
    echo "MACOS_DISTRIBUTION_MODE must be adhoc or developer-id" >&2
    exit 1
    ;;
esac

app_only="${MACOS_APP_ONLY:-${NO_DMG:-0}}"
case "$app_only" in
  0|1)
    ;;
  *)
    echo "MACOS_APP_ONLY must be 0 or 1" >&2
    exit 1
    ;;
esac
if [[ -n "${NO_DMG:-}" && -z "${MACOS_APP_ONLY:-}" ]]; then
  echo "warning: NO_DMG is deprecated; use MACOS_APP_ONLY=1" >&2
fi

if ((skip_build == 0)); then
  cargo xtask fresh-build --profile release --bootstrap-clean
fi

# NEOMACS_RELEASE_DIR selects an explicit cargo profile directory to package.
# Native macOS release jobs use the default non-PGO target/release product.
release_dir="${NEOMACS_RELEASE_DIR:-$repo_root/target/release}"

for required in "$release_dir/neomacs" "$release_dir/neomacsclient" "$release_dir/neomacs.pdump"; do
  if [[ ! -f "$required" ]]; then
    echo "missing required release artifact: $required" >&2
    echo "run cargo xtask fresh-build --profile release first, or pass --skip-build" >&2
    exit 1
  fi
done

neomacs_validate_info_manuals "$repo_root/info" "$release_dir/neomacs"
neomacs_require_uninstrumented_binary "$release_dir/neomacs"

rm -rf "$app_bundle"

# GNU's self-contained NS bundle, verbatim (configure.ac:2790-2793):
#
#   ns_appbindir     = Contents/MacOS
#   ns_applibexecdir = Contents/MacOS/libexec     <- libexecdir AND archlibdir
#   ns_appresdir     = Contents/Resources
#
# The archlib is where the dump image goes -- GNU installs exactly one file
# there for this layout, `${libexecdir}/Emacs.pdmp' (Makefile.in:639), which
# `load_pdump' finds on its fourth rung, `PATH_EXEC/basename(argv0).pdmp'
# (src/emacs.c:1096-1120).  Ours is Contents/MacOS/libexec/neomacs.pdump.
#
# It also has to go somewhere other than Contents/MacOS itself, and that is
# not a matter of taste.  Apple's default resource rules seal
#
#   '^(Frameworks|SharedFrameworks|PlugIns|Plug-ins|XPCServices|Helpers|MacOS
#     |Library/(Automator|Spotlight|LoginItems))/' = {nested=#T, weight=10}
#
# (Security, OSX/libsecurity_codesigning/lib/bundlediskrep.cpp, the V2 rules
# in BundleDiskRep::defaultResourceRules), and TN2206 says of those places
# that they "are expected to contain only code.  Putting arbitrary data files
# there will cause them to be rejected (since they're unsigned)."  Moving the
# dump one directory down does NOT escape that rule -- the pattern is matched
# with regexec, i.e. as a search, so it covers MacOS/ at any depth -- so
# sign-macos-app.sh signs every regular file under the code roots, which is
# what codesign --deep does for the Emacs.app builds that ship notarized with
# this same layout.
macos_dir="$app_bundle/Contents/MacOS"
archlib_dir="$macos_dir/libexec"

mkdir -p "$macos_dir"
mkdir -p "$archlib_dir"
mkdir -p "$app_bundle/Contents/Resources/neomacs"
mkdir -p "$app_bundle/Contents/Frameworks"

# GNU splits its helper programs the same way (lib-src/Makefile.in): the
# user-facing INSTALLABLES go to bindir, the private UTILITIES to archlibdir.
# neomacsclient is our emacsclient, so it stays beside the main executable
# where install.sh symlinks it onto $PATH; the build-internal binaries move
# into the archlib, which is what `exec-directory' now names.
for binary in neomacs neomacsclient; do
  if [[ -f "$release_dir/$binary" ]]; then
    install -m 0755 "$release_dir/$binary" "$macos_dir/$binary"
  fi
done
for binary in neomacs-temacs bootstrap-neomacs; do
  if [[ -f "$release_dir/$binary" ]]; then
    install -m 0755 "$release_dir/$binary" "$archlib_dir/$binary"
  fi
done

install -m 0644 "$release_dir/neomacs.pdump" "$archlib_dir/neomacs.pdump"

cp -a lisp "$app_bundle/Contents/Resources/neomacs/"
cp -a etc "$app_bundle/Contents/Resources/neomacs/"
cp -a leim "$app_bundle/Contents/Resources/neomacs/"
cp -a info "$app_bundle/Contents/Resources/neomacs/"

cat >"$app_bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>neomacs</string>
  <key>CFBundleDisplayName</key>
  <string>${product_name}</string>
  <key>CFBundleExecutable</key>
  <string>neomacs</string>
  <key>CFBundleIdentifier</key>
  <string>org.neomacs</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>CFBundleIconFile</key>
  <string>neomacs</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>${product_name} requires permission to send AppleEvents to other applications.</string>
  <key>NSDesktopFolderUsageDescription</key>
  <string>${product_name} requires permission to access files in your Desktop folder.</string>
  <key>NSDocumentsFolderUsageDescription</key>
  <string>${product_name} requires permission to access files in your Documents folder.</string>
  <key>NSDownloadsFolderUsageDescription</key>
  <string>${product_name} requires permission to access files in your Downloads folder.</string>
  <key>NSRemovableVolumesUsageDescription</key>
  <string>${product_name} requires permission to access files on Removable Volumes.</string>
  <key>NSNetworkVolumesUsageDescription</key>
  <string>${product_name} requires permission to access files on Network Volumes.</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key>
      <string>Plain Text</string>
      <key>LSItemContentTypes</key>
      <array>
        <string>public.plain-text</string>
      </array>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
      <key>LSHandlerRank</key>
      <string>Alternate</string>
    </dict>
    <dict>
      <key>CFBundleTypeName</key>
      <string>JSON</string>
      <key>LSItemContentTypes</key>
      <array>
        <string>public.json</string>
      </array>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
      <key>LSHandlerRank</key>
      <string>Alternate</string>
    </dict>
  </array>
</dict>
</plist>
PLIST

# The default app icon is rendered from the canonical runtime window icon: the
# same SVG `neomacs-display-runtime` embeds, framed in Apple's macOS HIG tile
# layout by `cargo xtask render-window-icon` and assembled into an `.icns` with
# `iconutil`.  macOS has no SVG icon format and `sips` cannot read SVG, so a
# silent `|| true` here is what once shipped DMGs whose .app had no icon at
# all while Info.plist named `neomacs.icns`.  Every step is fatal.  `--icon`
# lets packagers substitute a custom `.icns` before signing.
if [[ -n "$custom_icon_stage" ]]; then
  echo "using custom app icon: $custom_icon"
  install -m 0644 "$custom_icon_stage" "$app_bundle/Contents/Resources/neomacs.icns"
else
  echo "rendering neomacs.icns from the canonical window icon..."
  iconset="$app_bundle/Contents/Resources/neomacs.iconset"
  rm -rf "$iconset"
  cargo xtask render-window-icon --out-dir "$iconset"
  iconutil -c icns "$iconset" -o "$app_bundle/Contents/Resources/neomacs.icns"
  rm -rf "$iconset"
fi

install -m 0644 README.md "$app_bundle/Contents/Resources/README.md"
install -m 0644 COPYING "$app_bundle/Contents/Resources/COPYING"

scripts/vendor-macos-runtime.sh "$app_bundle"
scripts/sign-macos-app.sh "$app_bundle"

# Unconditional, and after signing: vendoring rewrites load commands and so
# invalidates the linker's ad-hoc signature, which on Apple Silicon makes the
# binary refuse to run until it is signed again.  This is the check that the
# PATH_EXEC probe compiled into the binary and the directory this script
# staged are the same directory, and that the dump-lookup rungs reach the
# image without being told where it is.
neomacs_verify_archlib \
  "$macos_dir/neomacs" \
  "$archlib_dir/neomacs.pdump" \
  "$archlib_dir" \
  "$app_bundle/Contents/Resources/neomacs"

if ((smoke)); then
  echo "smoke-testing .app bundle..."
  APP_BUNDLE="$app_bundle" python3 <<'PY'
import os
import re
import subprocess
import sys

app = os.environ["APP_BUNDLE"]
environment = os.environ.copy()
environment["NEOMACS_RUNTIME_ROOT"] = os.path.join(
    app, "Contents", "Resources", "neomacs"
)
# Pin JIT configuration explicitly so inherited environment variables cannot
# disable JIT or alter the default tier-up threshold, and require native
# compile + execution counters alongside the result.
environment["NEOVM_JIT"] = "on"
environment.pop("NEOVM_JIT_THRESHOLD", None)
environment.pop("NEOVM_JIT_STATS_FILE", None)
environment["NEOVM_JIT_COMPILE_STATS"] = "1"
# Exercise both startup and default-threshold JIT tier-up under the signed
# hardened runtime (regression check for MAP_JIT / com.apple.security.cs.allow-jit).
expr = (
    "(let ((f (byte-compile (lambda (n) "
    "(let ((s 0) (i 0)) (while (< i n) (setq s (+ s i) i (1+ i))) s))))) "
    "(dotimes (_ 1500) (funcall f 100)) "
    "(princ (funcall f 100)))"
)
result = subprocess.run(
    [
        os.path.join(app, "Contents", "MacOS", "neomacs"),
        "--batch",
        "--eval",
        expr,
    ],
    capture_output=True,
    text=True,
    env=environment,
    timeout=30,
)
if result.returncode != 0:
    print(
        f"JIT smoke test failed with exit code {result.returncode}\n"
        f"--- stdout ---\n{result.stdout}\n"
        f"--- stderr ---\n{result.stderr}",
        file=sys.stderr,
    )
    raise SystemExit(result.returncode if result.returncode > 0 else 1)
if result.stdout.strip() != "4950":
    raise SystemExit(
        f"unexpected JIT smoke-test output: {result.stdout!r}\nstderr:\n{result.stderr}"
    )
final_line = next(
    (line for line in result.stderr.splitlines() if "[neovm-jit-final]" in line),
    None,
)
if final_line is None:
    raise SystemExit(
        f"missing [neovm-jit-final] stats line in smoke-test stderr:\n{result.stderr}"
    )
ok_match = re.search(r"\bok=(\d+)\b", final_line)
entries_match = re.search(r"\bnative_entries=(\d+)\b", final_line)
ok_count = int(ok_match.group(1)) if ok_match else 0
native_entries = int(entries_match.group(1)) if entries_match else 0
if ok_count < 1 or native_entries < 1:
    raise SystemExit(
        f"JIT smoke test did not execute native code (ok={ok_count}, "
        f"native_entries={native_entries}):\n{final_line}"
    )
PY
fi

notarize_target() {
  local target="$1"
  local label="$2"
  local submission="$notary_dir/$label-submission.json"
  local log="$notary_dir/$label-log.json"
  local submission_id

  if ! xcrun notarytool submit "$target" \
    --key "$MACOS_NOTARY_KEY_PATH" \
    --key-id "$MACOS_NOTARY_KEY_ID" \
    --issuer "$MACOS_NOTARY_ISSUER_ID" \
    --wait \
    --output-format json >"$submission"; then
    echo "notarytool rejected $target" >&2
    return 1
  fi

  submission_id="$(python3 - "$submission" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as stream:
    submission = json.load(stream)
print(submission["id"])
PY
)"
  xcrun notarytool log "$submission_id" \
    --key "$MACOS_NOTARY_KEY_PATH" \
    --key-id "$MACOS_NOTARY_KEY_ID" \
    --issuer "$MACOS_NOTARY_ISSUER_ID" \
    "$log"
  python3 - "$submission" "$log" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as stream:
    submission = json.load(stream)
with open(sys.argv[2], encoding="utf-8") as stream:
    log = json.load(stream)
issues = log.get("issues", [])
if issues:
    for issue in issues:
        print(
            f"notary issue: {issue.get('severity', 'unknown')}: "
            f"{issue.get('path', '<unknown path>')}: {issue.get('message', '')}",
            file=sys.stderr,
        )
    raise SystemExit("notarization log contains issues")
if submission.get("status") != "Accepted":
    raise SystemExit(f"notarization was not accepted: {submission}")
PY
}

stage_app_payload() {
  local destination="$1"

  rm -rf "$destination"
  mkdir -p "$destination"
  # Apple recommends ditto because it preserves bundle metadata and symlinks
  # consistently across macOS releases.
  ditto "$app_bundle" "$destination/$app_bundle_name.app"
  if [[ "$distribution_mode" == adhoc ]]; then
    install -m 0644 scripts/macos-unnotarized-readme.txt \
      "$destination/If macOS blocks NEO Emacs.txt"
  fi
}

if [[ "$distribution_mode" == developer-id ]]; then
  # ZIP is an accepted notary input but cannot itself be stapled. Notarize a
  # temporary app-only ZIP, staple the resulting ticket to the app, and only
  # then create every public container from that same stapled app.
  notary_dir="$dist_dir/notary"
  app_notary_zip="$notary_dir/neomacs-app.zip"
  rm -rf "$notary_dir"
  mkdir -p "$notary_dir"
  ditto -c -k --sequesterRsrc --keepParent "$app_bundle" "$app_notary_zip"
  notarize_target "$app_notary_zip" app
  xcrun stapler staple "$app_bundle"
  xcrun stapler validate "$app_bundle"
  rm -f "$app_notary_zip"
fi

if [[ "$app_only" == "1" ]]; then
  echo "wrote $app_bundle (MACOS_APP_ONLY=1, skipping distribution containers)"
  exit 0
fi

echo "creating .zip and .tar.gz archives..."
archive_staging="$dist_dir/$artifact_stem"
stage_app_payload "$archive_staging"
rm -f "$zip" "$tarball"
ditto -c -k --sequesterRsrc --keepParent "$archive_staging" "$zip"
# Keep macOS metadata enabled. The tarball is a macOS binary distribution, and
# the clean-runner extraction verifies that signatures and any stapled app
# ticket survive the round trip.
#
# Members are recorded as root's (0/0), not the runner account's (501/20):
# root extracting the tarball, say into /Applications, restores the recorded
# owner, which would hand the bundle to whichever local account holds 501.
# Ownership is not part of the code signature.  --uid/--gid rather than
# --owner/--group, which older bsdtar releases may lack.  The audit runs here,
# in the release job, because nothing else checks the tarball automatically.
tar --uid 0 --gid 0 --numeric-owner -C "$dist_dir" -czf "$tarball" "$artifact_stem"
neomacs_audit_macos_tarball "$tarball"
rm -rf "$archive_staging"

echo "creating .dmg..."
rm -f "$dmg"

dmg_staging="$dist_dir/dmg-staging"
stage_app_payload "$dmg_staging"
ln -sf /Applications "$dmg_staging/Applications"

# hdiutil can intermittently fail with "hdiutil: create failed - Resource
# busy" on CI runners (a leftover mount of the same volume, or Spotlight/mds
# indexing the source folder while it is read). Detach any stale volume and
# retry a few times before giving up.
# hdiutil has no volume-icon option on current macOS (there is no
# `-volicon`), so the shipped DMG gets its icon the supported way: create a
# writable image, mount it, add `.VolumeIcon.icns` and set the
# kHasCustomIcon flag (`SetFile -a C` -- part of the same Command Line Tools
# that make `cargo` runnable), then convert to the shipped UDZO format.
# Without the flag Finder shows the generic disk-image icon even though the
# `.VolumeIcon.icns` file is present.
create_dmg() {
  local vol="/Volumes/$app_bundle_name"
  # `hdiutil create` appends `.dmg` to any path that lacks the suffix, so the
  # writable intermediate carries it explicitly: `$dmg.rw` would be written
  # as `$dmg.rw.dmg` and the later `hdiutil attach "$rw"` would miss.
  local rw="${dmg%.dmg}.rw.dmg"
  [[ -d "$vol" ]] && hdiutil detach "$vol" -force >/dev/null 2>&1 || true
  rm -f "$rw" "$dmg"
  hdiutil create \
    -volname "$app_bundle_name" \
    -srcfolder "$dmg_staging" \
    -ov \
    -format UDRW \
    "$rw" || return 1
  hdiutil attach "$rw" -nobrowse -mountpoint "$vol" >/dev/null || return 1
  local icon_stamped=0
  if cp "$app_bundle/Contents/Resources/neomacs.icns" "$vol/.VolumeIcon.icns" \
    && SetFile -a C "$vol"; then
    icon_stamped=1
  fi
  hdiutil detach "$vol" >/dev/null 2>&1 || true
  ((icon_stamped == 1)) || return 1
  hdiutil convert "$rw" -format UDZO -o "$dmg" -ov >/dev/null || return 1
  rm -f "$rw"
}

dmg_attempts=5
for attempt in $(seq 1 "$dmg_attempts"); do
  if create_dmg; then
    break
  fi
  if [[ "$attempt" -eq "$dmg_attempts" ]]; then
    echo "hdiutil create failed after $dmg_attempts attempts" >&2
    exit 1
  fi
  echo "hdiutil create failed (attempt $attempt/$dmg_attempts); retrying in 5s..." >&2
  sleep 5
done

rm -rf "$dmg_staging"
hdiutil verify "$dmg"

if [[ "$distribution_mode" == developer-id ]]; then
  codesign --force --timestamp \
    --identifier org.neomacs.dmg \
    --sign "$MACOS_SIGNING_IDENTITY" \
    "$dmg"
fi

if [[ "$distribution_mode" == developer-id ]]; then
  notarize_target "$dmg" dmg
  xcrun stapler staple "$dmg"
  xcrun stapler validate "$dmg"
else
  echo "warning: app is ad-hoc signed and unnotarized; users may need Apple's Open Anyway flow" >&2
fi

echo "wrote $dmg"
echo "wrote $zip"
echo "wrote $tarball"
