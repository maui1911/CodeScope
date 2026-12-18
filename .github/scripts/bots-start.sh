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

up() {
    docker compose logs --no-log-prefix host 2>&1 | grep -q "serves on" &&
        test "$(docker compose ps --status running --format '{{.Service}}' | wc -l)" = \
            "$((sandboxes + 1))"
}
for _ in $(seq 60); do if up; then break; fi; sleep 1; done
# A host that turns a sandbox away says so once they have met.
sleep 10
docker compose ps --all
docker compose logs --no-log-prefix host
up
if docker compose logs --no-log-prefix host | grep "no wake runs"; then exit 1; fi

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
