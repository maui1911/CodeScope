// node --test bots/src/phone/page/
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import { ago, byWhom, commandLine, diffLines, inOrder, joined, lines, movedFrom, proposal, ticked } from './read.js';

const name = (id) => ({ sentinel: 'Sentinel' })[id] ?? id;
const one = (kind, data) => lines([{ id: 1, at: '2026-12-15T10:00:00Z', kind, data }], 'd_1', name)[0];

const command = {
  id: 'p_1', hash: 'sha256:aa', status: 'open', option: 'A', action: 'docker.restart', effect: 'change',
  input: { host: 'web-1' }, argv: ['docker', 'restart', 'my api'], host: 'web-1', valid_until: '2026-12-15T11:00:00Z',
  commits: { bots: 'a71f3d2' },
};

test('a command is shown as it runs, and can be approved', () => {
  const shown = proposal(command);
  assert.equal(shown.command, "docker restart 'my api'");
  assert.equal(shown.refusal, '');
  assert.deepEqual(shown.rows, [['On', 'web-1']]);
  assert.equal(shown.effect, 'Changes something');
  assert.equal(commandLine(["it's", '']), "'it'\\''s' ''");
});

test('a proposal the page cannot show whole is not approved on it', () => {
  const refused = (change) => proposal({ ...command, ...change }).refusal;
  for (const change of [
    { surprise: true }, { argv: [] }, { argv: undefined }, { mail: { to: '', text: 'Hi' } }, { mail: null },
    { mail: { to: 'ann@customer.example' } }, { action: 'mail.send' }, { ticket: { kind: 'call', text: 'Hi' } },
    { ticket: { kind: 'note', text: '' } }, { ticket: null }, { action: 'board.file', argv: [], input: { repo: 'a/b', title: 'T' } },
  ]) {
    assert.match(refused(change), /CodeScope/, JSON.stringify(change));
  }
  assert.match(refused({ status: 'checking', hash: '' }), /still checking/);
  assert.match(refused({ status: 'check_failed' }), /check failed/);
  assert.match(refused({ status: 'expired' }), /expired/);
  assert.match(refused({ hash: '' }), /open/);
  assert.equal(proposal(undefined), null);
  assert.equal(proposal({ ...command, effect: 'new word' }).effect, 'Can’t be undone');
});

test('a mail, a ticket and an issue are shown with their whole text', () => {
  const long = 'Dear Ann,\n\n'.repeat(900);
  const mail = proposal({ ...command, argv: [], action: 'mail.send', mail: { from: 'me@example.com', to: 'ann@customer.example', subject: 'Re: Invoice', message_id: 'cs-1@example.com', text: long } });
  assert.ok(mail.rows.some(([key, value]) => key === 'Message-ID' && value === 'cs-1@example.com'));
  assert.equal(mail.body, long);
  assert.equal(mail.refusal, '');
  const ticket = { connector: 'desk', conversation: 9, number: 1017, subject: 'PDF', to: 'ann@customer.example', cc: ['b@customer.example'], bcc: [], kind: 'reply', text: 'Hi' };
  const { host, ...rest } = command;
  assert.deepEqual(proposal({ ...rest, ticket }).rows, [['On', '#1017 · PDF'], ['To', 'ann@customer.example'], ['Cc', 'b@customer.example']]);
  const issue = proposal({ ...rest, argv: [], action: 'board.file', input: { repo: 'acme/portal', title: 'PDF', text: 'It fails.' } });
  assert.deepEqual([issue.body, issue.refusal], ['It fails.', '']);
});

test('a request to a service is shown whole, and one that hides something is not approved', () => {
  const { host, ...rest } = command;
  const asks = (request, more = {}) => proposal({ ...rest, argv: [], action: 'books.draft-booking', request, ...more });
  const request = { title: 'Example Books', method: 'POST', url: 'https://api.books.example/v1/bookings', body: { amount: 121.5, note: 'Paid\nby bank ✔️' } };
  const shown = asks(request);
  assert.equal(shown.refusal, '');
  assert.deepEqual(shown.rows, [['Service', 'Example Books'], ['Asks', 'POST https://api.books.example/v1/bookings'], ['Sends', 'this']]);
  assert.equal(shown.body, '{\n  "amount": 121.5,\n  "note": "Paid\\nby bank ✔️"\n}');
  assert.equal(asks({ ...request, body: undefined }).refusal, '');
  for (const odd of [null, { ...request, url: '' }, { ...request, also: 1 }, { ...request, title: 'a\u200bb' }, { ...request, body: { a: 'b\u202ec' } },
    { ...request, body: { id: 9007199254740993 } }, { ...request, headers: { 'X-Tenant': 1 } }]) {
    assert.match(asks(odd).refusal, /CodeScope/);
  }
  assert.match(asks(request, { argv: ['ls'] }).refusal, /CodeScope/);
  const board = asks({ ...request, headers: { 'X-Tenant': 'main' } }, { action: 'board.file', input: { repo: 'a/b', title: 'T', text: 'Hi' } });
  assert.deepEqual(board.rows[2], ['Headers', 'X-Tenant: main']);
});

const booking = (supplier, amount, more = {}) => ({
  input: { supplier },
  request: {
    title: 'Example Books', method: 'POST', url: 'https://api.books.example/v1/bookings', headers: { 'X-Version': '3' },
    body: { status: 'draft', supplier, lines: [{ amount }], ...more },
  },
});
const list = (items, more = {}) => proposal({
  id: 'p_1', hash: 'sha256:ab', status: 'open', option: 'A', action: 'books.draft-booking', effect: 'change',
  commits: { bots: 'a71f3d2' }, valid_until: '2026-12-15T11:00:00Z', items, ...more,
});

test('a list shows where its rows differ, and once what is the same', () => {
  const shown = list([booking('Oak', 12.5, { note: '' }), booking('Elm', 7)]);
  assert.equal(shown.refusal, '');
  assert.deepEqual(shown.list.rows, [
    [['supplier', 'Oak'], ['amount', '12.5'], ['note', '']], [['supplier', 'Elm'], ['amount', '7'], ['note', null]],
  ]);
  assert.deepEqual(shown.list.same, [['request', 'POST https://api.books.example/v1/bookings'], ['X-Version', '3'], ['status', 'draft']]);
  const form = booking('Oak', 1);
  form.request.form = true;
  assert.deepEqual(list([form, booking('Oak', 1)]).list.rows, [[['sent as', 'a form']], [['sent as', null]]]);
  assert.deepEqual([ticked(3), ticked(3, new Set([2])), ticked(1, new Set([1]))], [[1, 2, 3], [1, 3], []]);
});

test('each value of a list has a name of its own', () => {
  const names = (body) => {
    const one = booking('Oak', 1);
    one.request.body = body;
    return list([one]).list.same.slice(2).map(([said]) => said);
  };
  assert.deepEqual(names({ lines: [{ amount: 1 }, { amount: 2 }], tags: ['a'] }), ['body lines 1 amount', 'body lines 2 amount', 'body tags 1']);
  for (const odd of [{ 'a b': { id: 1 }, a: { b: { id: 2 } } }, { 'body x 1': 'a', x: ['b'] }, { '["body","z"]': 1, 'body z': 2, q: { z: 3 }, z: 4 }]) {
    const all = names(odd);
    assert.equal(new Set(all).size, all.length, all.join(' | '));
  }
});

test('a list the page cannot show whole is not approved on it', () => {
  const good = booking('Oak', 1);
  const other = (change) => list([good, { ...good, ...change }]).refusal;
  assert.equal(other({}), '');
  const request = (change) => other({ request: { ...good.request, ...change } });
  for (const refusal of [
    list([]).refusal, list('x').refusal, list([null]).refusal, list([good], { argv: ['ls'] }).refusal, list([good], { input: {} }).refusal,
    list([good], { request: good.request }).refusal, list([good], { mail: { to: 'a@b.example', text: 'Hi' } }).refusal,
    other({ more: 1 }), request({ more: 1 }), request({ title: 'Other Books' }), request({ url: '' }), request({ form: 'yes' }),
    request({ body: { a: 'b\u202ec' } }), request({ body: { a: 'b\u0007c' } }), request({ body: { 'a\u200b': 'b' } }), request({ body: { 'a\u0007': 'b' } }),
    request({ body: { id: 9007199254740993 } }),
  ]) {
    assert.match(refusal, /Answer it in CodeScope/);
  }
});

test('a timeline says who did what', () => {
  const mine = one('event', { origin: 'owner', connector: 'codescope', actor: { codescope: 'd_1' }, body: 'Hi' });
  assert.deepEqual([mine.kind, mine.who, mine.mine, mine.text], ['said', 'You', true, 'Hi']);
  const closed = one('event', { origin: 'owner', connector: 'board', kind: 'issue.closed', title: 'acme/portal#17 was closed', body: '' });
  assert.equal(closed.kind, 'event');
  assert.equal(closed.text, 'acme/portal#17 was closed');
  const desk = one('event', { origin: 'owner', connector: 'codescope', actor: { codescope: 'd_2', device: 'Desk' }, body: 'Hi' });
  assert.equal(desk.who, 'You, Desk');
  const outside = one('event', { origin: 'outsider', connector: 'mail', kind: 'mail.received', title: 'Invoice', body: 'Wrong VAT' });
  assert.deepEqual([outside.source, outside.text, outside.outside], ['mail · mail.received', 'Invoice', true]);
  assert.equal(one('answer', { via: 'phone:d_1', answer: { option: 'A' }, label: 'Restart' }).text, 'You chose “Restart”');
  const start = (more) => one('answer', { via: 'phone:d_1', answer: { option: 'A', ...more }, label: 'Start' }).text;
  assert.equal(start({ approved: 'p_1', rights: ['read:a'], not_given: ['web:b'] }), 'You chose “Start”, with read:a and without web:b');
  assert.equal(start({ outdated: 'p_1' }), 'You chose “Start”; the bots repo had changed, so nothing did and it looks again');
  assert.equal(one('answer', { expired: { option: 'C' } }).text, 'No answer in time, so C counts');
  assert.equal(one('approval', { via: 'codescope:d_2', proposal: 'p_1' }).text, 'You in CodeScope approved p_1');
  assert.equal(one('approval', { via: 'codescope:d_2', proposal: 'p_1', items: [1, 3], of: 3 }).text, 'You in CodeScope approved 2 of the 3 in p_1');
  assert.equal(one('action', { run: 'r_1', action: 'books.draft', status: 'done', item: 3, of: 3 }).text, 'books.draft · 3 of 3: done');
  assert.equal(one('status', { status: 'resolved', by: 'sentinel' }).text, 'Resolved by Sentinel');
  assert.equal(byWhom('phone:d_3', 'd_1', name), 'you on another phone');
  assert.equal(one('wake', { bot: 'sentinel', events: 1 }).routine, true);
  assert.equal(one('wake', { bot: 'sentinel', outcome: 'failed: exit 1', retrying: true }).text, 'Sentinel’s wake failed: exit 1, trying again');
  const run = one('action', { run: 'r_1', action: 'docker.restart', host: 'web-1', status: 'failed', exit_code: 1, argv: ['docker'], output: 'no', error: 'it ended' });
  assert.deepEqual([run.text, run.tone, run.why, run.output], ['docker.restart on web-1: failed, exit 1', 'bad', 'It ended', 'no']);
  const talk = (what) => one('talk', { what, from: 'sentinel', to: 'pam', text: 'Known?\nOr not?', other: 'c_12' });
  assert.deepEqual([talk('question').kind, talk('question').source, talk('question').text], ['talk', 'Sentinel asks pam, c_12', 'Known?\nOr not?']);
  assert.equal(talk('answer').source, 'Sentinel answers pam, c_12');
  assert.deepEqual([talk('none').text, talk('none').tone], ['pam gets no answer from Sentinel, c_12: Known?\nOr not?', 'bad']);
  const moved = one('hand_over', { from: 'sentinel', to: 'pam', note: 'At eight.\nDaily.', wake: 'w_1' });
  assert.deepEqual([moved.kind, moved.source, moved.text], ['talk', 'Sentinel moved this chat to pam', 'At eight.\nDaily.']);
  assert.equal(start({ approved: 'p_1', made: { bot: 'scout', case: 'c_9' } }), 'You chose “Start”; scout is made, and speaks to you in its own chat, under Bots');
  assert.equal(one('something.new', undefined).text, 'something.new');
});

test('the page itself parses as the module it is', () => {
  const input = readFileSync(new URL('./app.js', import.meta.url));
  const { status, stderr } = spawnSync(process.execPath, ['--input-type=module', '--check'], { input });
  assert.equal(status, 0, String(stderr));
});

test('a chat is looked for only once the bot’s list lost it', () => {
  const cases = [{ id: 'c_1' }, { id: 'c_2' }];
  assert.equal(movedFrom(undefined, 'c_1', cases), null);
  assert.equal(movedFrom(undefined, 'c_3', cases), 'c_3');
  assert.equal(movedFrom('c_3', 'c_1', cases), 'c_3');
  assert.equal(movedFrom('new', 'c_3', cases), null);
  assert.equal(movedFrom(undefined, 'new', cases), null);
});

test('earlier entries stay on show, unless the new read does not reach them', () => {
  const entries = (from, to) => Array.from({ length: to - from + 1 }, (_, n) => ({ id: from + n }));
  const shown = { older: 1, timeline: entries(1, 6) };
  assert.deepEqual(joined(shown, { older: 4, timeline: entries(4, 8) }), { older: 1, timeline: entries(1, 8) });
  assert.equal(joined(shown, { older: 9, timeline: entries(9, 12) }).timeline.length, 4);
  assert.equal(joined(shown, { timeline: entries(1, 8) }).timeline.length, 8);
  assert.equal(joined(undefined, { older: 4, timeline: entries(4, 8) }).older, 4);
});

test('the oldest urgent ask comes first', () => {
  const asks = [['a_1', '03'], ['a_2', '02'], ['a_3', '01'], ['a_4', '04']].map(([id, hour]) => ({ id, opened_at: `2026-12-15T${hour}:00:00Z` }));
  const urgent = (ask) => (['a_1', 'a_4'].includes(ask.id) ? 'urgent' : 'normal');
  assert.deepEqual(inOrder(asks, urgent).map((ask) => ask.id), ['a_1', 'a_4', 'a_3', 'a_2']);
});

test('a time is short, and a diff shows what comes and goes', () => {
  const now = Date.parse('2026-12-15T12:00:00Z');
  const told = ['2026-12-15T12:00:30Z', '2026-12-15T11:59:00Z', '2026-12-15T09:10:00Z', '2026-12-14T11:00:00Z', '2026-12-10T12:00:00Z', 'x'].map((at) => ago(at, now));
  assert.deepEqual(told, ['now', '1 min', '2 h', '1 day', '5 days', 'now']);
  assert.deepEqual(diffLines('--- a\n+++ b\n-old\n+new\n same').map(([tone]) => tone), ['', '', 'del', 'add', '']);
});
