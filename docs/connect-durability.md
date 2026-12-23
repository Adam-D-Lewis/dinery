# Connect once, never sign in again

The rule for every connector: the owner connects a provider once, from the browser, and dine keeps it working from then on. The control plane holds a credential that does not expire and mints short-lived tokens from it itself. The owner hears from dine only when something truly breaks: the access was revoked or deleted, or a certificate dine cannot renew by itself nears its end years later. No credential material enters a sandbox, not even a short-lived token: sandboxes hold placeholders that msb or dined swap outside the VM ([cloud.md](cloud.md), [connectors.md](connectors.md)).

This page records, per provider, which credential lasts and the fewest browser steps that set it up, checked against each provider's own documentation on 2026-11-26. What a provider's docs do not say is marked **not documented**.

| Provider | What dine keeps | Lasts | Owner's steps | Status in dine |
|---|---|---|---|---|
| GitHub | A GitHub App's private key | Until revoked | Create the app, install it | Built |
| AWS | A certificate from dine's own CA (IAM Roles Anywhere) | Ten years | Open a prefilled CloudFormation page, sign in, tick, create; dine finishes by itself | Built |
| Google (Workspace data) | An OAuth refresh token from a client In production, Internal or Personal | Until revoked or 6 months unused | Publish the consent screen once, connect | Built; Testing warning planned |
| Google Cloud | Its own P-256 key per project, trusted by a workload identity pool (no Google key) | Until removed | Type the project, pick roles, agree once; dine finishes by itself | Built |
| Azure | A service principal with a certificate dine made | Years; dine rolls it itself | Paste one `az` command | Planned |
| Cloudflare | An account API token with no end date | Until revoked | Open a prefilled link, paste the token | Built (paste); prefilled link planned |
| Kubernetes (EKS, GKE, AKS) | Nothing new: the cloud account's own credential | As the cloud account | Pick clusters | Token minting built; import picker planned |

## GitHub: a GitHub App

**Why it lasts.** "Private keys do not expire and instead need to be manually revoked" ([managing private keys](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/managing-private-keys-for-github-apps)). The control plane signs a JWT with the key (RS256, `iat` 60 seconds back, `exp` at most 10 minutes ahead, `iss` the app's client ID: [generating a JWT](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app)) and trades it for an installation access token, which "will expire after 1 hour" ([installation access token](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app)). dine mints the next one 10 minutes before, forever.

**The fewest steps** ([registering an app from a manifest](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest)):

1. Connect GitHub. The browser posts dine's manifest, with a state, to `https://github.com/settings/apps/new` (or `https://github.com/organizations/ORG/settings/apps/new`). The owner clicks Create.
2. GitHub returns to `/connectors/callback` with a code. The control plane calls `POST /app-manifests/{code}/conversions` (no authentication; the whole flow must finish within an hour) and keeps the app's id, slug, client ID and `pem`, sealed. The browser goes on to `https://github.com/apps/{slug}/installations/new`.
3. The owner picks repositories and installs. GitHub returns to the setup URL with `installation_id`. GitHub warns that "bad actors can hit this URL with a spoofed `installation_id`" ([setup URL](https://docs.github.com/en/apps/creating-github-apps/registering-a-github-app/about-the-setup-url)), so the control plane asks GitHub, as the app, `GET /app/installations/{id}`: GitHub answers only for the app's own installations.

**What dine asks for.** A private app (`public: false`), no webhook, and the permissions agents use: contents, pull requests, issues and workflows (write), actions and checks (read), metadata (read). "A private app can be installed only on the account that created it" ([installing your own app](https://docs.github.com/en/apps/using-github-apps/installing-your-own-github-app)): to reach an organization's repositories, make the app in that organization. Not documented: whether `/apps/{slug}/installations/new` works for the owner of a private app (the docs describe it for public apps); the app's settings page, Install App, is the documented fallback.

**What each token asks for.** The access-token request names `permissions` and, when the owner limited the connection, `repositories` ([installation access token](https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app)): contents, pull requests and issues (write), actions and checks (read), metadata (read), and workflows (write) only on a connection the owner let change workflow files (`dine connect github limit --workflows`). The app keeps `workflows` so that opt-in works; no token has it otherwise. GitHub answers 422 for a repository the installation does not reach (the change is refused, and a stored connection asks to be fixed with `dine connect github limit`), and for a permission the installation no longer holds (its owner took it off the app): dine then reads what it holds (`GET /app/installations/{id}`) and asks once more for only those. Narrowing a connection revokes its old token (`DELETE /installation/token`).

**One repository per agent.** A new agent gets a part of the connection: one of its own, minted with `repositories` (those it starts on) and the `permissions` asked for, and renewed like the whole one while something holds it (`github_limit.rs` decides it, `daemon/github_app.rs` makes it). Whatever is minted for a part is checked first against the limits its connection has at that moment.

**What agents get.** `GH_TOKEN` holds a placeholder for the installation token; `gh` reads it, and git over https sends it as `x-access-token` ("You can also use an installation access token to authenticate for HTTP-based Git access", [authenticating as an installation](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/authenticating-as-a-github-app-installation)). New agent lists the installation's repositories from `GET /installation/repositories`, since its token may not call `/user/repos`. Rate limit: 5,000 requests an hour per installation, more for larger organizations, up to 12,500 ([rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)).

**When the owner is told.** GitHub refuses the JWT (401: the key or the app was deleted) or does not know the installation (404: uninstalled or suspended). The connection is marked, and its person gets "Connection needs reconnecting".

## AWS: IAM Roles Anywhere

**Why it lasts.** Roles Anywhere trusts a CA. dine makes its own CA and a leaf certificate, both valid ten years (AWS documents no maximum), keeps the leaf's key sealed on the control plane, drops the CA's key once the leaf is issued, and calls `CreateSession` with the leaf whenever session credentials are due. No access key exists. The only end date is the certificates', ten years out. AWS warns the account 45 days before either expires ([notifications](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/customize-notification-settings.html)), but those reach the AWS account, not dine: dine tracks its own end dates.

**CreateSession** ([create session](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-create-session.html), [signing](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-sign-process.html)):

- `POST https://rolesanywhere.{region}.amazonaws.com/sessions` with `profileArn`, `roleArn`, `trustAnchorArn` and `durationSeconds` (900 to 43,200, capped by the profile and the role's `MaxSessionDuration`, an hour by default). The answer (201) has `credentialSet[0].credentials` with the access key id, secret, session token and expiration.
- Signed like SigV4 with algorithm `AWS4-X509-ECDSA-SHA256` (or `-RSA-`), service `rolesanywhere`, the leaf in the signed `X-Amz-X509` header (base64 DER), and `Credential=` the leaf's serial number in decimal. AWS: "CreateSession is not included in any SDK", so dine signs it itself.
- Certificates must be X.509v3; the leaf has Digital Signature key usage and is not a CA; the CA has `CA: true` and Certificate Sign; SHA-256 or stronger ([trust model](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/trust-model.html)). RSA and EC keys are supported; the accepted EC curves are not documented.

**The fewest steps.** One click: dine opens a CloudFormation quick-create link, `https://REGION.console.aws.amazon.com/cloudformation/home?region=REGION#/stacks/quickcreate?templateURL=...&stackName=dine-...&param_...=...` ([quick-create links](https://docs.aws.amazon.com/AWSCloudFormation/latest/UserGuide/cfn-console-create-stacks-quick-create-links.html)), with every parameter filled in. The owner signs in, ticks the IAM acknowledgement AWS requires for templates that make IAM resources, and creates the stack. The stack makes the trust anchor (`CERTIFICATE_BUNDLE`, dine's CA), a profile, and a role trusted by `rolesanywhere.amazonaws.com` with `sts:AssumeRole`, `sts:TagSession` and `sts:SetSourceIdentity`, limited to dine's certificate by `aws:PrincipalTag/x509Subject/CN` and to the trust anchor by `aws:SourceArn`, with the managed policies picked.

Three limits shape this:

- `templateURL` "specifies the URL of the stack template located in an Amazon S3 bucket"; no inline template parameter is documented. So the template is static, the same for everyone, and what differs (dine's CA, a one-time code, the callback) are parameters. It is hosted once per fleet in the owner's own bucket ([cloud.md](cloud.md#once-per-fleet)); dine checks the hosted copy is byte for byte its own before linking to it. `NoEcho` parameters are ignored in links, so nothing secret is a parameter: the code is good once, for an hour.
- The trust anchor and profile ARNs hold IDs AWS generates, and CloudFormation cannot set Roles Anywhere's fixed alias names ([aliases](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/resource-aliases.html)). dine cannot call AWS before it knows them, so the stack tells it: a custom resource (an inline Lambda) posts them, with the code, to the fleet's public connect callback, pinning its certificate's SHA-256, and answers CloudFormation either way.
- IAM takes a moment to trust a role it just made, so dine retries `CreateSession` for up to 90 seconds before it says the connection failed.

Plain access keys stay supported ([cloud.md](cloud.md)). IAM Identity Center (SSO) is not used: its sessions end and need a person to sign in again.

## Google: refresh tokens that do not expire

Google's causes of a refresh token stopping ([refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)): revoked; unused for six months; a password change when it holds Gmail scopes; more than 100 live tokens per account per client (the oldest is dropped without warning); time-based access ending; an admin restricting the service; Google Cloud session control. And: a client whose consent screen is External and in **Testing** "is issued a refresh token expiring in 7 days" unless it asks only for name, email and profile.

So connect once works only with a client that is not in Testing ([manage app audience](https://support.google.com/cloud/answer/15549945)):

- **In production** (External): no 7-day expiry. Unverified, it shows an "unverified app" screen and takes at most 100 new users ([unverified apps](https://support.google.com/cloud/answer/7454865)); that is enough for a fleet.
- **Internal**: Workspace accounts of the client's own organization; no test-user list and no expiry.
- **Personal**: only the account that made the client; no verification, no user cap, no 7-day expiry. It cannot be changed to another audience later.

Workspace's [Google Cloud session control](https://knowledge.workspace.google.com/admin/security/set-session-length-for-google-cloud-services) applies to third-party apps only when they ask for Google Cloud scopes; dine's Gmail, Drive, Docs and Calendar scopes are not among them.

**Telling the owner the client is in Testing.** No API reads a client's publishing status (the old IAP brands API "was shut down on March 19, 2026"). Google's token answer has `refresh_token_expires_in` "only set when the user grants time-based access", and Google's Data Portability docs say a Testing app gets "7 days (604800 seconds) of access". Whether a Testing client's ordinary token answer carries the field is not documented: dine will warn when it does, and otherwise the guide (Settings > Connectors, OAuth clients) says to publish the app, and an expired token asks to be reconnected as today.

## Azure: a certificate the app rolls itself

A client secret lasts at most 24 months ([add credentials](https://learn.microsoft.com/en-us/entra/identity-platform/how-to-add-credentials)), so dine uses a certificate:

- dine makes a key pair and certificate, keeps the key sealed, and signs each token request's client assertion with it: `POST https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token`, `grant_type=client_credentials`, `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`, a JWT with header `x5t#S256` (PS256 per [certificate credentials](https://learn.microsoft.com/en-us/entra/identity-platform/certificate-credentials)) and `aud` the token URL, `iss` and `sub` the client ID, 5 to 10 minutes long. No refresh token: "when the token expires, repeat the request".
- Before the certificate ends, dine adds the next one itself with Microsoft Graph `addKey`: "An application doesn't need any specific permission to roll its own keys", proven with a JWT signed by a current certificate ([addKey](https://learn.microsoft.com/en-us/graph/api/application-addkey)). It then removes the old one. If every certificate lapsed, `addKey` no longer works and the owner sets it up again, so dine rolls well before the end. A tenant policy (`asymmetricKeyLifetime`, off by default) can cap certificate lifetimes.
- **The fewest steps**: one command dine generates, for Cloud Shell (shell.azure.com) or any `az`: `az ad sp create-for-rbac --name dine --role Reader --scopes /subscriptions/<id> --cert "<dine's certificate>" --create-password false --years 2` ([az ad sp](https://learn.microsoft.com/en-us/cli/azure/ad/sp)). `--create-password false` matters: by default it also makes a secret. The owner pastes the command's JSON answer (app id and tenant; no secret is in it) back into dine. No documented Cloud Shell URL runs or pre-fills a command.
- Federated credentials were considered: Entra fetches the issuer's OIDC discovery and keys from a public https URL, RS256 only, at most 20 per app ([workload identity federation](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation-create-trust)). A fleet on a home network has no such public issuer, so the certificate path is the default.

User refresh tokens are never used.

## Cloudflare

Third parties can now register Cloudflare OAuth clients (self-managed OAuth, [changelog 2026-06-03](https://developers.cloudflare.com/changelog/post/2026-06-03-public-oauth-clients/)): a private client, made by an account administrator, serves only that account's members, with the authorization code flow, PKCE, and `refresh_token` and `offline_access` in the live OpenID configuration. Its token lifetimes are not documented, and it needs the owner to make a client first, which is more steps than a token.

The durable path with the fewest steps is an API token with no end date: "By default, tokens do not expire" ([restrict tokens](https://developers.cloudflare.com/fundamentals/api/how-to/restrict-tokens/)). Cloudflare documents links that prefill the token form ([token templates](https://developers.cloudflare.com/fundamentals/api/how-to/account-owned-token-template/)): `https://dash.cloudflare.com/?to=/:account/api-tokens&permissionGroupKeys=<encoded [{"key":"dns","type":"edit"},...]>&name=dine` for an account-owned token (not tied to a person who may leave), or `https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys=...&accountId=*&zoneId=all&name=dine` for a user token. Unknown keys are dropped silently, and the owner still clicks Create and copies the token once. dine's guided dialog ([connectors.md](connectors.md#cloudflare)) will open that link. Rolling a token through the API needs a token that can make tokens ("API Tokens Write", which "can create tokens with access to any of a user's resources"), so dine does not ask for it: a token with no end date needs no rolling.

## Kubernetes: import through the cloud account

A managed cluster needs no credential of its own: the control plane already makes its token from the connected cloud account ([kubernetes.md](kubernetes.md#eks-gke-and-aks)). Importing only needs the cluster's address and CA, which each cloud lists:

- **EKS**: `ListClusters` and `DescribeCluster` give `endpoint` and `certificateAuthority.data` once the cluster is ACTIVE ([DescribeCluster](https://docs.aws.amazon.com/eks/latest/APIReference/API_DescribeCluster.html)). The role needs an access entry (`AWS::EKS::AccessEntry` can be in the same CloudFormation stack, with `AmazonEKSViewPolicy` or `AmazonEKSEditPolicy`, cluster or namespace scope); access entries need authentication mode `API` or `API_AND_CONFIG_MAP` ([access entries](https://docs.aws.amazon.com/eks/latest/userguide/setting-up-access-entries.html)).
- **GKE**: `GET https://container.googleapis.com/v1/projects/P/locations/-/clusters` gives `endpoint` and `masterAuth.clusterCaCertificate`. The token needs the `userinfo.email` scope as well ([API server authentication](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/api-server-authentication)); `roles/container.developer` grants access inside clusters.
- **AKS**: `listClusterUserCredential?format=exec` gives a kubeconfig with the server and CA; the token is for the AKS server app `6dae42f8-4368-4678-94ff-3960e28e3630`, and service principals work only with managed Entra integration ([kubelogin](https://learn.microsoft.com/en-us/azure/aks/kubelogin-authentication)). Azure role assignments take up to five minutes to apply.

## How renewals show

Every renewed connection shows, in Settings > Connectors, when it was last renewed and when it next is ("Renewed automatically 12 min ago · next in 28 min"). A failure that retrying can fix (the provider is down) is retried every minute and shown on the connection, with no notification. Only a refusal (revoked, deleted, uninstalled) marks the connection and notifies its person, once.
