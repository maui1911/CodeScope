# Let an agent ask the agent of another project

An agent that works on your app can ask the one in your infrastructure project to check something.
You name the project in your prompt; CodeScope finds the session there, or starts one, and Claude
Code carries the messages.

This works between Claude Code sessions in CodeScope's tabs. Other agents can't ask or be asked
yet.

## Turn it on

1. Open *Settings* with the gear in the status bar or `Ctrl+Shift+,`, and pick *Agents*.
2. Click *Claude Code* in the list.
3. Check *Reach the agents of other projects*, then click *Save*.

It applies from the next session that starts or resumes. Only the session that asks needs it.

## Ask

Say it in your own words, with the project's name or what tells it apart:

> Ask the infra agent at work whether the orders table has an index on created_at.

The agent sees your projects with their groups, so *at work* is enough to pick `acme-infra` in the
group *Work* over `infra` in *Home*. When two projects have the same name, it asks for one as
`Work/infra`.

The first time a project wants to reach another one, CodeScope asks you in a toast. While
CodeScope isn't the active window, you get an OS notification too.

| Button | What it does |
| --- | --- |
| Allow | Lets this one request through. The next one asks again. |
| Always allow | Lets this project reach that one from now on. The other way round still asks. |
| Deny | Refuses the request and tells the agent not to look for another way. |

Close the toast, or leave it for 5 minutes, and the agent hears that you didn't
answer.

## Which session gets the question

- A session that is open in the project's own folder: one that is idle, else the one used last. A
  busy session reads the question between two steps of its work, and may finish that work before
  it answers.
- With none open, CodeScope starts a new one in a tab behind the one you look at.
- Never a session in a worktree, so a question doesn't disturb a dispatch.

The answer comes back to the session that asked, also when one session answers several.

The receiving agent knows that an agent wrote, not you, and works with its own permissions. In a
session with `bypassPermissions`, Claude Code may hold the message until you approve it there.

## Ask again

To take *Always allow* back, right-click the project that asks in the sidebar, pick *Project
settings…*, click *Ask again* next to the project under *Reaches without asking*, and click *Save*.

This is about the way through CodeScope. Claude Code sessions can also message each other by name,
without CodeScope, when both are open. Claude Code's own `crossSessionInbound` setting decides
about those messages.
