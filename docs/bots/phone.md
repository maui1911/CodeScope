# Bots — the phone page

A web page the bot host serves to your phone: what needs you, a case, a
chat with a bot, and a notification when an ask waits. You put it on the
home screen and it opens like an app. Why a page and not Telegram or an
app from a store is in
[ADR-0042](../DECISIONS.md#adr-0042--the-phone-gets-a-page-the-bot-host-serves-not-a-messenger).

[§8](#8-the-parts) says in what order it comes and what is built.

## 1. What it does

- **Needs you:** the open asks of every bot, oldest urgent first, each
  with its question, its options and its whole proposal.
- **A case:** its summary and timeline, and a box to write on it.
- **A bot:** its chat and its cases.
- **Notifications:** an ask that waited too long at the desk
  ([README §5.5](README.md#55-asks-and-needs-you)).
- **The rest of the cockpit:** editing a draft before it goes, a bot's
  memory and its files, pausing a bot, connectors, the plan's usage and
  the log.
- **Bots:** making one, approving who it will be with a tick for each
  right it asks for ([new-bot.md §3](new-bot.md#3-what-you-approve)),
  and removing one.
- **What a bot is connected to:** the form of a service or a mailbox, and
  its key or password
  ([new-bot.md §8.1](new-bot.md#81-how-the-bot-gets-there)).

It carries CodeScope's logo and name, with the host's name beside them.

The phone does what CodeScope does, with two exceptions: pairing a
device, and opening a case in a terminal. What guards it is the
fingerprint (§4), not a list of things it may not do.

The page is plain HTML, CSS and JavaScript in the host's binary, with no
framework, no build step and nothing loaded from another server. It
lives in `bots/src/phone/page/`. Every text goes into it as text, and its
content policy has the browser refuse HTML built from a string. It
approves only a proposal it can show whole, as CodeScope does, and the
hash it sends is that of the proposal on screen. A small service worker
keeps the page's own files on the phone, and nothing of what the host
answers, so the page opens and says so when the host is out of reach. It
keeps one release of them at a time, whole.

A proposal that changes while you read it, because someone edited it in
CodeScope, is marked as changed and cannot be approved until you say that
you read it again.

A list of changes shows each with its tick and the values that differ, and
below them what is the same in each. The button says how many it
approves, and the fingerprint is for exactly those.

Who a bot will be shows as in CodeScope: its soul whole, or the lines that
change, its times in words, its skills, and a tick for each right, none of
them set beforehand. A new proposal in its place starts without ticks. One
that holds what the page does not know is not approved on it.

A form that connects a service or a mailbox shows as in CodeScope, and
its key or password is typed on a screen of its own. The page holds that
only while this screen is there, and keeps it nowhere on the phone. The
fingerprint is for that form with that key. What the service said of a
key it refused stays above the box. The proxy that brings TLS can see
what is typed, as it sees all of the page, so it belongs on a machine
you trust with your keys.

An edit of a proposal is saved as a new one in its place, which you then
approve like any other. Saving and approving each take a fingerprint.

What the page showed is covered when you leave it, and comes back once the
host said that the page is still open. Signing out drops all of it, with
anything half typed. The address names the screen by its id (`#case/c_41`),
so *back* and a reload work; an id says nothing of what is in a case.

To look at it without a host or a phone, `cargo test -p codescope-bots
--lib a_host_for_a_browser -- --ignored --nocapture` serves one with
something to show, on `http://localhost:7443`, and prints a pairing link.

## 2. Reaching the host

The host serves the page on an address of its own, next to the API's and
the hooks' ([host-api.md §1](host-api.md#1-transport)), off unless
`host.json` has it:

```json
"phone": { "listen": "127.0.0.1:7343",
           "url": "https://bots.example-tailnet.ts.net:8443",
           "public": false }
```

- **`listen`** is loopback only. A proxy on the same machine brings TLS.
  A host in a container ([install-a-host.md](install-a-host.md)) keeps
  port 7343 here: the compose file publishes that one, on the machine's
  loopback.
- **`url`** is the page's one address: a name in lowercase, as a passkey
  is bound to one and to no IP address, with a port if it is not 443.
  The host refuses a request whose `Host` is another (421), and one that
  changes something or opens the stream from another `Origin` (403).
  `http://localhost:…` does for development.
- **`public`** says that the proxy is reachable from the internet (§6).
  While it is off, the host answers nothing that came in over Tailscale
  Funnel, so a Funnel switched on by mistake opens nothing.

`host.json` is read for this when the host starts. A host in a dev slot
leaves the address to the real one and logs `phone.off`, as does a host
that cannot have it, which tries again every minute.

With Tailscale, `tailscale serve` puts that address on your tailnet with
a certificate. Your phone then needs Tailscale on to open the page, and
not to be notified: a notification comes through the phone's own push
service. When the host cannot be reached the page says so, with
*Turn on Tailscale and try again*, in place of the browser's error.

Nothing else here needs Tailscale: any proxy on the machine does that
brings a certificate the phone trusts and passes on `Host`, `Origin` and
WebSockets ([the steps](../guide/how-to/pair-a-phone.md#use-a-proxy-of-your-own)).
The host reads no `X-Forwarded-*`. It cannot tell whether such a proxy
is reachable from the internet, as it can with Funnel, so keeping it off
is the owner's part.

The certificate puts the machine's name and the tailnet's name in a
public log. Neither should say whose they are.

The address serves a list of routes of its own and nothing else:

| Route | For |
|---|---|
| the page's own files, for anyone who reaches the address | the page; they hold nothing of the host's |
| the API's routes for bots, memory, files, cases, asks, wakes, connectors, schedules, usage and the log ([host-api.md §3](host-api.md#3-requests)) | the cockpit |
| `GET /v1/phone` | the host's name, which phone this is, and until when the page is open (`open_until`) |
| `GET /v1/phone/stream` | that a case, an ask or a bot changed, by its id, or the plan or a connector (`host`); the page reads it again |
| `POST /v1/phone/pair`, `/unlock`, `/lock`, `/challenge`, `/sign-out` | the phone itself; `/lock` closes the page before its half hour is over |
| `GET`, `POST` and `DELETE /v1/phone/push`, `POST /v1/phone/push/test` | this phone's notifications (§5): how they are, on, off, and one to see that they work; only while the page is open |

The stream is a WebSocket. It opens with `{"ready": true}`, so what
changed before is in what the page reads next, and then sends
`{"cases": ["c_4"], "asks": ["a_2"], "bots": ["sentinel"]}` with what it
has. It closes with 4401 when the host signs the phone out, and with
4403 when the page closes (§4). A phone that
sends nothing for two minutes, not even the answer to a ping that a
browser gives by itself, is gone, and its connection is dropped by then.

A route not on the list is 404 there, so a new route of the API reaches
the phone only when someone adds it and says which lock of §4 it has.

## 3. Pairing a phone

In CodeScope, *Settings → Bot hosts → Phones → Pair a phone* shows a QR
code for ten minutes ([the steps](../guide/how-to/pair-a-phone.md)). On
the phone it opens the page and pairs it. CodeScope asks its PIN for that:
a phone approves `irreversible` actions with its
passkey, so pairing one takes what approving one at the desk does, and a
stolen token alone makes no phone. `ctl pair --phone` prints the same
link on the server, without a PIN. A code works once, as in
[host-api.md §2](host-api.md#2-pairing-and-devices), and only for a
phone. Five wrong ones withdraw the phones' codes and no others, so
nobody at this address can spoil the pairing of a CodeScope. The code
sits behind the `#` of the link, which a browser does not send, so it
reaches no proxy's log.

- A phone is a device of kind `phone`. Its session works only on the
  phone's address, and a CodeScope token only on the API's.
- The session is a cookie no script can read (`__Host-`, `HttpOnly`,
  `Secure`, `SameSite=Strict`). The host keeps its hash.
- A cookie is not bound to a port, so another service under the same host
  name receives it too. Give the bot host a name of its own.
- A browser keeps the cookie for 400 days. Pairing again in the same
  browser signs the phone it was before out.
- CodeScope lists the phones and signs one out at once. Its stream
  closes, and it gets no more notifications.

## 4. The fingerprint

The phone makes a passkey while it pairs. It signs only after the
fingerprint or the screen lock, and the host accepts no signature without
that check. There are two locks:

- **Opening the page** takes it once. The session is then open for 30
  minutes, counted by the host from the fingerprint and not from the last
  tap, so a stolen session cannot keep itself open. Closed, it reads
  nothing and the stream ends. Open, it reads, chats, answers an ask,
  resolves a case and pauses a bot.
- **A heavy change** takes it again, each time: approving a proposal,
  connecting something, making a bot or removing one, changing a bot's memory or a file of it,
  and an answer of which the
  host says that it throws something away: *Take the remote's* for a bots
  repo that cannot sync, *I'll look myself* for a wake the plan stops, and *It
  did* for a run whose outcome is unknown, as the host then deletes a
  sent mail's copies from the Drafts folder.

For a heavy change the host makes a challenge tied to the exact request:
its path, its body and, for a proposal, the hash of what the page showed.
It is good once, for two minutes. Then the host does what it does for
CodeScope ([security.md R4](security.md#r4--approval-is-of-the-bytes)).
A route or a question of the host's that nobody has marked counts as
heavy.

`irreversible` is approved the same way. The passkey stands in for the
PIN CodeScope asks: it needs this phone's session and your finger.

The host takes a passkey only as part of pairing, under the same code. A
phone that lost its passkey is paired again, so a stolen session cannot
add one of its own. Pairing takes the fingerprint, so it also opens the
page.

What the page sends, with every value in base64url:

- **Pairing.** The passkey is made over the challenge `codescope-bots
  pair 7KQ4HX29P`, with the code in capitals and no dashes. `POST
  /v1/phone/pair` takes `{code, device, platform, passkey}`, where
  `passkey` is `{id, client_data, authenticator_data}`. The page asks for
  ES256 and no attestation. One that does not do is a 400, and the code
  stays good.
- **Opening.** `POST /v1/phone/challenge` with `{}` gives `{challenge,
  passkey}`, the second being the ID of the passkey to use. `POST
  /v1/phone/unlock` takes `{id, client_data, authenticator_data,
  signature}` and gives `open_until`.
- **A heavy change.** `/challenge` with `{"change": {method, path,
  body}}`, where `body` is the exact text the page is about to send. The
  request itself then carries the signature, as the same JSON, in the
  header `codescope-fingerprint`.

Closed, a route answers 403 `closed`. A heavy change without a good
signature answers 403 `fingerprint` and changes nothing. The host logs
why a signature was refused, as `phone.refused`. A restart forgets the
open challenges, and the page asks for another.

## 5. Notifications

You turn them on under *Host → Notifications*, and *Send a test* shows
that they arrive. An iPhone has them only for a page on its home screen.
`reach.order` in `owner.json` has to name `phone`; the page says so when
it does not.

Web push, in the host. It encrypts each message to the phone's own key
(RFC 8291), so the push service, Google's for Chrome, sees that a message
came and how large it is, and not what it says.

- It holds the bot's name and that it needs you. `"preview": true` under
  `reach` in `owner.json` adds the question, cut to fit. A bot writes its
  question itself and can quote a customer in it, and a notification can
  show on a locked screen.
- It only opens the page. An answer is given there, next to the whole
  proposal.
- The channel is `phone` in the reach of `owner.json`. The order, the
  wait and the quiet hours apply as they do to every channel.
- An ask answered at the desk replaces its notification with a silent one
  that says so: a browser wants every push to show something.
- The host sends only to the push services it knows by name, so a
  subscription cannot point it at another address: Chrome's
  (`fcm.googleapis.com`, `jmt17.google.com`), Firefox's
  (`updates.push.services.mozilla.com`), Safari's (`web.push.apple.com`)
  and Edge's (`*.notify.windows.com`). The host needs a way out to the
  ones your phones use, on port 443.
- It signs each message with a key of its own, as they ask (RFC 8292),
  and names the CodeScope project as the one to turn to, not the page's
  address: that holds your tailnet's name. It does see the host's IP
  address and the number of the ask.
- The phone that gave the answer takes its own notification away. The
  other phones hear of it.
- Each phone with notifications on hears of every device paired after it,
  at any hour and whatever the reach says: that is for a pairing that was
  not yours.
- A phone that is off gets what came in the last week. One phone's push
  service taking the message is enough; with none, the host tries again,
  every minute at least. `phone.push_failed` in the log and the page
  say why. A service that forgot a phone gets nothing more, and the page
  subscribes again by itself the next time you open it.

## 6. Without Tailscale on the phone

**Tailscale Funnel** gives the same address to the whole internet, so the
phone needs nothing switched on. TLS still ends on your own machine;
Tailscale's relays pass it on encrypted. It is off by default, and takes
two switches: `tailscale funnel` on the machine, and `"public": true` in
`host.json`, which counts from the host's next start.

What changes with `"public": true`:

- Anything without a valid session gets an empty 404, the page itself
  included, and the same one for every path. A stranger learns that
  something answers, and not what. When the host cannot look a session
  up, its answer is an empty 503, so that a phone does not take itself
  for signed out.
- Pairing is off, and no link is made. A phone is paired at home first;
  one that was paired stays so, as the address is the same.
- A stranger costs the host little. They are answered before their body
  is read and without a look at the database, and they fill no log. A
  body is at most 64 KiB, headers have 10 seconds, and connections are
  capped; a request of a paired phone moves to one of 64 places that
  strangers cannot take.
- `irreversible` approvals, memory and files stay at the desk, and so do
  making a bot, approving who it is and removing it, connecting a service
  or a mailbox, and an answer that throws something away (§4): a mistake in the host's code then costs less.
- The host case notes it, also when it ends, and a host that cannot
  write that down does not serve the page. The Control room shows
  *The phone page is public.*

An address that keeps failing does not wait longer each time, as was the
plan. There is nothing to guess: a session is 256 random bits, and no code
is taken. Having someone wait only keeps their connection open, which is
what they would want.

What stays: the whole page rests on the host's own code being right, with
nobody's login in front of it. That is the price of not needing a VPN.

## 7. What an attacker gets

| With | They can | They cannot |
|---|---|---|
| the address, private | nothing | — |
| the address, public | see that a server answers | tell what it is, pair, read |
| a stolen session, closed | nothing | open it without your finger |
| a stolen session, or the phone itself, within 30 minutes of your fingerprint | read, answer asks without a proposal, and chat: have a bot look up what it may read, remember something, or run an `auto` action | approve, make or remove a bot, change memory or files themselves, throw something away |
| the phone and its screen lock | everything you can, until you sign the phone out | pair another device |
| text in a customer's mail | be shown as text | run as a script: the page builds no HTML from data, and its content policy allows its own script files only |

The screen lock is the weakest of these: whoever knows its code and has
the phone is you. CodeScope signs a lost phone out at once.

## 8. The parts

One pull request each, on the one before.

1. **The address.** *Built.* `phone` in `host.json`, the route list, the cookie
   session, the `Host` and `Origin` checks, the device kind, pairing with
   a link and codes of its own, the phone's stream, listing and signing
   out phones.
2. **The fingerprint.** *Built.* The passkey at pairing, the 30 minutes,
   and the challenge for a heavy change, with a mark on every route and
   every question of the host's. The address serves the cockpit's routes.
3. **The page.** *Built.* *Needs you*, cases, a bot's chat, live through
   the stream, installable, and the notice when the host cannot be
   reached.
4. **The rest of the cockpit.** *Built.* Editing a draft or another
   proposal, memory and its files with what waits for you and *undo*,
   pausing, the plan's usage, connectors and the log on the page.
5. **Reach.** *Built.* The order, the wait and the quiet hours of
   `owner.json` ([README §5.5](README.md#55-asks-and-needs-you)), and
   what each channel was told. Tested without a phone, and nothing is
   sent until part 6 gives it one.
6. **Push.** *Built.* The keys, the subscription, the encryption, and
   `phone` as a channel of the reach.
7. **CodeScope.** *Built.* *Pair a phone* with its QR code, the list,
   signing one out, and the guide. The *Done when* run went well with an
   owner's own phone and host (December 2026).
8. **Public.** *Built.* `"public": true` and Funnel, with the limits of
   §6, tests that attack the address from outside, and a security review
   before it is merged. Not yet run behind a real Funnel.

**Done when:** an urgent ask unanswered at the desk reaches your phone,
and an approval there runs exactly as one in CodeScope.

## 9. To find out

Each is settled in the part that needs it, not assumed here.

- Whether Funnel marks its requests so that the host can tell them from
  the tailnet's. *It does:* `tailscaled` sets `Tailscale-Funnel-Request`
  on each, and takes one off that a stranger sent (its `serve.go`,
  December 2026).
- Whether one port goes from `serve` to Funnel and keeps its address, so
  that a paired phone stays paired. *By its source it does:* Funnel is a
  mark on the port that `serve` already has, and `serve` on that port
  takes it off again. Funnel takes only 443, 8443 and 10000, so `url` uses
  one of those from the start.
- Whether Chrome on Android installs a page from an address only the
  tailnet reaches as an app, or as a shortcut. (Part 3.)
- How soon a push arrives on a phone that has been idle for hours.
  (Part 7.)
