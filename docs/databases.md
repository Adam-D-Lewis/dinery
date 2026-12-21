---
title: Databases
weight: 27
description: Let agents query a Postgres database, read-only by default, without the sandbox holding its password or a route to its network.
---

# Databases

At the end of this guide an agent can run `psql "$DATABASE_URL"` against your Postgres database, read-only unless you allow more, while its sandbox holds neither the password nor a route to the database's network. Postgres is built in; for MySQL, Redis and other protocols, the owner can install a [credential plug-in](credential-plugins.md).

`dined` connects to the database itself, on the machine, and checks every statement first ([API guard](concepts/api-guard.md)).

## Prerequisites

- A machine of the fleet that reaches the database. If the database is reachable only over a private network (a WireGuard tunnel, say), that machine must be on it; dinery does not set the tunnel up.
- A database role for agents with the least access the work needs. For reading:

  ```sql
  CREATE ROLE agents LOGIN PASSWORD 'a-long-random-password';
  GRANT CONNECT ON DATABASE analytics TO agents;
  GRANT pg_read_all_data TO agents;
  ```

  (`pg_read_all_data` is PostgreSQL 14 and later; otherwise grant `SELECT` on the tables it needs.)

## Steps

1. Tell dinery which private network the machine is on. Run this on that machine; the name is yours, the range is the network's:

   ```sh
   dine machine set --network wg-ops:wireguard:10.20.0.0/24
   ```

   `dine machine show` lists it. The same list is in **Settings**, **Machines**.
2. Store the database. The password is read from standard input and never shown again or sent to a sandbox:

   ```sh
   dine db add warehouse --host 10.20.0.1 --database analytics --user agents --network wg-ops < password.txt
   ```

   TLS is required and the certificate checked by default. `--ca file.pem` names the database's CA (`--ca rds` for AWS RDS), and `--tls-name` the name on its certificate when it differs from `--host`.
3. Check it, from a machine on that network. It logs in and says what the role may do:

   ```sh
   dine db test warehouse
   ```

4. Grant it to an agent like any credential:

   ```sh
   dine new --agent claude --cred claude --cred warehouse "how many orders came in last week?"
   ```

**What you should see:** inside the sandbox, `psql "$DATABASE_URL_WAREHOUSE"` connects, and a `DELETE` is refused with "this database is read-only through dine". The agent starts only on a machine on the database's network; anywhere else, dinery says which machines are.

## What the sandbox gets

`DATABASE_URL_WAREHOUSE`, plus `DATABASE_URL` and the `PG*` variables for the first database granted, pointing at `127.0.0.1:7484` inside the sandbox with a placeholder password that opens nothing but that sandbox's own connection through `dined`.

## Read-only and the guard

By default, sessions are read-only and every statement is checked: `SELECT`, `SHOW`, `EXPLAIN`, `WITH` and transactions pass; writes, `COPY`, `DO`, `CALL` and settings changes are refused. So are functions that run a query given as text (`query_to_xml`, `ts_stat`, `dblink`) and functions that write or act on the server from inside a `SELECT` (`set_config`, `nextval`, `setval`, large-object writes, `pg_read_file`, `pg_terminate_backend`, `pg_notify` and the like), however they are quoted or qualified. The session starts with `default_transaction_read_only=on`, and no statement that could turn it off passes. The guard is a second layer: a role that can only read is the first.

Change it (this reaches running sandboxes at once):

```sh
dine db guard warehouse --statement-timeout 30
dine db guard warehouse --read-write
```

`--statement-timeout` cancels a statement that runs longer than that many seconds.

## Audit and revoke

Every session is one line of the sandbox's audit log (`dine audit <workspace>`, or **Audit** in the app): the database, how many statements and refusals, how long, and how it ended. Never a password.

`dine cred revoke <workspace> warehouse` restarts the sandbox without the database and ends its sessions. `dine db rm warehouse` deletes it once no sandbox holds it. `dine db ls` lists databases.

## Related

- [Credentials and connectors](connectors.md)
- [API guard](concepts/api-guard.md)
