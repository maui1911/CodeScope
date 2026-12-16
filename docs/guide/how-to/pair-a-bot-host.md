# Pair with a bot host

Make this CodeScope a device of a bot host. *Settings → Bot hosts* lists the hosts it is paired
with and whether each one answers. Once paired, the host's bots show in the sidebar and the Control
room; see [Watch your bots and answer their asks](watch-your-bots.md). The bot host itself is
described in [the bots design](../../bots/README.md).

You need a bot host that runs `codescope-bots serve`, and an address on which this machine reaches
the host's API. Until the host serves TLS itself, its machine has the API on `127.0.0.1` only, on
port 7341 unless you moved it:

- On the host's own machine, the address is `127.0.0.1:7341`.
- From another machine, put a reverse proxy with TLS or a tunnel in front of the API and use its
  `https://` address. The proxy must pass WebSockets for `/v1/stream`; with nginx, set
  `proxy_http_version 1.1` and pass the `Upgrade` and `Connection` headers. An SSH forward works
  too: `ssh -L 7341:127.0.0.1:7341 <host>`, then pair with `127.0.0.1:7341`.

## Make a pairing code

On the host, run:

```sh
codescope-bots ctl pair --scopes read,chat
```

Without `codescope-bots` on the machine's `PATH`, run `docker compose exec host codescope-bots ctl
pair …` in the folder the host was started from.

It prints a code such as `Pairing code: 7KQ-4HX-29P (valid 10 minutes, once)`. The scopes say
what this CodeScope may do: `read` sees bots and cases, `chat` adds messages and answers, and
`approve` adds approvals. `--device "Desk"` names the device in the host's list; without it,
CodeScope sends this machine's name, followed by `[dev …]` for a dev build.

### A PIN for irreversible actions

An *irreversible* action, such as dropping a database, is approved only with a PIN. Add `--pin`,
which needs `approve`:

```sh
codescope-bots ctl pair --scopes read,chat,approve --pin
```

It prints the PIN once, six digits, under the code. The host keeps only a hash of it, and
CodeScope keeps nothing: you type it when you approve. A device paired without `--pin` approves
no irreversible action; pair it again to give it one.

## Add the host

1. Open *Settings* with the gear in the status bar and pick *Bot hosts*.
2. Click *+ Add host*.
3. Type the address and the code, and click *Pair*. Case, spaces and dashes in the code don't
   matter. Anything but its nine letters and digits is refused before CodeScope sends it, so a
   whole pasted line doesn't count as a wrong code on the host.

The address takes `https://` for any host. Plain `http://` is for this machine only: `127.0.0.1`,
`localhost` or `[::1]`. An address without a scheme gets `http://` when it is this machine and
`https://` otherwise. A user name, a password, a `?` or a `#` in the address is refused.

A code that is wrong, used or expired is refused in the host's words. Five wrong codes in a row
withdraw every open code, so make a new one with `ctl pair`.

Once you click *Pair*, the pairing is kept even if you close the dialog before the host answers: the
host has spent the code on it by then. A toast says so.

## Read the list

Each row shows the host's name and address, this device's scopes and id, and the day it paired.
CodeScope asks every host who it is when you open the page; the last line says what it found:

| Line | Means |
| --- | --- |
| *Online · codescope-bots 0.0.1* | The host answered with the device's token. |
| *Signed out by the host. Pair again.* | The host ended this device; see below. |
| *No answer: …* | The address, the network, the proxy or TLS failed, with the cause. |
| *Speaks API v2, newer than this CodeScope reads. Update CodeScope.* | The host is newer than this build. |

Pairing again with the same host replaces its row. The device it replaces stays on the host until
you revoke it there.

CodeScope reads `bot_hosts.json` again each time you open the page, so a file you fixed by hand
shows without a restart, and the sidebar and the Control room follow the host at its new address.

*Phones* shows on the row of a host that serves the phone page: see
[Pair a phone with a bot host](pair-a-phone.md).

## Pair again after the host signs you out

`codescope-bots ctl devices revoke <device id>` on the host ends a device at once. Its row then
says *Signed out by the host. Pair again.* Make a new code on the host, click *Pair again*, which
opens the dialog with the address filled in, and type the code. The new pairing takes the row's
place, also when the host was set up again and has a new id.

## Forget a host

*Forget* deletes this CodeScope's device token for the host, after you confirm. The host keeps the
device until you run `codescope-bots ctl devices revoke <device id>` on it; the confirmation names
the id.

## Where the token is kept

CodeScope keeps each host's device token in `bot_hosts.json` in its state folder; see
[Files](../reference/files.md#in-codescopes-folders). On Linux and macOS only your user can read
that file. A dev build keeps its own, so it pairs as a device of its own.

Every program you run can read that file, the agent sessions in CodeScope included. Pair with
`--scopes read,chat` unless you need *approve*, and revoke a device on the host when its token may
have got out. With *approve*, a program that has the token can approve what a bot proposed, but no
irreversible action: that takes the PIN, which is in no file.

CodeScope sends the token over plain `http` only to this machine, and never through a proxy there.
It follows no redirect with it, and reads at most 1 MiB of a host's answer.

When CodeScope can't read `bot_hosts.json`, it leaves the file as it is, says why on the page, and
pairs nothing until the file reads again: a pairing it couldn't keep would spend the code and
leave a device on the host.
