---
title: Credentials and connectors
weight: 7
description: Give agents your tokens and accounts (GitHub, Google, Cloudflare and more) without the sandbox ever holding a secret.
---

# Credentials and connectors

At the end of this guide your agents can use GitHub, Google, Cloudflare or a service of your own, while the sandbox holds only a placeholder: dinery puts the real value in on the way out, only for that service's hosts ([credentials](concepts/credentials.md)).

There are two ways in:

- **A token you paste** (`dine cred add`): a GitHub token, a Claude Code token, an API key.
- **A connector** (**Settings**, **Connectors** in the app): you sign in on the provider's own page once, and dinery keeps the account working from then on, renewing short-lived tokens itself.

Either way the result is a credential on the fleet's [control plane](control-plane.md). It is given to no agent until you grant it.

## Store a token

1. Make the token with the least access the work needs. For GitHub, a [fine-grained personal access token](https://github.com/settings/personal-access-tokens/new) with **Contents** and **Pull requests** set to **Read and write**, for only the repositories agents should touch.
2. Store it. `dine cred add` reads the token from standard input, never from an argument:

   ```sh
   dine cred add github
   ```

   Paste the token and press Enter. For Claude Code, run `claude setup-token` on a computer where Claude Code is signed in, then `dine cred add claude` with the token it printed.
3. Check it is there (names, variables and hosts, never values):

   ```sh
   dine cred ls
   ```

Names like `github`, `claude`, `anthropic` and `openai` are presets that set the variable, hosts and header for you; `github-work` uses the `github` preset too. `dine presets` lists the agents and the credential each one signs in with. For anything else, name the variable and hosts yourself:

```sh
dine cred add example-api --env EXAMPLE_API_KEY --host api.example.com --header Authorization
```

## Give it to an agent

- For one agent, name it when you start it:

  ```sh
  dine new https://github.com/example/app --agent claude --cred github --cred claude "fix the failing test"
  ```

- For every new agent started without `--cred`, switch it on as a default:

  ```sh
  dine cred default github on
  ```

- For a running sandbox (this restarts it; agents resume):

  ```sh
  dine cred grant <workspace> github
  dine cred revoke <workspace> github
  ```

In the app, **New agent**, **Access** picks credentials, and **Settings**, **Credentials** lists them.

**What you should see:** inside the sandbox, `echo $GH_TOKEN` prints a placeholder, yet `gh` and `git push` work.

> [!NOTE]
> On a fleet with several machines, a worker's own command line cannot grant credentials: start the agent from the app, or on the control plane. See [Mac](macos.md#credentials-on-a-mac-that-joined-a-fleet) for `dine device key`, which changes that.

## Connect an account

Open **Settings**, **Connectors** in the app. What each provider asks of you, once:

| Provider | What you do | Guide |
| --- | --- | --- |
| GitHub | Create the fleet's own GitHub App and install it (two clicks on GitHub) | [GitHub](#github) |
| Google (Gmail, Drive, Docs, Calendar) | Make an OAuth client in Google Cloud once, then sign in | [Google](#google) |
| Cloudflare | Paste an API token from a page dinery fills in, or sign in with your own OAuth client | [Cloudflare](#cloudflare) |
| Google Antigravity | Sign in with Google and paste the code it shows | [Google Antigravity](#google-antigravity) |
| ChatGPT (Codex) | Open a page and enter the code it shows, to run Codex on your ChatGPT subscription | [ChatGPT (Codex)](#chatgpt-codex) |
| AWS, Google Cloud, Azure | Sign in and pick a role; no long-lived key is kept | [Cloud accounts](cloud.md) |
| Kubernetes | Import a kubeconfig | [Kubernetes](kubernetes.md) |
| A service of your own | Describe it once, then paste its token | [A service of your own](#a-service-of-your-own) |

The dinery project registers nothing and hosts nothing: every connector uses your own app or client at the provider. Each connection is one account with one set of access, so a personal and a work account sit side by side. Connecting the same account with the same access again updates that connection in place.

Each connection shows when its token was last renewed and when it next is. When the provider refuses it (revoked, deleted, uninstalled), the connection shows **Reconnect** and you get a "Connection needs reconnecting" notification. **Disconnect** revokes the token at the provider, then deletes it.

### GitHub

1. In **Settings**, **Connectors**, choose **Connect GitHub**, then whose app it is: your personal account or an organization you own.
2. On GitHub, click **Create GitHub App**. The app is private, has no webhook, and asks for contents, pull requests, issues and workflows (write), actions and checks (read).
3. Pick the repositories and **Install**.

**What you should see:** a connection named `github-<account>-app`. Grant it like any credential; the sandbox gets `GH_TOKEN` with a placeholder. dinery mints a new hour-long token from the app's key before each one ends, so you never sign in again. Uninstall the app on GitHub to remove its access there.

### Google

Google needs an OAuth client of your own, made once by the fleet's owner. No API can make one, so this is done by hand in the [Google Cloud console](https://console.cloud.google.com/):

1. Pick or create a project.
2. Enable the APIs you will use: Gmail API, Google Drive API, Google Docs API, Google Calendar API (**APIs & Services**, **Library**).
3. **Google Auth Platform**, **Branding**: an app name and support email. **Audience**: see below. **Data Access**: the scopes you will use, for example `.../auth/gmail.readonly`.
4. **Google Auth Platform**, **Clients**, **Create client**, type **Web application**. Under **Authorized redirect URIs**, add exactly the address **Settings**, **Connectors** shows, for example `https://dine.example.com/connectors/callback`. Google needs HTTPS, so the web app must be at an HTTPS address of yours ([self-hosting](self-hosting.md#reaching-dinery-on-your-network)).
5. Paste the client ID and secret into **Settings**, **Connectors**, Google, under a label such as Personal.

Or from the terminal (the secret is read from standard input):

```sh
dine connect client add google --label Work --client-id 1234-abc.apps.googleusercontent.com --redirect-uri https://dine.example.com/connectors/callback < secret.txt
```

Then **Connect** Google, pick the access (read-only is chosen first; anything that changes things must be confirmed), and sign in on Google's page.

**Audience, and the 7-day trap.** A client with an external user type in **Testing** status gets refresh tokens that expire after 7 days, so the connection asks to be reconnected every week. Avoid it with one of:

- **In production** (unverified): Google shows an "unverified app" screen before consent, and allows up to 100 users.
- **Internal** (Google Workspace accounts of your own organization only).
- **Personal mode**, for an app used only by your own account.

Several clients can sit side by side, for accounts that cannot share one (a Workspace that allows only its own internal app). `dine connect client ls` lists them.

### Cloudflare

**An API token** (simplest, and the only way to limit access to some zones):

1. In **Settings**, **Connectors**, Cloudflare, open the link that makes the token in Cloudflare with its permissions filled in. Pick only the zones agents may change, and optionally an end date. Create it and copy it.
2. Paste it into the connector, or from the terminal:

   ```sh
   dine connect cloudflare --label Deploys < token.txt
   ```

   It prints the accounts and zones the token reaches and its end date. dinery refuses an expired or disabled token.

You are notified a week before the token's end date.

**Sign in with Cloudflare (OAuth).** If you make an OAuth client in the Cloudflare dashboard (**Manage Account**, **OAuth clients**, **Create client**: grant type authorization code, authentication `client_secret_post`, the redirect address **Settings**, **Connectors** shows, and the scopes you need plus `user:read`), paste its ID and secret into the connector, then **Connect Cloudflare** and pick the access: Read-only, DNS editor, or Workers deploy.

Either way, agents get `CLOUDFLARE_API_TOKEN` with a placeholder, which `wrangler` reads. dinery puts the real token in only for `api.cloudflare.com`, and refuses requests that would make new API tokens, so an agent cannot mint a credential of its own.

> [!WARNING]
> DNS editor access can get certificates for your domains or redirect their mail. Workers deploy can put lasting code on your routes. Grant these only to agents that need them.

### Google Antigravity

Connect Google Antigravity to run `agy` on your own Google account and its Antigravity plan instead of a Gemini API key.

1. **Settings**, **Connectors**, Google Antigravity, **Connect**.
2. Sign in with Google in the new tab, copy the code Google shows, and paste it into the card.

> [!WARNING]
> This signs in as Antigravity's own client from your machine, which may break Antigravity's terms; Google may restrict the account. A secondary Google account is safer. It has not yet been tested against a real account. `agy` does not run on a Mac.

### ChatGPT (Codex)

Connect ChatGPT to run `codex` on your own ChatGPT subscription instead of an OpenAI API key. This is a device-code sign-in, driven from the machine that runs the agents, so there is no browser callback to set up:

1. On that machine, run `dine connect chatgpt` (or `dine connect chatgpt --apps`, below). In the app: **Settings**, **Connectors**, **ChatGPT (Codex)**, **Connect**, then pick **Codex** or **Codex and ChatGPT apps**.
2. It shows a URL and a code. Open the URL in a browser signed in to your ChatGPT account and enter the code.
3. Approve, and the connection is stored.

**Codex only, or with the ChatGPT apps.** A ChatGPT sign-in can also reach the apps and plugins connected to the ChatGPT account (Gmail, Drive and the like), and OpenAI grants every sign-in the same scopes, so dinery decides at its guard. A connection is for Codex only unless made with `--apps` (**Codex and ChatGPT apps** in the app): its access token goes only to Codex's own calls on `chatgpt.com`: its model API under `/backend-api/codex/` (responses, compaction, models), and of `/backend-api/wham/` only the calls about its own use (usage, rate limits, settings, profile). A call with its placeholder anywhere else on `chatgpt.com` is refused (`dine audit net --blocked` lists them): the apps' `/backend-api/ps/`, Codex Cloud (`/backend-api/wham/tasks`, `/backend-api/wham/environments`: GitHub repositories connected through ChatGPT), remote control, spending reset credits, and the git repositories OpenAI hosts for the account (`/backend-api/codex/sites/`). Codex runs as before; only those are unavailable. A connection made with `--apps` reaches every app connected to the account, from every sandbox it is granted to: dinery cannot grant one app and not another. It is never given to a sandbox by default (pick it with `--cred`), an orchestrator asks you before typing into a sandbox that holds it, and no connection, with the apps or not, reaches the two calls that hand out a credential of their own (Codex's git sites and remote control). To give a sandbox one mailbox, connect that Google account instead (Gmail). The two kinds are separate connections, `chatgpt-<account>-codex` and `chatgpt-<account>-codex-apps`, so a sandbox gets whichever you grant it.

dined keeps the refresh token on the host and renews the access token there; the sandbox only ever holds a placeholder. Codex reads `~/.codex/auth.json`, which dinery writes in ChatGPT mode (its `id_token` goes in with the signature replaced, so it carries the account and plan Codex reads but cannot be traded for an OpenAI API key; the account id goes in plain; the access token is a placeholder and the refresh token a dummy that names no grant). When Codex refreshes, dined answers with the placeholder; the real access token is swapped in only toward `chatgpt.com`, on Codex's own paths there unless the connection has the apps. Nothing else from the sandbox reaches OpenAI's sign-in server (`auth.openai.com`), so neither a sign-in made in the sandbox nor a token exchange there (how Codex's own login turns an id_token into an API key) gets through. **Disconnect** revokes the refresh token at OpenAI, then deletes it. A Codex sandbox that has a ChatGPT connection uses it; one that has only an OpenAI API key is unaffected.

> [!NOTE]
> What to know about OpenAI's terms:
>
> - **Codex's own sign-in.** dined signs in and renews the token as Codex's own OAuth client, with Codex's client id, which OpenAI has not registered for dinery. Everything else comes from the real `codex` program, on a plan OpenAI sells for Codex, and counts against the plan's usual limits. OpenAI could still object to the sign-in and restrict the account; other tools, such as OpenCode, sign in to ChatGPT plans the same way.
> - **Your own sandboxes only.** OpenAI's terms say you may not make your account available to anyone else. Many sandboxes of your own are fine; granting the connection to sandboxes other people use (a shared fleet's members) is not.
> - **Work accounts.** A ChatGPT Business or Enterprise seat is also under its organization's agreement and admin settings.
>
> It needs a ChatGPT plan account (a plain API account has no `chatgpt_account_id`) with device-code sign-in allowed. Tested with Codex 0.169.0 against a real account.

### A service of your own

Any service with an API token can become a connector, with its own skill telling agents how to call it. On the machine that runs the agents (the example is a wiki on your home network):

1. Describe it. `--lan` makes its host reachable only from sandboxes granted it:

   ```sh
   dine connect provider add wiki --host wiki.example.com --lan
   ```

   The default header is `Authorization: Bearer <token>` and the variable `WIKI_TOKEN`; `--header`, `--format` and `--env` change them. `--from wiki.json` takes a whole definition instead, as in the built-in ones in `crates/dine-proto/src/connectors.json`.
2. Restart `dined` so it reads the new service (`launchctl kickstart -k gui/$(id -u)/io.github.aktech.dine.dined` on a Mac):

   ```sh
   systemctl --user restart dined
   ```

3. Make a token in the service with the least access the work needs, and connect it (standard input, never an argument):

   ```sh
   dine connect wiki < token.txt
   ```

**What you should see:** a credential for the wiki that you grant like any other. A granted sandbox gets `WIKI_TOKEN` with a placeholder and a `dine-wiki` skill with the base address and how to authenticate.

Put the same definition on every machine that runs agents granted it. `dine connect provider ls` lists yours; `dine connect provider rm wiki` removes one (take its host out of the machine's home network hosts too).

## Other connectors

- **SSH keys** agents log in with: [SSH keys](ssh-keys.md).
- **Your browser sign-ins**, for an agent's Chrome: [Chrome profiles](browser-profiles.md).
- **Databases**: [Databases](databases.md).
- **Speech** for voice: [Speech services](speech-services.md).
- **Phone calls** (a Vapi key, which never reaches a sandbox): [Phone calls](calls.md).

## Related

- [Credentials](concepts/credentials.md): placeholders and where the real values live.
- [API guard](concepts/api-guard.md): how dinery checks requests that carry a credential.
- [Workflows](workflows.md#least-privilege): least privilege for agents that read untrusted content.
