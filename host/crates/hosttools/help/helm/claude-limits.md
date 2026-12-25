---
summary: Whose work may use how much of Claude's plan, and what a waiting chat does
---
Helm applies these itself: a turn that may not start waits in the queue and opens by itself. Do not
pace your work, set a wake or poll.

- **Claude has refused, or a window is full:** nothing is sent until it opens again.
- **A message the person sends:** goes whenever Claude answers at all.
- **Work the person started,** and every chat it starts: may fill each 5-hour window, and use the
  share of the week set in Settings, Queue. The person can allow one piece of work more, with
  Allow more in the Queue.
- **Work that started by itself** (a repeating schedule): only while less of each window is used than
  has gone by, and never past the same share of the week.

`app_usage_summary` with `plan: true` says how this chat counts (`thisChat`) and what its next turn
would wait for. Work that a local model can do need not wait: start it there.
