#!/usr/bin/env bash
#
# Starts the bot host of the compose file in this folder as an owner does, on the example repo, and
# checks that it serves and that an agent's user reaches nothing: bots-start.sh [sandboxes].

set -euo pipefail

sandboxes=${1:-3}

docker compose run --rm host codescope-bots ctl secret kuma-hook --random > /dev/null
# The example repo straight into the volume, in place of a clone from a git server.
tar -C example-repo -c . | docker compose run --rm --no-TTY host sh -ec '
    mkdir /var/lib/codescope-bots/repo && cd /var/lib/codescope-bots/repo
    tar -x --no-same-owner && git init -q -b main && git add .
    git -c user.name=ci -c user.email=ci@example.com commit -qm "The example"'
docker compose up --detach

# How many sandboxes hold their line to the host: a connected socket (state 03), which Linux lists
# with the side that made the connection.
joined() {
    local n count=0
    for n in $(seq "$sandboxes"); do
        if docker compose exec --no-TTY "sandbox-$n" cat /proc/net/unix 2> /dev/null |
            awk '$6 == "03" && $8 ~ /\/job\.sock$/ { found = 1 } END { exit !found }'; then
            count=$((count + 1))
        fi
    done
    echo "$count"
}
for _ in $(seq 60); do
    if [[ $(joined) = "$sandboxes" ]]; then break; fi
    sleep 1
done
docker compose ps --all
log=$(docker compose logs --no-log-prefix host 2>&1)
echo "$log"
if [[ $(joined) != "$sandboxes" ]]; then
    echo "::error::$(joined) of $sandboxes sandboxes have reached the host"
    exit 1
fi
grep -q "serves on" <<< "$log"
# It says so too when it turns a sandbox of another build away.
if grep -E "no wake runs|build both from one commit" <<< "$log"; then exit 1; fi

# Into a variable first: grep -q ends at its match, and pipefail would blame whoever writes on.
pairing=$(./codescope-bots ctl pair)
grep -q "Pairing code" <<< "$pairing"
code=$(curl --silent --output /dev/null --write-out '%{http_code}' http://127.0.0.1:7341/v1/host)
test "$code" = 401

for n in $(seq "$sandboxes"); do
    in_sandbox() { docker compose exec --no-TTY --user 10001 "sandbox-$n" "$@"; }
    test "$(in_sandbox sh -c 'tail -n +3 /proc/net/dev | wc -l')" = 1
    for path in /job /var/run/docker.sock /var/lib/codescope-bots; do
        if in_sandbox ls "$path"; then echo "::error::the agent reads $path"; exit 1; fi
    done
    for path in /bot/x /wake/x /usr/x; do
        if in_sandbox touch "$path"; then echo "::error::the agent writes $path"; exit 1; fi
    done
    in_sandbox test -r /etc/claude-code/managed-settings.json
    in_sandbox claude --version
done
echo "The host runs with $sandboxes sandboxes."
