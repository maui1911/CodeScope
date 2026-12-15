#!/usr/bin/env bash
#
# Goes back to the bot host an update replaced:
#
#   sudo /usr/local/share/codescope-bots/restore.sh          lists the copies
#   sudo /usr/local/share/codescope-bots/restore.sh <time>   puts one in place
#
# It checks the copy first, and keeps what it replaces as a copy of its own, so
# nothing is lost by going back.

set -euo pipefail

BIN=/usr/local/bin/codescope-bots
STATE=/var/lib/codescope-bots
IMAGE=codescope-bots-runtime

fail() {
    echo "restore.sh: $*" >&2
    exit 1
}

# What the host in image $1 says it is, or nothing.
in_image() {
    docker run --rm --pull never --network none "$1" "$BIN" --version 2>/dev/null || true
}

[[ $EUID -eq 0 ]] || fail "run it as root"
if [[ $# -ne 1 ]]; then
    echo "The copies in $STATE/backup:"
    for dir in "$STATE"/backup/*/; do
        [[ -x $dir/codescope-bots ]] || continue
        echo "  $(basename "$dir")  $("$dir/codescope-bots" --version || echo unknown)"
    done
    exit 2
fi

# --- check the copy before anything changes ----------------------------------

stamp=$1
[[ $stamp =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || fail "$stamp is not the time of a copy"
backup=$STATE/backup/$stamp
[[ -x $backup/codescope-bots && -s $backup/host.db ]] || fail "there is no whole copy in $backup"
old=$("$backup/codescope-bots" --version) || fail "the host in $backup does not run"
image=$IMAGE:$(awk '{print $2}' <<<"$old")
saved=$IMAGE:backup-$stamp
retag=false
if [[ $(in_image "$image") != "$old" ]]; then
    [[ $(in_image "$saved") == "$old" ]] \
        || fail "no runtime image of $old is left; build it from that release first"
    retag=true
fi

# --- the swap ----------------------------------------------------------------

now=$(date -u +%Y%m%dT%H%M%SZ)
aside=$STATE/backup/$now
trap 'systemctl start codescope-bots || true' EXIT
systemctl stop codescope-bots
install -d -m 0700 "$aside"
if $retag; then
    if docker image inspect "$image" >/dev/null 2>&1; then
        docker tag "$image" "$IMAGE:backup-$now"
    fi
    docker tag "$saved" "$image"
fi
install -m 0755 "$BIN" "$aside/codescope-bots"
install -m 0755 "$backup/codescope-bots" "$BIN.new"
for file in host.db host.db-wal host.db-shm; do
    if [[ -e $STATE/$file ]]; then mv -- "$STATE/$file" "$aside/"; fi
done
for file in host.db host.db-wal host.db-shm; do
    if [[ -e $backup/$file ]]; then
        cp --preserve=mode,timestamps -- "$backup/$file" "$STATE/"
    fi
done
mv -f -- "$BIN.new" "$BIN"
trap - EXIT

systemctl reset-failed codescope-bots 2>/dev/null || true
systemctl start codescope-bots
sleep 3
if ! systemctl is-active --quiet codescope-bots; then
    journalctl -u codescope-bots --no-pager -o cat -n 15 >&2
    fail "the host does not stay up; the lines above say why. What was there is in $aside"
fi
echo "The host is $old again. What was there is in $aside."
