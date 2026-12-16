# Pair a phone with a bot host

A phone opens a page of the host's own: what needs you, the cases, each bot's chat and memory. You
open it with your fingerprint or screen lock, and approve with it. The page works as an app from
your home screen. A question that waits too long at your desk rings the phone, when you turn its
notifications on.

You need a paired host ([Pair with a bot host](pair-a-bot-host.md)), with this CodeScope paired
with `--scopes read,chat,approve --pin`, and something in front of the host that brings TLS. The
steps use [Tailscale](https://tailscale.com) for that, on the host's machine and on the phone. How
it all works is in [the phone page's design](../../bots/phone.md).

## Turn the page on

1. On the host's machine, put Tailscale in front of the page:

   ```sh
   sudo tailscale serve --bg --https=8443 http://127.0.0.1:7343
   ```

   It prints the page's address, such as `https://bots.example-tailnet.ts.net:8443`. It needs
   MagicDNS and HTTPS certificates, both under *DNS* in Tailscale's admin console. The name lands
   in a public list of certificates, so give the machine one that doesn't say whose it is.

2. In the bots repo, add that address to `host.json`:

   ```json
   "phone": { "listen": "127.0.0.1:7343",
              "url": "https://bots.example-tailnet.ts.net:8443" }
   ```

3. In `owner.json`, name the phone after the desk, and say how long a question waits there:

   ```json
   "reach": { "order": ["codescope", "phone"],
              "escalate_after": { "urgent": "5m", "normal": "4h" },
              "quiet": { "from": "22:30", "to": "07:00", "except": "urgent",
                         "tz": "Europe/Amsterdam" } }
   ```

   A priority without a time, here *background*, never rings. Set `tz`: a host in a container has
   the clock of UTC.

4. Push the bots repo and wait a minute, in which the host fetches it. Then restart the host, as it
   reads `phone` only when it starts:

   ```sh
   docker compose restart host
   ```

## Pair the phone

1. Turn Tailscale on on the phone.
2. In CodeScope, open *Settings → Bot hosts* and click *Phones* on the host's row. The button is
   there once the host is online and serves the page; open the settings again after a restart.
3. Click *Pair a phone*. Type a name if you like, and the PIN that `ctl pair --pin` printed for
   this CodeScope, and click *Show the code*. Five wrong PINs in a row block the PIN until you pair
   this CodeScope again.
4. Scan the QR code with the phone's camera, open the link, and tap *Pair*. The phone asks for your
   fingerprint or screen lock. CodeScope says that it is paired and shows it in the list.

The link works once, for ten minutes. It is as good as a key until then, so don't send it to
anyone. *Copy link* is for a phone that can't scan. Without CodeScope at hand, `codescope-bots ctl
pair --phone` on the host prints a link too.

Put the page on your home screen from the browser's menu. An iPhone has notifications only from
there.

## Turn on notifications

On the phone, open *Host* and tap *Turn on notifications*, then *Send a test*. They come through
the push service of the phone's browser, so also with Tailscale off; only opening the page needs
it. A notification says which bot needs you. Add `"preview": true` to `reach` to have the question
in it, which a locked screen shows to anyone.

When one doesn't arrive, *Host* on the phone says why.

## Open it without Tailscale on the phone

Tailscale Funnel puts the page on the internet, so a paired phone opens it with Tailscale off. Only
a phone that is paired sees anything: everyone else gets an empty answer. It does mean that the
internet reaches the host's own code, with nothing in front of it. Notifications don't need this.

1. Pair the phone first. None can be paired while the page is public.
2. In the bots repo, add `"public": true` to `phone` in `host.json`. Push it, wait a minute and
   restart the host.
3. On the host's machine, turn Funnel on for the same port:

   ```sh
   sudo tailscale funnel --bg --https=8443 http://127.0.0.1:7343
   ```

Approving what can't be undone, and a bot's memory, then stay in CodeScope. The Control room shows
*The phone page is public.* under the host.

To go back, run the `tailscale serve` command from above again, which turns Funnel off. Then take
`"public": true` out, push, wait a minute and restart the host. From then on it answers nothing
that comes in over Funnel.

## Sign a phone out

Lost it, or sold it? Click *Phones* on the host's row, then *Sign out*. The page closes at once and
the phone gets no more notifications. The host's own `codescope-bots ctl devices revoke <device
id>` does the same.

Each phone with notifications on hears of every device that is paired after it. If that wasn't you,
sign the new one out.
