---
title: The API guard
weight: 4
description: "A proxy in dined that stands between a sandbox and the cloud APIs whose tokens could mint the sandbox a key of its own."
---

# The API guard

Some tokens are more than a key to one service: they can make new keys. An Azure token can list a storage account's keys, a Microsoft Graph token can add a password to an app, a Cloudflare token can create another API token. If an agent made such a call, the new key would land inside the sandbox in plain text, and the rule that [no real credential enters a sandbox](credentials.md) would be broken.

The API guard stops that. It is a small HTTPS proxy inside `dined`, on the host, that stands in for these services:

- Azure Resource Manager (`management.azure.com`)
- Microsoft Graph (`graph.microsoft.com`)
- Cloudflare (`api.cloudflare.com`)
- Google Antigravity's Google hosts (Cloud Code, `www.googleapis.com` and Google's token endpoint)

## How a call reaches it

In a sandbox granted one of these tokens, those host names point at the sandbox itself, and the sandbox trusts a certificate authority `dined` made for the guard. A call to, say, `graph.microsoft.com` therefore lands at the guard, through the private pipe between `dined` and the sandbox. The ordinary credential proxy is given no rule for these hosts, so a call that found another way out would carry only the placeholder.

## What it does

For each call, the guard:

1. **Lets reads through, and writes only from a list.** On Azure, Graph and Cloudflare, a write passes only when it is one of the ordinary ones the guard knows:
   - Azure: resource groups, tags, storage accounts and their containers, shares, queues and tables, networks and DNS records, disks and snapshots, monitoring, SQL databases and firewall rules, App Service plans; starting, stopping and restarting; Resource Graph and cost queries. The body of an Azure write is read too: anonymous blob access (`allowBlobPublicAccess`, a container's `publicAccess`), a firewall rule for more than one address or starting at 0.0.0.0, an inbound security rule allowing anyone (`*`, `Internet`, `0.0.0.0/0`) and VNet peering are refused.
   - Graph: the user's own mail, calendar, files, contacts, to-do, notes, chats and planner; SharePoint drive and list items; chat and channel messages. Never sharing (`createLink`, `invite`, permissions and grants), membership, sign-in methods, app passwords and keys, app role grants or mail forwarding rules, anywhere, also when an action is written `microsoft.graph.invite` or with its parameters.
   - Cloudflare: Workers settings, secrets and deployments of versions already uploaded, KV, R2 buckets, D1, Pages projects, Queues, Vectorize, Workers AI and Images on an account; a new zone; a zone's DNS records, cache, settings and firewall. New Worker code and Pages deployments are refused, since they run with the secrets the script or project already holds; so are a zone's Workers routes, rulesets and page rules, which hand its traffic elsewhere, and Images and Stream signing keys, read or written.

   Anything else is refused before it leaves your machine, with an answer saying why: an ARM deployment (its outputs can call `listKeys()`), a VM's run command or extension, listing or regenerating keys, a role assignment, a Graph app, service principal or app role assignment, new or rolled Cloudflare API and service tokens, R2 temporary credentials, tunnel management, a new Cloud Storage HMAC key, and the like. A Graph body is parsed, so a member name such as `keyCredentials` is caught however it is written, inside a `$batch` too.
2. **Puts the real token in** where the placeholder is, in the credential's own headers only. It uses the token current at that moment, so a token the control plane renewed reaches a long-running agent at its next call.
3. **Masks the real token** out of every answer before the sandbox sees it. An Azure, Graph or Cloudflare answer that is text is read whole, and every value shaped like a key in it is masked too: account and Service Bus keys, connection strings, Entra client secrets, temporary access keys. One sandbox holds at most 64 MiB of such answers at once; an answer past that is refused with a 503 to try again.

Widening the write list for one credential (for example to let an agent create web apps or VMs) is not possible yet; the guard's list is the same for every credential.

Every call it passes or refuses can be written to the [network audit log](network-audit.md) (off by default), by credential name, never by value.

The guard covers only the hosts above. Other services' credentials are swapped by the ordinary credential proxy, and AWS has a proxy of its own that also refuses key-minting calls.

## Read more

- [AWS, Google Cloud and Azure](../cloud.md#what-is-refused) and [connectors](../connectors.md): what each service refuses.
- [`crates/dine/src/api_guard.rs`](https://github.com/aktech/dinery/blob/main/crates/dine/src/api_guard.rs): the guard itself, with the full list of refused calls.
- [Security](../security.md#a-malicious-agent-inside-a-sandbox): the guard in the wider threat model.
