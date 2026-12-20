---
title: Credentials
weight: 3
description: "Agents use your tokens without ever holding them: the sandbox gets a placeholder, swapped for the real value on your machine."
---

# Credentials

An agent needs your tokens to do real work: a GitHub token to push a branch, a key for its model provider. In dinery the agent never holds them. Inside the [sandbox](sandboxes.md) it sees a placeholder; your machine puts the real value in on the way out, and only on requests to the services that credential is meant for.

```mermaid
sequenceDiagram
  participant A as Agent in the sandbox
  participant P as Proxy on your machine
  participant G as api.github.com
  A->>P: request with GH_TOKEN placeholder
  P->>G: same request, real token in its header
  G-->>A: answer
  A->>P: placeholder sent to another host
  P--xA: refused
```

## How it works

1. **You store a credential once**, with `dine cred add github` (it reads the token when you paste it) or in the app under Settings, Credentials. It is kept, encrypted, on one machine of your fleet, the control plane ([Machines and fleets](machines.md)).
2. **You grant it per sandbox.** `dine new --cred github --cred claude` gives exactly those. Without `--cred`, a sandbox gets the credentials you switched on for new agents (`dine cred default NAME on`); `dine cred ls` shows which.
3. **The machine running the sandbox** fetches only the values granted to it and keeps them in memory.
4. **The sandbox sees a placeholder** in the usual variable (`GH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN` and so on). A proxy on the host swaps the real value into the named header, only on requests to that credential's hosts. A placeholder sent anywhere else is worth nothing.

**When a token expires or is rotated,** replace its value in place: the pencil beside it in Settings, Credentials, then Replace token, or `dine cred update NAME` (it reads the new value from stdin). The credential keeps its name, hosts, tags and default, every sandbox granted it keeps the grant, and running sandboxes send the new value from their next connection on, with no restart. A connected account signs in again instead. The value is stored once, on the control plane, whichever machine's app you use.

Each credential names its hosts: `github` goes to GitHub, `claude` to Anthropic. For any other API key, you say where it may go: `dine cred add NAME --env VAR --host api.example.com` puts it in the `Authorization` header of requests to that host only (`--header` names another header).

Some services go through dinery's own proxies instead, so they can refuse calls that would hand the sandbox a new real key: AWS, Azure, Microsoft Graph, Cloudflare, Kubernetes, PostgreSQL ([the API guard](api-guard.md) is one of them). For protocols that log in inside their own session (Redis, MySQL, LDAP), the owner can install a [credential plug-in](../credential-plugins.md) that logs in on the host for the sandbox. SSH keys and browser sign-ins never enter the sandbox either: your machine makes each SSH login itself, and a sandbox's Chrome is signed in through a proxy that holds the cookies.

## What it does not stop

An agent can still **use** a credential through its placeholder, against that credential's hosts. A GitHub token for all your repositories lets the agent push to all of them. Grant narrow credentials: fine-grained tokens for the repositories the agent needs, with an expiry.

On Linux machines without KVM (gVisor sandboxes), dinery refuses to grant credentials unless the machine runs with `DINE_GVISOR_CREDS=1` (experimental). Then each gVisor sandbox's only way out is microsandbox's own proxy, run by dinery, and it takes credentials that go in a request header (GitHub, the agents' keys, `dine cred add ... --host`); SSH keys, clusters, databases, plug-ins and cloud accounts still need a machine with KVM ([design](../design/credential-proxy.md)). A replaced value reaches a running gVisor sandbox when it next starts.

## Read more

- [Quick start, step 4](../quickstart.md#4-add-credentials): adding your first credentials.
- [Security](../security.md#credential-handling-in-short) and [architecture](../internals.md#credentials): the details per kind of credential.
- [Connectors](../connectors.md), [SSH keys](../ssh-keys.md), [AWS, Google Cloud and Azure](../cloud.md), [Kubernetes](../kubernetes.md) and [Chrome profiles](../browser-profiles.md).
