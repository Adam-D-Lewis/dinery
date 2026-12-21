---
name: dine-delegate
description: Delegate work to other coding agents in new dine sandboxes with the `dine` command (dine new, dine ls, dine wait, dine show, dine send). Use when a task splits into independent parts that can run in parallel, needs a different repository, or needs a clean machine; and to watch and verify the agents you started.
---

# Delegating with dine

You run inside a dine sandbox. `dine` starts other agents, each in its own new sandbox on the fleet, and lets you watch and steer them. Children cannot see your files, your terminal or your conversation: everything they need goes in the prompt.

## When to delegate

- Independent parts of a task that can run at once (one change per repository, a slow test matrix, a separate investigation).
- Work that needs a clean machine or another repository.

Do not delegate a small step you can do yourself in a few minutes, or work that edits the same files as you: two agents on one branch collide. Limits: a sandbox you start can start its own, but no deeper than 2 levels, and you may have at most 4 children running at once. `dine` says so when you hit either.

## Start one

```sh
dine new https://github.com/example/app --agent claude "PROMPT"   # prints the agent id, e.g. k3x9p2qa
dine new https://github.com/example/app --machine lab --agent codex "PROMPT"
```

Without `--machine`, dine picks the machine with the most free memory. The child gets those of that machine's default credentials your sandbox holds too, and your sandbox's network: never more than you have.

## Write prompts that do not stall

A child runs alone. Nobody answers its questions quickly, so a question stalls it. Every prompt should say:

1. **The goal and what done means**: the exact change, and the check that proves it (the test command, the page to load, the output to see).
2. **Context it cannot discover**: file paths, decisions already made, what you already ruled out.
3. **Git and push policy**: the branch to create, whether to commit, whether to push and where (for example "commit on branch fix-login and push it; never push to main; do not open a pull request").
4. **Permission to install**: "You may install the tools and packages you need in your sandbox without asking."
5. **No questions**: "Do not stop to ask questions. Make sensible choices, note them in the commit message and in your final message."
6. **What to report**: "End with a short summary: what changed, the commit SHA, and the output of the check."

## Watch and steer

```sh
dine ls                      # you and your children: status, machine, prompt
dine wait k3x9p2qa           # blocks until it is idle, needs input or exited
dine show k3x9p2qa --lines 80   # its status and the end of its terminal
dine send k3x9p2qa "Yes, push to the branch. Then run the full test suite."
dine agent k3x9p2qa --agent codex "Review the last commit on branch fix-login"
```

`needs input` means it is waiting on you: read `dine show`, then answer with `dine send`. Start several children first, then wait on each.

## Verify before you rely on it

A child saying "done" is not proof. Check the result yourself: fetch its branch (`git fetch origin fix-login`) and read the diff, run the tests, or look at the output it quotes. If something is off, `dine send` it a specific correction. Report to your own user what each child did and what you verified.

You cannot remove children from here. When you are finished, say which ones can go: the owner removes them in the app or with `dine rm`.
