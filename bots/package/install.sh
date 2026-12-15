#!/usr/bin/env bash
#
# Installs the bot host from an unpacked release, or updates it:
#
#   sudo ./install.sh
#
# It builds the wakes' runtime image, puts the binary and the service in place,
# and makes the host's folders. A host that runs is stopped for the swap only,
# after its database is copied, and started again. It never touches the secrets,
# the bots repo or a unit file of your own in /etc/systemd/system.

set -euo pipefail

BIN=/usr/local/bin/codescope-bots
UNIT=/usr/local/lib/systemd/system/codescope-bots.service
SHARE=/usr/local/share/codescope-bots
CONFIG=/etc/codescope-bots
STATE=/var/lib/codescope-bots
GUIDE=https://github.com/maui1911/CodeScope/blob/main/docs/bots/install-a-host.md

fail() {
    echo "install.sh: $*" >&2
    exit 1
}

here=$(cd "$(dirname "$0")" && pwd)
cd "$here"

# --- what has to be there ----------------------------------------------------

[[ $(uname -s) == Linux ]] || fail "the bot host runs on Linux only"
[[ $EUID -eq 0 ]] || fail "run it as root: sudo ./install.sh"
[[ -d /run/systemd/system ]] || fail "this machine does not run systemd"
command -v git >/dev/null || fail "git is missing; install it first"
command -v docker >/dev/null || fail "Docker is missing; install it first"
docker info >/dev/null 2>&1 || fail "Docker does not answer; is its service running?"
new=$(./codescope-bots --version) \
    || fail "this build does not run here; take the one for $(uname -m), on glibc 2.35 or newer"
version=$(awk '{print $2}' <<<"$new")

old=
if [[ -x $BIN ]]; then
    old=$("$BIN" --version) || old=unknown
fi

# --- the runtime image, while the old host still runs ------------------------

image=codescope-bots-runtime:$version
held=$(docker run --rm --pull never --network none "$image" \
    /usr/local/bin/codescope-bots --version 2>/dev/null) || held=
if [[ $held == "$new" ]]; then
    echo "The runtime image $image is there already."
else
    echo "Building the runtime image $image; this takes a few minutes."
    docker build --file image/Dockerfile --tag "$image" .
fi

# --- the swap ----------------------------------------------------------------

was_active=false
if systemctl is-active --quiet codescope-bots; then
    was_active=true
    echo "Stopping the host. Its running wakes go on after the update."
    systemctl stop codescope-bots
fi
# From here to the end a failure must not leave a host that ran switched off.
restart() {
    if $was_active; then
        systemctl start codescope-bots || true
    fi
}
trap restart EXIT

install -d -m 0700 "$CONFIG" "$CONFIG/secrets" "$STATE"
if [[ -f $STATE/host.db && -n $old && $old != "$new" ]]; then
    # A newer host can change the database, and an older one refuses it then.
    backup=$STATE/backup/$(date -u +%Y%m%dT%H%M%SZ)
    install -d -m 0700 "$STATE/backup" "$backup"
    for file in "$STATE"/host.db "$STATE"/host.db-wal "$STATE"/host.db-shm; do
        if [[ -e $file ]]; then cp --preserve=mode,timestamps -- "$file" "$backup/"; fi
    done
    if [[ -x $BIN ]]; then cp -- "$BIN" "$backup/codescope-bots"; fi
    echo "Copied the database and the old host to $backup."
fi

install -D -m 0755 codescope-bots "$BIN.new"
mv -f -- "$BIN.new" "$BIN"
install -D -m 0644 codescope-bots.service "$UNIT"
install -d -m 0755 "$SHARE"
rm -rf -- "$SHARE/server" "$SHARE/example-repo"
cp -r server example-repo "$SHARE/"
chmod -R u=rwX,go=rX "$SHARE"
systemctl daemon-reload

trap - EXIT
if $was_active; then
    systemctl start codescope-bots
    sleep 3
    if ! systemctl is-active --quiet codescope-bots; then
        journalctl -u codescope-bots --no-pager -o cat -n 15 >&2
        fail "the new host does not stay up; the lines above say why. To go back: $GUIDE#update-the-host"
    fi
fi

# --- what is left ------------------------------------------------------------

case $old in
    "") echo "Installed $new." ;;
    "$new") echo "$new was installed already; its files are in place again." ;;
    *) echo "Updated $old to $new." ;;
esac
if [[ -e /etc/systemd/system/codescope-bots.service ]]; then
    echo "Your own /etc/systemd/system/codescope-bots.service goes before the installed one."
fi
if $was_active; then
    echo "The host runs again."
elif [[ -d $STATE/repo ]]; then
    echo "Start it with: sudo systemctl enable --now codescope-bots"
else
    echo "Next: make your bots repo from $SHARE/example-repo and put the secrets in"
    echo "$CONFIG/secrets. Step 2 and on of $GUIDE"
fi
