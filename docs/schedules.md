---
title: Schedules
weight: 5
description: Start an agent on its own, once at a set time or repeatedly on a cron schedule.
---

# Schedules

At the end of this guide an agent starts by itself at the times you chose (for example every weekday at 9:00), does its job in a fresh sandbox, and you get notified when it is done.

Each run boots a new sandbox, like `dine new`, with the schedule's repositories, agent, prompt and credentials. Nothing has to exist beforehand, and no existing agent is touched.

## Prerequisites

- The credentials the agent needs, stored on the machine ([Credentials and connectors](connectors.md)).

## In the app

1. Open **Schedules** and tap **New schedule**.
2. Give it a name, and under **What runs** choose **An agent** (or **A workflow**). Fill in the machine, repositories, prompt and agent as for any new agent.
3. Under **When**, choose **On a repeat** (every weekday, every day, certain days, a cron expression, and more) or **Once**, and set the time.
4. Choose what happens to **Each run's sandbox**, then tap **Schedule**.

## From the terminal

1. Add a schedule. Every weekday at 9:00:

   ```sh
   dine schedule add --repo https://github.com/example/app --cron "0 9 * * 1-5" --agent claude "check the failing tests"
   ```

   Or once, at a set time:

   ```sh
   dine schedule add --agent codex --at "2026-12-24 09:00" "summarize what changed"
   ```

2. List schedules, with their next time and last result:

   ```sh
   dine schedule ls
   ```

3. Try one now, without waiting (`ls` shows its id):

   ```sh
   dine schedule run-now <id>
   ```

**What you should see:** the run's agent appears in the app like any agent. When it finishes or fails, you are notified by email, push and the bell, as your [notification settings](notifications.md) say.

## Options

`dine schedule add` takes these (defined in `crates/dine/src/cli_schedule.rs`):

| Option | What it does |
| --- | --- |
| `--cron "MIN HOUR DAY MONTH WEEKDAY"` | Repeat. `"0 9 * * 1-5"` is weekdays at 9:00. |
| `--at "YYYY-MM-DD HH:MM"` | Once, at that local time. |
| `--agent ID` | A preset id (`claude`, `codex`, `pi`, see `dine presets`) or any command line. |
| `--repo URL` | A repository to clone into each run's sandbox. Repeat for more; none gives an empty project. |
| `--cred NAME` / `--no-creds` | Only these credentials, or none. Without either, the credentials switched on for new agents. |
| `--github ACCESS`, `--github-repo`, `--github-all-repos` | What each run may do on GitHub. Without them, everything the connection may do, in the schedule's own repositories only ([Connectors](connectors.md#github)). |
| `--net open\|dev\|only\|none`, `--allow HOST` | Which hosts each run may reach. |
| `--machine NAME\|any` | Where each run boots. `any` (the default) picks the machine with the most free memory. |
| `--keep N\|all` | Keep the sandboxes of the newest N finished runs. Default 0: each is deleted when its run finishes; its output is kept in the run. |
| `--cpus N`, `--memory 4G` | The sandbox size. Default: what `dine new` gives. |
| `--overlap` | Start a run even while the last one is still going. Without it, that time is skipped. |
| `--tz Europe/Lisbon` | Your time zone. Default: this computer's. Daylight saving is handled. |
| `--name NAME` | A name for it. |
| `--custom ID` | Start a [workflow](workflows.md) instead, with exactly its settings. |

Manage schedules with `dine schedule pause <id>`, `dine schedule resume <id>` and `dine schedule rm <id>`.

## Good to know

- **Missed times:** a time that passes while `dined` is off runs once when it starts again, however many were missed.
- **When a run ends:** when the agent goes idle, needs input, or exits.
- **Run now** adds a run; it does not move the next time.
- **In a fleet:** every machine keeps every schedule. A run is started by the machine the schedule names (for `any`, the machine it was saved on). While that machine is off nothing runs; it catches up once when it is back.
- **People:** in a fleet shared with others, members see and change only their own schedules ([users](users.md)).

## Related

- [Workflows](workflows.md): saved agents with locked settings, which a schedule can start.
- [Agents](concepts/agents.md)
