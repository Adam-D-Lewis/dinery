---
title: Chrome profiles
weight: 11
description: Let an agent open sites signed in as you, through a Chrome in its sandbox, without any cookie entering the sandbox.
---

# Chrome profiles

At the end of this guide an agent's Chrome opens your sites already signed in as you, and you can watch it work in the app, while no cookie of yours ever enters the sandbox.

A Chrome profile is your sign-ins (cookies and local storage, at most 2 MiB), kept sealed on the fleet's control plane. Each person keeps their own (Personal, Work). A profile is off unless you choose it for an agent.

## Make a profile

1. In the app, open **Settings**, **Browser profiles**, **New Chrome profile**. Give it a name and choose **Open Chrome**.
2. Chrome opens in a sandbox of its own (no agent, no credentials), driven from the app. Sign in to the sites you want.
3. Choose **Save profile**. **Cancel** keeps nothing; an open sign-in closes by itself 30 minutes after its Chrome opened.

From the terminal (Enter keeps it, Ctrl-C cancels):

```sh
dine browser profile new Work
```

**Update** (`dine browser profile update Work`) opens it again, signed in, to add more sites.

### Or import from Chrome on your computer

Close Chrome, then:

```sh
dine browser profile new Work --from ~/.config/google-chrome
```

Chrome on most computers seals cookies with a key from the system keychain, which a sandbox does not have. The profile lists the sites that work as **Signed in to** and counts the rest as **locked**: sign in to those with **Update**.

## Use it

1. Choose the profile under **Browser** in **New agent** (or a workflow, or a schedule), or from the terminal:

   ```sh
   dine new --agent claude --cred claude --browser-profile Work "check my unread GitHub notifications"
   ```

2. Watch the agent's Chrome under **Browser** on the agent's screen. You can click and type there at any time.

**What you should see:** the agent opens the site and is already signed in.

Claude Code, Codex and Pi drive the Chrome through Playwright's browser tools. A script in the sandbox can connect to `http://127.0.0.1:9222`. With several profiles, each gets its own Chrome (the second on port 9223, and so on); the browser tools drive the first.

## Keep a profile as it is

When the sandbox stops, what sites set meanwhile goes back into the profile. To keep a profile exactly as saved, make it read-only:

```sh
dine browser profile set Work --read-only on
```

`dine browser profile ls` lists profiles, their sites and last use; `dine browser profile rm Work` deletes one.

## The cookie proxy

No cookie of a profile enters an agent's sandbox. The machine running the sandbox holds the profile in memory only (never on its disk), and the sandbox's Chrome starts with an empty cookie database. Chrome sends the profile's sites through a proxy on the machine, which adds the cookies to each request on its way out and keeps what the sites set. So `document.cookie` in the sandbox holds none of them, and a site whose own script reads its sign-in cookie may not work.

## Safety

- **The agent uses your session but never holds it.** Through Chrome, the agent can do anything you could on those sites. Choose a profile only for agents you would let act as you there.
- **The network still applies.** A site the sandbox may not reach stays unreachable, profile or not.
- **Untrusted input.** A workflow that reads content others wrote and has a profile gets a warning: what it reads could make it act as you. Use no profile, or a read-only one signed in only where needed.
- **Record of use.** Each profile lists every sandbox that used it, who started it, and whether its changes were kept.
- **What the sandbox hands back is checked.** The cookies Chrome set in the sandbox come back in its own cookie database, which the agent could have rewritten. dine reads it on the host only if it holds Chrome's `cookies` and `meta` tables and nothing that runs when read (no view, trigger or computed column), with at most 10,000 cookies, and within fixed limits on size and work; otherwise the profile keeps what it had and the log says it was not saved back.

## Limits

- 2 MiB per profile. Sites that keep their sign-in in IndexedDB or local storage are signed out in an agent's Chrome.
- At most 5 profiles per sandbox are signed in.
- The live **Browser** view shows the first profile's Chrome only.

## Related

- [Credentials and connectors](connectors.md)
- [Credentials](concepts/credentials.md)
