// The phone page (docs/bots/phone.md). What it shows is always what the host last said: the stream
// names what changed, and the page reads that again. Every text goes into the page as text.

import { change, commitRow, connector, editOf, edited, factSource, fileTitle, logJoined, plan, settled, waits } from './cockpit.js';
import { connects } from './connect.js';
import { ago, diffLines, inOrder, joined, lines, movedFrom, proposal, ticked } from './read.js';

const app = document.getElementById('app');
const LATEST = 40;

// ─── Drawing ────────────────────────────────────────────────────────

const el = (tag, props = {}, ...kids) => {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else if (value !== false && value != null) node.setAttribute(key, value === true ? '' : value);
  }
  node.append(...kids.flat(Infinity).filter((kid) => kid != null && kid !== false && kid !== ''));
  return node;
};

const drawing = (size, box, parts) => {
  const make = (tag, values) => {
    const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
    for (const [key, value] of Object.entries(values)) node.setAttribute(key, value);
    return node;
  };
  const svg = make('svg', { viewBox: `0 0 ${box} ${box}`, width: size, height: size, 'aria-hidden': 'true' });
  svg.append(...parts.map(([tag, values]) => make(tag, values)));
  return svg;
};

const ICONS = {
  finger: ['M12 11v3a8 8 0 0 1-1.6 4.8', 'M8.3 17.6A9 9 0 0 0 9 14v-3a3 3 0 0 1 6 0v2.5a12 12 0 0 1-1.4 5.6', 'M5.6 15.4A8 8 0 0 0 6 13v-2a6 6 0 0 1 12 0v2a18 18 0 0 1-.6 4.4', 'M4 8.5A9 9 0 0 1 20.3 8.6'],
  needs: ['M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z', 'M10 20.5h4'],
  cases: ['M4 7h16v12H4z', 'M9 7V4.5h6V7', 'M4 12.5h16'],
  bots: ['M4 5h16v11H11l-4 3.5V16H4z'],
  host: ['M4 5h16v6H4z', 'M4 13h16v6H4z', 'M7.5 8h.01', 'M7.5 16h.01'],
  back: ['M14.5 5.5 8 12l6.5 6.5'],
  go: ['m9.5 6 6 6-6 6'],
  send: ['M12 19V5', 'm6 11 6-6 6 6'],
};
const icon = (name, size = 24) => drawing(size, 24, ICONS[name].map((d) => ['path', { d }]));
const logo = (size) => {
  const svg = drawing(size, 256, [
    ['rect', { width: 256, height: 256, rx: 76, fill: '#0099ff' }],
    ['rect', { x: 128, y: 55, width: 73, height: 73, rx: 20, fill: '#fff' }],
  ]);
  svg.classList.add('logo');
  return svg;
};

// ─── What the page knows ────────────────────────────────────────────

const state = {
  /** `start`, `away` (no host), `unpaired`, `closed` or `open`. */
  at: 'start',
  me: null,
  openUntil: 0,
  /** The host's clock less this phone's. */
  skew: 0,
  bots: [],
  asks: [],
  cases: null,
  older: null,
  /** Cases by id: those of the lists, and the ones read with their timeline. */
  known: new Map(),
  details: new Map(),
  /** Each bot's conversation: a case, or `new`. */
  chats: new Map(),
  botTab: new Map(),
  drafts: new Map(),
  /** How often the draft in each box was sent: a box is drawn anew, empty, when that changes. */
  sent: new Map(),
  shown: new Set(),
  /** The proposal someone reads, by its ask: its id and its hash. */
  seen: new Map(),
  /**
   * The ticks someone turned on a proposal, by its ask, with the hash of that proposal: the rows
   * they left out of a list, or the rights they give a bot.
   */
  turned: new Map(),
  /** The edit of a proposal, by its ask, from *Edit it* until it is saved or dropped. */
  edits: new Map(),
  /**
   * The key or the password someone types for a form, by its ask, with the form it is for. It is
   * kept nowhere else, and only while that screen is there.
   */
  keys: new Map(),
  /** The memory of the bot on show, and its history. */
  memory: null,
  usage: null,
  connectors: [],
  log: null,
  /** How this phone's notifications are, as the host has it. */
  push: null,
  toast: '',
  problem: '',
  busy: false,
  /** The ask whose form the host tries at its service, for this phone. */
  trying: null,
  /** The box the next drawing gives the keyboard to. */
  focus: '',
};

const now = () => Date.now() + state.skew;
const botName = (id) => (id === 'host' ? 'The host' : state.bots.find((bot) => bot.id === id)?.name ?? id);
const askById = (id) => state.asks.find((ask) => ask.id === id);
const priorityOf = (ask) => state.known.get(ask.case)?.priority;
const sent = (key) => {
  state.drafts.delete(key);
  state.sent.set(key, (state.sent.get(key) ?? 0) + 1);
};
const hash = () => {
  try {
    return decodeURIComponent(location.hash.slice(1));
  } catch {
    return '';
  }
};
/** The code of a pairing link. A phone that is paired can be paired again: it lost its passkey. */
const pairing = () => /^pair=(.+)$/.exec(hash())?.[1] ?? '';
const go = (name) => {
  location.hash = name;
};

// ─── The host ───────────────────────────────────────────────────────

class Refused extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

/** The host was not reached, or answered nothing this page knows. */
class Away extends Error {}

async function ask(method, path, body, headers, patience) {
  try {
    return await askOnce(method, path, body, headers, patience);
  } catch (error) {
    // A phone that just woke loses its first request now and then; reading again harms nothing.
    if (method !== 'GET' || !(error instanceof Away)) throw error;
    await new Promise((done) => setTimeout(done, 400));
    return askOnce(method, path, body, headers, patience);
  }
}

async function askOnce(method, path, body, headers, patience = 75000) {
  let answer;
  try {
    answer = await fetch(path, {
      method,
      body,
      headers: { ...(body === undefined ? {} : { 'content-type': 'application/json' }), ...headers },
      // The first question of every read: without Tailscale it would hang, not fail.
      // A change that took a finger can have the host push to the bots repo first.
      signal: AbortSignal.timeout(path === '/v1/phone' ? 6000 : headers ? patience : 15000),
    });
    const date = Date.parse(answer.headers.get('date') ?? '');
    if (date) state.skew = date - Date.now();
    const told = await answer.text();
    if (answer.ok) return told ? JSON.parse(told) : null;
    // All that a page the internet reaches says to a phone it does not know.
    if (answer.status === 404 && !told) throw new Refused('unknown', 'The host doesn’t know this phone, or takes it only over your own network.');
    const error = JSON.parse(told).error;
    throw new Refused(error.code, error.message);
  } catch (error) {
    if (error instanceof Refused) throw error;
    throw new Away();
  }
}

/** Sends a request, and once more with a fingerprint for it when the host asks for one. */
async function call(method, path, value, patience) {
  const body = value === undefined ? undefined : JSON.stringify(value);
  try {
    return await ask(method, path, body);
  } catch (error) {
    if (error.code !== 'fingerprint') throw error;
  }
  const signed = await sign({ method, path, body: body ?? '' });
  return ask(method, path, body, { 'codescope-fingerprint': JSON.stringify(signed) }, patience);
}

const encode = (buffer) =>
  btoa(String.fromCharCode(...new Uint8Array(buffer))).replaceAll('+', '-').replaceAll('/', '_').replaceAll('=', '');
const decode = (text) =>
  Uint8Array.from(atob(text.replaceAll('-', '+').replaceAll('_', '/')), (char) => char.charCodeAt(0));

/** Has the phone sign for opening the page, or for the one request `change` is. */
async function sign(change) {
  const asked = await ask('POST', '/v1/phone/challenge', JSON.stringify(change ? { change } : {}));
  const { id, response } = await navigator.credentials.get({
    publicKey: {
      challenge: decode(asked.challenge),
      allowCredentials: [{ type: 'public-key', id: decode(asked.passkey) }],
      userVerification: 'required',
      timeout: 110000,
    },
  });
  return {
    id,
    client_data: encode(response.clientDataJSON),
    authenticator_data: encode(response.authenticatorData),
    signature: encode(response.signature),
  };
}

async function pair(typed) {
  // As the host reads a code: capitals, no dashes, and the look-alikes it does not use.
  const code = typed.toUpperCase().replace(/[\s-]/g, '').replaceAll('O', '0').replace(/[IL]/g, '1');
  const { id, response } = await navigator.credentials.create({
    publicKey: {
      challenge: new TextEncoder().encode(`codescope-bots pair ${code}`),
      rp: { name: 'CodeScope' },
      user: { id: crypto.getRandomValues(new Uint8Array(16)), name: 'CodeScope', displayName: 'CodeScope' },
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
      authenticatorSelection: {
        authenticatorAttachment: 'platform',
        residentKey: 'discouraged',
        userVerification: 'required',
      },
      attestation: 'none',
    },
  });
  await ask('POST', '/v1/phone/pair', JSON.stringify({
    code,
    device: '',
    platform: /Android/.test(navigator.userAgent) ? 'android' : /iPhone|iPad/.test(navigator.userAgent) ? 'ios' : 'browser',
    passkey: {
      id,
      client_data: encode(response.clientDataJSON),
      authenticator_data: encode(response.getAuthenticatorData()),
    },
  }));
}

// ─── Notifications ──────────────────────────────────────────────────

const canNotify = 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;

/** Not `ready`: without a service worker that waits for ever. */
const pushes = async () => {
  const registration = await navigator.serviceWorker.getRegistration();
  if (!registration) throw new Error('no service worker');
  return registration.pushManager;
};

/** A browser asks its push service, which can leave it without an answer. */
const within = (work) => Promise.race([work, new Promise((_, fail) => setTimeout(() => fail(new Error('the push service does not answer')), 10000))]);

let changing = Promise.resolve();
/** One change of the subscription at a time, or mending it could undo *Turn off*. */
const inTurn = (work) => {
  const mine = changing.then(work);
  changing = mine.catch(() => {});
  return mine;
};

/** Subscribes this browser under the host's key, and tells the host where that is. */
async function subscribe(key, device) {
  const pushManager = await pushes();
  // One from before can be bound to another host's key, or be gone at its service.
  await unsubscribe();
  const made = await within(pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: decode(key) }));
  const { endpoint, keys } = made.toJSON();
  await ask('POST', '/v1/phone/push', JSON.stringify({ device, endpoint, p256dh: keys.p256dh, auth: keys.auth }));
}

async function unsubscribe() {
  if (!canNotify) return;
  const mine = await (await pushes()).getSubscription();
  if (mine) await within(mine.unsubscribe());
}

/** Reads how the notifications are, and mends them: a browser can change its address by itself. */
async function mend(device) {
  let push = await ask('GET', '/v1/phone/push');
  if (canNotify && push.endpoint && Notification.permission === 'granted') {
    try {
      const mine = await (await pushes()).getSubscription();
      if (push.gone || mine?.endpoint !== push.endpoint) {
        await subscribe(push.key, device);
        push = await ask('GET', '/v1/phone/push');
      }
    } catch (error) {
      if (error instanceof Away || error instanceof Refused) throw error;
      // The host screen says that they do not work.
      console.error(error);
      push.gone = true;
    }
  }
  return push;
}

let mending = false;
/** [`mend`] beside the rest, one at a time: the page does not wait for a push service. */
async function readPush() {
  if (mending) return;
  mending = true;
  const whose = state.me?.device;
  try {
    const push = await inTurn(() => mend(whose));
    if (state.at === 'open' && state.me?.device === whose) state.push = push;
    draw();
  } catch (error) {
    // What the next read of the page finds too, and says.
    if (!(error instanceof Away || error instanceof Refused)) console.error(error);
  } finally {
    mending = false;
  }
}

/** Takes away the notifications of what is settled. */
async function tidy() {
  if (!canNotify) return;
  const registration = await navigator.serviceWorker.getRegistration();
  const shown = (await registration?.getNotifications()) ?? [];
  const old = shown.filter(({ tag }) => /^a_/.test(tag) && !askById(tag));
  if (!old.length) return;
  // Asked anew: one can have opened, and rung, since the page read them.
  const open = new Set((await readPages('/v1/asks?limit=500', 'asks')).map((one) => one.id));
  for (const one of old) if (!open.has(one.tag)) one.close();
}

let signedOut = false;
/** Drops all that the host said and all that was typed: the next pairing starts empty. */
function forget() {
  Object.assign(state, { me: null, openUntil: 0, bots: [], asks: [], cases: null, older: null, botCases: null, memory: null, usage: null, connectors: [], log: null, push: null });
  for (const kept of ['known', 'details', 'chats', 'botTab', 'drafts', 'sent', 'shown', 'seen', 'turned', 'edits', 'keys']) state[kept].clear();
  if (!pairing()) history.replaceState(null, '', '/');
}

/** What went wrong, in words; moves the page when that is what it means. */
function explain(error) {
  if (error instanceof Away) {
    state.at = 'away';
    return '';
  }
  if (error.code === 'closed') {
    state.at = 'closed';
    return '';
  }
  if (['unauthorized', 'revoked', 'unknown'].includes(error.code)) {
    // Once: a code that is being typed is a draft too.
    if (!signedOut) forget();
    signedOut = true;
    state.at = 'unpaired';
    return error.code === 'unauthorized' ? '' : error.message;
  }
  if (error instanceof Refused) return error.message;
  // The phone's own: cancelled, timed out, or no fingerprint and no screen lock.
  if (error.name === 'NotAllowedError') return 'Cancelled. Nothing was changed.';
  if (error.name === 'NotSupportedError') return 'This browser has no fingerprint or screen lock to ask.';
  console.error(error);
  return 'That didn’t work. Try again.';
}

const hold = (held) => {
  for (const box of app.querySelectorAll('textarea, input')) box.readOnly = held;
};

/** Runs what a tap does, one at a time. */
async function act(work) {
  if (state.busy) return;
  state.busy = true;
  app.setAttribute('aria-busy', 'true');
  // What is sent is what is in the box: typing on waits until it went.
  hold(true);
  try {
    await work();
  } catch (error) {
    const said = explain(error);
    if (said) toast(said);
  } finally {
    state.busy = false;
    app.removeAttribute('aria-busy');
    hold(false);
  }
  await refresh();
}

// ─── Reading ────────────────────────────────────────────────────────

const keep = (list) => {
  for (const one of list) state.known.set(one.id, one);
};

/** Every item of a paged list. */
async function readPages(path, name) {
  const all = [];
  let next;
  do {
    const page = await ask('GET', next ? `${path}&before=${encodeURIComponent(next)}` : path);
    all.push(...page[name]);
    next = page[name].length ? page.next : undefined;
  } while (next);
  return all;
}

async function readDetail(id) {
  const read = await ask('GET', `/v1/cases/${id}?limit=${LATEST}`);
  keep([read]);
  state.details.set(id, joined(state.details.get(id), read));
}

async function readView() {
  const [kind, ...rest] = hash().split('/');
  const id = rest.join('/');
  if (kind === 'cases') {
    const page = await ask('GET', '/v1/cases?limit=50');
    keep(page.cases);
    // Older pages that were read on request stay below the newest.
    const ids = new Set(page.cases.map((one) => one.id));
    const below = (state.cases ?? []).filter((one) => !ids.has(one) && state.older?.read);
    state.cases = [...page.cases.map((one) => one.id), ...below];
    if (!state.older?.read) state.older = { next: page.next, read: false };
  } else if (kind === 'case' && id) {
    await readDetail(id);
  } else if (kind === 'ask' && askById(id)) {
    const { case: on } = askById(id);
    if (!state.known.has(on)) keep([await ask('GET', `/v1/cases/${on}?limit=1`)]);
  } else if (kind === 'bot' && id) {
    const page = await ask('GET', `/v1/cases?bot=${encodeURIComponent(id)}&limit=50`);
    keep(page.cases);
    const newest = page.cases.find((one) => one.kind === 'chat' && !one.background)?.id ?? 'new';
    const reads = (state.botTab.get(id) ?? 'Chat') === 'Chat' && state.botCases?.bot === id;
    const onShow = reads ? state.botCases.on : 'new';
    const gone = movedFrom(state.chats.get(id), onShow, page.cases);
    if (gone) {
      await readDetail(gone);
      const to = state.details.get(gone)?.case.bot ?? id;
      if (to !== id) {
        state.chats.delete(id);
        if (gone === onShow) return goAlong(gone, id, to);
      }
    }
    const on = state.chats.get(id) ?? newest;
    if (on !== 'new') await readDetail(on);
    state.botCases = { bot: id, cases: page.cases.map((one) => one.id), on };
    if (state.botTab.get(id) === 'Memory' && !state.me.public) {
      const of = `/v1/bots/${encodeURIComponent(id)}/memory`;
      const [view, history] = await Promise.all([ask('GET', of), ask('GET', `${of}/history`)]);
      state.memory = { bot: id, ...view, commits: history.commits };
    }
  } else if (kind === 'host') {
    const [usage, list] = await Promise.all([ask('GET', '/v1/usage'), ask('GET', '/v1/connectors')]);
    state.usage = usage;
    state.connectors = list.connectors;
    readPush();
  } else if (kind === 'log') {
    const page = await ask('GET', '/v1/log?order=newest&limit=60');
    state.log = logJoined(state.log, page);
  }
}

/** The chat on show is the bot `to`'s now: goes there with it, and with what is typed under it. */
function goAlong(chat, from, to) {
  state.botCases = null;
  state.chats.set(to, chat);
  state.botTab.set(to, 'Chat');
  const typed = state.drafts.get(`bot/${from}/${chat}`);
  if (typed) {
    state.drafts.set(`bot/${to}/${chat}`, typed);
    state.drafts.delete(`bot/${from}/${chat}`);
  }
  if (hash() === `bot/${from}`) go(`bot/${to}`);
}

async function readAll(turn) {
  let me;
  try {
    me = await ask('GET', '/v1/phone');
  } catch (error) {
    // Nobody said that the page is open, so it is not.
    state.at = 'away';
    throw error;
  }
  state.me = me;
  signedOut = false;
  if (!me.open_until) {
    state.at = 'closed';
    return;
  }
  state.openUntil = Date.parse(me.open_until);
  if (state.at === 'open') {
    checked = turn;
    uncover();
  }
  const [bots, asks] = await Promise.all([ask('GET', '/v1/bots'), readPages('/v1/asks?limit=500', 'asks')]);
  state.bots = bots.bots;
  // Their case says how urgent they are, and that can change.
  if (asks.length) keep(await readPages('/v1/cases?status=needs_you&limit=200', 'cases'));
  state.asks = inOrder(asks, priorityOf);
  for (const kept of [state.seen, state.edits]) for (const id of kept.keys()) if (!askById(id)) kept.delete(id);
  // Open from here: a view that cannot be read says why, and the rest works.
  state.at = 'open';
  tidy().catch((error) => console.error(error));
  // Once for each time the page was opened; the host screen reads it again.
  if (!state.push && canNotify) readPush();
  await readView();
}

/** Counts each time the page went out of sight or came back, and which of them a read answered. */
let turns = 0;
let checked = 0;
const uncover = () => checked === turns && app.classList.remove('covered');

let reading = null;
let again = false;
/** Reads what is on show again; calls while it reads end in one more read. */
function refresh() {
  // Its half hour is over by the host's clock, whatever the host answers next.
  if (state.at === 'open' && now() >= state.openUntil) {
    state.at = 'closed';
    draw();
  }
  if (reading) {
    again = true;
    return reading;
  }
  reading = (async () => {
    do {
      again = false;
      const turn = turns;
      try {
        await readAll(turn);
        state.problem = '';
      } catch (error) {
        state.problem = explain(error);
      }
      checked = turn;
      draw();
      // Changes that keep coming are read together, a few times a second.
      if (again) await new Promise((done) => setTimeout(done, 300));
    } while (again);
    reading = null;
    follow();
  })();
  return reading;
}

// ─── The stream ─────────────────────────────────────────────────────

let socket = null;
let retry = 1000;
let waiting;

function follow() {
  clearTimeout(waiting);
  if (state.at === 'away' && !document.hidden) waiting = setTimeout(refresh, 5000);
  if (state.at !== 'open' || document.hidden) {
    socket?.close();
    socket = null;
    return;
  }
  if (socket) return;
  const mine = new WebSocket(`${location.origin.replace(/^http/, 'ws')}/v1/phone/stream`);
  socket = mine;
  mine.onmessage = () => {
    retry = 1000;
    refresh();
  };
  mine.onclose = ({ code }) => {
    if (socket !== mine) return;
    socket = null;
    if (code === 4401 || code === 4403) {
      refresh();
      return;
    }
    waiting = setTimeout(refresh, retry);
    retry = Math.min(retry * 2, 30000);
  };
}

// ─── What a tap does ────────────────────────────────────────────────

let toasting;
function toast(text) {
  state.toast = text;
  clearTimeout(toasting);
  toasting = setTimeout(() => {
    state.toast = '';
    app.querySelector('.toast')?.remove();
  }, Math.max(4500, text.length * 60));
}

const unlock = () => act(async () => {
  await ask('POST', '/v1/phone/unlock', JSON.stringify(await sign()));
});

/** Answers `asked` as it is on show: the hash sent is that of the proposal drawn. */
const answer = (asked, value, approves) => act(async () => {
  await call('POST', `/v1/asks/${asked.id}/answer`, value);
  sent(`ask/${asked.id}`);
  toast(approves ? `Approved. ${botName(asked.asker)} carries on.` : 'Answered.');
  if (hash() === `ask/${asked.id}`) go('needs');
});

/**
 * Approves the form of `asked` with what was typed, if it takes a key. The host tries that at the
 * service before it answers, so this can take minutes; what it says of it stays above the box.
 */
const connect = (asked, option, shown, typed) => act(async () => {
  const value = { option, hash: shown, ...(typed?.text.trim() ? { key: typed.text.trim() } : {}) };
  state.trying = asked.id;
  toast('');
  draw();
  try {
    await call('POST', `/v1/asks/${asked.id}/answer`, value, 180000);
  } catch (error) {
    if (typed && error instanceof Away) typed.why = 'The host’s answer got lost. It may be trying this still, so wait a minute.';
    if (!typed || !(error instanceof Refused)) throw error;
    typed.why = error.message;
    if (['key_refused', 'no_answer', 'bad_request'].includes(error.code)) return;
    throw error;
  } finally {
    state.trying = null;
  }
  state.keys.delete(asked.id);
  sent(`ask/${asked.id}`);
  toast('The host tried it. The case says how that went.');
  if (hash() === `ask/${asked.id}`) go(`case/${asked.case}`);
});

/**
 * Sends what was written in `key`'s box. The host takes the same `client_id` once, so a message
 * whose answer got lost is not written twice when it is sent again.
 */
const send = (key, path, more, landed) => act(async () => {
  const draft = state.drafts.get(key);
  const said = draft?.text.trim();
  if (!said) return;
  if (draft.sent !== said) {
    draft.sent = said;
    draft.id = `m_${crypto.randomUUID().replaceAll('-', '')}`;
  }
  const posted = await call('POST', path, { ...more, text: said, client_id: draft.id });
  sent(key);
  state.bottom = true;
  landed(posted.case);
});

// ─── Screens ────────────────────────────────────────────────────────

const button = (kind, label, onclick, finger) =>
  el('button', { class: `btn ${kind}`, type: 'button', onclick }, finger && icon('finger', 22), el('span', {}, label));

const badge = (id) => {
  const bot = state.bots.find((one) => one.id === id);
  const dot = !bot ? '' : bot.paused ? 'off' : bot.needs_you ? 'wait' : bot.working ? 'busy' : 'ok';
  return el('span', { class: `badge ${dot}`, 'aria-hidden': 'true' }, id === 'host' ? 'Ho' : botName(id).slice(0, 2));
};

const minutesLeft = () => Math.max(1, Math.ceil((state.openUntil - now()) / 60000));
const header = (title, back) =>
  el('header', {},
    back
      ? [el('button', { class: 'back', type: 'button', 'aria-label': 'Back', onclick: () => go(back) }, icon('back')), el('b', {}, title)]
      : [logo(26), el('b', {}, 'CodeScope', el('span', { class: 'on' }, state.me?.host ?? ''))],
    el('small', { id: 'left' }, `Open for ${minutesLeft()} min`));

const tabs = (current) =>
  el('footer', { 'data-key': `tabs/${current}/${state.asks.length}` },
    el('nav', {}, [['needs', 'Needs you'], ['cases', 'Cases'], ['bots', 'Bots'], ['host', 'Host']].map(([id, label]) =>
      el('button', { type: 'button', 'aria-current': current === id && 'page', onclick: () => go(id) },
        icon(id), label, id === 'needs' && state.asks.length > 0 && el('i', {}, String(state.asks.length))))));

const writeBox = (key, label, onsend, kind = 'form') => {
  const draft = state.drafts.get(key);
  const grow = (box) => {
    box.style.height = 'auto';
    box.style.height = `${Math.min(box.scrollHeight, 160)}px`;
  };
  const box = el('textarea', {
    id: 'write', rows: 1, maxlength: 20000, placeholder: label, 'aria-label': label,
    oninput: () => {
      state.drafts.set(key, { ...state.drafts.get(key), text: box.value });
      grow(box);
    },
  });
  box.value = draft?.text ?? '';
  box.readOnly = state.busy;
  requestAnimationFrame(() => box.value && grow(box));
  return el(kind, kind === 'form' ? { onsubmit: (event) => { event.preventDefault(); onsend(); } } : {},
    box, el('button', { class: 'send', 'aria-label': 'Send', type: 'submit' }, icon('send', 20)));
};
const compose = (key, label, onsend) =>
  el('footer', { 'data-key': `write/${key}/${label}/${state.sent.get(key)}` }, writeBox(key, label, onsend));

const STATUS = { open: 'Open', needs_you: 'Needs you', resolved: 'Resolved' };
const caseRow = (id) => {
  const one = state.known.get(id);
  return el('button', { class: 'row', type: 'button', onclick: () => go(`case/${id}`) },
    badge(one.bot),
    el('span', { class: 'grow' }, el('b', {}, one.title),
      el('small', {}, `${botName(one.bot)} · ${STATUS[one.status] ?? one.status} · ${ago(one.updated_at, now())}`)),
    icon('go', 20));
};

const wait = (title, back) => [header(title, back), el('main', {}, el('p', { class: 'empty' }, state.problem || 'Reading…')), tabs('')];

const folded = (id, title, body, cls = '') =>
  el('details', {
    class: cls, open: state.shown.has(id),
    ontoggle: (event) => (event.target.open ? state.shown.add(id) : state.shown.delete(id)),
  }, el('summary', {}, title), body);
const output = (text) => el('pre', {}, diffLines(text).map(([tone, line]) => el('span', { class: tone }, `${line}\n`)));

function needs() {
  const count = state.asks.length;
  return [
    header(),
    el('main', {},
      el('h1', {}, count === 0 ? 'Nothing needs you' : count === 1 ? '1 thing needs you' : `${count} things need you`),
      state.asks.map((one) => el('button', { class: 'ask', type: 'button', onclick: () => go(`ask/${one.id}`) },
        el('span', { class: 'who' }, badge(one.asker), el('span', { class: 'grow' }, botName(one.asker)),
          priorityOf(one) === 'urgent' && el('span', { class: 'urgent' }, 'Urgent'), el('span', {}, ago(one.opened_at, now()))),
        el('p', {}, one.question),
        el('span', { class: 'next' },
          [one.options.length ? `${one.options.length} choices` : 'Your own words', one.proposal && 'with a proposal'].filter(Boolean).join(', '),
          icon('go', 20)))),
      count === 0 && el('p', { class: 'empty' }, 'What a bot asks you shows here.')),
    tabs('needs'),
  ];
}

const clock = (at) => new Date(at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
const isToday = (at) => new Date(at).toDateString() === new Date(now()).toDateString();
const until = (at) => (isToday(at) ? clock(at) : `${day(at)}, ${clock(at)}`);
const day = (at) => new Date(at).toLocaleDateString([], { weekday: 'long', day: 'numeric', month: 'long' });

/** The rows of a list, each with its tick; `flip` takes one away, or puts it back. */
function listCard({ same, rows }, on, flip) {
  const said = (value) => el('dd', { class: value ? '' : 'none' }, value ?? 'not sent', value === '' && 'empty');
  const values = (pairs) => el('dl', {}, pairs.map(([name, value]) => [el('dt', {}, name), said(value)]));
  return [
    el('div', { class: 'picks' }, rows.map((row, i) => el('button', {
      class: 'pick', type: 'button', role: 'checkbox', 'aria-checked': String(on.includes(i + 1)), onclick: () => flip(i + 1),
    }, el('i', { 'aria-hidden': 'true' }, on.includes(i + 1) && '✓'), el('span', { class: 'grow' }, el('small', {}, `${i + 1} of ${rows.length}`), values(row))))),
    el('div', {}, el('p', { class: 'note' }, 'The same in each'), values(same)),
  ];
}

/** What a bot wrote, in a box: outside one the card itself speaks, so a bot can't write a line of the card's. */
const words = (said) => el('div', { class: 'words' }, said);

/** A text of a bot's whole, or line by line where it changes; as it is written, as Markdown could hide some of it. */
function wholeOrChanged({ text, changes }) {
  if (!changes) return words(text);
  if (changes.every(([sign]) => sign === '…')) return el('p', { class: 'note' }, 'It stays as it is.');
  const tone = { '+': 'add', '-': 'del', '…': 'note', '': 'stays' };
  return words(changes.map(([sign, line]) => el('div', { class: `change ${tone[sign]}` }, el('span', {}, sign === '-' ? '−' : sign), el('span', {}, line))));
}

/** Who a bot will be, and a tick for each right it asks for. */
function selfCard(bot, on, flip) {
  const was = (said, text) => text !== null && [el('p', { class: 'note' }, said), el('div', { class: 'words was' }, text)];
  const stay = bot.wakes.length === 0 ? 'As it does now.' : bot.wakesStay === 1 ? 'One other stays as it is.' : `${bot.wakesStay} others stay as they are.`;
  return [
    bot.purpose !== null && part('What I am for', words(bot.purpose), was('It was:', bot.purposeWas)),
    bot.soul && part('Who I am', wholeOrChanged(bot.soul)),
    (bot.wakes.length > 0 || bot.wakesStay > 0) && part('When I wake',
      bot.wakes.map((wake) => [
        el('p', {}, wake.when, wake.needsRight && el('b', {}, ' · only with its tick below')),
        wake.was !== null && el('p', { class: 'note' }, `Was: ${wake.was}`),
        words(wake.prompt), was('It was told:', wake.promptWas)]),
      bot.wakesStay > 0 && el('p', { class: 'note' }, stay)),
    bot.skills.length > 0 && part('What I can do', bot.skills.map((skill) => [el('p', {}, `skill: ${skill.name}`), wholeOrChanged(skill)])),
    bot.drops.length > 0 && part('What I give up', bot.drops.map((drop) => el('p', {}, drop))),
    bot.rights.length > 0 && part('I would like to reach', el('p', { class: 'note' }, 'Of these it gets only what you tick.')),
    bot.rights.length > 0 && el('div', { class: 'picks' }, bot.rights.map((right) => el('button', {
      class: 'pick right', type: 'button', role: 'checkbox', 'aria-checked': String(on.includes(right.key)), onclick: () => flip(right.key),
    }, el('i', { 'aria-hidden': 'true' }, on.includes(right.key) && '✓'), el('span', { class: 'grow' }, el('span', {}, right.title), el('small', {}, right.says))))),
    bot.notPossible.length > 0 && part('Not possible yet', words(bot.notPossible.join('\n'))),
  ];
}

const part = (title, ...more) => el('div', { class: 'part' }, el('h2', {}, title), more);
const note = (said) => el('p', { class: 'note' }, said);

/** What a form connects. What came from a service's own pages stands in a box. */
function formCard(form) {
  const sent = (text) => el('div', { class: 'words sent' }, text);
  if (form.kind === 'mailbox') {
    return [
      part('Servers', sent([`in   ${form.readsAt}`, form.sendsAt && `out  ${form.sendsAt}`, `as   ${form.user}`].filter(Boolean).join('\n')), form.found && note(form.found)),
      part('What the bot may do',
        el('p', {}, form.sends ? `${form.bot} drafts answers to the mail it gets, and sends one only after you approved it.` : `${form.bot} can’t send mail from it.`),
        note(`It gets none of the mail yet: ${form.bot} asks you for that next.`)),
      part('Password', el('p', {}, 'Only the host gets it, for these servers; the bot never sees it.'), form.help && el('p', {}, form.help)),
    ];
  }
  const each = (title, requests) => requests.length > 0 && part(title, requests.map((one) =>
    el('div', { class: 'part request' }, el('p', {}, one.id), words([one.what, el('div', { class: 'sent' }, one.sends)]), note(one.says))));
  return [
    part('Address', sent([form.url, ...form.headers].join('\n')), note(`${form.bot} reaches nothing else there.`),
      form.sources.length > 0 && note(`The host read pages of ${form.sources.join(', ')}.`)),
    each('It reads', form.reads),
    each('It changes', form.changes),
    form.key
      ? part('Key', el('p', {}, 'Only the host gets it; the bot never sees it. It goes as:'), sent(form.key.goes),
        form.key.help && [el('p', {}, 'Where you make one, by the service’s pages:'), words(form.key.help)])
      : part('Key', el('p', {}, 'This service asks for none.')),
  ];
}

/** The bot that another bot asks for. What that bot wrote stands in boxes. */
const bornCard = (born) => [
  part('What it is for', words(born.purpose)),
  part('What it hears that you said', words(born.said)),
  part('What it may reach', el('p', {}, 'Nothing yet. It asks you what it still needs to know, and then proposes who it will be; you tick what it may reach.')),
];

function proposalCard(view, on, flip) {
  const bot = view.itself;
  const headed = (title, kind) => el('div', { class: 'head' }, el('b', {}, title), kind && el('span', {}, kind));
  return el('section', { class: 'prop', 'aria-label': 'Proposal' },
    view.action === '~self'
      ? headed(bot?.name ?? 'Who it is', bot && (bot.new ? 'New bot' : 'Change'))
      : connects(view.action)
        ? headed(view.form?.title ?? 'What it connects', view.action === '~mailbox' ? 'Mailbox' : 'Service')
        : view.action === '~bot'
          ? headed(view.born?.name ?? 'A new bot', 'New bot')
          : headed(view.action, view.effect),
    bot && selfCard(bot, on, flip),
    view.form && formCard(view.form),
    view.born && bornCard(view.born),
    (view.rows.length > 0 || view.validUntil) && el('dl', {},
      view.rows.map(([key, value]) => [el('dt', {}, key), el('dd', {}, value)]),
      view.validUntil && [el('dt', {}, 'Valid until'), el('dd', {}, until(view.validUntil))]),
    view.list && listCard(view.list, on, flip),
    view.command && el('pre', {}, view.command),
    view.body && el('div', { class: 'mail' }, view.body),
    view.check && el('div', {}, el('p', { class: 'note' }, view.checkCut ? 'What the check said, cut short' : 'What the check said'), output(view.check)),
    view.refusal && el('p', { class: 'refusal' }, view.refusal));
}

const markOf = ({ id, hash: hashed }) => ({ id, hash: hashed });
/** Whether `view` is another proposal than the one marked. One being checked has no hash yet. */
const isOther = (mark, view) => mark.id !== view.id || (mark.hash !== '' && mark.hash !== view.hash);

function askScreen(id) {
  const one = askById(id);
  if (!one) {
    return [header('Answered', 'needs'), el('main', {}, el('h1', {}, 'This is settled'), el('p', { class: 'sub' }, 'The question was answered, or it was withdrawn.'), button('', 'See what needs you', () => go('needs'))), tabs('needs')];
  }
  const view = proposal(one.proposal);
  const key = `ask/${id}`;
  if (view && !state.seen.has(id)) state.seen.set(id, markOf(view));
  // It became another one under the reader's eyes: nobody approves that with the same tap.
  const changed = Boolean(view) && isOther(state.seen.get(id), view);
  if (view && !changed) state.seen.set(id, markOf(view));
  const edit = state.edits.get(id);
  if (edit) return editScreen(one, view, edit);
  const typed = state.keys.get(id);
  if (typed) return keyScreen(one, view, typed);
  const own = state.shown.has(`own/${id}`);
  // The host refuses it too.
  const isSelf = view?.action === '~self';
  const isForm = connects(view?.action);
  const isBorn = view?.action === '~bot';
  const atDesk = state.me.public && (isSelf || isForm || isBorn || one.proposal?.effect === 'irreversible');
  // What was turned on another proposal says nothing of this one.
  const kept = state.turned.get(id);
  const turned = kept && kept.hash === view?.hash ? kept.ticks : new Set();
  // Of a list every row starts with a tick, and of a bot no right does.
  const rights = view?.itself?.rights.map((right) => right.key);
  const on = view?.list ? ticked(view.list.rows.length, turned) : rights ? rights.filter((right) => turned.has(right)) : null;
  const flip = (tick) => {
    // While an approval waits for the finger, the ticks on show are the ones it is for.
    if (state.busy) return;
    const ticks = new Set(turned);
    if (!ticks.delete(tick)) ticks.add(tick);
    state.turned.set(id, { hash: view.hash, ticks });
    draw();
  };
  const gives = () => {
    if (view.list) return `Approves ${on.length} of ${view.list.rows.length}`;
    if (!rights.length) return 'It asks for no new right';
    return on.length ? `With ${on.length} of the ${rights.length} rights it asks for` : 'Without any of the rights it asks for';
  };
  const choose = (option) => {
    const approves = view?.option === option.key;
    const blocked = approves && (view.refusal !== '' || changed || atDesk || (view.list && on.length === 0));
    const some = approves && on && gives();
    const picked = on && (view.list ? { items: on } : { rights: on });
    const asksFor = approves && view.form?.asksFor;
    const tap = () => {
      if (asksFor) {
        state.keys.set(id, { option: option.key, ...markOf(view), text: '', why: '' });
        state.focus = 'key';
        draw();
      } else if (approves && view.form) connect(one, option.key, view.hash);
      else answer(one, { option: option.key, ...(approves ? { hash: view.hash, ...picked } : {}) }, approves);
    };
    const more = asksFor ? `You give the ${asksFor} next` : approves && state.trying === id ? 'The host is trying it now' : some;
    const node = button(option.recommended ? 'main' : '', [option.label, option.detail && el('small', {}, option.detail), more && el('small', {}, more)], tap, approves && !asksFor);
    node.disabled = blocked;
    return node;
  };
  const fallback = one.options.find((option) => option.key === one.on_expiry);
  return [
    header(botName(one.asker), 'needs'),
    el('main', {},
      el('h1', { class: 'asks' }, one.question),
      one.expires_at && el('p', { class: 'sub' }, `${fallback ? `Without an answer by ${until(one.expires_at)}, “${fallback.label}” counts.` : `It waits until ${until(one.expires_at)}.`}`),
      changed && el('p', { class: 'refusal' }, 'This proposal changed since you read it. Read it again.'),
      view && proposalCard(view, on, flip),
      atDesk && el('p', { class: 'note' }, isSelf ? 'Approve who a bot is in CodeScope: the internet reaches this page.' : isBorn ? 'Make a bot in CodeScope: the internet reaches this page.' : isForm ? 'Connect it in CodeScope: the internet reaches this page.' : 'This can’t be taken back, so approve it in CodeScope: the internet reaches this page.'),
      changed && button('', 'I read the change', () => {
        state.seen.set(id, markOf(view));
        draw();
      }),
      !changed && editOf(one.proposal ?? {}, view) && button('', 'Edit it', () => {
        state.edits.set(id, editOf(one.proposal, view));
        draw();
      }),
      el('div', { class: 'two' },
        button('', 'Open the case', () => go(`case/${one.case}`)),
        button('', own ? 'Pick a choice' : 'Say it yourself', () => {
          if (own) state.shown.delete(`own/${id}`);
          else state.shown.add(`own/${id}`);
          state.focus = 'write';
          draw();
        }))),
    // A change of the proposal draws new buttons, so a tap is always on what is on show.
    el('footer', { 'data-key': `${key}/${own}/${view?.hash}/${changed}/${view?.refusal}/${on}/${state.trying === id}/${state.sent.get(key)}` },
      own || !one.options.length
        ? writeBox(key, `Answer ${botName(one.asker)}`, () => {
          const said = state.drafts.get(key)?.text.trim();
          if (said) answer(one, { text: said }, false);
        })
        : el('div', { class: 'acts' }, one.options.map(choose))),
  ];
}

/** Where the key of a service is typed, or the password of a mailbox. The host tries it, and keeps it only when it works. */
function keyScreen(one, view, typed) {
  const place = `key/${one.id}/${typed.id}`;
  const form = view?.form;
  const what = form?.asksFor || 'key';
  const trying = state.trying === one.id || (one.proposal?.status === 'applying' && !isOther(typed, view));
  const blocked = trying ? 'The host is trying it now.' : !form || isOther(typed, view) ? 'This form changed. Read it again.' : view.refusal;
  const box = el('input', {
    id: 'key', type: 'password', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false', maxlength: 4096,
    oninput: () => {
      typed.text = box.value;
    },
    // The keyboard's own button for a box that is not in a form.
    onkeydown: (event) => event.key === 'Enter' && send(),
  });
  box.value = typed.text;
  box.readOnly = state.busy;
  const back = button('', 'Back to the form', () => {
    if (state.busy) return;
    state.keys.delete(one.id);
    draw();
  });
  const send = () => {
    if (state.busy || blocked) return;
    if (!typed.text.trim() && !form.again) {
      toast(`Type or paste the ${what} first.`);
      draw();
      return;
    }
    connect(one, typed.option, typed.hash, typed);
  };
  const tries = button('main', 'Connect', send, true);
  tries.disabled = blocked !== '';
  const keeps = what === 'password' ? 'The host signs in with it, and keeps it only when that works.' : 'The host tries the reads with it, and keeps it only when they work.';
  return [
    header(botName(one.asker), 'needs'),
    el('main', { 'data-key': `${place}/${blocked}/${typed.why}` },
      el('h1', { class: 'asks' }, `The ${what}`),
      form && el('p', { class: 'sub pre' }, `${form.title}\n${form.goesTo}`),
      blocked ? el('p', { class: 'refusal' }, blocked) : typed.why && el('p', { class: 'refusal' }, typed.why),
      el('div', { class: 'fields' }, el('label', {}, el('span', {}, what === 'password' ? 'Password' : 'Key'), box)),
      el('p', { class: 'sub' }, `${keeps} No bot sees it.${form?.again ? ' Leave it empty to use the key you gave before.' : ''}`)),
    el('footer', { 'data-key': `${place}/${blocked}/try` }, el('div', { class: 'two' }, back, tries)),
  ];
}

/** The proposal's fields to type in. What is saved is a new proposal, which then asks for its own approval. */
function editScreen(one, view, edit) {
  const key = `edit/${one.id}`;
  const gone = !view || !editOf(one.proposal, view);
  const other = !gone && isOther(edit, view);
  const drop = () => {
    state.edits.delete(one.id);
    draw();
  };
  const box = (field) => {
    const node = el(field.long ? 'textarea' : 'input', {
      rows: field.long && 14, autocomplete: 'off', autocapitalize: field.long ? 'sentences' : 'off', spellcheck: field.long ? 'true' : 'false',
      oninput: () => {
        field.text = node.value;
      },
    });
    node.value = field.text;
    node.readOnly = state.busy;
    return el('label', {}, el('span', {}, field.name, field.kind !== 'text' && el('small', {}, ` ${field.kind}`)), node);
  };
  const save = () => {
    const { body, error } = edited(edit);
    if (error) {
      toast(error);
      draw();
      return;
    }
    act(async () => {
      const { proposal: made } = await call('POST', `/v1/asks/${one.id}/revise`, body);
      state.edits.delete(one.id);
      // On show at once, so the edit is not saved twice; who wrote it need not hear it changed.
      state.asks = state.asks.map((asked) => (asked.id === one.id ? { ...asked, proposal: made } : asked));
      state.seen.set(one.id, markOf(made));
      toast('Saved. Approve it when it reads right.');
      draw();
    });
  };
  const blocked = gone ? 'This proposal can no longer be edited.' : other ? 'This proposal changed while you edited it.' : '';
  const keep = button('main', 'Save', save, true);
  keep.disabled = blocked !== '';
  return [
    header(botName(one.asker), 'needs'),
    el('main', { 'data-key': `${key}/${edit.id}/${blocked}` },
      el('h1', { class: 'asks' }, `Edit ${view?.action ?? 'it'}`),
      blocked ? el('p', { class: 'refusal' }, blocked) : el('p', { class: 'sub' }, 'Your version takes the place of this one. Nothing runs until you approve it.'),
      el('div', { class: 'fields' }, edit.fields.map(box))),
    el('footer', { 'data-key': `${key}/${edit.id}/${blocked}/save` },
      el('div', { class: 'two' }, button('', other ? 'Show the new one' : 'Drop the edit', drop), keep)),
  ];
}

function cases() {
  if (!state.cases) return wait();
  const open = state.cases.filter((id) => state.known.get(id).status !== 'resolved');
  const closed = state.cases.filter((id) => state.known.get(id).status === 'resolved');
  const part = (title, ids) => ids.length > 0 && el('section', {}, el('h2', {}, title), el('div', { class: 'rows' }, ids.map(caseRow)));
  return [
    header(),
    el('main', {}, el('h1', {}, 'Cases'), part('Open', open), part('Resolved', closed),
      state.older?.next && button('text', 'Show older cases', () => act(async () => {
        const page = await ask('GET', `/v1/cases?limit=50&before=${encodeURIComponent(state.older.next)}`);
        keep(page.cases);
        state.cases = [...new Set([...state.cases, ...page.cases.map((one) => one.id)])];
        state.older = { next: page.next, read: true };
      }))),
    tabs('cases'),
  ];
}

/** A timeline as rows with their time, or as a chat's bubbles. */
function timeline(detail, chat) {
  let last = '';
  const rows = [];
  for (const line of lines(detail.timeline, state.me.device, botName)) {
    if (chat && line.routine) continue;
    if (day(line.at) !== last) {
      last = day(line.at);
      rows.push(el('div', { class: 'when' }, last));
    }
    const open = line.kind === 'ask' && askById(line.id);
    const what = line.kind === 'output'
      ? [el('span', {}, line.text), line.why && el('p', { class: 'sub' }, line.why),
        (line.command || line.output) && folded(`e/${line.id}`, line.command || 'What it said', [line.output && output(line.output), line.cut && el('p', { class: 'note' }, 'Cut short.')])]
      : line.kind === 'event'
        ? [el('p', { class: 'note' }, line.source, line.outside && ' · from outside'), el('span', {}, line.text), line.body && line.body !== line.text && folded(`e/${line.id}`, 'Read it', el('div', { class: 'mail' }, line.body), 'plain')]
        : line.kind === 'ask'
          ? [el('span', {}, line.text), open && button('main', 'Answer', () => go(`ask/${line.id}`))]
          : line.kind === 'talk' || (line.kind === 'said' && !chat)
            ? [el('p', { class: 'note' }, line.source ?? line.who), el('span', { class: 'pre' }, line.text)]
            : line.text;
    if (chat && line.kind === 'said') rows.push(el('div', { class: `say ${line.mine ? 'me' : ''}` }, line.who.startsWith('You,') && el('p', { class: 'note' }, line.who), line.text));
    else rows.push(el('div', { class: `line ${line.kind} ${line.tone ?? ''}` }, el('time', {}, clock(line.at)), el('div', {}, what)));
  }
  return rows;
}

const earlier = (id) => {
  const detail = state.details.get(id);
  return detail?.older !== undefined && button('text', 'Show earlier', () => act(async () => {
    const page = await ask('GET', `/v1/cases/${id}?limit=${LATEST}&before=${detail.older}`);
    const shown = state.details.get(id);
    if (shown.older !== detail.older) return;
    state.details.set(id, { ...shown, older: page.older, timeline: [...page.timeline, ...shown.timeline] });
  }));
};

function caseScreen(id) {
  const detail = state.details.get(id);
  if (!detail) return wait('Case', 'cases');
  const open = state.asks.find((one) => one.case === id);
  const hosts = detail.kind === 'host';
  const move = (what, done) => act(async () => {
    await call('POST', `/v1/cases/${id}/${what}`, {});
    toast(done);
  });
  return [
    header(botName(detail.bot), 'cases'),
    el('main', {},
      el('h1', {}, detail.title),
      detail.summary && el('p', { class: 'sub' }, detail.summary),
      open && button('main', 'Answer the open question', () => go(`ask/${open.id}`)),
      earlier(id),
      el('section', { class: 'log', 'aria-label': 'Timeline' }, timeline(detail, false)),
      !hosts && (detail.status === 'resolved'
        ? button('text', 'Reopen this case', () => move('reopen', 'The case is open again.'))
        : button('text', 'Resolve this case', () => move('resolve', 'The case is resolved.')))),
    hosts ? tabs('cases') : compose(`case/${id}`, `Message ${botName(detail.bot)}`,
      () => send(`case/${id}`, `/v1/cases/${id}/messages`, {}, (on) => on !== id && go(`case/${on}`))),
  ];
}

function bots() {
  const doing = (bot) => (bot.paused ? 'Paused' : bot.working ? 'Working' : bot.new ? 'Not finished' : bot.purpose);
  return [
    header(),
    el('main', {}, el('h1', {}, 'Bots'),
      el('div', { class: 'rows' }, state.bots.map((bot) => el('button', { class: 'row', type: 'button', onclick: () => go(`bot/${bot.id}`) },
        badge(bot.id),
        el('span', { class: 'grow' }, el('b', {}, bot.name), el('small', {}, doing(bot))),
        icon('go', 20)))),
      !state.me.public && button('', 'New bot', () => go('new'))),
    tabs('bots'),
  ];
}

/** What an owner can begin with; each only opens the conversation. CodeScope has the same ones. */
const SENTENCES = [
  'Watch something, and tell me when it is wrong.',
  'Take in what arrives, and sort it out.',
  'Tell me regularly how things are.',
  'Do a chore I keep putting off.',
];

/** The name a bot that takes what goes to no other starts with. */
const CHIEF = 'Chief';

/** Makes a bot that knows nothing yet; it then asks what it is for, in its chat. */
function newBot() {
  // A bot that takes what goes to no other is offered while the host has none, and first on a new host.
  const offered = !state.bots.some((bot) => bot.by_default);
  const first = offered && state.bots.length === 0;
  const draft = () => state.drafts.get('new') ?? { name: first ? CHIEF : '', note: '', chief: first };
  const type = (field, said) => {
    const typed = { ...draft(), [field]: said };
    state.drafts.set('new', typed);
  };
  // One that was tried before may be there already, so it stays as it was.
  const chief = draft().chief;
  const turn = () => {
    if (state.busy) return;
    const { name: typed } = draft();
    type('chief', !chief);
    if (!chief && !typed.trim()) type('name', CHIEF);
    else if (chief && typed.trim() === CHIEF) type('name', '');
    draw();
  };
  const box = (tag, field, label, more) => {
    const node = el(tag, { ...more, oninput: () => type(field, node.value) });
    node.value = draft()[field];
    node.readOnly = state.busy;
    return [node, el('label', {}, el('span', {}, label), node)];
  };
  const [, name] = box('input', 'name', 'Its name', { id: 'name', maxlength: 40, autocomplete: 'off', autocapitalize: 'words' });
  // Half of what a message may hold: the fingerprint's challenge has the request in it as JSON, escaped twice.
  const [note, wants] = box('textarea', 'note', 'What do you want from it? You can leave this empty.', { id: 'note', rows: 4, maxlength: 10000 });
  const begin = (sentence) => button('', sentence, () => {
    if (state.busy) return;
    note.value = sentence;
    type('note', sentence);
  });
  const make = () => act(async () => {
    const typed = { name: draft().name.trim(), note: draft().note.trim(), chief: draft().chief };
    if (!typed.name) {
      toast('Give it a name first.');
      return;
    }
    // The same again finishes the one of which the answer got lost, and makes no second bot.
    const said = JSON.stringify(typed);
    const kept = draft();
    const id = kept.said === said ? kept.id : `b_${crypto.randomUUID().replaceAll('-', '')}`;
    state.drafts.set('new', { ...kept, said, id });
    const made = await call('POST', '/v1/bots', { name: typed.name, ...(typed.note ? { note: typed.note } : {}), ...(typed.chief ? { by_default: true } : {}), client_id: id }).catch((error) => {
      if (error instanceof Away) toast('The host’s answer got lost. Make it again: that makes no second bot.');
      throw error;
    });
    sent('new');
    state.chats.set(made.bot, made.case);
    state.botTab.set(made.bot, 'Chat');
    // On show at once, also when the next read of the host fails.
    if (!state.bots.some((bot) => bot.id === made.bot)) state.bots = [...state.bots, { id: made.bot, name: typed.name, purpose: '', new: true, by_default: typed.chief }];
    if (hash() === 'new') go(`bot/${made.bot}`);
  });
  if (state.me.public) return [header('New bot', 'bots'), el('main', {}, el('p', { class: 'empty' }, 'Make a bot in CodeScope: the internet reaches this page.')), tabs('bots')];
  return [
    header('New bot', 'bots'),
    el('main', { 'data-key': `new/${state.sent.get('new')}/${chief}` },
      el('p', { class: 'sub' }, 'It starts empty and can reach nothing. It asks what it is for, and then you say who it will be.'),
      (offered || chief) && el('div', { class: 'picks' }, el('button', { class: 'pick right', type: 'button', role: 'checkbox', 'aria-checked': String(chief), onclick: turn },
        el('i', { 'aria-hidden': 'true' }, chief && '✓'),
        el('span', { class: 'grow' }, el('span', {}, 'Make it your Chief'), el('small', {}, 'It takes what you send to no other bot: it answers, gives the chat to the bot it belongs with, or asks you to make one.')))),
      el('div', { class: 'fields' }, name, wants),
      // A Chief's own work is settled.
      !chief && el('div', { class: 'acts begin' }, SENTENCES.map(begin))),
    el('footer', { 'data-key': 'new/make' }, button('main', 'Make it', make, true)),
  ];
}

function botScreen(id) {
  const bot = state.bots.find((one) => one.id === id);
  if (!bot) return [header('Gone', 'bots'), el('main', {}, el('h1', {}, 'This bot is gone'), el('p', { class: 'sub' }, 'It was removed. Its cases are still there to read.'), button('', 'See your bots', () => go('bots'))), tabs('bots')];
  const list = state.botCases?.bot === id && state.botCases;
  if (!list) return wait(bot.name, 'bots');
  const tab = state.botTab.get(id) ?? 'Chat';
  const turn = (what, done) => act(async () => {
    await call('POST', `/v1/bots/${encodeURIComponent(id)}/${what}`);
    toast(done);
  });
  const pick = [
    el('div', { class: 'seg' }, ['Chat', 'Cases', 'Memory'].map((name) =>
      el('button', { type: 'button', 'aria-pressed': String(name === tab), onclick: () => {
        state.botTab.set(id, name);
        state.bottom = name === 'Chat';
        draw();
        refresh();
      } }, name))),
    bot.paused && el('div', { class: 'bar' }, el('span', {}, 'Paused. What comes in waits.'),
      button('', 'Resume', () => turn('resume', `${bot.name} goes on.`))),
  ];
  const remove = () => act(async () => {
    state.shown.delete(`remove/${id}`);
    await call('DELETE', `/v1/bots/${encodeURIComponent(id)}`);
    state.chats.delete(id);
    toast(`${bot.name} is removed.`);
    if (hash() === `bot/${id}`) go('bots');
  });
  const removing = state.shown.has(`remove/${id}`)
    ? [el('p', { class: 'sub' }, `Nothing wakes ${bot.name} any more, and its open cases are closed. Its soul, skills and memory go out of the bots repo, and stay in git’s history.`),
      button('bad', `Yes, remove ${bot.name}`, remove, true)]
    : button('text', `Remove ${bot.name}`, () => {
      state.shown.add(`remove/${id}`);
      state.bottom = true;
      draw();
    });
  if (tab === 'Cases') {
    return [header(bot.name, 'bots'),
      el('main', {}, pick, el('div', { class: 'rows' }, list.cases.map(caseRow)), !list.cases.length && el('p', { class: 'empty' }, 'No cases yet.'),
        !bot.paused && button('text', `Pause ${bot.name}`, () => turn('pause', `${bot.name} is paused. What runs now still finishes.`)),
        !state.me.public && removing),
      tabs('bots')];
  }
  if (tab === 'Memory') {
    const away = el('p', { class: 'empty' }, 'Memory stays in CodeScope while the internet reaches this page.');
    return [header(bot.name, 'bots'), el('main', {}, pick, state.me.public ? away : memory(id)), tabs('bots')];
  }
  const { on } = list;
  const detail = on !== 'new' && state.details.get(on);
  const fresh = () => {
    state.chats.set(id, 'new');
    refresh();
  };
  return [
    header(bot.name, 'bots'),
    el('main', { class: 'talk' }, pick, detail && earlier(on),
      el('div', { class: 'chat' },
        detail ? timeline(detail, true) : el('p', { class: 'empty' }, `Ask ${bot.name} anything. ${bot.purpose}`),
        bot.working && el('p', { class: 'note' }, `${bot.name} is working…`),
        bot.new && !bot.working && !bot.needs_you && el('p', { class: 'note' }, `${bot.name} is not finished: go on with the conversation, and it proposes who it will be.`)),
      detail && button('text', 'Start a new conversation', fresh)),
    compose(`bot/${id}/${on}`, `Message ${bot.name}`, () => {
      const landed = (made) => state.chats.set(id, made);
      if (on === 'new') send(`bot/${id}/${on}`, '/v1/cases', { bot: id }, landed);
      else send(`bot/${id}/${on}`, `/v1/cases/${on}/messages`, {}, landed);
    }),
  ];
}

/** What a bot remembers, what waits for the owner, and how it came to be. */
function memory(id) {
  const kept = state.memory?.bot === id && state.memory;
  if (!kept) return el('p', { class: 'empty' }, 'Reading…');
  const at = `/v1/bots/${encodeURIComponent(id)}/memory`;
  const settle = (accept, ids) => act(async () => {
    const { results } = await call('POST', `${at}/${accept ? 'accept' : 'reject'}`, { pending: ids });
    toast(settled(accept, results));
  });
  const both = (ids, all = '') => el('div', { class: 'two' },
    button('', `Reject${all}`, () => settle(false, ids), true), button('', `Accept${all}`, () => settle(true, ids), true));
  // The host takes fifty at a time, so no more are on show.
  const pending = kept.pending.slice(0, 50);
  const more = kept.pending.length - pending.length;
  const undo = (commit) => act(async () => {
    const { commit: done } = await call('POST', `${at}/revert`, { commit });
    toast(done ? 'Undone.' : 'That was undone already.');
  });
  return [
    kept.pending.length > 0 && el('section', {}, el('h2', {}, 'Waiting for you'),
      el('p', { class: 'sub' }, 'A case with text from outside taught these. None counts until you accept it.'),
      pending.map((one) => {
        const { what, from } = waits(one, now());
        return el('div', { class: 'card' }, el('p', {}, what), el('p', { class: 'note' }, from), both([one.id]));
      }),
      pending.length > 1 && both(pending.map((one) => one.id), more ? ' these 50' : ' all'),
      more > 0 && el('p', { class: 'sub' }, `${more} more ${more === 1 ? 'waits' : 'wait'} after these.`)),
    kept.files.map((file) => el('section', {}, el('h2', {}, fileTitle(file)),
      file.facts.length ? el('ul', { class: 'facts' }, file.facts.map((fact) => el('li', {}, fact.text, el('small', {}, factSource(fact))))) : el('p', { class: 'sub' }, 'Nothing yet.'))),
    kept.commits.length > 0 && el('section', {}, el('h2', {}, 'How it came to be'),
      kept.commits.map((commit) => {
        const row = commitRow(commit, now(), state.me.device);
        return folded(`m/${commit.commit}`, [row.title, el('small', {}, row.undone ? `${row.from} · undone` : row.from)],
          [output(row.diff), row.undoable && button('', 'Undo this', () => undo(commit.commit), true)], 'plain');
      })),
  ];
}

function planCard() {
  if (!state.usage) return null;
  const { windows, lines: said } = plan(state.usage, now(), botName);
  return el('section', {}, el('h2', {}, 'The plan'),
    windows.map((one) => {
      const bar = el('i', {});
      bar.style.width = `${Math.min(one.percent, 100)}%`;
      return el('div', { class: `gauge ${one.full ? 'high' : ''}` },
        el('div', { class: 'head' }, el('b', {}, one.name), el('small', {}, [`${one.percent}%`, one.resets].filter(Boolean).join(' · '))),
        el('div', { class: 'track' }, bar));
    }),
    said.map((line) => el('p', { class: `sub ${line.tone}` }, line.text)));
}

function logScreen() {
  if (!state.log) return wait('Log', 'host');
  let last = '';
  return [
    header('Log', 'host'),
    el('main', {}, el('h1', {}, 'Log'),
      el('section', { class: 'log', 'aria-label': 'Log' }, state.log.entries.map((entry) => {
        const one = change(entry);
        const first = day(one.at) !== last && el('div', { class: 'when' }, last = day(one.at));
        return [first, el('div', { class: 'line' }, el('time', {}, clock(one.at)),
          el('div', {}, el('b', { class: 'kind' }, one.type),
            one.said.length > 0 && el('dl', {}, one.said.map(([key, value]) => [el('dt', {}, key),
              el('dd', {}, key === 'case' && one.case ? el('button', { class: 'link', type: 'button', onclick: () => go(`case/${one.case}`) }, one.case) : value)]))))];
      })),
      state.log.next !== undefined && button('text', 'Show older', () => act(async () => {
        const from = state.log.next;
        const page = await ask('GET', `/v1/log?order=newest&limit=60&before=${from}`);
        // What came in meanwhile may have started the list anew.
        if (state.log.next === from) state.log = { entries: [...state.log.entries, ...page.entries], next: page.next };
      }))),
    tabs('host'),
  ];
}

/** Whether this phone rings, and the button that changes it. */
function notifications() {
  const said = (text, cls = 'sub') => el('p', { class: cls }, text);
  const turnOn = (label) => button('main', label, () => act(async () => {
    // Asked first: a browser shows its question only right after the tap.
    if (await Notification.requestPermission() !== 'granted') {
      toast('The browser does not allow notifications for this page.');
      return;
    }
    await inTurn(() => subscribe(state.push.key, state.me.device));
    toast('Notifications are on.');
  }));
  const parts = () => {
    if (!canNotify) {
      const ios = /iPhone|iPad/.test(navigator.userAgent);
      return [said(ios ? 'Add this page to your home screen first; notifications work from there.' : 'This browser has no notifications.')];
    }
    if (!state.push) return [said('Reading…')];
    const { endpoint, gone, problem, in_reach: inReach } = state.push;
    if (Notification.permission === 'denied') return [said('The browser blocks notifications from this page. Allow them in its settings.')];
    if (!endpoint) return [said('Off. Turn them on to hear when something waits for you, also with Tailscale off.'), turnOn('Turn on notifications')];
    return [
      gone ? said('This phone has to turn them on again.', 'sub bad') : problem ? said(`The last one did not arrive: ${problem}.`, 'sub bad') : said('On. One opens the page; you answer here.'),
      !inReach && said('Questions do not come here yet: add "phone" to the order of reach in owner.json.', 'sub bad'),
      el('div', { class: 'acts' },
        gone ? turnOn('Turn on again') : button('', 'Send a test', () => act(async () => {
          await ask('POST', '/v1/phone/push/test', '{}');
          toast('Sent. It should be here in a moment.');
        })),
        button('text', 'Turn off', () => act(async () => {
          await inTurn(async () => {
            await ask('DELETE', '/v1/phone/push');
            await unsubscribe().catch((error) => console.error(error));
          });
        }))),
    ];
  };
  return el('section', {}, el('h2', {}, 'Notifications'), parts());
}

function hostScreen() {
  return [
    header(),
    el('main', {}, el('h1', {}, state.me.host),
      planCard(),
      state.connectors.length > 0 && el('section', {}, el('h2', {}, 'Connectors'),
        el('div', { class: 'rows' }, state.connectors.map((one) => {
          const { name, ok, about, problems } = connector(one, now());
          return el('div', { class: 'row' }, el('span', { class: `dot ${ok ? 'ok' : 'wait'}` }),
            el('span', { class: 'grow' }, el('b', {}, name), el('small', {}, about), problems.map((why) => el('small', { class: 'bad' }, why))));
        }))),
      button('', 'Show the log', () => go('log')),
      notifications(),
      el('section', {}, el('h2', {}, 'This phone'),
        el('p', { class: 'sub' }, `Paired as ${state.me.name}. The page closes by itself 30 minutes after your fingerprint.`)),
      el('div', { class: 'acts' },
        button('', 'Close it now', () => act(() => ask('POST', '/v1/phone/lock', '{}'))),
        state.shown.has('sign-out')
          ? button('bad', 'Yes, sign this phone out', () => act(async () => {
            state.shown.delete('sign-out');
            await ask('POST', '/v1/phone/sign-out', '{}');
            // Not waited for: the host sends nothing more either way.
            inTurn(unsubscribe).catch((error) => console.error(error));
          }))
          : button('text', 'Sign this phone out', () => {
            state.shown.add('sign-out');
            draw();
          }))),
    tabs('host'),
  ];
}

const cover = (title, text, ...more) => [el('div', { class: 'full' }, logo(92), el('h1', {}, title), el('p', {}, text), more)];

function covers() {
  if (state.at === 'start') return [el('div', { class: 'full' }, logo(92))];
  if (state.at === 'away') return cover('Can’t reach the host', state.problem || 'Turn on Tailscale and try again.', button('main', 'Try again', () => act(async () => {})));
  if (state.at === 'closed' && !pairing()) {
    return cover('CodeScope', `Open ${state.me?.host ?? 'the host'} with your fingerprint or screen lock. It stays open for 30 minutes.`, button('main', 'Open', unlock, true));
  }
  const linked = pairing();
  const field = el('input', { id: 'code', autocomplete: 'off', autocapitalize: 'characters', placeholder: '7KQ-4HX-29P', 'aria-label': 'Pairing code' });
  field.value = linked || (state.drafts.get('code') ?? '');
  field.addEventListener('input', () => state.drafts.set('code', field.value));
  const submit = (event) => {
    event.preventDefault();
    const code = field.value.trim();
    if (!code) return;
    act(async () => {
      await pair(code);
      state.drafts.delete('code');
      history.replaceState(null, '', '/');
    });
  };
  return cover('Pair this phone',
    linked ? 'Your fingerprint or screen lock will open CodeScope on this phone.' : `${state.problem ? `${state.problem} ` : ''}Open a pairing link on this phone, or type its code.`,
    el('form', { class: 'pair', onsubmit: submit }, field, el('button', { class: 'btn main', type: 'submit' }, icon('finger', 22), 'Pair')));
}

function screen() {
  const [kind, ...rest] = hash().split('/');
  const id = rest.join('/');
  if (kind === 'ask' && id) return askScreen(id);
  if (kind === 'case' && id) return caseScreen(id);
  if (kind === 'bot' && id) return botScreen(id);
  return ({ cases, bots, new: newBot, host: hostScreen, log: logScreen }[kind] ?? needs)();
}

let drawn = '';
let pressed = false;
let owed = false;
function draw() {
  // Between a finger's down and up nothing moves, or the tap would miss its button.
  owed = pressed;
  if (pressed) return;
  const read = askById(hash().replace(/^ask\//, ''))?.proposal;
  // A check that came in is read from the top too.
  const edits = state.edits.has(hash().slice(4));
  // A key that was typed goes with its screen, and when the page closes, also out of reach of the host.
  const over = !['open', 'away'].includes(state.at) || now() >= state.openUntil;
  for (const id of state.keys.keys()) if (over || hash() !== `ask/${id}` || !askById(id)) state.keys.delete(id);
  const types = state.keys.has(hash().slice(4));
  const reads = read && !edits && !types ? `${read.id}/${read.hash}/${read.status}` : '';
  const place = `${state.at}/${hash()}/${state.botTab.get(hash().slice(4)) ?? ''}/${reads}/${edits}/${types}`;
  const before = app.querySelector('main');
  const same = place === drawn;
  const top = same && before ? before.scrollTop : 0;
  const atEnd = same && before && before.scrollHeight - before.scrollTop - before.clientHeight < 60;
  const next = state.at === 'open' && !pairing() ? screen() : covers();
  // A box someone types in stays the very same one while nothing about it changed.
  const stays = new Map(same ? [...app.children].filter((node) => node.dataset.key).map((node) => [node.dataset.key, node]) : []);
  const nodes = next.map((node) => stays.get(node.dataset.key) ?? node);
  // A code half typed stays too.
  if (same && state.at !== 'away' && document.activeElement?.id === 'code') return;
  for (const node of [...app.children]) if (!nodes.includes(node)) node.remove();
  // Those that stay are not moved, which would take the keyboard away.
  let after = app.firstChild;
  for (const node of nodes) {
    if (node === after) after = node.nextSibling;
    else app.insertBefore(node, after);
  }
  if (state.focus) document.getElementById(state.focus)?.focus();
  state.focus = '';
  if (state.toast) app.append(el('div', { class: 'toast', role: 'status' }, state.toast));
  const main = app.querySelector('main');
  if (main) {
    const talks = main.classList.contains('talk');
    main.scrollTop = state.bottom || (talks && (atEnd || !same)) ? main.scrollHeight : top;
    state.bottom = false;
  }
  drawn = place;
  uncover();
}

addEventListener('pointerdown', () => {
  pressed = true;
});
for (const lifted of ['pointerup', 'pointercancel']) {
  addEventListener(lifted, () => {
    // After the click that follows it.
    setTimeout(() => {
      pressed = false;
      if (owed) draw();
    });
  });
}
addEventListener('hashchange', () => {
  draw();
  refresh();
});
document.addEventListener('visibilitychange', () => {
  // Out of sight the page may be closed or signed out, so it shows nothing until the host was asked.
  turns += 1;
  app.classList.add('covered');
  if (document.hidden) follow();
  else refresh();
});
addEventListener('online', refresh);
setInterval(() => {
  if (state.keys.size && now() >= state.openUntil) draw();
  if (state.at !== 'open' || document.hidden) return;
  if (now() >= state.openUntil) refresh();
  const left = document.getElementById('left');
  if (left) left.textContent = `Open for ${minutesLeft()} min`;
}, 15000);

// Keeps the page itself on the phone, so it can say that the host is out of reach.
if ('serviceWorker' in navigator) {
  const own = { createScriptURL: (url) => (url === '/sw.js' ? url : '') };
  const policy = window.trustedTypes?.createPolicy('worker', own) ?? own;
  // A new release of the page takes over whole; a page that shows the old one loads again, once
  // nothing typed would be lost.
  if (navigator.serviceWorker.controller) {
    navigator.serviceWorker.addEventListener('controllerchange', () => {
      const load = () => (state.busy || state.edits.size || state.keys.size || [...state.drafts.values()].some((draft) => draft.text ?? draft)
        ? setTimeout(load, 3000)
        : location.reload());
      load();
    });
  }
  // A tap on a notification, while the page was there already.
  navigator.serviceWorker.addEventListener('message', ({ data }) => go(data.go));
  navigator.serviceWorker.register(policy.createScriptURL('/sw.js')).catch((error) => console.error(error));
}

draw();
refresh();
