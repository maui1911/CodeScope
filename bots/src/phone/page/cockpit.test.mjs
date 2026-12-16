// node --test bots/src/phone/page/cockpit.test.mjs
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { change, commitRow, connector, editOf, edited, factSource, logJoined, plan, settled, until, waits } from './cockpit.js';
import { proposal } from './read.js';

const NOW = Date.parse('2026-12-15T12:00:00Z');
const base = { id: 'p_1', hash: 'sha256:a', status: 'open', option: 'A', effect: 'change' };
const editing = (data) => editOf({ ...base, ...data }, proposal({ ...base, ...data }));

test('a command is edited field by field, each as the kind it was', () => {
  const input = { container: 'api', times: 2, force: false, tags: ['a'] };
  const edit = editing({ action: 'docker.restart', argv: ['docker', 'restart', 'api'], input });
  assert.deepEqual(edit.fields.map((field) => [field.key, field.text]), [['container', 'api'], ['times', '2'], ['force', 'false'], ['tags', '["a"]']]);
  assert.deepEqual(edited(edit), { body: { input } });
  const typed = (key, said) => edited({ ...edit, fields: edit.fields.map((field) => (field.key === key ? { ...field, text: said } : field)) });
  assert.equal(typed('container', '12').body.input.container, '12');
  assert.equal(typed('times', '3').body.input.times, 3);
  assert.equal(typed('times', '"3"').error, 'times is a number.');
  assert.equal(typed('times', '').error, 'times is a number.');
  assert.equal(typed('times', '9007199254740993').error, 'times holds a number too large to edit here.');
  assert.equal(typed('force', 'yes').error, 'force is true or false.');
  assert.equal(typed('tags', '[a').error, 'tags does not read as JSON.');
});

test('a mail is edited as its draft, and a ticket and an issue as the text of their input', () => {
  const mail = editing({ action: 'mail.send', input: {}, mail: { to: 'ann@customer.example', text: 'Hi Ann' } });
  assert.deepEqual(edited(mail), { body: { text: 'Hi Ann' } });
  const ticket = editing({ action: 'ticket.reply', input: { text: 'Done', cc: [] }, ticket: { kind: 'reply', number: 7, text: 'Done' } });
  assert.deepEqual(edited({ ...ticket, fields: [{ ...ticket.fields[0], text: 'Fixed' }] }), { body: { input: { text: 'Fixed', cc: [] } } });
  const issue = editing({ action: 'board.file', input: { repo: 'ann/shop', title: 'Broken', text: 'It broke' } });
  assert.equal(issue.fields.length, 1);
});

test('what is settled, not shown whole or not exact here is not edited', () => {
  const command = { argv: ['a'], input: { n: 1 } };
  assert.ok(editing(command));
  assert.ok(editing({ ...command, status: 'check_failed' }));
  for (const other of [{ status: 'approved' }, { surprise: 1 }, { input: {} }, { input: { n: 2 ** 60 } }, { input: { n: [2 ** 60] } }]) {
    assert.equal(editing({ ...command, ...other }), null, JSON.stringify(other));
  }
});

test('a field keeps its name, whatever it is', () => {
  const input = JSON.parse('{"__proto__": "x"}');
  assert.equal(JSON.stringify(edited(editing({ argv: ['a'], input })).body), '{"input":{"__proto__":"x"}}');
});

test('memory says whose a fact is, what waits, and what a commit did', () => {
  assert.equal(factSource({ date: '2026-12-11', source: 'c_41' }), '2026-12-11 · from c_41');
  assert.equal(factSource({}), 'yours');
  const held = waits({ change: 'forget', fact: 'web-1 is slow', file: 'MEMORY.md', case: 'c_4', at: '2026-12-15T11:00:00Z' }, NOW);
  assert.deepEqual(held, { what: 'Forget: web-1 is slow', from: 'In MEMORY.md, from c_4 · 1 h ago' });
  const commit = { commit: 'a71f3d2', at: '2026-12-15T12:00:00Z', author: 'Sentinel', subject: 'memory(sentinel): remember x', case: 'c_4', by: 'phone:d_2', revertible: true, diff: ['+- x', '-y'] };
  const row = commitRow(commit, NOW, 'd_2');
  assert.deepEqual([row.title, row.from, row.diff, row.undoable], ['remember x', 'Sentinel · c_4 · accepted by you · just now', '+ x\n- y', true]);
  assert.equal(commitRow({ ...commit, reverted_by: 'b' }, NOW, 'd_2').undoable, false);
  assert.match(commitRow({ ...commit, by: 'codescope:d_9', reverts: 'c' }, NOW, 'd_2').from, /undone in CodeScope/);
});

test('an accept says what landed and what still waits', () => {
  const results = [{ id: 'm_1', outcome: 'committed' }, { id: 'm_2', outcome: 'gone' }, { id: 'm_3', outcome: 'refused', why: 'the file is full' }];
  assert.equal(settled(true, results), 'Accepted 1. 1 no longer waited. m_3 still waits: the file is full.');
  assert.equal(settled(false, [{ id: 'm_1', outcome: 'rejected' }]), 'Rejected 1.');
});

test('the plan shows its windows while they are fresh, and says what waits', () => {
  const read = { fresh: true, five_hour: { percent: 91.4, resets_at: '2026-12-15T14:10:00Z' }, seven_day: { percent: 20 } };
  const full = plan({ ...read, bots: [{ bot: 'sentinel', five_hour: 0.2 }], held: [{}] }, NOW, (id) => id);
  assert.deepEqual(full.windows[0], { name: '5 hours', percent: 91, full: true, resets: 'resets in 2 h 10 min' });
  assert.deepEqual(full.lines.map((line) => line.text), ['The bots’ share of these 5 hours: sentinel <1%', '1 wake waits on the plan.']);
  const stale = plan({ ...read, fresh: false, unread: 'it answers 401' }, NOW, (id) => id);
  assert.deepEqual([stale.windows, stale.lines[0]], [[], { text: 'No plan reading (it answers 401): background work waits.', tone: 'wait' }]);
  const out = plan({ signed_out: 'x', limit_until: '2026-12-15T12:30:00Z', background_without_reading: true }, NOW, (id) => id);
  assert.deepEqual(out.lines.map((line) => line.tone), ['bad', 'bad', '']);
  assert.equal(until('2026-12-17T13:00:00Z', NOW), '2 d 1 h');
  assert.equal(until('2026-12-15T11:00:00Z', NOW), '');
});

test('a connector says what is wrong with it', () => {
  const one = connector({ name: 'uptime', type: 'kuma', ok: false, problems: { hook: 'its key is missing' }, last_event_at: '2026-12-15T11:30:00Z' }, NOW);
  assert.deepEqual(one, { name: 'uptime', ok: false, about: 'kuma · last event 30 min ago', problems: ['hook: its key is missing'] });
});

test('the log shows every kind with all it says, and joins its pages without a gap', () => {
  const line = change({ seq: 4, at: 'x', type: 'never.seen', data: { case: 'c_4', exit_code: 1, why: null, more: { a: 1 }, long: 'x'.repeat(400) } });
  assert.deepEqual(line.said.slice(0, 3), [['case', 'c_4'], ['exit code', '1'], ['more', '{"a":1}']]);
  assert.equal(line.said[3][1].length, 301);
  assert.equal(line.case, 'c_4');
  const page = (from, to, next) => ({ entries: Array.from({ length: from - to + 1 }, (_, i) => ({ seq: from - i })), next });
  const seqs = (log) => log.entries.map((entry) => entry.seq);
  const both = logJoined(page(10, 3, 3), page(12, 8, 8));
  assert.deepEqual([seqs(both), both.next], [[12, 11, 10, 9, 8, 7, 6, 5, 4, 3], 3]);
  assert.deepEqual(seqs(logJoined(page(10, 3, 3), page(30, 26, 26))), [30, 29, 28, 27, 26]);
  assert.deepEqual(seqs(logJoined(undefined, page(2, 1))), [2, 1]);
  assert.equal(logJoined(page(5, 1), page(5, 1, 1)).next, undefined);
});
