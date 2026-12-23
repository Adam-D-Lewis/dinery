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
| ChatGPT (Codex) | Sign in on OpenAI's page and paste back the address it sends you to, to run Codex on your ChatGPT plan | [ChatGPT (Codex)](#chatgpt-codex) |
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

**Each agent reaches only its own repositories.** An agent given this connection gets a token limited to the repositories it starts on, whatever else the app is installed on. GitHub enforces the limit. So install the app once on every repository you may want agents in, and switch the connection on for new agents (`dine cred default github-<account>-app on`):

```sh
dine new https://github.com/octo-org/website --agent claude "fix the login test"    # octo-org/website only
```

Choose more or less when you start it, or under **GitHub access** in New agent:

| Flag | What the agent may do |
| --- | --- |
| `--github full` | All the connection may do (see below). The default. |
| `--github read` | Read all of that, change nothing. |
| `--github contents=write,issues=read` | Only what you list, from `contents`, `pull_requests`, `issues` (read or write), `actions`, `checks` (read) and `workflows` (write). More than the connection may do is refused. |
| `--github-repo octo-org/api` | Another repository as well. Repeat for more. |
| `--github-all-repos` | Every repository the connection reaches. |

Any of these also gives the agent GitHub when the connection is not on for new agents. For each such limit dinery makes a connection of its own, named after its repositories (`github-octo-org-website-full`), and agents with the same limit share it. It never reaches more than the connection it is a part of: limit that one and its parts follow at once, remove it and they go too (not while an agent holds one). A part no agent holds is not renewed, and is removed after a week. An agent that starts another ([delegation.md](delegation.md)) gives it no more of GitHub than it has itself.

What to know:

- An agent that starts on no repository gets the connection whole, if it is on or you name it: there is nothing to limit it to. dinery says so when it starts.
- An agent that starts only on someone else's repositories, or on ones the app is not installed on, starts without a connection that is merely on for new agents, and says so. If you named the connection, it does not start: add `--github-repo` or `--github-all-repos` to say what it may use.
- Other private repositories the work needs, such as a submodule or a private dependency, need `--github-repo`.
- A repository added to a running sandbox later (`dine project add`) is not added to its token: a private one does not clone, and the agent cannot push to it. Start a new agent with it, or give the sandbox more with `dine cred grant`.
- A schedule's runs are limited to its repositories like any new agent, also when it names the connection. `dine schedule add` takes the same flags, and a schedule's form has the same **GitHub access**. A run that cannot have GitHub starts without it and says so in its details; one whose schedule asks for more than there is fails with the reason.
- Work you send with `dine handoff` is limited to the repository the clone's `origin` names; it takes the same flags. When you approve a terminal in the app, it shows that repository.
- Custom agents (workflows) that name credentials get exactly those. To limit one, make a connection with `dine connect github limit ... --as` (below) and name that. `dine cred grant` also gives a running sandbox the connection as it is.
- Two connections on one account that are both on for new agents: an agent gets one, the first unless only the other reaches its repositories. Name both with `--cred` for both.
- A sandbox with repositories of two accounts holds a token for each, but `git` and `gh` use the first; the other is in its own `GH_TOKEN_...` variable.
- A personal access token stored as `github` is not limited: it reaches whatever it was made for.
- Update workers along with the control plane. A worker older than this gets no GitHub App connection for a new agent until it is updated.

**What its tokens can do.** Each token dinery mints asks GitHub for less than the app holds: contents, pull requests and issues (write), actions and checks (read), and no workflow files. An agent can clone, push branches, open and merge pull requests, comment, and read CI results with `git` and `gh`. GitHub refuses a push that changes a file under `.github/workflows/`, whoever wrote the change: a branch that merges in or rebases onto a `main` whose workflows changed cannot be pushed with it either. Update such a branch on GitHub (**Update branch** on the pull request), or use a connection that may change workflows.

Limit a connection further, or let it change workflow files, from the terminal. Each run sets every limit (no `--repo`: every repository the app is installed on; no `--workflows`: no workflow files; no `--access`: `full`), mints a token with the new limits at once and revokes the old one:

```sh
dine connect github limit github-octo-org-app --repo octo-org/website          # only that repository
dine connect github limit github-octo-org-app                                  # every repository again
dine connect github limit github-octo-org-app --repo octo-org/website --workflows --as "Website CI"
dine connect github limit github-octo-org-app --repo octo-org/website --access read --as "Website, reading"
```

`--as` keeps the connection as it is and makes a second one on the same installation with the limits given (not the first one's), so only the sandboxes you grant it can change workflows. One made for chosen repositories is given to agents as it is. `--access` takes what `dine new --github` does. Installing the app again keeps a connection's limits and never changes a second one. Removing a connection revokes its token. If GitHub refuses a connection's limits (a repository was renamed or removed from the installation), the connection asks to be fixed with `dine connect github limit`. An installation whose permissions you reduced on GitHub gets tokens with what it still holds.

The app itself keeps workflows (write), so that a connection can be allowed them. If no connection of yours needs workflow files, remove the permission from the app on GitHub (the app's settings, **Permissions & events**); `--workflows` then fails. A dinery older than this one ignores the limits and mints tokens for every repository and permission again: do not move the control plane to an older build while connections are limited.

> [!WARNING]
> **Granting a GitHub connection lets an agent run code with the repositories' Actions secrets.** A workflow runs on GitHub's runners with the repository's secrets, and with `id-token: write` gets OIDC tokens for any cloud role that trusts the repository. dinery cannot see or stop this: it happens on GitHub. Workflow edits are off by default, but the remaining permissions still start existing workflows with the agent's code or input:
>
> - a push to a branch (`contents: write`) runs workflows on `push`, with that branch's code;
> - a pull request from a branch of the same repository (not a fork) runs workflows on `pull_request` with the branch's code and the repository's secrets;
> - a pushed tag runs release workflows on tags;
> - `POST /repos/{owner}/{repo}/dispatches` (`contents: write`) runs `repository_dispatch` workflows with a payload the agent chooses;
> - issues, comments and pull requests (`issues` and `pull_requests: write`) run `issues`, `issue_comment` and `pull_request_target` workflows, which hold secrets and often put the event's text into scripts;
> - local actions (`.github/actions/`) and scripts a workflow runs are ordinary files, not covered by the workflows permission.
>
> Hold what the token can do on GitHub's side:
>
> - Keep secrets in [environments](https://docs.github.com/en/actions/managing-workflow-runs-and-deployments/managing-deployments/managing-environments-for-deployment) with required reviewers, not as repository secrets.
> - Protect the branches and tags deploys run from with [rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets) (required pull requests and reviews, no force-push or deletion, who may create tags).
> - Trust cloud roles for OIDC only from an environment or a protected branch (the `sub` claim), never the whole repository.
> - Limit the connection to the repositories the agent works on (`--repo`).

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

Connect ChatGPT to run `codex` on your own ChatGPT plan instead of an OpenAI API key. dinery uses OpenAI's official [Sign in with ChatGPT token sharing for open-source apps](https://developers.openai.com/siwc/token-sharing-open-source), a preview:

1. Run `dine connect chatgpt` on the machine that runs the agents, or in the app: **Settings**, **Connectors**, **ChatGPT (Codex)**, **Connect**.
2. Open the page it gives you, in a browser signed in to your ChatGPT account, and approve **dinery**.
3. OpenAI then sends the browser to an address starting with `http://127.0.0.1:1455/auth/callback`. Nothing answers there unless the machine is the one you browse on, so the page may show an error: copy the whole address from the address bar and paste it back. dined finishes the sign-in and stores the connection.

How it works:

- **Your own client.** The first sign-in registers a client of your own at OpenAI, bound to your account and workspace (you see it in ChatGPT's settings as **dinery**). dined keeps its client id and signs in again with it (**Reconnect** in the app). No other app's client is used.
- **Sign-in.** OAuth with PKCE: dined makes the PKCE verifier and keeps it, so the pasted address is useless to anyone else, and it works once. dined checks the returned id_token's issuer, audience, expiry and nonce. It does not check the id_token's signature, because the token came straight from OpenAI's token endpoint over TLS, which OpenID Connect Core allows (section 3.1.3.7). The machine that signs in names itself to OpenAI with a stable `ext_agent_host_id` (`urn:uuid:...`, kept in its data directory), the same for every sign-in from it.
- **Tokens.** The access token and the refresh token are stored only encrypted, on the machine that holds the fleet's credentials. dined renews the access token there (it lasts an hour) for `https://api.openai.com/v1` with your client. A sandbox gets only a placeholder in `CODEX_CHATGPT_OAUTH_TOKEN`, swapped for the real token only in the `Authorization` header of calls to `api.openai.com`. OpenAI's token works only for `https://api.openai.com/v1` and the routes it supports for ChatGPT plans.
- **Codex.** A Codex sandbox granted the connection starts on OpenAI's documented ChatGPT-plan provider: the Responses API at `https://api.openai.com/v1`, the placeholder as its bearer token, no Codex sign-in, over HTTP. One with only an OpenAI API key is unaffected. A new Codex gets a stored ChatGPT connection by default, else the OpenAI key.
- **Disconnect** revokes the refresh token at OpenAI, then deletes it. A sign-in that could not be stored, for example one where you did not allow use of the plan, has its new refresh token revoked at once.

> [!NOTE]
> Limits of OpenAI's preview, from its [preview limitations](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations):
>
> - Only the Responses API, with `store: false` and `stream: true`. Hosted tools are not supported: image generation, file search, Code Interpreter, hosted MCP and connectors, and Responses `tool_search`. Codex's own shell and MCP tools run as usual.
> - Use a model the account may use (`GET https://api.openai.com/v1/models` lists them). With Codex 0.169.0 its default model (`gpt-6.1-sol`) sends no `tool_search`. An older model such as `gpt-5.5` sends it, which the preview refuses.
> - Use counts against your plan's limits; for ChatGPT Plus the five-hour limit is shared across every app using the plan. You can set this app's own limit in [ChatGPT settings, Usage](https://chatgpt.com/settings/usage).
> - OpenAI's docs cover open-source and locally hosted apps. OpenAI's terms say an account is for its owner, so grant the connection only to your own sandboxes, not to a shared fleet's members.
> - The preview may change. dinery's side is tested against a stand-in for OpenAI's sign-in server and with the real `codex` 0.169.0 against a stand-in for `api.openai.com`. It has not yet been tested against a real ChatGPT account.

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
- **Slack** (a bot or user token): granted the ordinary way it reads; granted with approval, agents post only messages you approve: [Approve each use](approvals.md#slack).
- **Texts** (Twilio), only ever granted with approval: [Approve each use](approvals.md#texts).
- **Email an agent sends only after you approve it** (a send-only Google connection granted with `--ask`, which never reaches a sandbox): [Approve each use](approvals.md).

## Related

- [Credentials](concepts/credentials.md): placeholders and where the real values live.
- [API guard](concepts/api-guard.md): how dinery checks requests that carry a credential.
- [Workflows](workflows.md#least-privilege): least privilege for agents that read untrusted content.
