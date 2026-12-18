#!/usr/bin/env bash
#
# Packs what an owner needs to run a released bot host: package.sh <version> <image> <folder>.
#
# <image> is the published host image, with its digest. The package builds on it, so it compiles
# nothing and holds no sources. Writes codescope-bots-<version>.tar.gz and its checksum to <folder>.

set -euo pipefail

version=$1 image=$2
bots=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$3"
out=$(cd "$3" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
to=$work/codescope-bots
mkdir -p "$to/image"

# Everything from `host` on builds on the `release` stage alone, which is the published image here.
{
    printf '# syntax=docker/dockerfile:1\n\n'
    printf '# The images of bot host %s. It builds on what we publish; Claude Code comes from npm.\n\n' \
        "$version"
    printf 'FROM %s AS release\n\n' "$image"
    sed -n '/^FROM release AS host$/,$p' "$bots/image/Dockerfile"
} > "$to/image/Dockerfile"

sed -e 's|context: \.\.|context: image|' -e 's|dockerfile: bots/image/Dockerfile|dockerfile: Dockerfile|' \
    "$bots/compose.yaml" > "$to/compose.yaml"

fail() { echo "package.sh: $1" >&2; exit 1; }
grep -q '^FROM node.* AS sandbox$' "$to/image/Dockerfile" || fail "the Dockerfile lost its sandbox"
if grep -E '^(COPY|ADD) ' "$to/image/Dockerfile" | grep -qv -e '--from=release '; then
    fail "a stage after release copies from the checkout"
fi
[[ $(grep -cE 'context: image(,|$)' "$to/compose.yaml") = 2 ]] || fail "compose.yaml builds otherwise"
if grep -qE 'bots/image|context: \.\.' "$to/compose.yaml"; then
    fail "compose.yaml still points at the checkout"
fi

cp -R "$bots/codescope-bots" "$bots/compose.override.example.yaml" "$bots/example-repo" \
    "$bots/server" "$bots/../LICENSE" "$to/"
printf '%s\n' "$version" > "$to/VERSION"
name=codescope-bots-$version.tar.gz
tar -C "$work" --sort=name --owner=0 --group=0 --numeric-owner -czf "$out/$name" codescope-bots
(cd "$out" && sha256sum "$name" > "$name.sha256")
echo "$out/$name"
