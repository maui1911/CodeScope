// Reads the forms that connect something (docs/bots/new-bot.md §8), as CodeScope does: a service
// with its requests (src/bot_connect.rs) and a mailbox (src/bot_mailbox.rs); and the bot that
// another bot asks for (§7, src/bot_proposed.rs). A form that holds what
// this page does not know, or that it can't show whole, reads as null, and nobody approves that
// here. Like read.js it touches neither the page nor the network (connect.test.mjs).

import { HIDES, empty, isObject, known, must, reads, said, texts } from './self.js';

// On every proposal of an ask; what it would run is absent or empty here.
const EACH = ['id', 'hash', 'status', 'option', 'action', 'effect', 'valid_until', 'bot', 'bot_name', 'name', 'title', 'commits', 'input', 'argv'];
const SERVICE = [...EACH, 'url', 'headers', 'requests', 'key', 'sources', 'again'];
const MAILBOX = [...EACH, 'user', 'reads_at', 'sends_at', 'sends', 'found', 'help'];
const BORN = ['id', 'hash', 'status', 'option', 'action', 'effect', 'valid_until', 'by', 'name', 'purpose', 'said', 'commits', 'input', 'argv'];
const REQUEST = ['id', 'what', 'effect', 'asks', 'input', 'tried_with', 'body', 'form', 'same'];
/** The most a form may hold to be shown whole; what a host makes stays far below it. */
const BYTES_MAX = 200000;
const REQUESTS_MAX = 60;
const HASH_MAX = 100;

/** Whether this page holds every number in `value` as the host sent it. */
export const safe = (value) => {
  if (typeof value === 'number') return !Number.isInteger(value) || Number.isSafeInteger(value);
  return value === null || typeof value !== 'object' || Object.values(value).every(safe);
};

const filled = (value) => {
  must(said(value) !== '');
  return value;
};
const flag = (value) => {
  must(typeof value === 'boolean');
  return value;
};
const list = (value) => {
  must(Array.isArray(value));
  return texts(value);
};

/** What each must be: nothing hides in it, and approving it runs nothing else. */
function whole(data, keys) {
  known(data, keys);
  let bytes = 0;
  const shows = (value) => {
    if (typeof value === 'string') {
      bytes += new TextEncoder().encode(value).length;
      return !HIDES.test(value);
    }
    if (value === null || typeof value !== 'object') return true;
    return Object.entries(value).every(([key, one]) => (Array.isArray(value) || shows(key)) && shows(one));
  };
  must(shows(data) && bytes <= BYTES_MAX && safe(data));
  must(data.effect === 'change' && empty(data.argv) && empty(data.input));
  must(said(data.hash).length <= HASH_MAX);
}

function form(data, keys) {
  whole(data, keys);
  return { title: filled(data.title), bot: filled(data.bot_name) };
}

const EFFECTS = {
  read: 'It changes nothing.',
  change: 'It asks you first, each time.',
  outward: 'It reaches other people. It asks you first, each time.',
  irreversible: 'It can’t be undone. It asks you first, each time.',
};

/** A request the bot may make: its name, what it is for, all that goes out, and what the host says of it. */
function requestOf(data) {
  known(data, REQUEST);
  const effect = filled(data.effect);
  must(Object.hasOwn(EFFECTS, effect));
  let sends = filled(data.asks);
  must([undefined, true, false].includes(data.form));
  if (data.body !== undefined && data.body !== null) {
    sends += `\n${data.form === true ? 'as a form, ' : ''}${JSON.stringify(data.body, null, 2)}`;
  }
  let says = `${EFFECTS[effect]} The bot fills in: ${said(data.input)}.`;
  if (data.same !== undefined && data.same !== null) says += ` The same ${list(data.same).join(' and ')} goes out once.`;
  if (data.tried_with !== undefined && data.tried_with !== null) {
    must(isObject(data.tried_with));
    const inputs = Object.entries(data.tried_with).map(([name, value]) => `${name} ${JSON.stringify(value)}`);
    says += ` The host tries it with ${inputs.join(', ')}.`;
  }
  return { id: filled(data.id), what: filled(data.what), effect, sends, says };
}

function service(data) {
  const { title, bot } = form(data, SERVICE);
  must(Array.isArray(data.requests) && data.requests.length > 0 && data.requests.length <= REQUESTS_MAX);
  const requests = data.requests.map(requestOf);
  must(isObject(data.headers));
  let key = null;
  if (data.key !== null && data.key !== undefined) {
    known(data.key, ['goes', 'help']);
    key = { goes: said(data.key.goes), help: said(data.key.help) };
  }
  return {
    kind: 'service',
    title,
    bot,
    url: filled(data.url),
    headers: Object.entries(data.headers).map(([name, value]) => `${name}: ${said(value)}`),
    reads: requests.filter(({ effect }) => effect === 'read'),
    changes: requests.filter(({ effect }) => effect !== 'read'),
    key,
    sources: list(data.sources),
    // A form for it was approved before, with a key the host may still have.
    again: flag(data.again),
    goesTo: data.url,
    asksFor: key ? 'key' : '',
  };
}

function mailbox(data) {
  const { title, bot } = form(data, MAILBOX);
  const sendsAt = data.sends_at === null || data.sends_at === undefined ? null : filled(data.sends_at);
  const sends = flag(data.sends);
  must(!sends || sendsAt !== null);
  return {
    kind: 'mailbox',
    title,
    bot,
    user: filled(data.user),
    readsAt: filled(data.reads_at),
    sendsAt,
    sends,
    // How the host knows the servers, and where the password comes from if not from the account.
    found: said(data.found),
    help: said(data.help),
    again: false,
    goesTo: data.reads_at,
    asksFor: 'password',
  };
}

/** A `~connect` or `~mailbox` proposal as its ask shows it, or null for one this page can't show whole. */
export const formOf = (data) => reads(() => (data.action === '~mailbox' ? mailbox(data) : service(data)));

/** A `~bot` proposal: the bot it makes and what that hears first, or null for one this page can't show whole. */
export const bornOf = (data) => reads(() => {
  // What the owner said can be more than one line.
  whole({ ...data, said: said(data.said).replace(/[\n\t]/g, ' ') }, BORN);
  const [name, purpose, words] = [data.name, data.purpose, data.said].map(filled);
  must([name, purpose, words, filled(data.by)].every((one) => one.trim() !== ''));
  return { name, purpose, said: words };
});

/** Whether `action` is that of a form that connects something. */
export const connects = (action) => action === '~connect' || action === '~mailbox';

/** What came of an answer to such a form; empty for another answer. */
export function connectLine(answer) {
  if (typeof answer?.connected === 'string') return `; ${answer.connected} is connected`;
  if (typeof answer?.mending === 'string') return '; it does not all work yet, so the host looks again and then asks again';
  return '';
}
