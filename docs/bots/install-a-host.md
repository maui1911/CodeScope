# Install a bot host with Sentinel

How to run `codescope-bots serve` on a Linux machine with Sentinel, the infra watch of
[README §7](README.md#7-the-first-bots), woken by Uptime Kuma and reading your servers over
SSH. The bots repo to start from is [`bots/example-repo`](../../bots/example-repo); the
servers' wrapper is [`bots/server/bot-read`](../../bots/server/bot-read). To update a host
that runs, see [Update the host](#update-the-host).

Sentinel starts read-only: its `bot.json` lists no actions, so it can diagnose and propose,
and change nothing.

## What you need

- A Linux machine with systemd, Docker and `git`, on the same private network as Uptime Kuma
  and the servers, x64 or arm64, with glibc 2.35 or newer (Ubuntu 22.04, Debian 12).
- A Claude subscription and a token for it from `claude setup-token`, or an API key.

  **Check Anthropic's terms first.** Bots run unattended, and the terms for a subscription
  speak of *ordinary, individual usage* and do not name that. Read
  [their page on authentication and acceptable use](https://code.claude.com/docs/en/legal-and-compliance)
  and decide whether it covers yours. If you are not sure, use an API key:
  [agent-backends.md §3](agent-backends.md#3-authentication-and-the-subscription).
- Uptime Kuma 2 or later.
- The servers Sentinel may read, reachable over SSH from the host. The example names them
  `web-*`.
- A git remote for the bots repo that the host can push to, with a deploy key.

## 1. Install the host

There is no release yet: build the package from a checkout, as at the end of this step, and
run its `install.sh`. Once there is one, take the newest *Bot host* release from
[the releases page](https://github.com/maui1911/CodeScope/releases?q=bots-v), `x86_64` or
`aarch64` as `uname -m` says, and install it:

```sh
version=0.1.0 arch=$(uname -m)
name=codescope-bots-v$version-$arch-linux
base=https://github.com/maui1911/CodeScope/releases/download/bots-v$version
curl -fLO "$base/$name.tar.gz" -O "$base/$name.tar.gz.sha256"
sha256sum -c "$name.tar.gz.sha256" && tar -xzf "$name.tar.gz"
cd "$name" && sudo ./install.sh
```

It puts `codescope-bots` in `/usr/local/bin` and its service next to it, makes the host's
folders, and builds the image each wake runs in. That image holds Claude Code, which npm
gives your server directly, so the release has only what it is built from. The example bots
repo and the servers' wrappers go to `/usr/local/share/codescope-bots`.

A host whose image is missing, or built from other sources, logs `host.wakes_off` with why
and keeps its wakes queued until it is there.

To build from a checkout of this repository instead, with a Rust toolchain:

```sh
cargo build --release -p codescope-bots
bots/package/package.sh target/release/codescope-bots "$(uname -m)" dist
```

The package in `dist` is the same as a release's.

## 2. Make the bots repo

Copy the example into a repository of its own and push it:

```sh
cp -r /usr/local/share/codescope-bots/example-repo ~/ops-bots && cd ~/ops-bots
git init -b main && git add . && git commit -m "Sentinel, read-only"
git remote add origin git@git.example.com:you/ops-bots.git && git push -u origin main
```

Then make it yours:

- `host.json`: `hooks.listen` is the private address and port Kuma posts to. Use one of
  the host's own addresses on the network Kuma is on.
- `connectors.json`: `kuma.url` is where the host reads Kuma's `/metrics`.
- `bots/sentinel/bot.json`: `reach.ssh` and `reach.http` name the servers and sites
  Sentinel may read. A pattern's first label alone may hold `*` or `?`.
- `bots/sentinel/SOUL.md` and `skills/`: how Sentinel works, in your words.

The host refuses a commit with a field it does not know, so a misspelt name fails loudly.

## 3. Put the secrets in place

The host keeps secrets in `/etc/codescope-bots/secrets`, one file each, readable by root
only:

```sh
sudo install -d -m 0700 /etc/codescope-bots/secrets
sudo install -m 0600 ~/.ssh/ops-bots-deploy /etc/codescope-bots/secrets/bots-repo-key
sudo sh -c 'umask 077 && cd /etc/codescope-bots/secrets &&
  printf %s "<token from claude setup-token>" > claude-oauth-token &&
  openssl rand -hex 32 > kuma-hook &&
  printf %s "<a Kuma API key>" > kuma-metrics &&
  ssh-keygen -q -t ed25519 -N "" -C bot-reader -f bot-reader-key'
sudo ls -l /etc/codescope-bots/secrets
```

Everything there but `bot-reader-key.pub` should read `-rw-------` and belong to root. The
whole store is root's: the shell you type in never changes into it.

- `claude-oauth-token` signs Sentinel's wakes in on your subscription.
- `kuma-hook` is the bearer token Kuma sends with each notification (step 6).
- `kuma-metrics` is a Kuma API key (*Settings → API Keys*), for the reconcile that catches
  a notification the host missed.
- `bots-repo-key` is the repo's deploy key, with write access: the host commits what
  Sentinel remembers.
- `bot-reader-key` is the key of the servers' `bot-reader` account (step 5).
  `bot-reader-key.pub` goes to the servers.

Then the servers' host keys, which a wake's `ssh` trusts and nothing else. Check each
fingerprint against the server's own (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`
there):

```sh
ssh-keyscan -t ed25519 web-1 web-2 | sudo tee /etc/codescope-bots/known_hosts
```

## 4. Clone the bots repo and start the host

```sh
sudo install -d -m 0700 /var/lib/codescope-bots
sudo GIT_SSH_COMMAND="ssh -i /etc/codescope-bots/secrets/bots-repo-key -o IdentitiesOnly=yes" \
  git clone git@git.example.com:you/ops-bots.git /var/lib/codescope-bots/repo
```

```sh
sudo systemctl enable --now codescope-bots
journalctl -u codescope-bots -f
```

It says `ops serves on http://127.0.0.1:7341`. A stop (SIGTERM) stops the running wakes,
and the next start resumes them.

## 5. Let Sentinel read the servers

On each server Sentinel may read, a `bot-reader` account runs one command for the host:
`bot-read`, which runs what a wake sends only when it fits one of the `ssh` templates in its
own copy of `reads.json`, word for word, with no shell. The hook in the wake checks the same
templates first; the wrapper is the second lock, on the server's side.

Copy three files into a folder on the server, and run the commands below from it:
`bot-read` from the host's `/usr/local/share/codescope-bots/server`, `reads.json` from the
bots repo, and
`bot-reader-key.pub` from the host's secret store (`sudo cat
/etc/codescope-bots/secrets/bot-reader-key.pub` there).

```sh
sudo useradd --system --create-home --shell /bin/sh bot-reader
sudo usermod -aG docker,systemd-journal bot-reader
sudo install -m 0755 bot-read /usr/local/bin/bot-read
sudo install -d /etc/bot-read && sudo install -m 0644 reads.json /etc/bot-read/reads.json
sudo install -d -m 0700 -o bot-reader -g bot-reader ~bot-reader/.ssh
echo 'restrict,command="/usr/local/bin/bot-read" '"$(cat bot-reader-key.pub)" |
  sudo tee ~bot-reader/.ssh/authorized_keys
sudo chown bot-reader: ~bot-reader/.ssh/authorized_keys
```

`bot-read` needs Python 3. Its `reads.json` is a copy of the bots repo's; a server's copy
may hold fewer templates than the repo's, never more.

The `docker` group lets `docker ps` and `docker logs` run, and it is as strong as root:
anyone who runs `docker` freely owns the server. What keeps `bot-reader` to reads is
`bot-read` as the forced command, with `restrict` (no shell, no forwarding, no pty). Don't
give the account a password or another key.

Check it from the host, with the key and the host keys the wakes use:

```sh
sudo ssh -i /etc/codescope-bots/secrets/bot-reader-key \
  -o UserKnownHostsFile=/etc/codescope-bots/known_hosts bot-reader@web-1 docker ps -a
sudo ssh -i /etc/codescope-bots/secrets/bot-reader-key \
  -o UserKnownHostsFile=/etc/codescope-bots/known_hosts bot-reader@web-1 id
```

The first lists the containers, stopped ones too; the second says `bot-read: refused: 'id' fits no read
command`.

## 6. Point Uptime Kuma at the host

In Kuma, add a notification:

- *Notification Type*: Webhook.
- *Post URL*: `http://<hooks.listen>/hooks/kuma`, such as `http://10.0.0.5:7342/hooks/kuma`.
- *Request Body*: Preset - application/json.
- *Additional Headers*: `{ "Authorization": "Bearer <the contents of kuma-hook>" }`.

Apply it to the monitors Sentinel watches, and press *Test*. The host answers 200 and logs
a `kuma.message` on its host case; no watch matches a test.

## 7. Pair CodeScope

Follow [Pair with a bot host](../guide/how-to/pair-a-bot-host.md): `codescope-bots ctl pair
--scopes read,chat` on the host, and an SSH forward or a reverse proxy with TLS from your
machine, since the API listens on `127.0.0.1` only. Sentinel shows in the sidebar.

## 8. Give a bot hands

Optional, and only once Sentinel's reads tell you what you would have done by hand. An
`ssh-exec` action runs on a server as the `bot-actor` account, whose forced command,
[`bots/server/bot-actor`](../../bots/server/bot-actor), runs an action only from its own copy
of the bots repo's `actions.json`: the host sends the action's id, its input and the command
it expects, and the server builds the command itself and runs it only when the two agree. A
server whose copy differs from the repo's runs nothing for that action.

On the host, make the actor key:

```sh
sudo sh -c 'umask 077 && cd /etc/codescope-bots/secrets &&
  ssh-keygen -q -t ed25519 -N "" -C bot-actor -f bot-actor-key'
```

On each server, with `bot-actor`, `actions.json` and `bot-actor-key.pub` copied there as for
step 5 (`bot-actor` is in `/usr/local/share/codescope-bots/server` too):

```sh
sudo useradd --system --create-home --shell /bin/sh bot-actor
sudo install -m 0755 bot-actor /usr/local/bin/bot-actor
sudo install -d /etc/bot-actor && sudo install -m 0644 actions.json /etc/bot-actor/actions.json
sudo install -d -m 0700 -o bot-actor -g bot-actor ~bot-actor/.ssh
echo 'restrict,command="/usr/local/bin/bot-actor" '"$(cat bot-actor-key.pub)" |
  sudo tee ~bot-actor/.ssh/authorized_keys
sudo chown bot-actor: ~bot-actor/.ssh/authorized_keys
```

Give the account what its actions need and no more: `docker` for `docker restart`, a
`sudoers` line for one `systemctl restart` unit. A server's `actions.json` may hold fewer
actions than the repo's, never more.

Then declare the action in the bots repo's `actions.json` ([README
§5.4](README.md#54-actions-the-hosts-hands)) and list it in the bot's `bot.json`. With
`"policy": { "default": "ask" }` the bot proposes it and it runs once you approve the command
shown; with `auto` for an input, the bot runs it itself and tells you. Either way the result
lands on the case. If the host stops while an action runs, the case asks you whether it took
effect, and the host does not run it again by itself unless the action says `idempotent`.

### Ansible

An `ansible` action runs `ansible-playbook` on the host itself, from a repository of yours
that `host.json` names:

```json
"repos": { "infra": { "url": "git@github.com:me/infra.git", "branch": "main" } }
```

Install `ansible-core` on the host, give the repository a read-only deploy key, and put the
keys in the secret store:

```sh
sudo install -m 0600 ~/.ssh/infra-deploy /etc/codescope-bots/secrets/repo-infra-key
sudo install -m 0600 ~/.ssh/ansible /etc/codescope-bots/secrets/ansible-key
```

`ansible-key` is the key the playbook logs in to the servers with, as the user your inventory
or `ansible.cfg` names; it never leaves the host. The host keeps its clone and the trees it
runs from under `/var/lib/codescope-bots/repos`, runs the playbook from the tree with no
environment but its own, and checks the servers' host keys against
`/etc/codescope-bots/known_hosts`.

A proposed `ansible` action shows on its ask as *checking* first: the host runs the playbook
in check mode, and the ask shows what it would change. It refuses a playbook with a task that
sets `check_mode` to anything but true. When you approve, it runs the check again and runs
the playbook only when the check shows the same at the same commit.

## 9. Add the front desk

Optional. Concierge, in `bots/concierge`, answers customers: it reads each mail or ticket,
drafts the reply, and files the bugs it finds on your board. Its watches name three
connectors the example leaves out, so it sleeps until you add them to `connectors.json` as
[connectors.md](connectors.md) shows: `support`, a mailbox ([§7](connectors.md#7-mail));
`freescout`, if your support runs there ([§8.1](connectors.md#81-freescout)); and `board`
([§13](connectors.md#13-the-board)). Leave out the ones you don't use, and their watches with
them. Put each connector's secrets in the store, as in step 3.

Concierge starts with no actions, like Sentinel: it puts each draft in its reply to you. Give
it hands one at a time in `bots/concierge/bot.json`:

- `mail.draft` and `ticket.note` save the draft where you read it, and run by themselves.
- `board.file` files a bug in *Todo* on the board, by itself.
- `mail.send` and `ticket.reply` always ask: you approve the exact message, or change its words
  in the ask first (CodeScope, *Edit*).

Name your own accounts in `owner.json` (`"email"`, `"freescout"`, `"git"`), so what you write
counts as yours and the rest as a customer's. Then tell it, in `SOUL.md` and its memory, how
you sign and which product is whose.

## Check it works

Stop a container a monitor watches (`docker stop api` on `web-1`). Within a few minutes
Sentinel has an incident case in CodeScope, *Cases*, with the readings it cited as
evidence and its diagnosis. Start the container again: the monitor's *up* attaches to the
same case, and Sentinel asks to resolve it.

If nothing comes:

- `journalctl -u codescope-bots` shows each hook, wake and refusal.
- A notification answered 401 has the wrong bearer token; 404, the wrong connector name.
- `host.wakes_off` says why no wake runs, such as a missing image. A wake that cannot start
  for a missing `claude-oauth-token`, `bot-reader-key` or `known_hosts` ends with that name.

## Update the host

Unpack the new release and run its `sudo ./install.sh`. It builds the new image while the old
host still runs, then stops the host, copies its database and its binary to
`/var/lib/codescope-bots/backup/<time>`, and starts the new one. The running wakes go on
after it. Your secrets, your bots repo and a unit file of your own in `/etc/systemd/system`
stay as they are.

The wrappers on your servers (`bot-read`, `bot-actor`) are copies: when a release changes
one, copy it there again.

To go back, list the copies and put one in place:

```sh
sudo /usr/local/share/codescope-bots/restore.sh
sudo /usr/local/share/codescope-bots/restore.sh <time>
```

The database goes back with the host, as an older host refuses a newer one's. The host then
knows nothing of what happened since the copy: it can read a mail again and ask you again
about what you settled. What it replaces is kept as a copy too.

## Not yet

- The host does not serve TLS itself; the API stays on loopback behind a proxy or tunnel.
- The example's Sentinel has no actions; step 8 gives a bot one.
- Concierge reads what its case holds: the thread or conversation, and an earlier case this
  one follows. It cannot search a customer's older cases yet; the `history` tool has no
  phase.
