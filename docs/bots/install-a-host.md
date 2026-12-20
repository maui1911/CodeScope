# Install a bot host with Sentinel

How to run a bot host in Docker with Sentinel, the infra watch of
[README §7](README.md#7-the-first-bots), woken by Uptime Kuma and reading your servers over
SSH.

The host and the sandboxes its bots work in are containers that one `docker compose up` starts.
They get no folder of the machine, no Docker socket and no right on the machine, so it takes no
virtual machine and no root service. A bot works in a sandbox without a network, and reaches the
outside through the host only ([security.md §5](security.md#5-the-sandbox)). The bots repo to start from is [`bots/example-repo`](../../bots/example-repo); the
servers' wrapper is [`bots/server/bot-read`](../../bots/server/bot-read). To update a host
that runs, see [Update the host](#update-the-host).

Sentinel starts read-only: its `bot.json` lists no actions, so it can diagnose and propose,
and change nothing.

## What you need

- A Linux machine, x64 or arm64, with Docker Engine 26 or newer and Docker Compose 2.26 or newer,
  on the same private network as Uptime Kuma and the servers. You need to be allowed to use
  `docker`; nothing below asks for root but the optional command in step 4.
- Memory for the sandboxes: each takes up to 2 GB while a bot works in it, and next to nothing
  while it waits. The compose file starts three.
- A Claude subscription and a token for it from `claude setup-token`, or an API key.

  **Check Anthropic's terms first.** Bots run unattended, and the terms for a subscription
  speak of *ordinary, individual usage* and do not name that. Read
  [their page on authentication and acceptable use](https://code.claude.com/docs/en/legal-and-compliance)
  and decide whether it covers yours. If you are not sure, use an API key:
  [agent-backends.md §3](agent-backends.md#3-authentication-and-the-subscription).
- Uptime Kuma 2 or later.
- The servers Sentinel may read, reachable over SSH from the host. The example names them
  `web-*`.
- A git remote for the bots repo that the host can push to, over HTTPS with a token or over SSH
  with a deploy key.

## 1. Get the host

Its releases are the ones named *Bot host* on the
[releases page](https://github.com/maui1911/CodeScope/releases?q=bots-v). Take the newest with the
same first two numbers as your CodeScope: host 0.11.3 goes with CodeScope 0.11.0 and 0.11.1. On the
machine:

```sh
version=0.11.0
from=https://github.com/maui1911/CodeScope/releases/download/bots-v$version
curl -fLO "$from/codescope-bots-$version.tar.gz" -fLO "$from/codescope-bots-$version.tar.gz.sha256"
sha256sum -c "codescope-bots-$version.tar.gz.sha256" &&
  tar -xzf "codescope-bots-$version.tar.gz" && cd codescope-bots
docker compose build
```

That makes two images. The host's is the one we publish, by the digest that the package names. The
sandbox's holds Claude Code, so it is built here: npm gives your machine Claude Code directly; it
is not ours to hand out. Run every `docker compose` command below from this `codescope-bots`
folder.

To run what is on `main` instead, or your own changes, use the `bots` folder of a checkout. The
commands are the same; its first build compiles the host and takes a few minutes:

```sh
git clone https://github.com/maui1911/CodeScope.git && cd CodeScope/bots
docker compose build
```

## 2. Make the bots repo

Copy the example into a repository of its own:

```sh
cp -r example-repo ~/ops-bots
git -C ~/ops-bots init -b main
git -C ~/ops-bots remote add origin git@git.example.com:you/ops-bots.git
```

Make it yours:

- `host.json`: `hooks.listen` is the private address and port Kuma posts to. Use one of the
  machine's own addresses on the network Kuma is on, and keep port 7342: step 4 publishes it.
- `connectors.json`: `kuma.url` is where the host reads Kuma's `/metrics`. The host's own
  `localhost` is its container, so name Kuma by an address or a name on your network.
  `kuma.monitors` picks the monitors Sentinel hears of, by name or number. Without it, an
  outage of any monitor in that Kuma wakes Sentinel, whether or not it posts to the host.
- `bots/sentinel/bot.json`: `reach.ssh` and `reach.http` name the servers and sites
  Sentinel may read. A pattern's first label alone may hold `*` or `?`.
- `bots/sentinel/SOUL.md` and `skills/`: how Sentinel works, in your words.

Then push it:

```sh
git -C ~/ops-bots add . && git -C ~/ops-bots commit -m "Sentinel, read-only"
git -C ~/ops-bots push -u origin main
```

The host refuses a commit with a field it does not know, so a misspelt name fails loudly.

## 3. Put the secrets in place

The host keeps its secrets in a Docker volume of its own, one file each, that no sandbox mounts.
`ctl secret` takes one from the terminal without showing it:

```sh
alias host='docker compose run --rm host'
host codescope-bots ctl secret claude-oauth-token
host codescope-bots ctl secret bots-repo-token
host codescope-bots ctl secret kuma-metrics
host codescope-bots ctl secret kuma-hook --random
host codescope-bots ctl secret bot-reader-key --ssh-key
```

- `claude-oauth-token`, what `claude setup-token` printed, signs Sentinel's wakes in on your
  subscription.
- `bots-repo-token` is a token of the git server that can write to the bots repo: the host
  commits what Sentinel remembers. Make it for an account that reaches that repo and nothing
  else. The host sends it to the repo's own server only, and only over `https`.
- `kuma-metrics` is a Kuma API key (*Settings → API Keys*), for the reconcile that catches
  a notification the host missed.
- `kuma-hook` is the bearer token Kuma sends with each notification (step 6). `--random` makes it
  and shows it.
- `bot-reader-key` is the key of the servers' `bot-reader` account (step 5). `--ssh-key` makes it
  and shows its public half, which goes to the servers.

For a bots repo over SSH, make a deploy key in place of the token, and give its public half write
access on the repo: `host codescope-bots ctl secret bots-repo-key --ssh-key`.

Then the servers' host keys, which a wake's `ssh` trusts and nothing else, with the git server's
among them if the repo goes over SSH. Check each fingerprint against the server's own
(`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` there):

```sh
host sh -c 'ssh-keyscan -t ed25519 web-1 web-2 > /etc/codescope-bots/known_hosts &&
  ssh-keygen -lf /etc/codescope-bots/known_hosts'
```

## 4. Start the host

Write what is yours in a file `.env` next to `compose.yaml`: the bots repo, which the host clones
on its first start, and the machine's private address for the hooks.

```sh
CODESCOPE_BOTS_REPO=https://git.example.com/you/ops-bots.git
CODESCOPE_BOTS_HOOKS=10.0.0.5:7342
```

```sh
docker compose up --detach
docker compose logs --follow host
```

It says `ops serves on http://0.0.0.0:7341`, which is inside its container: the compose file
publishes the API on the machine's `127.0.0.1` only. A stop interrupts the running wakes, and the
next start resumes them. The host and its sandboxes come back by themselves after a reboot.

### The `codescope-bots` command

Don't skip this one: CodeScope's *Open in terminal* and the commands from here on need it. The
package holds a small script that passes `codescope-bots` on to the container. Link it into the
machine's `PATH`, once:

```sh
sudo ln -sf "$PWD/codescope-bots" /usr/local/bin/codescope-bots
codescope-bots --version
```

It prints the host's version. As it is a link, an update of the host brings the newer script along.
Link it again when you move the folder, or go from a checkout to a release. Whoever runs it, also
over SSH, must be able to read that folder and to use `docker`.

Without it, `docker compose exec host codescope-bots` does the same for `ctl`, and *Open in
terminal* ends with `codescope-bots: command not found`.

### More bots at once

You can have any number of bots. A wake waits in the queue until a sandbox is free, urgent ones
first. As many run at once as there are sandboxes, up to `max_wakes` in `host.json` and
`parallel_wakes` in each `bot.json`. To add a fourth, copy `compose.override.example.yaml` to
`compose.override.yaml`, raise `max_wakes`, and run `docker compose up --detach` again. The host
finds it by itself. For a fifth, copy the block in that file and count on in its name and its five
folders, up to eight. Keep one more sandbox than `max_wakes` for a session you open in a terminal.

Leave `compose.yaml` as it is: an update replaces it, and leaves `compose.override.yaml` and `.env`
alone.

## 5. Let Sentinel read the servers

On each server Sentinel may read, a `bot-reader` account runs one command for the host:
`bot-read`, which runs what a wake sends only when it fits one of the `ssh` templates in its
own copy of `reads.json`, word for word, with no shell. The hook in the wake checks the same
templates first; the wrapper is the second lock, on the server's side.

Copy three files into a folder on the server, and run the commands below from it:
`bot-read` from `bots/server` in the checkout, `reads.json` from the bots repo, and
`bot-reader-key.pub`, the public half step 3 showed (`docker compose exec host cat
/etc/codescope-bots/secrets/bot-reader-key.pub` shows it again).

```sh
sudo useradd --system --create-home --shell /bin/sh bot-reader
sudo install -m 0755 bot-read /usr/local/bin/bot-read
sudo install -d /etc/bot-read && sudo install -m 0644 reads.json /etc/bot-read/reads.json
sudo install -d -m 0700 -o bot-reader -g bot-reader ~bot-reader/.ssh
echo 'restrict,command="sudo -n /usr/local/bin/bot-read" '"$(cat bot-reader-key.pub)" |
  sudo tee ~bot-reader/.ssh/authorized_keys
sudo chown bot-reader: ~bot-reader/.ssh/authorized_keys
sudo tee /etc/sudoers.d/bot-reader <<'END'
Defaults:bot-reader env_keep += "SSH_ORIGINAL_COMMAND"
bot-reader ALL=(root) NOPASSWD: /usr/local/bin/bot-read ""
END
sudo chmod 0440 /etc/sudoers.d/bot-reader && sudo visudo -c
```

`bot-read` needs Python 3. Put `from="<the host's address>",` in front of `restrict` to take the
key from the host's machine only.

`docker` and the journal take root or a group as strong as root, so the account gets neither:
it may run `bot-read` as root, without an argument, and nothing else. `restrict` keeps the key
from a shell, forwarding and a terminal. Don't give the account a password, another key or the
`docker` group.

Check it from the host, with the key and the host keys the wakes use:

```sh
read_as() { docker compose exec host ssh -i /etc/codescope-bots/secrets/bot-reader-key "$@"; }
read_as bot-reader@web-1 docker ps -a
read_as bot-reader@web-1 id
```

The first lists the containers, stopped ones too; the second says `bot-read: refused: 'id' fits no read
command`.

### What a bot may read here

A server's `reads.json` is a copy of the bots repo's, and may allow less than the repo's, never
more. Take out the lines a server should not answer. Logs are where secrets and customers' data
turn up, so name the containers whose logs a bot may read, in place of the line with
`{container}`:

```json
{ "id": "logs-web", "argv": ["ssh", "{host}", "docker", "logs", "--tail", "{lines}", "web"] },
{ "id": "logs-api", "argv": ["ssh", "{host}", "docker", "logs", "--tail", "{lines}", "api"] },
```

The same goes for `{unit}` in `journal`. The repo's own `reads.json` keeps its slots; a read the
server does not allow comes back to the bot as refused.

## 6. Point Uptime Kuma at the host

In Kuma, add a notification:

- *Notification Type*: Webhook.
- *Post URL*: `http://<hooks.listen>/hooks/kuma`, such as `http://10.0.0.5:7342/hooks/kuma`.
- *Request Body*: Preset - application/json.
- *Additional Headers*: `{ "Authorization": "Bearer <kuma-hook, as step 3 showed it>" }`.

Apply it to the monitors Sentinel watches, the same as in `kuma.monitors`, and press *Test*.
The host answers 200 and logs a `kuma.message` on its host case; no watch matches a test.

## 7. Pair CodeScope

Follow [Pair with a bot host](../guide/how-to/pair-a-bot-host.md): `codescope-bots ctl pair
--scopes read,chat` on the host, and an SSH forward or a reverse proxy with TLS from your
machine, since the API is on the machine's `127.0.0.1` only. Sentinel shows in the sidebar.

To have it on your phone too, follow [Pair a phone with a bot
host](../guide/how-to/pair-a-phone.md). That takes `--scopes read,chat,approve --pin`.

## 8. Give a bot hands

Optional, and only once Sentinel's reads tell you what you would have done by hand. An
`ssh-exec` action runs on a server as the `bot-actor` account, whose forced command,
[`bots/server/bot-actor`](../../bots/server/bot-actor), runs an action only from its own copy
of the bots repo's `actions.json`: the host sends the action's id, its input and the command
it expects, and the server builds the command itself and runs it only when the two agree. A
server whose copy differs from the repo's runs nothing for that action.

On the host, make the actor key:

```sh
codescope-bots ctl secret bot-actor-key --ssh-key
```

On each server, with `bot-actor`, `actions.json` and `bot-actor-key.pub` copied there as for
step 5 (`bot-actor` is in `bots/server` too):

```sh
sudo useradd --system --create-home --shell /bin/sh bot-actor
sudo install -m 0755 bot-actor /usr/local/bin/bot-actor
sudo install -d /etc/bot-actor && sudo install -m 0644 actions.json /etc/bot-actor/actions.json
sudo install -d -m 0700 -o bot-actor -g bot-actor ~bot-actor/.ssh
echo 'restrict,command="/usr/local/bin/bot-actor" '"$(cat bot-actor-key.pub)" |
  sudo tee ~bot-actor/.ssh/authorized_keys
sudo chown bot-actor: ~bot-actor/.ssh/authorized_keys
```

When an action needs root, as `docker restart` and `systemctl restart` do, let the account run
`bot-actor` as root and nothing else: the two `sudoers` lines of step 5 with `bot-actor` in both
names, and `command="sudo -n /usr/local/bin/bot-actor"`. Don't give it the `docker` group. A
server's `actions.json` may hold fewer actions than the repo's, never more.

Then declare the action in the bots repo's `actions.json` ([README
§5.4](README.md#54-actions-the-hosts-hands)) and list it in the bot's `bot.json`. With
`"policy": { "default": "ask" }` the bot proposes it and it runs once you approve the command
shown; with `auto` for an input, the bot runs it itself and tells you. Either way the result
lands on the case. If the host stops while an action runs, the case asks you whether it took
effect, and the host does not run it again by itself unless the action says `idempotent`.

### Ansible

An `ansible` action runs `ansible-playbook` in the host's container, from a repository of yours
that `host.json` names:

```json
"repos": { "infra": { "url": "git@github.com:me/infra.git", "branch": "main" } }
```

Add `EXTRA_PACKAGES=ansible-core` to `.env` and run `docker compose up --detach --build`, which
puts Debian's Ansible in the host's image. Give the repository a read-only deploy key, and put
the keys in the secret store:

```sh
codescope-bots ctl secret repo-infra-key < ~/.ssh/infra-deploy
codescope-bots ctl secret ansible-key < ~/.ssh/ansible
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

- `docker compose logs host` shows each hook, wake and refusal.
- A notification answered 401 has the wrong bearer token; 404, the wrong connector name.
- `host.wakes_off` says why no wake runs, such as a sandbox of another build;
  `docker compose logs sandbox-1` is the other side of it. A wake that cannot start
  for a missing `claude-oauth-token`, `bot-reader-key` or `known_hosts` ends with that name.

## Update the host

Unpack the new release over the old one, in the folder that holds `codescope-bots`, and start it:

```sh
version=0.11.1
from=https://github.com/maui1911/CodeScope/releases/download/bots-v$version
curl -fLO "$from/codescope-bots-$version.tar.gz" -fLO "$from/codescope-bots-$version.tar.gz.sha256"
sha256sum -c "codescope-bots-$version.tar.gz.sha256" &&
  tar -xzf "codescope-bots-$version.tar.gz" && cd codescope-bots &&
  docker compose up --detach --build
```

In a checkout it is `git pull && docker compose up --detach --build`. You can go from a checkout to
a release: copy your `.env` and `compose.override.yaml` along, and [link the
command](#the-codescope-bots-command) again. Both use the same volumes.

It builds both images while the old host still runs, then replaces the containers. The running
wakes go on after it. Your secrets and the bots repo are in the volumes, and stay. The images of
before stay too, until you run `docker image prune`.

Nothing updates the host by itself. A release also brings a newer Claude Code and the host's newer
Debian packages, so follow the releases also when you need nothing new. The sandbox's own Debian
packages, and those of `EXTRA_PACKAGES`, come from Debian when you build: `docker compose build
--pull --no-cache` before the last command gets the newest.

The wrappers on your servers (`bot-read`, `bot-actor`) are copies: when an update changes one,
copy it there again. `/usr/local/bin/codescope-bots` needs that only when it is a copy too, as this
guide had it before: `ls -l` shows an arrow for a link. [Link it](#the-codescope-bots-command) once
to be done with that.

A newer host can change the database, and an older one refuses it then. Before it does, it copies
the database to `host.schema-<n>.db` next to it, and says so in its log. To go back over such a
change, first see which copies there are:

```sh
docker compose stop host
docker compose run --rm host sh -c 'cd /var/lib/codescope-bots && ls host.*'
```

Then put the copy with the number you want in place and start the older release, whose package you
need next to the `codescope-bots` folder. Each step runs only when the one before it went well, and
the newer database stays, in the folder `newer`:

```sh
schema=12 version=0.11.0
tar -tzf "../codescope-bots-$version.tar.gz" > /dev/null &&
  docker compose run --rm host sh -ec 'cd /var/lib/codescope-bots
    test -f "host.schema-$0.db"
    mkdir newer && mv host.db* newer/
    cp "host.schema-$0.db" host.db' "$schema" &&
  cd .. && tar -xzf "codescope-bots-$version.tar.gz" && cd codescope-bots &&
  docker compose up --detach --build
```

The host then knows nothing of what happened since the copy: it can read a mail again and ask you
again about what you settled.

Everything the host has is in the volumes `codescope-bots_config`, the secrets, and
`codescope-bots_state`. `docker compose down` keeps them; `docker compose down --volumes` deletes
them for good. To back them up, stop the host first:

```sh
docker compose stop host
docker compose run --rm --no-TTY host tar -C / -cz etc/codescope-bots var/lib/codescope-bots \
  > bots-backup.tar.gz
docker compose start host
```

The file holds your secrets, so keep it as one.

## Not yet

- The host does not serve TLS itself; the API stays on loopback behind a proxy or tunnel.
- The host trusts the certificate authorities its image and its libraries come with, so a git
  server or Kuma behind a private one needs a public certificate.
- `host.json`'s `repos` go over SSH only for Ansible. A bot that reads their code also gets them
  over HTTPS, with the token `repo-<name>-token`.
- The example's Sentinel has no actions; step 8 gives a bot one.
- Concierge finds a customer's older cases by the address the mail server vouches for, or by the
  customer in FreeScout. Two addresses of one customer are two people to it.
