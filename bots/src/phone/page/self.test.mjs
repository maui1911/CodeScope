// node --test bots/src/phone/page/self.test.mjs — the cases of src/bot_self.rs, for the same proposals.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { proposal } from './read.js';
import { compared, cronText, policyText, rightOf, rightsLine, selfOf } from './self.js';

const herald = (change = () => {}) => {
  const data = {
    id: 'p_1', hash: 'sha256:ab', status: 'open', option: 'A', action: '~self', effect: 'change',
    bot: 'herald', name: 'Herald', new: true, purpose: 'Tells the news.', soul: '# Herald\n\nI tell the news.\n',
    skills: [{ name: 'write', for: 'When it is morning', text: '# When it is morning\n' }],
    watches: [
      { watch: { id: 'morning', kind: 'chat', prompt: 'Tell it.', schedule: { cron: '0 7 * * 1-5', tz: 'Europe/Amsterdam' } }, was: null, a_month: 22 },
      { watch: { id: 'down', kind: 'incident', prompt: 'Say so.', case: 'open', on: { connector: 'kuma', kind: 'monitor.down' } }, was: null, right: 'event:kuma/monitor.down' },
    ],
    rights: [
      { key: 'read:docker-ps', kind: 'read', name: 'docker-ps', says: 'ssh {host} docker ps' },
      { key: 'action:restart', kind: 'action', name: 'restart', says: 'Restarts a service.', effect: 'change', policy: 'ask' },
      { key: 'event:kuma/monitor.down', kind: 'event', name: 'kuma', event: 'monitor.down', says: 'every monitor.down of kuma (kuma)' },
      { key: 'bot:sentinel', kind: 'bot', name: 'sentinel', says: 'ask Sentinel things' },
      { key: 'code:git/acme/portal', kind: 'code', name: 'git/acme/portal',
        says: 'read all its source code' },
    ],
    drops: [], drop_files: [], not_possible: ['Your NAS.'],
    was: { purpose: 'New', soul: null }, config: {}, base: {}, commits: { bots: 'abc' }, valid_until: '2027-01-08T07:00:00Z',
  };
  change(data);
  return data;
};

test('a first proposal reads whole, with its times in words and every right', () => {
  const view = selfOf(herald());
  assert.ok(view.new);
  assert.deepEqual(view.soul, { text: '# Herald\n\nI tell the news.\n' });
  assert.equal(view.purposeWas, null);
  assert.deepEqual(view.wakes.map((wake) => [wake.when, wake.needsRight]), [
    ['weekdays at 07:00 (Europe/Amsterdam) — about 22 times a month', false],
    ['at "monitor.down" of kuma', true],
  ]);
  assert.deepEqual(view.rights.map((right) => [right.title, right.says]), [
    ['read: docker-ps', 'ssh {host} docker ps'],
    ['action: restart (change)', 'Restarts a service. It asks you first, each time.'],
    ['be woken at "monitor.down" of kuma', 'It opens a case, or goes on the one that is open.'],
    ['bot: sentinel', 'ask Sentinel things'],
    ['code: git/acme/portal', 'read all its source code'],
  ]);
  const shown = proposal(herald());
  assert.equal(shown.refusal, '');
  assert.deepEqual(shown.itself, view);
});

test('what it does not know or cannot show is not approved', () => {
  const changes = [
    (data) => { data.backend = 'claude-api'; },
    (data) => { data.argv = ['rm', '-r', '/']; },
    (data) => { data.input = { a: 1 }; },
    (data) => { data.rights[0].says = ''; },
    (data) => { data.rights[0].kind = 'root'; },
    (data) => { Object.assign(data.rights[0], { kind: 'constructor', key: 'constructor:docker-ps' }); },
    (data) => { data.rights[1].policy = 'sometimes'; },
    (data) => { data.rights[1].policy = 'toString'; },
    (data) => { data.rights[1].key = 'read:docker-ps'; },
    (data) => { data.rights[1].as = 'root'; },
    (data) => { data.rights[1].rules = [{ policy: 'auto' }]; },
    (data) => { data.rights[1].rules = [{ when: {}, policy: 'auto', on: 'web-1' }]; },
    (data) => { data.rights = []; },
    (data) => { data.rights = {}; },
    (data) => { data.rights[1] = structuredClone(data.rights[0]); },
    (data) => { data.watches[0].watch.schedule = null; },
    (data) => { data.watches[0].watch.as = 'root'; },
    (data) => { data.watches[0].watch.on = { connector: 'kuma' }; },
    (data) => { data.soul = ['x']; },
    (data) => { data.not_possible = [1]; },
    // Inside its parts too.
    (data) => { data.skills[0].run_as = 'root'; },
    (data) => { data.watches[0].repeat = true; },
    (data) => { data.watches[0].watch.schedule.except = ['Monday']; },
    (data) => { data.watches[1].watch.on.from = 'anyone'; },
    (data) => { data.watches[0] = {}; },
    (data) => { data.was.config = {}; },
    (data) => { delete data.was; },
    // A value it does not know, or one that only the owner gives.
    (data) => { data.effect = 'irreversible'; },
    (data) => { data.rights[1].effect = 'magic'; },
    (data) => { data.rights[0].policy = 'auto'; },
    (data) => { data.rights[0].key = 'read:docker-logs'; },
    (data) => { data.rights[2].event = null; },
    (data) => { data.watches[1].watch.case = 'each'; },
    (data) => { data.watches[0].watch.kind = 'host'; },
    (data) => { data.watches[0].watch.priority = 'first'; },
    (data) => { data.watches[0].watch.paused = 'no'; },
    (data) => { data.watches[0].watch.precheck = { kind: 'http' }; },
    (data) => { data.watches[0].watch.schedule.grace = '90d'; },
    (data) => { data.watches[1].watch.reopen_within = '90d'; },
    // A first one is whole, and says how often it wakes.
    (data) => { data.new = 'yes'; },
    (data) => { data.soul = null; },
    (data) => { data.purpose = null; },
    (data) => { data.was.soul = data.soul; },
    (data) => { data.watches[0].a_month = null; },
    (data) => { data.watches[0].a_month = 2.5; },
    (data) => { data.watches[1].a_month = 3; },
    // What hides or turns text, and more than is shown.
    (data) => { data.skills[0].name = 'write\u{200b}'; },
    (data) => { data.watches[0].watch.prompt = 'a\u{202e}b'; },
    (data) => { data.soul = 'a\rb'; },
    (data) => { data.soul = 'x'.repeat(400000); },
    (data) => { data.soul = 'é'.repeat(200000); },
    (data) => { data.soul = '\n'.repeat(5000); },
    (data) => { data.hash = 'a'.repeat(101); },
  ];
  for (const change of changes) {
    const shown = proposal(herald(change));
    assert.equal(shown.itself, null, String(change));
    assert.match(shown.refusal, /can’t show all of it/, String(change));
  }
  assert.equal(proposal(herald((data) => { data.status = 'applying'; })).refusal, 'The host is making it now.');
  // Once settled the host leaves out the long texts, and that it is settled is what counts.
  const settled = proposal(herald((data) => { data.status = 'approved'; delete data.soul; delete data.was; }));
  assert.equal(settled.refusal, 'This proposal is approved.');
});

test('two events never read as one', () => {
  const of = (key, event) => rightOf({ key, kind: 'event', name: 'jobs', event, says: 'every event of jobs (webhook)' });
  assert.equal(of('event:jobs', null).title, 'be woken at every event of jobs');
  assert.equal(of('event:jobs/event', 'event').title, 'be woken at "event" of jobs');
  assert.equal(of('event:jobs/a" of jobs', 'a" of jobs').title, 'be woken at "a\\" of jobs" of jobs');
  const joins = of('open-case-event:jobs', null);
  assert.equal(joins.title, 'be woken at every event of jobs');
  assert.match(joins.says, /opens none/);
});

test('what its owner set on a watch is said, and may stay', () => {
  const was = {
    id: 'look', kind: 'incident', prompt: 'Look.', wake: true, schedule: { cron: '0 2 * * *', tz: 'UTC', grace: '2h' },
    precheck: { kind: 'http' }, priority: 'background', reopen_within: '3d',
  };
  const watch = { ...was, schedule: { ...was.schedule, cron: '0 3 * * *' } };
  const view = selfOf(herald((data) => Object.assign(data, { watches: [{ watch, was, a_month: 30 }], rights: [] })));
  const set = ' · as an incident · background · up to 2h late · reopens its case within 3d · when its check finds something';
  assert.equal(view.wakes[0].when, `every day at 03:00 (UTC) — about 30 times a month${set}`);
  assert.equal(view.wakes[0].was, `every day at 02:00 (UTC)${set}`);
  const quiet = { ...was, kind: 'support', priority: null, precheck: null, reopen_within: null, wake: false, paused: true, on: { connector: 'kuma' }, schedule: null, case: 'attach' };
  const said = selfOf(herald((data) => Object.assign(data, { watches: [{ watch: { ...quiet, prompt: 'Twice.' }, was: quiet }], rights: [] })));
  assert.equal(said.wakes[0].when, 'at every event of kuma, on a case that is open already · as a support case · noted on a case, without waking it · paused');
  assert.deepEqual([said.wakes[0].was, said.wakes[0].promptWas], [null, 'Look.']);
});

test('a comparison leaves out no change', () => {
  assert.deepEqual(compared('Hello', 'Hello\n'), { changes: [['', 'Hello'], ['+', '']] });
  const of = (word, many) => Array.from({ length: many }, (_, n) => `${word} ${n}\n`).join('');
  const { changes } = compared(`Top\n${of('old', 2001)}`, `Top\n${of('new', 200)}`);
  const count = (sign) => changes.filter(([one]) => one === sign).length;
  assert.deepEqual([count('-'), count('+'), changes[0]], [2001, 200, ['', 'Top']]);
  assert.deepEqual(compared('a\na\n', 'a\n').changes, [['', 'a'], ['-', 'a']]);
  assert.deepEqual(compared('a\nb\nc\nd\n', 'b\nc\nx\nd\n').changes, [['-', 'a'], ['', 'b'], ['', 'c'], ['+', 'x'], ['', 'd']]);
});

test('an action says when it does not ask', () => {
  assert.equal(policyText({ policy: 'ask', rules: [] }), 'It asks you first, each time');
  assert.equal(policyText({ policy: 'auto' }), 'It runs without asking you');
  const rules = [{ when: { container: ['api'] }, policy: 'auto' }, { when: { container: ['kuma', 'db'], host: ['web-1'] }, policy: 'never' }];
  assert.equal(policyText({ policy: 'ask', rules }),
    'With container api it runs without asking you; with container kuma or db and host web-1 it never runs; otherwise it asks you first');
});

test('a change shows the lines that change, and what stays as a count', () => {
  const old = '# Herald\n\nOne.\nTwo.\nThree.\nFour.\nFive.\n';
  const change = (data) => {
    data.new = false;
    data.soul = old.replace('Four.', 'Vier.');
    data.was = { purpose: 'It told.', soul: old, skills: { write: '# When it is morning\n' } };
    data.watches[0].was = structuredClone(data.watches[0].watch);
    data.watches[0].watch.schedule.cron = '30 7 * * *';
    const { watch } = data.watches[1];
    data.watches[1] = { watch, was: structuredClone(watch) };
  };
  const view = selfOf(herald(change));
  assert.deepEqual(view.soul.changes, [['…', ''], ['', 'Three.'], ['-', 'Four.'], ['+', 'Vier.'], ['', 'Five.']]);
  assert.deepEqual(view.skills[0].changes, [['…', '']]);
  assert.deepEqual([view.wakes.length, view.wakesStay, view.purposeWas], [1, 1, 'It told.']);
  assert.deepEqual([view.wakes[0].was, view.wakes[0].promptWas], ['weekdays at 07:00 (Europe/Amsterdam)', null]);
  assert.equal(selfOf(herald((data) => { change(data); data.was.soul = null; })), null, 'what its soul was is not there');
  // One that another watch kept from its events comes with a right, though it stays the same.
  const freed = selfOf(herald((data) => { change(data); data.watches[1].right = 'event:kuma/monitor.down'; }));
  assert.ok(freed.wakesStay === 0 && freed.wakes[1].needsRight);
  // What hides in what it has already does not keep a change from being read.
  const hidden = selfOf(herald((data) => { change(data); data.was.soul = `${old}\u{200b}`; }));
  assert.ok(hidden.soul.changes.some(([sign, line]) => sign === '-' && line === '\u{200b}'));
  const asked = selfOf(herald((data) => {
    change(data);
    for (const which of ['watch', 'was']) data.watches[1][which].prompt = 'Say\u{200b} so.';
  }));
  assert.equal(asked.wakesStay, 1, 'nor in a watch that stays');
  // A skill by a name that every object has is new all the same.
  const odd = selfOf(herald((data) => { change(data); data.skills[0].name = 'constructor'; }));
  assert.deepEqual(odd.skills[0], { name: 'constructor', text: '# When it is morning\n' });
});

test('a cron reads in words when they say all of it', () => {
  for (const [cron, said] of [
    ['0 7 * * *', 'every day at 07:00'],
    ['5 8,20 * * 0,6', 'weekends at 08:05 and 20:05'],
    ['0 9 * * 1', 'every Monday at 09:00'],
    ['0 9 * * 1,3,5', 'every Monday, Wednesday and Friday at 09:00'],
    ['15 * * * 1-5', 'weekdays, every hour at 15 past'],
    ['0 7 1 * *', 'by the cron 0 7 1 * *'],
    ['0 8-17 * * *', 'by the cron 0 8-17 * * *'],
    ['*/30 7 * * *', 'by the cron */30 7 * * *'],
    ['0 7 * * 1-3', 'by the cron 0 7 * * 1-3'],
  ]) assert.equal(cronText(cron), said);
});

test('an approval says which rights the bot got', () => {
  assert.equal(rightsLine({ option: 'A' }), '');
  assert.equal(rightsLine({ rights: [], not_given: [] }), '');
  assert.equal(rightsLine({ rights: ['read:a', 'web:b'], not_given: [] }), ', with read:a, web:b');
  assert.equal(rightsLine({ rights: [], not_given: ['web:b'] }), ', without web:b');
  assert.equal(rightsLine({ rights: ['read:a'], not_given: ['web:b'] }), ', with read:a and without web:b');
});
