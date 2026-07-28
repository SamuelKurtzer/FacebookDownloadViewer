#!/usr/bin/env bash
# Print a download URL for a BtbN FFmpeg build matching the given asset-name regex.
#
# The `latest` tag is not usable: its asset list is rebuilt in place, so during a
# rebuild the API still advertises assets whose URLs 404. Dated `autobuild-*`
# releases are immutable, so this walks the newest releases and takes the first
# matching asset from a non-`latest` tag.
#
#   ./.github/resolve-ffmpeg.sh 'linux64-lgpl\.tar\.xz$'
set -euo pipefail

PATTERN="${1:?usage: resolve-ffmpeg.sh <asset-name-regex>}"
API="https://api.github.com/repos/BtbN/FFmpeg-Builds/releases?per_page=30"

# A token lifts the anonymous rate limit; the script still works without one.
AUTH=()
if [ -n "${GH_TOKEN:-}" ]; then
    AUTH=(-H "Authorization: Bearer ${GH_TOKEN}")
fi

URL=$(curl -fsSL "${AUTH[@]}" "$API" | python3 -c "
import json, re, sys
pattern = re.compile(sys.argv[1])
for release in json.load(sys.stdin):
    if release.get('draft') or release['tag_name'] == 'latest':
        continue
    for asset in release.get('assets', []):
        if pattern.search(asset['name']):
            print(asset['browser_download_url'])
            sys.exit()
" "$PATTERN")

if [ -z "$URL" ]; then
    echo "no BtbN FFmpeg asset matched /$PATTERN/" >&2
    exit 1
fi
echo "$URL"
