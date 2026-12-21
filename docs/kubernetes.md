---
title: Kubernetes
weight: 9
description: Let agents use kubectl and helm on your clusters, limited to the namespaces you choose, without the cluster's token entering the sandbox.
---

# Kubernetes clusters

At the end of this guide an agent can run `kubectl` and `helm` against your cluster, limited to the namespaces and verbs you chose, while the cluster's token or client key never enters its sandbox.

`dined` keeps the credential and makes every request to the cluster itself, after checking it ([API guard](concepts/api-guard.md)).

## Prerequisites

- A kubeconfig for the cluster, with a bearer token or a client certificate over HTTPS. For EKS, GKE and AKS, a connected cloud account instead ([below](#eks-gke-and-aks)).
- Best: a service account with a Role and RoleBinding in only the namespaces agents use, not your admin context. dinery's limits come on top of the cluster's own permissions.

## Steps

1. Add the cluster from your kubeconfig. This one allows only reading, in two namespaces:

   ```sh
   dine kube add --context prod --namespace web --namespace jobs --read-only
   ```

   `--kubeconfig` defaults to `$KUBECONFIG`, else `~/.kube/config`; `--context` to the current one; the name to `kube-<context>`. In the app: **Settings**, **Credentials**, **Add credential**, **Kubernetes cluster**, then paste the output of `kubectl config view --minify --flatten`.
2. Check it:

   ```sh
   dine kube ls
   ```

3. Grant it to an agent:

   ```sh
   dine new https://github.com/example/app --agent claude --cred claude --cred kube-prod "why is the web deployment restarting?"
   ```

**What you should see:** inside the sandbox, `kubectl get pods -n web` works. `~/.kube/config` points at `https://127.0.0.1:7480` with a placeholder token that works only through dinery.

Change the limits later with `dine kube limits kube-prod --namespace web` (leaving out `--read-only` allows changes). `dine kube rm <name>` removes a cluster.

## What is refused

dinery refuses kubeconfigs with `insecure-skip-tls-verify`, plain HTTP, user names and passwords, and auth plugins other than the cloud ones below.

On every request, whatever the limits:

- With a namespace list, anything outside it, cluster-wide lists (`kubectl get pods -A`) and cluster-scoped resources (nodes).
- With `--read-only`, anything but get, list and watch, and no exec, attach, port-forward or proxy.
- Always: reading or changing Secrets, service account tokens, certificate signing requests, impersonation, `exec` and `attach` into pods, and workloads that mount a Secret or a service account token. Their answers would carry credentials into the sandbox.
- Always: anything that reaches past a workload to the node or the cluster's rights. The API server's proxies to nodes, services and pods; RBAC writes (roles, role bindings, cluster roles and bindings); PersistentVolume writes. Writes (deletes too) go through only to built-in workloads and what they use: pods, services, ConfigMaps, Secrets (create only), PersistentVolumeClaims, ReplicationControllers, pod templates, namespaces, events, Deployments, StatefulSets, DaemonSets, ReplicaSets, Jobs, CronJobs, HorizontalPodAutoscalers and PodDisruptionBudgets, plus scaling, evicting a pod and port-forwarding to one. Everything else is refused: admission webhooks and policies, aggregated APIs, CRDs and every custom resource (a controller such as Argo Workflows or Tekton runs pods dinery never checks), controller revisions, any `status`, pod bindings, nodes, service accounts, endpoints. A namespace's Pod Security labels may be set only to `restricted`, never removed, and a namespace is patched, not replaced. Port-forwarding to a pod on the node's network (`hostNetwork`) is refused; dinery looks the pod up first. A workload (any kind with a pod template, created, replaced or patched) may use only emptyDir, configMap, persistentVolumeClaim, ephemeral and downwardAPI volumes, and must meet the "restricted" Pod Security Standard: no privileged container, host network, PID or IPC, host port, added capability other than `NET_BIND_SERVICE`, root user, privilege escalation, unconfined seccomp or AppArmor, unmasked `/proc` or sysctls. It runs as the namespace's `default` service account only: on EKS, GKE and AKS another may be tied to a cloud identity. dinery sets `runAsNonRoot`, the runtime's default seccomp profile, no privilege escalation and dropping every capability wherever the workload leaves them out or sets them to `null` or a wrong type, so an image that must run as root does not start. A JSON patch may not touch the pod spec, and a strategic merge patch may use no `$` directive there but kubectl's `$setElementOrder` and `$patch: delete` on a list item.

A refusal comes back as a Kubernetes 403, so kubectl prints the reason.

## Audit and revoke

Every request, allowed or refused, is one line in the sandbox's audit log (the **Audit** panel, or `dine audit <workspace>`). Revoking a cluster from a sandbox (`dine cred revoke <workspace> kube-prod`) refuses its placeholder at once, cuts open watches and log streams, and restarts the sandbox without it.

## EKS, GKE and AKS

A kubeconfig whose user runs `aws eks get-token`, `gke-gcloud-auth-plugin` or `kubelogin get-token` logs in through one of your [cloud accounts](cloud.md). dinery makes the cluster's token itself:

```sh
dine kube add --context prod --cloud aws-123456789012
```

Leave out `--cloud` when you have only one account of that cloud. The cloud account's own identity needs access to the cluster (an EKS access entry, a GKE IAM role, an AKS role assignment).

## Related

- [Cloud accounts](cloud.md)
- [Credentials and connectors](connectors.md)
- [API guard](concepts/api-guard.md)
