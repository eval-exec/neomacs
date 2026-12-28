#!/usr/bin/env bash
set -euo pipefail

if (($# != 1)); then
  echo "usage: $0 DESTINATION_ROOT" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
destination_root="$1"
asset_root="$repo_root/crates/neomacs-display-runtime/assets"
desktop_source="$asset_root/neomacs.desktop"
client_desktop_source="$asset_root/neomacsclient.desktop"
desktop_file_id="$(basename "$desktop_source")"
client_desktop_file_id="$(basename "$client_desktop_source")"
icon_name="$(sed -n 's/^Icon=//p' "$desktop_source")"
client_icon_name="$(sed -n 's/^Icon=//p' "$client_desktop_source")"

if [[ -z "$icon_name" || "$icon_name" == *$'\n'* ]]; then
  echo "desktop entry must define Icon exactly once" >&2
  exit 1
fi
if [[ "$client_icon_name" != "$icon_name" ]]; then
  echo "client desktop entry Icon ($client_icon_name) must match primary Icon ($icon_name)" >&2
  exit 1
fi

install -d -m 0755 \
  "$destination_root/share/applications" \
  "$destination_root/share/icons/hicolor/scalable/apps"
install -m 0644 \
  "$desktop_source" \
  "$destination_root/share/applications/$desktop_file_id"
install -m 0644 \
  "$client_desktop_source" \
  "$destination_root/share/applications/$client_desktop_file_id"
install -m 0644 \
  "$asset_root/window-icon.svg" \
  "$destination_root/share/icons/hicolor/scalable/apps/$icon_name.svg"
