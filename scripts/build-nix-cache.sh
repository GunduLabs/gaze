#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later
set -euo pipefail

out="${1:?usage: build-nix-cache.sh <output-dir>}"
upstream="${NIX_UPSTREAM_CACHE:-https://cache.nixos.org}"
packages=(gaze gaze-gui gaze-gnome-extension gaze-cinnamon-extension gaze-kcm)

system="$(nix eval --raw --impure --expr builtins.currentSystem)"
version="$(nix eval --raw ".#packages.$system.gaze.version")"
if [ -n "${VERSION:-}" ] && [ "$VERSION" != "$version" ]; then
    echo "VERSION is $VERSION but the flake builds $version" >&2
    exit 1
fi

mkdir -p "$out"
out="$(cd "$out" && pwd)"
if [ -n "$(ls -A "$out")" ]; then
    echo "$out is not empty" >&2
    exit 1
fi

built="$(nix build -L --no-link --print-out-paths "${packages[@]/#/.#packages.$system.}")"
mapfile -t roots <<< "$built"
built="$(nix path-info --recursive "${roots[@]}")"
mapfile -t closure <<< "$built"

ours=()
borrowed=()
for path in "${closure[@]}"; do
    name="${path##*/}"
    narinfo="${name%%-*}.narinfo"
    status="$(curl -sS --retry 3 -o "$out/$narinfo" -w '%{http_code}' "$upstream/$narinfo")"
    case "$status" in
        200) borrowed+=("$out/$narinfo") ;;
        404)
            rm -f "$out/$narinfo"
            ours+=("$path")
            ;;
        *)
            echo "HTTP $status for $upstream/$narinfo" >&2
            exit 1
            ;;
    esac
done

nix copy --no-recursive --to "file://$out?compression=zstd&parallel-compression=true" "${ours[@]}"
rm -f "${borrowed[@]}" "$out/nix-cache-info"
find "$out" -mindepth 1 -type d -empty -delete

printf '%s\n' "${ours[@]}" > "$out/nix-paths.txt"
cat > "$out/nix-target.env" <<EOF
FORMAT=nix
SYSTEM=$system
VERSION=$version
EOF

echo "${#ours[@]} of ${#closure[@]} store paths are not on $upstream:"
cat "$out/nix-paths.txt"
du -sh "$out"
