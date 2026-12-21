# Any model, any agent

Status: being built (see [Slices](#slices)). This note records the decisions.

## The problem

An agent's model was fixed by fleet-wide settings: Pi's `models.json` and default model (`dine machine set --pi-models/--pi-default-model`), Claude Code's managed settings. Running a Pi agent on Fireworks' DeepSeek V4.1 Flash Ultra-fast took a hand edit of the machine settings and then `/model fireworks/...` typed into the agent's terminal. `dine new --model` passed the text straight to the agent's `--model` flag: nothing checked that the agent could reach the model, that it held the key, or that the agent's config knew the provider. The app had no model choice, the orchestrator could not pick one, and a running agent could not be moved to another model.

The goal: pick any model from any provider for any agent, at start and live, from the CLI, the app and the orchestrator, with no hand edits.

## Words

- **Provider**: where models are served: a base URL, the kind of API it speaks, and the credential its requests carry. Fireworks, OpenAI, the owner's `homelab` llama server.
- **Model**: `provider/model`, split at the first `/` (`fireworks/accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast`).
- **Harness**: the agent program (Claude Code, Codex, Pi, opencode, Gemini CLI, ...).
- **Catalogue**: every provider and model the fleet knows, and for each model which harnesses can run it and which credential it needs.

## The catalogue

One list for the fleet, made by dined (`crate::models`) and served to the CLI, the app and the orchestrator with `Request::Models`. It has three sources:

1. **Built-in providers**: those dine has a credential preset for (`presets::CREDENTIALS`): Anthropic (`anthropic` API key, or the `claude` subscription token), OpenAI, Fireworks, OpenRouter, Gemini, Hugging Face. Their model lists come from Pi's own catalogue at the pinned Pi version (`pi-ai`'s `models.generated.js`), copied into `crates/dine/src/models/builtin.json` by `scripts/models-catalogue.mjs`. Pi's list is the widest one checked against the providers, it is versioned with the Pi dine ships, and it includes the Fireworks ultrafast router. A new Pi pin regenerates it.
2. **Providers the owner adds** (Settings > Providers, `dine provider add`): a name, an OpenAI-compatible or Anthropic-compatible base URL, the credential its requests carry (or none, for a server that needs no key), and its models: fetched from the provider's `GET {base}/models` when it answers, else typed.
3. **Pi's `models.json` set by hand** (`dine machine set --pi-models`): every provider in it appears in the catalogue as it is, labelled "from Pi models.json", with nothing changed. See [Migration](#migration).

### Which harness runs which model

What each harness can be pointed at, from its own docs and verified where marked:

| Harness | Providers | How dine configures it |
| --- | --- | --- |
| Pi | every provider in the catalogue | `--model provider/model`; OpenAI-compatible providers are written into `~/.pi/agent/models.json` as `api: openai-completions` with `apiKey: "$ENV"` (verified live against Fireworks, below) |
| Claude Code | Anthropic | `--model <id>` |
| Codex | OpenAI | `--model <id>` |
| Gemini CLI | Gemini | none yet (it starts on its own default) |
| opencode, others | their own defaults | none yet |

Choosing a model picks the harness: with no `--agent`, `dine new --model fireworks/...` starts Pi (the first harness in the table that runs it). With `--agent`, the pair is checked and a harness that cannot run the model is refused, naming the harnesses that can.

Not in this first version, recorded so it is not mistaken for impossible: Claude Code on an Anthropic-compatible provider through `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` (Fireworks answers `POST /inference/v1/messages` with a Bearer key, verified with curl), Codex on an OpenAI-compatible provider through `model_providers` in `config.toml`, and opencode through its `provider` config. Each needs its own live check before it is offered.

### Fireworks

Pi 1.5.2 knows a `fireworks` provider, but it speaks the Anthropic API there and sends the key as `x-api-key`. A credential whose value dine swaps only into `Authorization` (the owner's `fireworks` credential, and the new preset) then fails with 401 "The API key you provided is invalid" (seen from a sandbox on 2026-12-20). Fireworks' OpenAI-compatible API takes `Authorization: Bearer`, so dine writes Fireworks models into Pi's `models.json` as OpenAI-compatible entries at `https://api.fireworks.ai/inference/v1`. With that entry, `pi -p --model fireworks/accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast` answered from inside a sandbox holding the owner's credential.

The new credential preset `fireworks`: variable `FIREWORKS_API_KEY`, host `api.fireworks.ai`, header `Authorization`.

## Credentials

A model needs the credential of its provider. The rules:

- **Chosen, never silently picked.** The stored credentials that fit a provider are those whose variable is the provider's (`FIREWORKS_API_KEY`) and whose hosts cover the provider's host. With `--cred` (or the app's credential list) the person chose already. Otherwise: exactly one fitting credential is used and named before anything starts (the CLI prints `Model fireworks/... uses credential fireworks`; the picker shows it next to the model); more than one is refused, asking which; none is refused with what to add: `no stored credential for Fireworks (FIREWORKS_API_KEY): add one with dine cred add fireworks --preset fireworks`.
- **Granted with the model.** The fitting credential is added to the sandbox's credentials: at start, with the rest; on a live switch, as a grant the person sees in the switcher first.
- **Only to its provider's hosts.** A credential's value is swapped in by the proxy only for its own hosts and headers (docs/design/credential-proxy.md); nothing here changes that. A provider the owner adds may name a credential only when the provider's host is one of that credential's hosts, so a custom base URL can never be used to send, say, the `openai` key to another server: dine refuses the provider when it is saved and again when a model of it is chosen.
- **The provider's host is reachable.** The sandbox's network gets the provider's host, as a credential's hosts are added today (`credential_hosts`).

## Switching a running agent

A model change is a live action on any agent, the orchestrator's included: the model switcher in the agent page header and in the chat header, `dine model set <agent> provider/model`, `Request::SetModel`, and the orchestrator's `set_model` action.

1. dined resolves the model as at start: the harness must run it; the credential is found by the same rules. When the sandbox does not hold it yet, the switcher shows "Grants credential fireworks" and the request must name it; the grant goes through `update_policy` (the sandbox restarts to take a new secret, as any grant does, and its agents resume).
2. The agent's `model` is saved and its process is restarted on its resume line with the new model (Pi `--continue --model`, Claude Code `--resume <session> --model`, Codex `resume --last --model`). The conversation is kept: each harness reloads its own session file. Pi carries a session across providers (its sessions are provider-neutral).
3. A model the agent's harness cannot run is refused with the reason and the closest working option: "Claude Code cannot run fireworks models. Pi can: dine model set A --restart-as pi fireworks/...". `--restart-as` starts a new agent of that harness in the same sandbox, in the same folder, with a first message that points it at the old agent's conversation (its transcript file) and tells it to carry on; the old agent is stopped. The picker shows such models under "Needs a restart in Pi" rather than hiding them.

## Local and LAN providers

A provider on a LAN (the owner's `homelab`, `https://llama.london.iakte.ch/v1`) is reachable only from machines on that network. A Pi agent on Box failed with `getaddrinfo ENOTFOUND llama.london.iakte.ch`. Rule: never a silent failure.

- Each machine checks the providers it would use: name resolution, then `GET {base}/models` with a short timeout, cached for a minute. `Request::Models` answers for the machine asked, so the picker shows each model as available or "Unavailable on box: llama.london.iakte.ch does not resolve there".
- Starting or switching to an unavailable model is refused with that reason, before anything is created.
- A provider's host that is a LAN host goes into the sandbox's reachable hosts on machines where it resolves, as `lan_hosts` do.
- Reaching a LAN provider from a machine on another network (through the machine that can reach it) is a separate piece of work: it needs a forwarder between machines and its own security review.

## Migration

The owner's hand-made fleet setting (Pi `models.json` with providers `homelab` and `fireworks`, default `homelab/homelab-gpu`) is kept as it is and is read as the catalogue's own providers: each appears in `dine models`, the app's pickers and Settings > Providers, labelled "from Pi models.json", with every field it had. Providers the owner adds from the app or with `dine provider add` are written into that same fleet document, beside the hand-made ones, through the same fleet setting (`SetPi`), so there is one store and no conversion step that could drop a field (`compat`, a model's context window). Changing a provider keeps whatever its entry says that the form does not show. Nothing is rewritten on start (rule 6 of docs/design/grants.md). The default model stays the fleet default.

A hand-made entry for a built-in provider (the owner's `fireworks`) adds its models to the built-in list and may change its base URL, but never which credential the provider takes: that stays the provider's own variable, so a hand edit cannot point Fireworks at another service's key.

## API

- `Request::Models` → `Response::Models { providers, default_model }`: each provider with its kind, base URL host, credential variable, fitting stored credentials, source and availability here; each model with its id, name, context window, and the harnesses that run it.
- `Request::New` keeps `model` (`StartTune`); with no harness named (`agent.harness` absent) the model picks it.
- `Request::SetModel { agent, model, credentials, restart_as }`.
- `Request::ProviderSave { provider }`, `Request::ProviderDelete { id }`, `Request::ProviderModels { base_url, env }` (a provider's `GET /models`, with the credential holding `env` only when the base URL is on its hosts; no redirects are followed).
- Inside a sandbox: `SandboxRequest::Models`, `SandboxRequest::New { model }`, `SandboxRequest::SetModel` (never a grant; a child gets a model only when its credential is among the owner's defaults, else `dine ask --new --model`).

## Slices

Each was pushed when its tests passed; each was complete on its own, so no flag was needed.

1. Done: catalogue, Fireworks preset, `dine models`, `dine new --model` picks and checks the harness, grants the fitting credential, refuses a missing one, writes Pi's provider config.
2. Done: `Request::Models` and the app's model picker in New agent and the workflow editor.
3. Done: `dine model set` and `Request::SetModel`; switchers in the agent and chat headers.
4. Done: `dine provider add|rm` and the provider requests; Settings > Providers in the app.
5. Done: reachability of the owner's providers from the machine asked.
6. Done: inside a sandbox (the orchestrator, agents that may start agents): `dine models`, `dine new --model`, `dine model set`, `dine ask --new --model`.
7. Not done: restarting an agent in another harness with its conversation carried over (`--restart-as`); the switcher says which agent runs the model and points to New agent instead. Reaching a LAN provider through another machine.
