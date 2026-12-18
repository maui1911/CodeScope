// Reads who a bot proposes to be (docs/bots/new-bot.md §3), as CodeScope does (src/bot_self.rs):
// what it will be, what changes, and the rights to tick. A proposal that holds what this page does
// not know, or that it can't show whole, reads as null, and nobody approves that here. Like
// read.js it touches neither the page nor the network (self.test.mjs).

/**
 * What draws nothing or turns the text around it, as `hides` of bots-proto has it: a page that
 * shows it shows something else than what goes out. Line breaks and tabs match too.
 */
export const HIDES = new RegExp(
  '[\\p{Cc}\\u{ad}\\u{34f}\\u{61c}\\u{115f}\\u{1160}\\u{17b4}\\u{17b5}\\u{180b}-\\u{180f}\\u{200b}-\\u{200f}'
  + '\\u{2028}-\\u{202e}\\u{2060}-\\u{206f}\\u{2800}\\u{3164}\\u{feff}\\u{ffa0}\\u{fff9}-\\u{fffb}'
  + '\\u{1bca0}-\\u{1bca3}\\u{1d173}-\\u{1d17a}\\u{e0000}-\\u{e0fff}]',
  'u',
);

const KEYS = [
  'id', 'hash', 'status', 'option', 'action', 'effect', 'valid_until', 'bot', 'name', 'new', 'purpose', 'soul',
  'skills', 'watches', 'rights', 'drops', 'not_possible', 'was', 'commits',
  // What the host writes and checks it against; the rest says the same in words.
  'config', 'base', 'drop_files',
  // On every proposal of an ask, absent or empty here.
  'input', 'argv',
];
const WATCH = ['id', 'kind', 'prompt', 'schedule', 'on', 'case', 'priority', 'paused', 'precheck', 'wake', 'reopen_within'];
/** The most that is shown whole, and the longest hash. A host takes far less from a bot. */
const BYTES_MAX = 400000;
const ROWS_MAX = 5000;
const HASH_MAX = 100;
/** Past this many pairs of lines two texts are not compared: the old one goes and the new one comes. */
const COMPARED_MAX = 400000;

/** Something this page does not know or can't show. */
class Unknown extends Error {}
export const must = (holds) => {
  if (!holds) throw new Unknown();
};

export const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const none = (value) => value === undefined || value === null;
export const known = (value, keys) => must(isObject(value) && Object.keys(value).every((key) => keys.includes(key)));
/** A text that has to be there. */
export const said = (value) => {
  must(typeof value === 'string');
  return value;
};
/** One that may be absent: null then. */
const maybe = (value) => (none(value) ? null : said(value));
const each = (value) => {
  must(none(value) || Array.isArray(value));
  return value ?? [];
};
export const texts = (value) => each(value).map(said);
/** Absent, or an object or a list with nothing in it. */
export const empty = (value) => none(value) || (typeof value === 'object' && !Object.keys(value).length);
const own = (value, key) => (isObject(value) && Object.hasOwn(value, key) ? value[key] : null);

const same = (a, b) => {
  if (a === b) return true;
  if (Array.isArray(a) !== Array.isArray(b) || a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => Object.hasOwn(b, key) && same(a[key], b[key]));
};

/** Whether all of `data` is shown as it is: not too much, and nothing hidden but in what the bot has already. */
function shows(data) {
  let bytes = 0;
  let rows = 0;
  const sum = (value, already) => {
    if (typeof value === 'string') {
      bytes += new TextEncoder().encode(value).length;
      rows += value.split('\n').length - 1;
      return already || !HIDES.test(value.replace(/[\n\t]/g, ''));
    }
    if (Array.isArray(value)) {
      rows += value.length;
      return value.every((one) => sum(one, already));
    }
    if (!isObject(value)) return true;
    return Object.entries(value).every(([key, one]) => {
      const unseen = ['config', 'base', 'drop_files'].includes(key);
      const stays = key === 'watch' && same(one, value.was);
      return unseen || sum(one, already || key === 'was' || stays);
    });
  };
  return sum(data, false) && bytes <= BYTES_MAX && rows <= ROWS_MAX;
}

/** `at "monitor.down" of kuma`. The kind of a webhook's event is free text, so it is quoted. */
const eventText = (connector, event) => (event === null ? `at every event of ${connector}` : `at ${JSON.stringify(event)} of ${connector}`);

/** When an action asks the owner, with each rule that differs. */
export function policyText(data) {
  const does = (policy) => {
    const words = { ask: 'it asks you first', auto: 'it runs without asking you', never: 'it never runs' };
    must(typeof policy === 'string' && Object.hasOwn(words, policy));
    return words[policy];
  };
  const otherwise = does(data.policy);
  const rules = each(data.rules);
  if (!rules.length) return `${otherwise.replace('it', 'It')}${data.policy === 'ask' ? ', each time' : ''}`;
  const when = rules.map((rule) => {
    known(rule, ['when', 'policy']);
    must(isObject(rule.when));
    const inputs = Object.entries(rule.when).map(([input, values]) => `${input} ${texts(values).join(' or ')}`);
    return `with ${inputs.join(' and ')} ${does(rule.policy)}`;
  });
  return `${when.join('; ').replace('with', 'With')}; otherwise ${otherwise}`;
}

/** A right to tick: the key an approval names it by, what it is, and what it lets the bot do. */
export function rightOf(data) {
  must(isObject(data));
  const filled = (key) => {
    must(said(data[key]) !== '');
    return data[key];
  };
  const [key, kind, name, what] = ['key', 'kind', 'name', 'says'].map(filled);
  const keys = ['key', 'kind', 'name', 'says'];
  let named = `${kind}:${name}`;
  let right;
  if (kind === 'event') {
    keys.push('event');
    const event = maybe(data.event);
    const joins = key.startsWith('open-case-');
    named = `${joins ? 'open-case-' : ''}${named}${event === null ? '' : `/${event}`}`;
    right = {
      title: `be woken ${eventText(name, event)}`,
      says: joins ? 'It goes on a case that is open already, and opens none.' : 'It opens a case, or goes on the one that is open.',
    };
  } else if (kind === 'action') {
    keys.push('effect', 'policy', 'rules');
    must(['read', 'change', 'outward', 'irreversible'].includes(data.effect));
    right = { title: `action: ${name} (${data.effect})`, says: `${what.replace(/\.+$/, '')}. ${policyText(data)}.` };
  } else {
    const words = { read: 'read', server: 'server', web: 'web address', bot: 'bot', code: 'code' };
    must(Object.hasOwn(words, kind));
    right = { title: `${words[kind]}: ${name}`, says: what };
  }
  known(data, keys);
  must(key === named);
  return { key, ...right };
}

/** `a`, `a and b`, `a, b and c`. */
const listed = (all) => (all.length < 2 ? all.join('') : `${all.slice(0, -1).join(', ')} and ${all.at(-1)}`);

/** `0 7 * * 1-5` as `weekdays at 07:00`; a cron with more to it as it is written. */
export function cronText(cron) {
  const written = `by the cron ${cron}`;
  const fields = cron.split(/\s+/).filter(Boolean);
  const [minute, hours, , , on] = fields;
  const number = (digits) => /^\d{1,2}$/.test(digits);
  if (fields.length !== 5 || fields[2] !== '*' || fields[3] !== '*' || !number(minute)) return written;
  const names = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
  const spans = {
    '*': 'every day', '0-6': 'every day', '1-7': 'every day', '1-5': 'weekdays',
    '0,6': 'weekends', '6,0': 'weekends', '6,7': 'weekends', '6-7': 'weekends',
  };
  const days = on.split(',');
  if (!Object.hasOwn(spans, on) && !days.every((day) => /^[0-7]$/.test(day))) return written;
  const when = Object.hasOwn(spans, on) ? spans[on] : `every ${listed(days.map((day) => names[day]))}`;
  if (hours === '*') return `${when}, every hour at ${Number(minute)} past`;
  const times = hours.split(',');
  if (!times.every(number)) return written;
  return `${when} at ${listed(times.map((hour) => `${hour.padStart(2, '0')}:${minute.padStart(2, '0')}`))}`;
}

/** When `watch` wakes its bot, in words, with all that its owner set on it. */
function whenOf(watch, aMonth) {
  known(watch, WATCH);
  const { schedule, on } = watch;
  must(none(schedule) !== none(on));
  let words;
  if (none(on)) {
    known(schedule, ['cron', 'tz', 'grace']);
    words = `${cronText(said(schedule.cron))} (${said(schedule.tz)})`;
  } else {
    known(on, ['connector', 'kind']);
    words = eventText(said(on.connector), maybe(on.kind));
  }
  const onCase = maybe(watch.case);
  must([null, 'open', 'attach'].includes(onCase));
  if (onCase === 'attach') words += ', on a case that is open already';
  if (aMonth !== null) words += ` — about ${aMonth} ${aMonth === 1 ? 'time' : 'times'} a month`;
  const kind = maybe(watch.kind);
  must([null, 'incident', 'chat', 'support'].includes(kind));
  // Said where it is not what such a watch has by itself.
  if (kind === 'support') words += ' · as a support case';
  else if (kind === 'chat' && !none(on)) words += ' · as a chat';
  else if (kind !== 'chat' && none(on)) words += ' · as an incident';
  const priority = maybe(watch.priority);
  must([null, 'urgent', 'normal', 'background'].includes(priority));
  if (priority !== null) words += ` · ${priority}`;
  const grace = maybe(schedule?.grace);
  if (grace !== null) words += ` · up to ${grace} late`;
  const within = maybe(watch.reopen_within);
  if (within !== null) words += ` · reopens its case within ${within}`;
  if (!none(watch.precheck)) words += ' · when its check finds something';
  for (const yesOrNo of [watch.wake, watch.paused]) must(none(yesOrNo) || typeof yesOrNo === 'boolean');
  if (watch.wake === false) words += ' · noted on a case, without waking it';
  if (watch.paused === true) words += ' · paused';
  return words;
}

/** A watch that comes or changes; its right has to be among `rights`. */
function wakeOf(one, rights) {
  const { watch } = one;
  must(isObject(watch) && (none(one.was) || isObject(one.was)));
  const was = one.was ?? null;
  must(none(one.right) || rights.has(one.right));
  // Only the owner sets these: a bot's change keeps or loses one, and never gives it.
  const given = (now, before) => !none(now) && !same(now, before);
  must(!given(watch.precheck, was?.precheck) && !given(watch.reopen_within, was?.reopen_within)
    && !given(watch.schedule?.grace, was?.schedule?.grace));
  const aMonth = one.a_month ?? null;
  must(none(watch.schedule) ? aMonth === null : Number.isSafeInteger(aMonth) && aMonth >= 0);
  const before = was && whenOf(was, null);
  const prompt = said(watch.prompt);
  const promptWas = maybe(was?.prompt);
  return {
    when: whenOf(watch, aMonth),
    was: before === whenOf(watch, null) ? null : before,
    prompt,
    promptWas: promptWas === prompt ? null : promptWas,
    needsRight: !none(one.right),
  };
}

/** Adds what becomes of the lines `old` in `fresh` to `all`. */
function differing(old, fresh, all) {
  if (old.length * fresh.length > COMPARED_MAX) {
    all.push(...old.map((line) => ['-', line]), ...fresh.map((line) => ['+', line]));
    return;
  }
  // `common[i][j]`: how many lines `old` from i and `fresh` from j have in common, in order.
  const common = Array.from({ length: old.length + 1 }, () => new Uint32Array(fresh.length + 1));
  for (let i = old.length - 1; i >= 0; i -= 1) {
    for (let j = fresh.length - 1; j >= 0; j -= 1) {
      common[i][j] = old[i] === fresh[j] ? common[i + 1][j + 1] + 1 : Math.max(common[i + 1][j], common[i][j + 1]);
    }
  }
  let [i, j] = [0, 0];
  while (i < old.length || j < fresh.length) {
    if (i < old.length && j < fresh.length && old[i] === fresh[j]) {
      all.push(['', old[i]]);
      i += 1;
      j += 1;
    } else if (j === fresh.length || (i < old.length && common[i + 1][j] >= common[i][j + 1])) {
      all.push(['-', old[i]]);
      i += 1;
    } else {
      all.push(['+', fresh[j]]);
      j += 1;
    }
  }
}

/**
 * `now` as `{ text }` when there `was` none, and otherwise as `{ changes }`: each line that goes
 * (`-`) or comes (`+`), the lines around it (``), and `…` for lines that stay and are left out.
 */
export function compared(was, now) {
  if (was === null) return { text: now };
  // Split at each line break, so that one more or less at the end is a line too.
  const both = was.endsWith('\n') && now.endsWith('\n');
  const [old, fresh] = [was, now].map((text) => (both ? text.slice(0, -1) : text).split('\n'));
  const least = Math.min(old.length, fresh.length);
  let head = 0;
  while (head < least && old[head] === fresh[head]) head += 1;
  let tail = 0;
  while (tail < least - head && old.at(-1 - tail) === fresh.at(-1 - tail)) tail += 1;
  const all = old.slice(0, head).map((line) => ['', line]);
  differing(old.slice(head, old.length - tail), fresh.slice(head, fresh.length - tail), all);
  all.push(...old.slice(old.length - tail).map((line) => ['', line]));
  const changed = (at) => Boolean(all[at]?.[0]);
  const changes = [];
  all.forEach((line, at) => {
    if (changed(at - 1) || changed(at) || changed(at + 1)) changes.push(line);
    else if (changes.at(-1)?.[0] !== '…') changes.push(['…', '']);
  });
  return { changes };
}

function read(data) {
  known(data, KEYS);
  must(shows(data) && data.effect === 'change');
  // It runs nothing: a command beside it would go unseen.
  must(empty(data.argv) && empty(data.input));
  must(said(data.hash).length <= HASH_MAX && typeof data.new === 'boolean');
  const before = data.was;
  known(before, ['purpose', 'soul', 'skills']);
  const rights = each(data.rights).map(rightOf);
  const keys = new Set(rights.map((right) => right.key));
  must(keys.size === rights.length);
  const wakes = [];
  let wakesStay = 0;
  for (const one of each(data.watches)) {
    known(one, ['watch', 'was', 'right', 'a_month']);
    must(isObject(one.watch));
    if (same(one.watch, one.was) && none(one.right)) wakesStay += 1;
    else wakes.push(wakeOf(one, keys));
  }
  const skills = each(data.skills).map((skill) => {
    known(skill, ['name', 'for', 'text']);
    const name = said(skill.name);
    return { name, ...compared(maybe(own(before.skills, name)), said(skill.text)) };
  });
  const [purpose, soul, soulWas] = [maybe(data.purpose), maybe(data.soul), maybe(before.soul)];
  // A first one gives both whole, and a change of the soul says what it was.
  must(data.new ? purpose !== null && soul !== null && soulWas === null : soul === null || soulWas !== null);
  return {
    name: said(data.name),
    new: data.new,
    purpose,
    purposeWas: data.new ? null : maybe(before.purpose),
    soul: soul === null ? null : compared(soulWas, soul),
    wakes,
    wakesStay,
    skills,
    rights,
    drops: texts(data.drops).map((drop) => drop.replaceAll(':', ': ')),
    notPossible: texts(data.not_possible),
  };
}

/** What `work` reads, or null when it met what this page does not know or can't show whole. */
export function reads(work) {
  try {
    return work();
  } catch (error) {
    if (error instanceof Unknown) return null;
    throw error;
  }
}

/** A `~self` proposal as its ask shows it, or null for one this page can't show whole. */
export const selfOf = (data) => reads(() => read(data));

/** What an answer gave of the rights a bot asked for; empty for one that was about none. */
export function rightsLine(answer) {
  const names = (key) => (Array.isArray(answer?.[key]) ? answer[key].filter((one) => typeof one === 'string') : []);
  const [given, not] = [names('rights'), names('not_given')];
  if (!given.length && !not.length) return '';
  if (!not.length) return `, with ${given.join(', ')}`;
  if (!given.length) return `, without ${not.join(', ')}`;
  return `, with ${given.join(', ')} and without ${not.join(', ')}`;
}
