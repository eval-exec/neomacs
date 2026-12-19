#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
package_script="$script_dir/package-macos-app.sh"

python3 - "$package_script" <<'PY'
import plistlib
import re
import sys
from pathlib import Path

text = Path(sys.argv[1]).read_text(encoding="utf-8")
match = re.search(r'cat >"\$app_bundle/Contents/Info\.plist" <<PLIST\n(.*?)\nPLIST\n', text, re.S)
if not match:
    sys.exit("FAIL: could not locate Info.plist heredoc in scripts/package-macos-app.sh")

rendered = (
    match.group(1)
    .replace("${product_name}", "NEO Emacs")
    .replace("${version}", "0.0.22")
)
plist = plistlib.loads(rendered.encode("utf-8"))

required_core = {
    "CFBundleName": "neomacs",
    "CFBundleDisplayName": "NEO Emacs",
    "CFBundleExecutable": "neomacs",
    "CFBundleIdentifier": "org.neomacs",
    "CFBundleIconFile": "neomacs",
    "CFBundlePackageType": "APPL",
}
for key, expected in required_core.items():
    actual = plist.get(key)
    if actual != expected:
        sys.exit(f"FAIL: Info.plist {key} expected {expected!r}, got {actual!r}")

# GNU Emacs 31.1 nextstep/templates/Info.plist.in + macOS Network Volumes TCC key
required_tcc_keys = [
    "NSAppleEventsUsageDescription",
    "NSDesktopFolderUsageDescription",
    "NSDocumentsFolderUsageDescription",
    "NSDownloadsFolderUsageDescription",
    "NSRemovableVolumesUsageDescription",
    "NSNetworkVolumesUsageDescription",
]
missing = []
for key in required_tcc_keys:
    value = plist.get(key)
    if not isinstance(value, str) or not value.strip():
        missing.append(key)

if missing:
    sys.exit(f"FAIL: Info.plist missing macOS TCC usage description keys: {', '.join(missing)}")

print("macos Info.plist TCC contract ok")
PY
