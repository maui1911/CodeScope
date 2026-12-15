// Reads the rest of the cockpit into what the page shows: an edit of a proposal, a bot's memory,
// the plan's usage, the connectors and the log. Like read.js it touches neither the page nor the
// network; cockpit.test.mjs covers it. The words are CodeScope's (src/proposal.rs,
// src/bot_memory.rs, src/control_room.rs).

import { ago } from './read.js';

const text = (value) => (typeof value === 'string' ? value : '');
const since = (at, now) => {
  const said = ago(at, now);
  return said === 'now' ? 'just now' : `${said} ago`;
};

// ─── Editing a proposal ─────────────────────────────────────────────

const kindOf = (value) => ({ string: 'text', number: 'number', boolean: 'yes or no' }[typeof value] ?? 'JSON');

/**
 * What the owner edits of a proposal: the draft a send sends, the text a ticket or an issue
 * holds, or a command's input field by field. `view` is the proposal as read.js reads it. Null
 * for one that is settled or that this page cannot show whole.
 */
export function editOf(data, view) {
  if (!view?.readable || !['open', 'checking', 'check_failed'].includes(data.status)) return null;
  const input = data.input ?? {};
  const which = { id: view.id, hash: view.hash };
  const whole = (name, said) => [{ key: 'text', name, kind: 'text', long: true, text: said }];
  if (data.mail) return { ...which, draft: true, fields: whole('The mail', text(data.mail.text)) };
  if (data.ticket || (data.action === 'board.file' && view.body)) {
    return text(input.text) ? { ...which, input, fields: whole('The text', input.text) } : null;
  }
  const fields = Object.entries(input).map(([key, value]) => {
    const kind = kindOf(value);
    const said = kind === 'text' ? value : JSON.stringify(value);
    return { key, name: key, kind, long: said.includes('\n'), text: said };
  });
  // A number this page cannot hold exactly would change by being read.
  return fields.length && exact(input) ? { ...which, input, fields } : null;
}

const exact = (value) => {
  if (typeof value === 'number') return !Number.isInteger(value) || Number.isSafeInteger(value);
  return value === null || typeof value !== 'object' || Object.values(value).every(exact);
};

/** The body that sends `edit` to the host, or `{ error }` for a field that does not read. */
export function edited(edit) {
  if (edit.draft) return { body: { text: edit.fields[0].text } };
  const input = { ...edit.input };
  for (const { key, name, kind, text: said } of edit.fields) {
    let value = said;
    if (kind !== 'text') {
      try {
        value = JSON.parse(said);
      } catch {
        value = undefined;
      }
      const reads = value !== undefined && (kind === 'JSON' || kindOf(value) === kind);
      if (!reads) return { error: { number: `${name} is a number.`, 'yes or no': `${name} is true or false.` }[kind] ?? `${name} does not read as JSON.` };
      if (!exact(value)) return { error: `${name} holds a number too large to edit here.` };
    }
    // Not `input[key] =`, which a field named `__proto__` would not survive.
    Object.defineProperty(input, key, { value, enumerable: true, configurable: true, writable: true });
  }
  return { body: { input } };
}

// ─── Memory ─────────────────────────────────────────────────────────

/** When and from where a fact came. */
export function factSource({ date, source }) {
  const from = !source || source === 'owner' ? 'yours' : `from ${source}`;
  return date ? `${date} · ${from}` : from;
}

export function fileTitle({ file, lines }) {
  if (file === 'memory/archive.md') return 'Retired';
  return `${file} · ${lines === 1 ? '1 line' : `${lines} lines`}`;
}

/** A change that waits for the owner: what it does, and where it came from. */
export function waits(change, now) {
  return {
    what: `${change.change === 'forget' ? 'Forget' : 'Remember'}: ${change.fact}`,
    from: `In ${change.file}, from ${change.case} · ${since(change.at, now)}`,
  };
}

/** A commit of a bot's memory; `me` is this phone's id on the host. */
export function commitRow(commit, now, me) {
  const cut = commit.subject.indexOf('): ');
  const from = [commit.author];
  if (commit.case) from.push(commit.case);
  if (commit.by) {
    const [kind, id] = commit.by.split(':');
    const who = id === me ? 'by you' : { phone: 'on another phone', codescope: 'in CodeScope' }[kind] ?? `by ${commit.by}`;
    from.push(`${commit.reverts ? 'undone' : 'accepted'} ${who}`);
  }
  from.push(since(commit.at, now));
  return {
    title: cut < 0 ? commit.subject : commit.subject.slice(cut + 3),
    from: from.join(' · '),
    undone: Boolean(commit.reverted_by),
    undoable: commit.revertible === true && !commit.reverted_by && commit.diff.length > 0,
    // `+- x` is a fact `x` that came.
    diff: commit.diff.map((line) => `${line.slice(0, 1)} ${line.slice(1).replace(/^- /, '')}`).join('\n'),
  };
}

/** What an accept or a reject came to. */
export function settled(accept, results) {
  const count = (...outcomes) => results.filter((one) => outcomes.includes(one.outcome)).length;
  const done = count('committed', 'unchanged', 'rejected');
  const gone = count('gone');
  return [
    done > 0 && `${accept ? 'Accepted' : 'Rejected'} ${done}.`,
    gone > 0 && `${gone} no longer waited.`,
    ...results.filter((one) => one.outcome === 'refused').map((one) => `${one.id} still waits: ${one.why ?? 'memory refused it'}.`),
  ].filter(Boolean).join(' ');
}

// ─── The plan and the connectors ────────────────────────────────────

/** How long until `at`, `2 h 10 min`; empty for a time that passed or that does not read. */
export function until(at, now) {
  const minutes = Math.ceil((Date.parse(at) - now) / 60000);
  if (!(minutes > 0)) return '';
  if (minutes < 60) return `${minutes} min`;
  const [hours, left] = [Math.floor(minutes / 60), minutes % 60];
  if (hours < 24) return left ? `${hours} h ${left} min` : `${hours} h`;
  return `${Math.floor(hours / 24)} d ${hours % 24} h`;
}

/** The governor's view in lines, each with its tone, and the plan's windows as bars. */
export function plan(usage, now, botName) {
  const lines = [];
  const say = (said, tone = '') => lines.push({ text: said, tone });
  if (usage.signed_out) say('Signed out: no bot on the subscription runs until the host has a new token.', 'bad');
  if (usage.limit_until && until(usage.limit_until, now)) {
    say(`Plan limit: wakes on the subscription wait until it resets in ${until(usage.limit_until, now)}.`, 'bad');
  }
  const windows = [['5 hours', usage.five_hour], ['Week', usage.seven_day]]
    .filter(([, window]) => usage.fresh === true && window)
    .map(([name, { percent, resets_at: at }]) => ({
      name, percent: Math.round(percent), full: percent >= 85,
      resets: at && until(at, now) ? `resets in ${until(at, now)}` : '',
    }));
  const missing = !windows.length ? 'No plan reading'
    : !usage.five_hour ? 'No reading of the 5-hour window'
      : !usage.seven_day ? 'No reading of the week' : '';
  if (missing) {
    const why = !windows.length && usage.unread ? ` (${usage.unread})` : '';
    const warned = usage.warned_until ? until(usage.warned_until, now) : '';
    if (!usage.background_without_reading) say(`${missing}${why}: background work waits.`, 'wait');
    else if (warned) say(`${missing}${why}: background work waits ${warned}, a wake heard the plan is near a limit.`, 'wait');
    else say(`${missing}${why}: background work runs on its bots’ budgets.`);
  }
  const shares = (usage.bots ?? []).filter((share) => share.five_hour > 0)
    .map((share) => `${botName(share.bot)} ${share.five_hour < 0.5 ? '<1' : Math.round(share.five_hour)}%`);
  if (shares.length) say(`The bots’ share of these 5 hours: ${shares.join(', ')}`);
  const held = (usage.held ?? []).length;
  if (held) say(held === 1 ? '1 wake waits on the plan.' : `${held} wakes wait on the plan.`);
  return { windows, lines };
}

export function connector(one, now) {
  const about = [one.type];
  if (one.reconciled_at) about.push(`checked ${since(one.reconciled_at, now)}`);
  if (one.last_event_at) about.push(`last event ${since(one.last_event_at, now)}`);
  return {
    name: one.name, ok: one.ok === true, about: about.join(' · '),
    problems: Object.entries(one.problems ?? {}).map(([part, why]) => `${part}: ${why}`),
  };
}

// ─── The log ────────────────────────────────────────────────────────

const shown = (value) => {
  const said = typeof value === 'string' ? value : JSON.stringify(value);
  const marks = [...said];
  return marks.length > 300 ? `${marks.slice(0, 300).join('')}…` : said;
};

/**
 * One change as the log shows it: its kind as the host names it, and each thing it says. A kind
 * this page never heard of reads the same way, so nothing is left out.
 */
export function change({ seq, at, type, data }) {
  const said = Object.entries(data ?? {}).filter(([, value]) => value !== null && value !== '');
  return {
    seq, at, type,
    case: /^c_\d+$/.test(text(data?.case)) ? data.case : '',
    said: said.map(([key, value]) => [key.replaceAll('_', ' '), shown(value)]),
  };
}

/** The newest page, and below it the older ones that were read on request. */
export function logJoined(kept, page) {
  const last = page.entries.at(-1)?.seq;
  if (!kept || last === undefined || page.next === undefined) return page;
  // More arrived at once than a page holds: what is below would have a gap above it.
  if (!kept.entries.length || kept.entries[0].seq < last) return page;
  const below = kept.entries.filter((entry) => entry.seq < last);
  // The page may end where the log does, which only the read below it found out.
  const same = kept.entries.at(-1).seq === last;
  return below.length || same ? { entries: [...page.entries, ...below], next: kept.next } : page;
}
