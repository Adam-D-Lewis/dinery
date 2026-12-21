---
title: Cloud accounts
weight: 8
description: Let agents use AWS, Google Cloud and Azure with the usual CLIs, while the sandbox holds only placeholders.
---

# AWS, Google Cloud and Azure

At the end of this guide an agent can run `aws`, `gcloud` or `az` (and the clouds' SDKs) against your account, with only the access you picked, and nothing credential-like ever enters its sandbox: not your key, and not even a short-lived token.

The fleet's control plane keeps the account and makes short-lived credentials from it. Outside the sandbox, `dined` signs AWS requests and puts Google Cloud and Azure tokens into requests on their way out ([credentials](concepts/credentials.md)).

There are two ways to add an account:

- **Connect** in **Settings**, **Connectors** (recommended): one sign-in, no long-lived key is kept anywhere, and it never asks you to sign in again.
- **Add a key** with `dine cloud add`: an access key, a service account key or a client secret you already have.

Either way the account is off for new agents until you grant it ([below](#give-it-to-an-agent)).

## AWS

### Connect AWS

1. In **Settings**, **Connectors**, AWS, choose **Connect AWS**.
2. Pick what agents may do: ReadOnlyAccess, PowerUserAccess, or your own managed policy ARNs. Choose **Continue to AWS**.
3. AWS opens CloudFormation with everything filled in. Sign in, tick "I acknowledge that AWS CloudFormation might create IAM resources", and choose **Create stack**.

**What you should see:** the card turns to **Connected** by itself when the stack is done, showing "All regions · no access key". The account is named `aws-<account id>`.

No access key is made: dinery signs in with a certificate of its own, trusted only by the role the stack made (IAM Roles Anywhere).

#### Once per fleet

Connect AWS needs the fleet's own relay with its connect callback running, so the stack can report back ([relay](relay.md#connect-awss-callback)). For the filled-in page above, it also needs dinery's template in an S3 bucket of yours, once:

```sh
scripts/publish-aws-template.sh
```

Run it from a checkout, with the `aws` CLI signed in. Without the template in S3, Connect AWS saves the template as a file instead: on the Create stack page, choose **Upload a template file**, pick it, name the stack, tick the acknowledgement and **Submit**.

### Or add an access key

The secret is asked for on standard input. `--role-arn` makes dinery assume that role; `--service`, `--region` and `--action` limit what agents may call:

```sh
dine cloud add aws --access-key-id AKIAEXAMPLE --role-arn arn:aws:iam::123456789012:role/agents --service s3 --region eu-west-1
```

## Google Cloud

### Connect Google Cloud

You need the fleet's Google OAuth client first ([Google](connectors.md#google)).

1. In **Settings**, **Connectors**, Google Cloud, choose **Connect Google Cloud**.
2. Type the project id and pick what agents may do: Read-only, Deploy to Cloud Run, or Cloud Storage objects, and any extra roles.
3. Agree on Google's consent page.

**What you should see:** the card follows each step and turns to **Connected**. The account is named `gcp-<project>`.

dinery sets up workload identity federation with a key of its own, then revokes the token from your consent. No service account key is made. Roles that could give out access (Owner, Editor, IAM admin roles and the like) are refused.

From the terminal, the same flow (it prints Google's consent page; paste back the address Google sends you to):

```sh
dine connect gcp --project demo-project --preset read-only
```

### Or add a service account key

```sh
dine cloud add gcp --key-file ./demo-project-agents.json
```

`--scope` limits the tokens' scopes (default `cloud-platform`). A personal `gcloud auth` sign-in is refused.

## Azure

### Connect Azure

1. Once per fleet, in **Settings**, **Connectors**, Azure, choose **Set up Azure**: copy the code it shows and sign in on Microsoft's device page. dinery makes the fleet's own Entra app, whose only credential is a certificate dinery holds (no client secret).
2. Choose **Connect Azure** and sign in.
3. Pick a subscription, the whole of it or one resource group (the least access), and a role: Reader, Contributor, Storage Blob Data Reader or Contributor, or any role by name. The card shows exactly what will be given before you choose **Give the role and connect**. You need Owner, User Access Administrator or Role Based Access Control Administrator there.

**What you should see:** the account, named `azure-<first 8 characters of the subscription>`, under Azure.

From the terminal, on the control plane:

```sh
dine connect azure --resource-group agents --role reader
```

**Disconnect** signs in to delete the role assignment dinery made, then removes the account.

### Or add a client secret

```sh
dine cloud add azure --tenant-id 00000000-0000-0000-0000-000000000000 --client-id 00000000-0000-0000-0000-000000000000 --subscription-id 00000000-0000-0000-0000-000000000000
```

## Give it to an agent

Grant the account by name, like any credential:

```sh
dine new https://github.com/example/infra --agent claude --cred claude --cred aws-123456789012 "list my S3 buckets"
```

Or pick it under **Access** in **New agent**. `dine cloud ls` lists accounts.

**What you should see:** inside the sandbox, `aws s3 ls` works, while `~/.aws/credentials` holds only dummy keys that work nowhere but through dinery. For Google Cloud the sandbox gets a metadata server like a Compute Engine VM's; for Azure, a managed-identity endpoint. With several accounts, the first granted is the default, and the `dine-connectors` skill tells the agent how to use each.

Give agents the least the work needs: a role with only the actions they use, a service account with narrow roles on one project, a role scoped to one resource group.

## Where the real credentials live

- The control plane holds each account's secret, sealed, and never sends it to any client or worker. It mints short-lived credentials from it (an hour for AWS and Google Cloud) and renews them before they run out. Workers get only what was minted.
- **AWS:** the session credentials stay in `dined`, which checks each request from the sandbox and signs it again with them.
- **Google Cloud and Azure:** the real token is put into the `Authorization` header on the way out, only for that cloud's own hosts. For Azure Resource Manager and Microsoft Graph, dinery's [API guard](concepts/api-guard.md) does this instead, and refuses calls that would hand the sandbox a key or secret of its own.
- Real values are masked out of every answer, so an error that echoes them cannot carry them into the sandbox.

## What is refused

- **AWS:** services and regions outside the account's lists; any call whose answer is a credential (assuming roles, making access keys, reading secret values, registry tokens); presigned URLs. Also, unless the account's `--action` list names the call exactly (a wildcard does not count): calls that run code holding a role (SSM commands, automations and documents, Lambda function code, configuration and invocations, ECS tasks, services and task definitions, CodeBuild builds, CloudFormation stacks, EC2 instances given a role or new user data, launch templates and fleets, Auto Scaling groups, schedules and EventBridge targets, Step Functions state machines, Glue jobs and sessions, Batch jobs, and every SageMaker, App Runner and Elastic Beanstalk write); every IAM, Organizations, IAM Roles Anywhere, IAM Identity Center, Identity Store and RAM write; and resource policies, permissions, grants and ACLs that could let another account in (S3, KMS, Lambda, SNS, SQS, ECR, Secrets Manager). Each call is named the way its service reads it, so an `X-Amz-Target` or `Action` added to an S3 or Lambda request is refused, not believed. Other writes pass, since agents deploy with these accounts: the list is reviewed, not complete, and the role's own policy is the first limit.
- **Google Cloud:** identity tokens, and the APIs that mint service account tokens and keys.
- **Azure:** resources the account was not granted, and every write that is not on the API guard's list of ordinary ones ([API guard](concepts/api-guard.md)): deployments, run commands, key listing, role assignments and the like.

A refusal comes back in the cloud's own error form, with a reason starting `dine:`.

## Audit and revoke

Every AWS request, every Google Cloud token read and every Azure token request is one line in the sandbox's audit log: the **Audit** panel in the app, or

```sh
dine audit <workspace>
```

`dine cred revoke <workspace> aws-123456789012` restarts the sandbox without the account. `dine cloud rm` refuses an account still granted to a sandbox: revoke it there first.

## Not yet supported

- None of the three has been run against the real clouds yet; the tests use stand-ins that check what each cloud checks.
- `az login --identity` is not expected to work. The Azure SDKs' `DefaultAzureCredential` and `ManagedIdentityCredential` do.
- AWS SDKs that do not read `endpoint_url`: Go v1, Java 1.x and JavaScript v2.
- Machines without KVM (gVisor sandboxes) take no credentials yet.

## Related

- [Credentials and connectors](connectors.md)
- [Kubernetes](kubernetes.md): clusters, including EKS, GKE and AKS through these accounts.
- [Credentials](concepts/credentials.md)
