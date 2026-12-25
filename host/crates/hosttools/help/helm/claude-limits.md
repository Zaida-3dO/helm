---
summary: Whose work may use how much of Claude's plan, and what a waiting chat does
---
Helm applies these itself: a turn that may not start waits in the queue and opens by itself. Do not
pace your work, set a wake or poll.

- **Claude has refused:** nothing is sent until that window opens again. A chat it stopped in
  the middle of a turn then goes on by itself.
- **A message the person sends:** goes whenever Claude answers at all, also when a window reads full.
- **A window reads 98% or more:** everything else waits; what is left is for the person.
- **Work the person started,** and every chat it starts: may fill each 5-hour window, and use the
  share of the week set in Settings, Queue. The person can let one piece of work use more until the
  week resets, with the button on its waiting message or in the Queue.
- **Work that started by itself** (every run of a repeating schedule, in whichever chat, and the
  chats it makes): only while less of each window is used than
  has gone by, and never past the same share of the week.

`app_usage_summary` with `plan: true` says how this chat counts (`thisChat`) and what its next turn
would wait for. Work that a local model can do need not wait: start it there.
