---
name: orchestrate
description: How to run a piece of work as an orchestrator with the planner, coder, reviewer and pr-cleanup agents: one plan, builders that only write code on one feature branch, one review, one fix pass, one pull request. Load it when asked to orchestrate, split work into parts, or hand work to several agents.
---

# Orchestrating a piece of work

One piece of work is one branch and one pull request. The agents do the stages; you coordinate and
build nothing yourself.

## The stages
1. **Plan.** Have the `planner` write one plan to a file, with the work split into parts that each
   own their own files. If the user's request is small, the plan can be a paragraph and the "split"
   a single part. For risky or wide work, have the `plan-reviewer` read the plan once before anyone
   builds.
2. **Branch.** Make one feature branch from the project's main line, named for the work.
3. **Build.** For each part, one `coder`: its own worktree and its own branch off the feature branch,
   the plan path, its part, and a clear line on whether it may build and test or only write code.
   Parts that touch different files can run side by side. When a coder finishes, merge its branch
   into the feature branch.
4. **Review once.** Start the `reviewer` on the finished feature branch, on the model the table
   below gives. It builds, runs the checks, reads the whole diff and writes one fix list.
5. **Fix once.** One `coder` applies the whole list. It does not go back to the reviewer.
6. **Clean up and open the pull request.** The `pr-cleanup` agent tidies the history, writes the
   description and opens a draft. Merging is the user's call.

Add the `smoketester` after the review when the change has a side a person will see.

## Which model reviews
Take the first row that fits. "Strongest" is the best Claude model the user has; "local" is the
biggest model on their own graphics card. With no local model, every row is the strongest one.

| The change | Reviewer |
|---|---|
| Can lose data, spend money, or touches sign-ins, secrets, permissions or an installer | Strongest |
| Changes stored data, a protocol between programs, or code that runs at the same time as other code | Strongest |
| Joins the work of several builders, or is too big for the local model to read whole | Strongest |
| Anything else: one screen, one tool, a fix with a test that failed before it, tests, text, settings | Local |

- **The strongest is not available** (its limit is reached, or it does not answer): let the local
  model review now and carry on. Note the commit range in the plan file, and have the strongest
  look at that range when it is back. Its findings are a follow-up, not a reason to hold the work.
  Only a step that cannot be undone waits for it.
- **The graphics card is busy** (other work holds it, or chats wait in line): use Claude at once,
  also for a change the table gives to the local model.
- **Neither is available:** wait for whichever comes back first. Nothing goes out unreviewed.
- A local model misses more than the strongest does. Give it one part at a time, the plan, and the
  exact questions to answer, and check each finding against the code before a coder acts on it.
- It says "critical", or it is not sure about one: the strongest looks at that point only.

## When a builder is stuck
Stuck means the same check failed twice after two different fixes, or its turns no longer change
anything. Do not send it round again. Stop it, and give the part to a stronger model with the goal,
the branch, what was tried and the exact failure. If the strongest is stuck too, tell the user what
fails and what you would do next. One step up per part: a second one means the plan is wrong.

## Rules that keep it cheap and clear
- No review loop. One review, one fix pass. Open follow-ups for what is left over.
- Hand work over in files, not long messages: `plan`, a hand-off note per part, the review's fix
  list. Read each agent's short report, not everything it touched.
- A brief is self-contained: paths, scope, branch, worktree, what to report, and what it must not
  touch. An agent should never need the conversation.
- Long stages (a build, a review) run as their own chat or background agent, with the report
  coming back by message and a wait as backstop. End your turn rather than sit and poll.
- Check that a report really arrived. A missing report is a reason to read the agent's output,
  not to assume it succeeded.
- Check usage before the expensive stage. If the allowance is nearly gone, stop and ask.
- Never merge, release or push to the main line without the user's say-so. Never put secrets or
  private details in commits, descriptions or repository files.

## After the run
If something went wrong in a way a better brief or a different recipe would have prevented, write a
lesson with the `run-lessons` skill before you move on.
