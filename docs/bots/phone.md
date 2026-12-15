# Bots — the phone page

A web page the bot host serves to your phone: what needs you, a case, a
chat with a bot, and a notification when an ask waits. You put it on the
home screen and it opens like an app. Why a page and not Telegram or an
app from a store is in
[ADR-0042](../DECISIONS.md#adr-0042--the-phone-gets-a-page-the-bot-host-serves-not-a-messenger).

Nothing here is built yet; [§8](#8-the-parts) says in what order it comes.

## 1. What it does

- **Needs you:** the open asks of every bot, oldest urgent first, each
  with its question, its options and its whole proposal.
- **A case:** its summary and timeline, and a box to write on it.
- **A bot:** its chat and its cases.
- **Notifications:** an ask that waited too long at the desk
  ([README §5.5](README.md#55-asks-and-needs-you)).

It leaves out what is done better at the desk: memory, a bot's files,
editing a draft, pausing a bot, the log, and pairing. A draft that needs
other words is sent back with a message on the case.

The page is plain HTML, CSS and JavaScript in the host's binary, with no
framework, no build step and nothing loaded from another server.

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
- **`url`** is the page's one address. The host refuses a request whose
  `Host` is another, and one that changes something from another `Origin`.
- **`public`** says that the proxy is reachable from the internet (§6).

With Tailscale, `tailscale serve` puts that address on your tailnet with
a certificate. Your phone then needs Tailscale on to open the page, and
not to be notified: a notification comes through the phone's own push
service. When the host cannot be reached the page says so, with
*Turn on Tailscale and try again*, in place of the browser's error.

The certificate puts the machine's name and the tailnet's name in a
public log. Neither should say whose they are.

The address serves the routes the page uses and nothing else:

| Route | For |
|---|---|
| the page's own files | — |
| `GET /v1/bots`, `/v1/cases`, `/v1/cases/{case}`, `/v1/asks` | reading |
| `GET /v1/phone/stream` | that a case, an ask or a bot changed, by its id |
| `POST /v1/cases`, `/v1/cases/{case}/messages` | chat |
| `POST /v1/asks/{ask}/answer` | an answer, and an approval with a passkey |
| `POST /v1/phone/pair`, `/passkey`, `/push`, `/sign-out` | the phone itself |

A route not on this list is 404 there, so a new route of the API reaches
the phone only when someone adds it here. The stream is the phone's own:
the API's sends every line of the audit log, held memory among it. The
phone's names what changed, and the page reads that again.

## 3. Pairing a phone

In CodeScope, *Settings → Bot hosts → Pair a phone* shows a QR code for
ten minutes. On the phone it opens the page and pairs it. `ctl pair
--phone` prints the same link on the server. A code works once, as in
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
- CodeScope lists the phones and signs one out at once. Its stream
  closes, and it gets no more notifications.

## 4. Answering and approving

An answer without a proposal needs the session, unless the answer itself
does something that cannot be undone. The host's question about a bots
repo it cannot sync is one: *Take the remote's* drops commits. Such an
ask says *Answer in CodeScope*, and the host refuses an answer to it from
a phone. Each kind of question the host asks is marked for the phone or
not, and a new kind is not until someone marks it.

An **approval** also needs the phone's fingerprint or screen lock, each
time:

1. The page shows the whole proposal. A tap on its option asks the host
   for a challenge, which the host ties to that ask, that option and that
   proposal's hash. It is good once, for two minutes.
2. The phone signs it with the passkey it made at pairing, after the
   fingerprint or the screen lock. The host accepts no signature without
   that check.
3. The host checks the signature, then approves by the hash as it does
   for CodeScope ([security.md R4](security.md#r4--approval-is-of-the-bytes)).

The host takes a passkey only as part of pairing, under the same code. A
phone that lost its passkey is paired again, so a stolen session cannot
add one of its own.

**A message or an answer from the phone holds its case back**, as outside
text does, unless it is an approval with the passkey
([security.md R6](security.md#r6--memory-is-input)): what the bot learns
there waits for you in CodeScope, and an `auto` action asks first, unless
the action says `auto_when_tainted`. Otherwise whoever holds a session
could have a bot remember a lie, or run an action no one approves. The
message is still yours to the bot.

So an unlocked phone in someone's hand, or a stolen session, can read and
chat but send no mail. `irreversible` is not approved from a phone: the
page shows it with *Approve in CodeScope*.

## 5. Notifications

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
  subscription cannot point it at another address.

## 6. Without Tailscale on the phone

**Tailscale Funnel** gives the same address to the whole internet, so the
phone needs nothing switched on. TLS still ends on your own machine;
Tailscale's relays pass it on encrypted. It is off by default, and is
built only after a security review of its own (§8, part 7).

What changes with `"public": true`:

- Anything without a valid session gets an empty 404, the page itself
  included. A stranger learns that something answers, and not what.
- Pairing is off. A phone is paired at home first.
- A body is at most 64 KiB, headers have 10 seconds, and connections are
  capped, with places kept for paired phones. An address that keeps
  failing waits longer each time, which never locks out a valid session.
- The host case notes it, and the Control room shows *phone page is
  public*.

What stays: the whole page rests on the host's own code being right, with
nobody's login in front of it. That is the price of not needing a VPN.

## 7. What an attacker gets

| With | They can | They cannot |
|---|---|---|
| the address, private | nothing | — |
| the address, public | see that a server answers | tell what it is, pair, read |
| a stolen session | read cases, chat, have a bot look up what it may read, answer asks without a proposal, until you sign the phone out | approve, answer what stays at the desk, change what a bot remembers, start an `auto` action that is not marked `auto_when_tainted` |
| the unlocked phone | the same | approve without your fingerprint or screen lock |
| the phone and its screen lock | approve up to `outward` | approve `irreversible`, change a bot or its memory |
| text in a customer's mail | be shown as text | run as a script: the page builds no HTML from data, and its content policy allows its own script files only |

## 8. The parts

One pull request each, on the one before.

1. **The address.** `phone` in `host.json`, the route list, the cookie
   session, the `Host` and `Origin` checks, the device kind, pairing with
   a link and codes of its own, the phone's stream, the case a phone
   message holds back, the host's questions that stay at the desk, listing
   and signing out phones.
2. **The page.** A mockup first, for the owner to look at. Then *Needs
   you*, a case, a bot's chat, live through the stream, installable, and
   the notice when the host cannot be reached.
3. **Passkeys.** Made at pairing, asked for on every approval.
4. **Reach.** The order, the wait and the quiet hours of `owner.json`,
   which the host reads and does not act on yet. Tested without a phone.
5. **Push.** The keys, the subscription, the encryption, and `phone` as a
   channel of the reach.
6. **CodeScope.** *Pair a phone* with its QR code, the list, signing one
   out, and the guide. Then the *Done when* run with a real phone, over
   Tailscale.
7. **Public.** `"public": true` and Funnel, with the limits of §6, stubs
   that attack the address from outside, and a security review before it
   is merged.

**Done when:** an urgent ask unanswered at the desk reaches your phone,
and an approval there runs exactly as one in CodeScope, up to `outward`.

## 9. To find out

Each is settled in the part that needs it, not assumed here.

- Whether Funnel marks its requests so that the host can tell them from
  the tailnet's. If it does, the host refuses them while `public` is
  `false`, so a Funnel switched on by mistake opens nothing. (Part 7.)
- Whether one port goes from `serve` to Funnel and keeps its address, so
  that a paired phone stays paired. Funnel takes only 443, 8443 and
  10000, so `url` uses one of those from the start. (Parts 1 and 7.)
- Whether Chrome on Android installs a page from an address only the
  tailnet reaches as an app, or as a shortcut. (Part 2.)
- How soon a push arrives on a phone that has been idle for hours.
  (Part 6.)
