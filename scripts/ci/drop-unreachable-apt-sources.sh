#!/usr/bin/env bash
# Hosted Ubuntu runner images ship a packages.microsoft.com source that can
# answer 403 Forbidden and abort apt-get update before any install. No job in
# this repository installs Microsoft packages, so strip only the Microsoft
# lines/deb822 stanzas from APT source files (*.list / *.sources), preserving
# unrelated repositories and ignoring non-APT files in sources.list.d/.
set -euo pipefail

drop_microsoft_source() {
    local file=$1
    case $file in
        *.sources)
            local tmp
            tmp=$(mktemp)
            awk '
              BEGIN { stanza = ""; drop = 0 }
              {
                stanza = stanza $0 "\n"
                if (index($0, "packages.microsoft.com") > 0) drop = 1
                if ($0 ~ /^[[:space:]]*$/) {
                  if (!drop) printf "%s", stanza
                  stanza = ""
                  drop = 0
                }
              }
              END {
                if (stanza != "" && !drop) printf "%s", stanza
              }
            ' "$file" > "$tmp"
            sudo cp "$tmp" "$file"
            rm -f "$tmp"
            ;;
        *.list)
            sudo sed -i '/packages\.microsoft\.com/d' "$file"
            ;;
    esac
}

for file in /etc/apt/sources.list /etc/apt/sources.list.d/*; do
    [ -f "$file" ] || continue
    case $file in
        *.list|*.sources)
            if grep -q 'packages\.microsoft\.com' "$file"; then
                drop_microsoft_source "$file"
            fi
            ;;
    esac
done
