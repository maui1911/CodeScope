#!/usr/bin/env bash
#
# Packs a built bot host for a release: the binary, the installer, the service,
# what the runtime image is built from, the servers' wrappers, the example bots
# repo and the install guide, as one .tar.gz with its checksum.
#
# The runtime image itself is not in it. It holds Claude Code, which is not ours
# to hand out, so install.sh builds it on the server from npm.
#
# Usage: bots/package/package.sh <binary> <arch> <out dir>

set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "usage: $0 <binary> <arch> <out dir>" >&2
    exit 2
fi
binary=$1 arch=$2 out=$3
root=$(cd "$(dirname "$0")/../.." && pwd)

version=$("$binary" --version | awk '{print $2}')
name="codescope-bots-v$version-$arch-linux"
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
dir=$work/$name
mkdir -p "$dir/image" "$dir/server"

install -m 0755 "$binary" "$dir/codescope-bots"
install -m 0755 "$root/bots/package/install.sh" "$root/bots/package/restore.sh" "$dir/"
install -m 0644 "$root/bots/package/codescope-bots.service" "$dir/"
install -m 0755 "$root/bots/server/bot-read" "$root/bots/server/bot-actor" "$dir/server/"
install -m 0644 "$root/bots/image/managed-settings.json" "$root/bots/image/ssh_config" "$dir/image/"
install -m 0644 "$root/LICENSE" "$dir/"
cp -r "$root/bots/example-repo" "$dir/example-repo"

# The image's Dockerfile without the stage that compiles the host: the package
# holds that binary already, and the server needs no Rust.
awk '/^FROM /{stage++} stage >= 2' "$root/bots/image/Dockerfile" \
    | sed -e 's|^COPY --from=build /src/target/release/codescope-bots |COPY codescope-bots |' \
          -e 's|^COPY bots/image/|COPY image/|' > "$dir/image/Dockerfile"
if grep -nE -- '--from=|bots/image|cargo' "$dir/image/Dockerfile" >&2 \
    || [[ $(grep -c '^FROM ' "$dir/image/Dockerfile") != 1 ]] \
    || ! grep -q '^COPY codescope-bots /usr/local/bin/codescope-bots$' "$dir/image/Dockerfile"; then
    echo "package.sh no longer fits bots/image/Dockerfile" >&2
    exit 1
fi

mkdir -p "$out"
tar -C "$work" --owner=0 --group=0 --numeric-owner -czf "$out/$name.tar.gz" "$name"
(cd "$out" && sha256sum --binary -- "$name.tar.gz" > "$name.tar.gz.sha256")
echo "$out/$name.tar.gz"
