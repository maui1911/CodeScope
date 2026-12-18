// Reads what the host sends into what the page shows: a timeline's entries, and a proposal. It
// touches neither the page nor the network, so `node --test` covers it (read.test.mjs). The words
// are those of CodeScope's own bot page (src/bot_page.rs, src/proposal.rs).

import { bornOf, connectLine, connects, formOf, safe } from './connect.js';
import { HIDES, rightsLine, selfOf } from './self.js';

const text = (value) => (typeof value === 'string' ? value : '');
const capital = (said) => said.charAt(0).toUpperCase() + said.slice(1);

/** How `by` (`phone:d_1`, `codescope:d_2`, a bot's id, `router`) reads, `you` for this phone. */
export function byWhom(by, me, botName) {
  const [kind, id] = text(by).split(':');
  if (id !== undefined && id === me) return 'you';
  if (kind === 'phone' && id) return 'you on another phone';
  if (kind === 'codescope' && id) return 'you in CodeScope';
  if (by === 'router') return 'a new event';
  return botName(text(by));
}

/** `argv` as one line that keeps each argument whole: one a shell would split is quoted. */
export function commandLine(argv) {
  if (!Array.isArray(argv)) return '';
  return argv
    .map((arg) => String(arg))
    .map((arg) => (/^[\p{L}\p{N}\-_./:=@,+%]+$/u.test(arg) ? arg : `'${arg.replaceAll("'", "'\\''")}'`))
    .join(' ');
}

const KNOWN = new Set([
  'id', 'hash', 'status', 'option', 'action', 'effect', 'input', 'argv', 'commits', 'valid_until',
  'host', 'repo', 'check', 'check_first', 'mail', 'ticket',
  'request', 'items',
]);

const REQUEST = new Set(['title', 'method', 'url', 'headers', 'body', 'form']);

const EFFECTS = {
  read: 'Only reads',
  change: 'Changes something',
  outward: 'Goes to someone else',
};

/** A change of a connected service: what it says, and whether this page shows all of it. */
function requestOf(data) {
  const request = data ?? {};
  const headers = Object.entries(request.headers ?? {});
  const all = [text(request.title), text(request.method), text(request.url)];
  const along = headers.map(([name, value]) => `${name}: ${text(value)}`);
  const body = request.body === undefined ? '' : JSON.stringify(request.body, null, 2);
  const readable = !all.includes('') && Object.keys(request).every((key) => REQUEST.has(key))
    && headers.every(([, value]) => typeof value === 'string') && safe(request.body)
    && [undefined, true, false].includes(request.form)
    && ![...all, ...along, body.replaceAll('\n', '')].some((said) => HIDES.test(said));
  return { service: all[0], line: `${all[1]} ${all[2]}`, headers, along, body, form: request.form === true, readable };
}

/** Every value the request `data` sends: where it is in it, and what it is. */
function leavesOf(data, view) {
  const leaves = [[['request'], view.line], ...view.headers.map(([name, value]) => [['header', name], value])];
  if (view.form) leaves.push([['sent as'], 'a form']);
  const walk = (value, at) => {
    const inside = value !== null && typeof value === 'object' ? Object.entries(value) : [];
    for (const [key, one] of inside) walk(one, [...at, Array.isArray(value) ? String(Number(key) + 1) : key]);
    if (!inside.length) leaves.push([at, typeof value === 'string' ? value : JSON.stringify(value)]);
  };
  if (data.body !== undefined) walk(data.body, ['body']);
  return leaves;
}

/** What each of `places` is called: its last name, or all of it where another one ends the same. */
function namesOf(places) {
  const named = new Set();
  const alone = (names, name) => names.filter((other) => other === name).length === 1;
  const [last, whole] = [places.map((at) => at.at(-1)), places.map((at) => at.join(' '))];
  return places.map((at, i) => {
    const short = alone(last, last[i]) && !/^\d*$/.test(last[i]);
    let name = short ? last[i] : alone(whole, whole[i]) ? whole[i] : JSON.stringify(at);
    // A last name can still read as the whole of another.
    while (named.has(name)) name += ` ${JSON.stringify(at)}`;
    named.add(name);
    return name;
  });
}

/**
 * The same change of a service for several inputs, as `ListView` of CodeScope (src/bot_list.rs) has
 * it: what is the `same` in each, and of each of the `rows` what differs, by name. A value is null
 * where the row sends none. Null for a list this page can't show whole.
 */
function listOf(items) {
  if (!Array.isArray(items) || !items.length) return null;
  const views = items.map((item) => requestOf(item?.request));
  const known = (item) => Object.keys(item).every((key) => ['input', 'request'].includes(key));
  if (!views.every((view, i) => view.readable && known(items[i]) && view.service === views[0].service)) return null;
  const sent = items.map((item, i) => new Map(leavesOf(item.request, views[i]).map(([at, value]) => [JSON.stringify(at), value])));
  const places = [...new Set(sent.flatMap((row) => [...row.keys()]))];
  // Here a text stands as it is, not as JSON writes it, so what hides in it would.
  const shown = [...places.flatMap((at) => JSON.parse(at)), ...sent.flatMap((row) => [...row.values()])];
  if (shown.some((said) => HIDES.test(said.replace(/[\n\t]/g, '')))) return null;
  const names = namesOf(places.map((at) => JSON.parse(at)));
  const value = (row, at) => row.get(at) ?? null;
  const isSame = places.map((at) => sent.every((row) => row.get(at) === sent[0].get(at)));
  const pick = (row, which) => places.flatMap((at, i) => (isSame[i] === which ? [[names[i], value(row, at)]] : []));
  return { service: views[0].service, same: pick(sent[0], true), rows: sent.map((row) => pick(row, false)) };
}

/** The numbers, from 1, of the rows of a list of `of` that are ticked: all but those in `off`. */
export const ticked = (of, off) => Array.from({ length: of }, (_, i) => i + 1).filter((number) => !off?.has(number));

/**
 * A proposal as its ask shows it. `refusal` says why nobody can approve it here, and is empty for
 * one whose option approves it: a proposal this page cannot show whole is never approved on it.
 */
export function proposal(data) {
  if (!data || !text(data.id)) return null;
  const rows = [];
  let body = null;
  let list = null;
  let readable = Object.keys(data).every((key) => KNOWN.has(key));
  const command = commandLine(data.argv);
  const itself = data.action === '~self' ? selfOf(data) : null;
  const form = connects(data.action) ? formOf(data) : null;
  const born = data.action === '~bot' ? bornOf(data) : null;
  if (['~self', '~bot'].includes(data.action) || connects(data.action)) {
    readable = itself !== null || form !== null || born !== null;
  } else if (data.items !== undefined) {
    list = listOf(data.items);
    readable &&= list !== null && ['argv', 'input', 'request', 'mail', 'ticket'].every((key) => data[key] === undefined);
    if (list) rows.push(['Service', list.service], ['Asks', 'once for each that is ticked']);
  } else if (data.request !== undefined) {
    const request = requestOf(data.request);
    body = request.body;
    readable &&= command === '' && request.readable;
    rows.push(['Service', request.service], ['Asks', request.line], ['Headers', request.along.join(', ')]);
    if (body) rows.push(['Sends', request.form ? 'this, as a form' : 'this']);
  } else if (data.mail !== undefined || data.action === 'mail.send') {
    const mail = data.mail ?? {};
    body = text(mail.text);
    readable &&= text(mail.to) !== '' && typeof mail.text === 'string';
    rows.push(['From', text(mail.from)], ['To', text(mail.to)], ['Subject', text(mail.subject)],
      ['Message-ID', text(mail.message_id)]);
  } else if (data.ticket !== undefined) {
    const ticket = data.ticket ?? {};
    const list = (value) => (Array.isArray(value) ? value.join(', ') : '');
    const on = ticket.number ? `#${ticket.number}` : `${text(ticket.connector)} ${ticket.conversation}`;
    body = text(ticket.text);
    readable &&= body !== '' && ['reply', 'note'].includes(ticket.kind);
    rows.push(['On', text(ticket.subject) ? `${on} · ${ticket.subject}` : on]);
    if (ticket.kind === 'reply') {
      rows.push(['To', text(ticket.to) || 'the customer'], ['Cc', list(ticket.cc)], ['Bcc', list(ticket.bcc)]);
    } else {
      rows.push(['Goes to', 'nobody: an internal note']);
    }
  } else if (data.action === 'board.file' && !command) {
    const issue = data.input ?? {};
    body = text(issue.text);
    readable &&= body !== '' && text(issue.repo) !== '' && text(issue.title) !== '';
    rows.push(['Board', text(issue.repo)], ['Title', text(issue.title)]);
  } else {
    readable &&= command !== '';
  }
  if (text(data.host)) rows.push(['On', data.host]);
  if (data.repo && text(data.repo.name)) {
    const commit = text(data.commits?.[data.repo.name]);
    rows.push(['From', commit ? `${data.repo.name} @ ${commit.slice(0, 12)}` : data.repo.name]);
  }
  const status = text(data.status);
  let refusal = '';
  if (status === 'checking') refusal = 'The host is still checking this.';
  else if (status === 'check_failed') refusal = 'Its check failed. The bot looks again.';
  else if (status === 'applying') refusal = connects(data.action) ? 'The host is trying it now.' : 'The host is making it now.';
  else if (status !== 'open' || !text(data.hash)) refusal = `This proposal is ${status || 'closed'}.`;
  else if (!readable) refusal = 'This page can’t show all of it. Answer it in CodeScope.';
  return {
    id: data.id,
    option: text(data.option),
    action: text(data.action),
    // A word this page does not know reads as the most dangerous.
    effect: EFFECTS[data.effect] ?? 'Can’t be undone',
    hash: text(data.hash),
    rows: rows.filter(([, value]) => value),
    command,
    body,
    list,
    itself,
    form,
    born,
    check: text(data.check?.output),
    checkCut: data.check?.clipped === true,
    validUntil: text(data.valid_until),
    refusal,
    readable,
  };
}

/** The lines of a check's output or a command's, each with how it reads in a diff. */
export function diffLines(output) {
  return output.split('\n').map((line) => {
    const tone = /^\+(?!\+\+)/.test(line) ? 'add' : /^-(?!--)/.test(line) ? 'del' : '';
    return [tone, line];
  });
}

function runLine(data) {
  const place = text(data.repo) ? ` from ${data.repo}` : text(data.host) ? ` on ${data.host}` : text(data.to) ? ` to ${data.to}` : '';
  const on = text(data.conversation) ? ` on ${data.conversation}` : '';
  const one = data.item && data.of ? ` · ${data.item} of ${data.of}` : '';
  const what = `${data.check === true ? 'Check of ' : ''}${text(data.action)}${place}${on}${one}`;
  const why = capital(text(data.error));
  const ended = (said, tone, more) => ({
    kind: 'output', text: `${what}: ${said}`, tone, why: more ?? why,
    command: commandLine(data.argv), output: text(data.output), cut: data.clipped === true,
  });
  switch (data.status) {
    case 'queued': return { kind: 'note', text: `${what}: waiting its turn`, tone: 'quiet' };
    case 'running': return { kind: 'note', text: `${what}: running`, tone: 'quiet' };
    case 'done': return ended('done', 'good');
    case 'failed': return ended(data.exit_code === undefined ? 'failed' : `failed, exit ${data.exit_code}`, 'bad');
    case 'stale': return ended('did not run', 'quiet', why || 'Something changed since it was approved.');
    case 'unknown': return ended('outcome unknown', 'bad', `${why ? `${why}. ` : ''}Look before it runs again; the host asks you.`);
    default: return { kind: 'note', text: `${what}: ${text(data.status)}`, tone: 'quiet' };
  }
}

function verifyLine(data) {
  const monitor = text(data.monitor) || 'the monitor';
  const why = text(data.why);
  if (data.reading !== undefined) {
    const tone = { up: 'good', down: 'bad' }[data.status] ?? 'quiet';
    return { kind: 'note', text: `Reading ${data.reading} of ${data.of}: ${text(data.status)}${why ? ` (${why})` : ''}`, tone };
  }
  switch (data.status) {
    case 'waiting': return { kind: 'note', text: `The host watches ${monitor}: ${data.readings} readings`, tone: 'quiet' };
    case 'held': return { kind: 'note', text: `It held: every reading of ${monitor} was up`, tone: 'good' };
    case 'failed': return { kind: 'note', text: `It did not hold: ${monitor} read down`, tone: 'bad' };
    default: return { kind: 'note', text: `Not verified: ${why || 'not every reading was up'}`, tone: 'quiet' };
  }
}

/** The bot that an answer made; empty for another answer. */
function madeLine(answer, botName) {
  const made = text(answer.made?.bot);
  return made && `; ${botName(made)} is made, and speaks to you in its own chat, under Bots`;
}

function answerLine(data, me, botName) {
  const who = capital(byWhom(data.via, me, botName));
  const label = (key) => (text(data.label) ? `“${data.label}”` : key);
  if (text(data.answer?.option)) {
    const chose = `${who} chose ${label(data.answer.option)}`;
    if (data.answer.outdated !== undefined) return { kind: 'note', text: `${chose}; the bots repo had changed, so nothing did and it looks again`, tone: 'quiet' };
    return { kind: 'note', text: `${chose}${rightsLine(data.answer)}${connectLine(data.answer)}${madeLine(data.answer, botName)}`, tone: 'good' };
  }
  if (text(data.answer?.text)) return { kind: 'note', text: `${who} answered: ${data.answer.text}`, tone: 'good' };
  if (text(data.expired?.option)) return { kind: 'note', text: `No answer in time, so ${label(data.expired.option)} counts`, tone: 'quiet' };
  if (data.withdrawn_by !== undefined) return { kind: 'note', text: `The question was withdrawn by ${byWhom(data.withdrawn_by, me, botName)}`, tone: 'quiet' };
  return { kind: 'note', text: 'The question was closed', tone: 'quiet' };
}

function wakeLine(data, botName) {
  const bot = botName(text(data.bot));
  const again = data.retrying === true ? ', trying again' : '';
  const outcome = data.outcome;
  if (typeof outcome !== 'string') return { kind: 'note', text: `${bot} woke`, tone: 'quiet', routine: true };
  if (outcome === 'done') return { kind: 'note', text: `${bot} is done`, tone: 'quiet', routine: true };
  if (outcome === 'interrupted') return { kind: 'note', text: `${bot} was interrupted${again}`, tone: 'bad' };
  if (outcome.startsWith('waits: ')) return { kind: 'note', text: `${bot} waits for the plan: ${outcome.slice(7)}`, tone: 'bad' };
  return { kind: 'note', text: `${bot}’s wake ${outcome}${again}`, tone: 'bad' };
}

function eventLine(data, me) {
  // What the owner did without a word, such as closing an issue, reads as what happened.
  if (data.origin === 'owner' && text(data.body).trim()) {
    const mine = data.actor?.codescope === me;
    return { kind: 'said', mine: true, who: mine ? 'You' : `You, ${text(data.actor?.device) || text(data.connector)}`, text: text(data.body) };
  }
  return {
    kind: 'event',
    source: [data.connector, data.kind].filter(text).join(' · '),
    text: text(data.title) || text(data.body).split('\n')[0] || text(data.kind),
    body: text(data.body),
    outside: data.origin === 'outsider',
  };
}

/** What one bot wrote another through the host, with the case the other end of it is on. */
function talkLine(data, botName) {
  const [from, to, on] = [botName(text(data.from)), botName(text(data.to)), text(data.other)];
  if (data.what !== 'question' && data.what !== 'answer') return { kind: 'note', text: `${to} gets no answer from ${from}, ${on}: ${text(data.text)}`, tone: 'bad' };
  return { kind: 'talk', source: `${from} ${data.what === 'question' ? 'asks' : 'answers'} ${to}, ${on}`, text: text(data.text) };
}

function oneLine({ kind, data }, me, botName) {
  const note = (said, tone = 'quiet') => ({ kind: 'note', text: said, tone });
  const who = () => capital(byWhom(data.via, me, botName));
  switch (kind) {
    case 'event': return eventLine(data, me);
    case 'message': return { kind: 'said', mine: false, who: botName(text(data.from)), text: text(data.text) };
    case 'evidence': return {
      kind: 'output', text: data.failed === true ? `${text(data.read)} could not be read` : `Read ${text(data.read)}`,
      tone: data.failed === true ? 'bad' : '', why: '', command: text(data.command), output: text(data.output), cut: data.clipped === true,
    };
    case 'ask': return { kind: 'ask', id: text(data.ask), text: `${data.asker === 'host' ? 'The host' : botName(text(data.asker))} asks: ${text(data.question)}` };
    case 'answer': return answerLine(data, me, botName);
    case 'status': {
      const by = byWhom(data.by, me, botName);
      return data.status === 'resolved' ? note(`Resolved by ${by}`, 'good') : data.status === 'open' ? note(`Reopened by ${by}`) : note(`Now ${text(data.status)}, by ${by}`);
    }
    case 'wake': return wakeLine(data, botName);
    case 'approval': return note(`${who()} approved ${Array.isArray(data.items) ? `${data.items.length} of the ${data.of} in ` : ''}${text(data.proposal)}`, 'good');
    case 'revision': return note(`${who()} edited ${text(data.from)}; ${text(data.to)} takes its place`);
    case 'memory': return note(`${who()} ${data.accepted === true ? 'accepted' : 'rejected'}: ${data.change === 'forget' ? 'forget' : 'remember'} “${text(data.fact)}”`, data.accepted === true ? 'good' : 'quiet');
    case 'action': return runLine(data);
    case 'verify': return verifyLine(data);
    case 'governor': return note(`${botName(text(data.bot))} ${text(data.text)}`, ['plan_limit', 'signed_out'].includes(data.why) ? 'bad' : 'quiet');
    case 'handoff': return data.gone === true ? note(`${text(data.issue)} is gone; the host follows it no further`) : note(`Filed ${text(data.issue)} for the board: “${text(data.title)}”`, 'good');
    case 'follow': return note(`Follows ${text(data.issue)}, which is on the board already`);
    case 'talk': return talkLine(data, botName);
    case 'hand_over': return { kind: 'talk', source: `${botName(text(data.from))} moved this chat to ${botName(text(data.to))}`, text: text(data.note) };
    case 'attach': return data.outcome === 'started' ? note('You opened this case in a terminal') : note(`The terminal closed: ${text(data.why)}`);
    case 'device': return data.revoked !== undefined ? note(`Device ${text(data.device)} was signed out`) : note(`${text(data.name)} was paired`);
    case 'tidy': return data.outcome === 'done' ? note(`${botName(text(data.bot))} tidied its memory`, 'good') : data.outcome === 'nothing' ? note(`${botName(text(data.bot))}’s memory needed no tidying`) : note(`${botName(text(data.bot))}’s tidy-up was refused: ${text(data.why)}`, 'bad');
    default: return note(text(kind));
  }
}

/** The conversation picked or on show that `cases` no longer has: it moved to another bot, or is an old one. */
export function movedFrom(picked, onShow, cases) {
  const on = picked ?? onShow;
  return on === 'new' || cases.some((one) => one.id === on) ? null : on;
}

/** The lines of a timeline, oldest first, each with its entry's id and time. */
export function lines(timeline, me, botName) {
  return timeline.map((entry) => ({ id: entry.id, at: entry.at, ...oneLine({ kind: entry.kind, data: entry.data ?? {} }, me, botName) }));
}

/**
 * The timeline just read, joined to the one on show: earlier entries that were read on request
 * stay when the new read reaches back to them.
 */
export function joined(shown, read) {
  const [first, last] = [read.timeline[0], shown?.timeline.at(-1)];
  if (!first || !last || read.older === undefined || first.id > last.id) return read;
  const earlier = shown.timeline.filter((entry) => entry.id < first.id);
  if (!earlier.length) return read;
  return { ...read, older: shown.older, timeline: [...earlier, ...read.timeline] };
}

/** The open asks, the oldest urgent one first. */
export function inOrder(asks, priorityOf) {
  const rank = { urgent: 0, normal: 1, background: 2 };
  return [...asks].sort((a, b) => (rank[priorityOf(a)] ?? 1) - (rank[priorityOf(b)] ?? 1) || a.opened_at.localeCompare(b.opened_at));
}

/** How long ago `at` is, in as few words as do. */
export function ago(at, now) {
  const minutes = Math.floor((now - Date.parse(at)) / 60000);
  if (!(minutes >= 1)) return 'now';
  if (minutes < 60) return `${minutes} min`;
  if (minutes < 24 * 60) return `${Math.floor(minutes / 60)} h`;
  const days = Math.floor(minutes / 1440);
  return days === 1 ? '1 day' : `${days} days`;
}
