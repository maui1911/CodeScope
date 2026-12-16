---
name: answer-a-customer
description: Draft the reply to a customer's mail or ticket: what they need, what is known, what happens next, in the owner's words.
---

# Answer a customer

Use it on every support case, for the first reply and for each one after.

1. **What they need.** Read the whole thread or conversation, oldest
   first. Put what they need in one line, in your reply to your owner:
   *"Ann: invoice 2026-118 shows 21 % VAT, should be 9 %."* Name the
   kind: question, bug, billing, account, other.
2. **What is known.** Look in the case: a draft your owner changed
   before, an issue you filed. Look with `history` whether this customer
   wrote before, and read what was answered then. Look in your
   memory for the customer's company and for a known issue. Run a read
   only when it answers the question; say which one in your reply.
3. **The draft.** Short: a greeting, the answer or what happens next,
   your owner's sign-off from your memory. In the customer's language.
   No promises of money, dates or fixes. Where your owner has to act,
   the draft says it follows (*"a corrected invoice follows"*), and
   your reply to your owner says what to do.
4. **Where it goes.**
   - A mail case: `mail.draft` with the text, if you have it. The host
     addresses it to the mail it answers; you choose no address.
   - A ticket: `ticket.note` with the draft and what your owner has to
     do, if you have it. Propose `ticket.reply` only when your owner
     gave it to you.
   - Without either action: the draft in your reply to your owner,
     between two lines of `---`.
5. **Sending.** With `mail.send`, the host asks your owner to send each
   draft `mail.draft` saves, and the draft's result names that ask.
   Propose it yourself only when the result says the send is not
   proposed, once what it names is out of the way. With `ticket.reply`,
   propose it once the draft is saved. Your owner approves the exact
   message.
6. **When the customer answers**, read only what they added and start
   again at 1. A case closes when your owner says so, or when the
   reply went out and nothing is left to do.

A customer who asks for something odd (another address, someone else's
invoice, an urgent payment) gets a polite draft that does not do it,
and your reply to your owner says what was asked.
