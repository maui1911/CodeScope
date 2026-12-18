// node --test bots/src/phone/page/connect.test.mjs — the cases of src/bot_connect.rs and
// src/bot_mailbox.rs, for the same forms.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { bornOf, connects, formOf } from './connect.js';
import { editOf } from './cockpit.js';
import { lines, proposal } from './read.js';

const changed = (data, change = () => {}) => {
  change(data);
  return data;
};
const books = (change) => changed({
  id: 'p_1', hash: 'sha256:ab', status: 'open', option: 'A', action: '~connect', effect: 'change',
  bot: 'penny', bot_name: 'Penny', name: 'books', title: 'Example Books', url: 'https://api.books.example/v1',
  headers: { 'X-Version': '3' }, sources: ['docs.books.example'], again: false,
  commits: { bots: '1a2b' }, valid_until: '2027-01-01T00:00:00Z',
  key: { goes: 'Authorization: Bearer <key>', help: 'Settings, API.' },
  requests: [
    { id: 'books.suppliers', what: 'Suppliers by name', effect: 'read', asks: 'GET /suppliers?search={name}', input: 'name; name one line', tried_with: { name: 'a', page: 2 } },
    { id: 'books.draft', what: 'Makes a draft', effect: 'change', asks: 'POST /bookings', input: 'supplier; supplier one line', body: { supplier: '{supplier}' }, form: false, same: ['supplier', 'day'] },
    { id: 'books.send', what: 'Sends it', effect: 'outward', asks: 'POST /send', input: 'nothing', body: { to: 1 }, form: true },
  ],
}, change);
const mail = (change) => changed({
  id: 'p_1', hash: 'sha256:ab', status: 'open', option: 'A', action: '~mailbox', effect: 'change',
  bot: 'penny', bot_name: 'Penny', name: 'ann', title: 'ann@books.example', user: 'ann@books.example',
  reads_at: 'imap.books.example:993 with TLS', sends_at: 'smtp.books.example:587 with STARTTLS', sends: true,
  found: 'books.example itself names these servers.', help: '', commits: { bots: '1a2b' }, valid_until: '2027-01-01T00:00:00Z',
}, change);

const scout = (change) => changed({
  id: 'p_1', hash: 'sha256:ab', status: 'open', option: 'A', action: '~bot', effect: 'change', by: 'chief',
  name: 'Scout', purpose: 'Watches the backups.', said: 'Tell me when one is old.\nEvery morning.',
  commits: {}, valid_until: '2027-01-01T00:00:00Z',
}, change);

test('a bot that another asks for shows all that it begins with, and is not edited', () => {
  assert.deepEqual(bornOf(scout()), { name: 'Scout', purpose: 'Watches the backups.', said: 'Tell me when one is old.\nEvery morning.' });
  const view = proposal(scout());
  assert.deepEqual([view.refusal, view.born.name, view.form, view.itself], ['', 'Scout', null, null]);
  assert.equal(editOf(scout(), view), null);
  assert.equal(proposal(scout((data) => { data.status = 'applying'; })).refusal, 'The host is making it now.');
});

test('a bot with more than this page shows is not approved on it', () => {
  for (const change of [
    (data) => { data.extra = 1; },
    (data) => { data.reach = { ssh: ['web-*'] }; },
    (data) => { data.argv = ['rm']; },
    (data) => { data.input = { a: 'b' }; },
    (data) => { data.name = ' '; },
    (data) => { data.purpose = null; },
    (data) => { data.said = 'Do\u202e this'; },
    (data) => { delete data.by; },
    (data) => { data.effect = 'outward'; },
  ]) {
    const odd = scout(change);
    assert.equal(bornOf(odd), null, JSON.stringify(odd));
    assert.notEqual(proposal(odd).refusal, '');
  }
});

test('a service says where it goes, what it does and where the key goes', () => {
  const form = formOf(books());
  assert.deepEqual([form.title, form.bot, form.url, form.goesTo], ['Example Books', 'Penny', 'https://api.books.example/v1', 'https://api.books.example/v1']);
  assert.deepEqual(form.headers, ['X-Version: 3']);
  assert.deepEqual(form.reads, [{
    id: 'books.suppliers', what: 'Suppliers by name', effect: 'read', sends: 'GET /suppliers?search={name}',
    says: 'It changes nothing. The bot fills in: name; name one line. The host tries it with name "a", page 2.',
  }]);
  assert.deepEqual(form.changes.map(({ sends, says }) => [sends, says]), [
    ['POST /bookings\n{\n  "supplier": "{supplier}"\n}', 'It asks you first, each time. The bot fills in: supplier; supplier one line. The same supplier and day goes out once.'],
    ['POST /send\nas a form, {\n  "to": 1\n}', 'It reaches other people. It asks you first, each time. The bot fills in: nothing.'],
  ]);
  assert.deepEqual([form.key, form.asksFor], [{ goes: 'Authorization: Bearer <key>', help: 'Settings, API.' }, 'key']);
  assert.deepEqual([form.sources, form.again], [['docs.books.example'], false]);
  assert.equal(formOf(books((data) => { data.again = true; })).again, true);
  const free = formOf(books((data) => { data.key = null; }));
  assert.deepEqual([free.key, free.asksFor], [null, '']);
});

test('a mailbox says where the password goes and what the bot may send', () => {
  const form = formOf(mail());
  assert.deepEqual([form.title, form.user, form.readsAt, form.sendsAt], ['ann@books.example', 'ann@books.example', 'imap.books.example:993 with TLS', 'smtp.books.example:587 with STARTTLS']);
  assert.deepEqual([form.sends, form.found, form.help, form.asksFor, form.goesTo, form.again], [true, 'books.example itself names these servers.', '', 'password', form.readsAt, false]);
  const reads = formOf(mail((data) => { data.sends = false; data.sends_at = null; }));
  assert.deepEqual([reads.sends, reads.sendsAt], [false, null]);
});

test('a form is approved as it is shown, and not edited', () => {
  for (const data of [books(), mail()]) {
    const view = proposal(data);
    assert.equal(view.refusal, '');
    assert.deepEqual(view.form, formOf(data));
    assert.equal(editOf(data, view), null);
  }
  assert.equal(proposal(books((data) => { data.status = 'applying'; })).refusal, 'The host is trying it now.');
  assert.deepEqual(['~connect', '~mailbox', '~self', undefined].map(connects), [true, true, false, false]);
});

test('what it does not know or cannot show is not approved', () => {
  const odd = [
    ...[
      (data) => { data.extra = 1; },
      (data) => { data.argv = ['rm']; },
      (data) => { data.input = { a: 1 }; },
      (data) => { data.effect = 'read'; },
      (data) => { data.hash = 'a'.repeat(101); },
      (data) => { data.title = ''; },
      (data) => { data.bot_name = ''; },
      (data) => { data.url = ''; },
      (data) => { data.requests = []; },
      (data) => { data.requests = {}; },
      (data) => { data.requests = Array(61).fill(data.requests[0]); },
      (data) => { data.requests[0].more = 'x'; },
      (data) => { data.requests[0].effect = 'other'; },
      (data) => { data.requests[0].effect = 'toString'; },
      (data) => { data.requests[0].id = ''; },
      (data) => { data.requests[0].what = ''; },
      (data) => { data.requests[0].what = 'Reads\u{202e}sdaer'; },
      (data) => { data.requests[0].what = 'Reads\nIt changes nothing.'; },
      (data) => { data.requests[0].what = 'a'.repeat(200001); },
      (data) => { data.requests[0].asks = ''; },
      (data) => { delete data.requests[0].input; },
      (data) => { data.requests[0].tried_with = 'a'; },
      (data) => { data.requests[1].same = 'supplier'; },
      (data) => { data.requests[1].form = 'yes'; },
      (data) => { data.requests[1].body = { 'a\u{200b}': 1 }; },
      (data) => { data.requests[1].body = { number: 2 ** 60 }; },
      (data) => { data.key.more = 'x'; },
      (data) => { data.key = 'typed'; },
      (data) => { delete data.key.goes; },
      (data) => { delete data.key.help; },
      (data) => { data.headers = { X: 1 }; },
      (data) => { data.headers = null; },
      (data) => { data.sources = null; },
      (data) => { data.sources = [1]; },
      (data) => { data.again = 'yes'; },
      (data) => { data.user = 'ann'; },
    ].map(books),
    ...[
      (data) => { data.extra = 1; },
      (data) => { data.argv = ['rm']; },
      (data) => { data.sends_at = null; },
      (data) => { data.sends_at = 587; },
      (data) => { data.sends = 'yes'; },
      (data) => { data.reads_at = ''; },
      (data) => { data.user = ''; },
      (data) => { data.user = 'ann\u{202e}nna'; },
      (data) => { delete data.found; },
      (data) => { delete data.help; },
      (data) => { data.effect = 'outward'; },
      (data) => { data.url = 'https://books.example'; },
    ].map(mail),
  ];
  odd.forEach((data, i) => {
    assert.equal(formOf(data), null, `${i}`);
    assert.match(proposal(data).refusal, /can’t show all of it/, `${i}`);
  });
});

test('the timeline says what came of it', () => {
  const said = (answer) => lines([{ id: 1, at: '', kind: 'answer', data: { via: 'phone:d_1', label: 'Connect', answer: { option: 'A', ...answer } } }], 'd_1', (id) => id)[0].text;
  assert.equal(said({ approved: 'p_1', connected: 'books', reads: ['books.suppliers'], actions: [] }), 'You chose “Connect”; books is connected');
  assert.equal(said({ mending: 'p_1', why: 'The host tried.' }), 'You chose “Connect”; it does not all work yet, so the host looks again and then asks again');
  assert.equal(said({ approved: 'p_1', run: 'r_1' }), 'You chose “Connect”');
});
