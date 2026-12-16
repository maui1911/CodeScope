---
name: diagnose-container
description: Find out why a container stopped answering, from its status, its logs, the kernel's OOM lines, memory and disk.
---

# Diagnose a container

Use it when a monitor for a service that runs in Docker goes down.

1. **Which host, which container.** Your memory may say which host runs
   the service. If not, run `docker-ps` on each host your reach names
   until you find it. Note its status: `Up`, `Restarting (137)`,
   `Exited (1)`.
2. **Its status says where to look.**
   - `Restarting` or `Exited (137)`: it was killed. Run `kernel-oom` on
     the host (`--grep oom`, 200 lines), then `free`.
   - `Exited` with another code: it stopped itself. Read its logs with
     `docker-logs`, 200 lines, and look for the last error before it
     stopped.
   - `Up`: it runs but doesn't answer. Read its logs, then `http-get`
     the monitor's URL to see what it answers.
3. **Has it happened before?** `history` lists the earlier cases of this
   monitor. Read the last one when it looks the same: what it was, what
   helped. Say it when it keeps coming back: a restart that is needed
   every week is not a fix.
4. **Rule out the host.** `df` for a full disk (`100%` on `/` or
   `/var/lib/docker`), `free` for memory and swap.
5. **Report.** What is down, why, the readings that show it (cite them),
   and the fix you would propose. If the readings disagree with each
   other, say so.

A container killed by the OOM killer shows `Killed process … (<name>)`
in the kernel log, `Restarting (137)` in `docker ps`, and often a heap
that grows in its own logs before it. All three make a diagnosis; one
of them is a guess.
