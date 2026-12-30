# Tenants

A tenant is a closed space inside one cluster: its machines, its volumes,
its users and the tokens of its programs. Whoever signs in as a user of a
tenant sees and touches what is the tenant's. What is another's answers
as what does not exist.

Everything that has no tenant is **the provider's**: that is how
everything was before there were tenants, and nothing changes for a
cluster until its first tenant is made. The provider's accounts go on
seeing all of it.

This is the first piece. What is **not** here yet, and what follows from
it, is said below.

## How it works

- A **tenant** has a name (`acme`: 2 to 24 lower-case letters, digits and
  `-`) and an identifier drawn at random once, `tn-` and sixteen
  hexadecimal characters, that never changes. It is kept in the
  cluster's record, so a node in no cluster has no tenants.
- A **user of a tenant** is called `ana@acme`. The name is one within
  its tenant: `ana@acme` and `ana@beta` are two people with two
  passwords. Each has one of the three roles, within the tenant: its
  administrator manages the tenant's users and tokens, its operator
  runs its machines and volumes, its viewer looks.
- A **machine** is of a tenant or of the provider. Its disks, snapshots
  and console go with it. A **volume** that goes with no machine has a
  tenant of its own, and goes only on a machine of whose it is.
- A **token for a program** made within a tenant is the tenant's.

One door decides, for every request (`api/src/tenants.rs`):

1. within which tenant it is asked: the account's own, or for an account
   of the provider the one named with `--tenant` (`X-Caiman-Tenant`);
2. for an account of a tenant, whether that is something answered
   tenant by tenant at all. It is a list: a route that is added is the
   provider's until it is named there (403);
3. whether what the path names is the tenant's (404 if not).

## The provider

    caimanos tenant create acme --description "ACME, production"
    caimanos tenant list                     # and how much each has
    caimanos --tenant acme user add ana --role admin
    caimanos --tenant acme vm create web-1 --image debian-12.img --firmware
    caimanos --tenant acme vm list           # only what is acme's
    caimanos tenant give old-vm --to acme    # a machine of the provider becomes acme's
    caimanos tenant take old-vm --from acme  # and the provider's again
    caimanos tenant disable acme             # nobody of it comes in, on any node
    caimanos tenant enable acme
    caimanos tenant remove acme              # only one that has nothing

With `--tenant NAME` (or `CAIMANOS_TENANT`) any command is asked within
that tenant: what is listed is the tenant's, what is made is made for
it, and a machine or volume of another answers "not found".

A machine in groups of the firewall is not given or taken: the groups
are the cluster's, not the tenant's. Take it out of them first.

Switching a tenant off ends its sessions and tokens on every node within
a couple of seconds, and nothing is made in it. Its machines go on as
they are.

## An account of a tenant

    caimanos auth login --username ana@acme

It may: list and read its machines, start, stop, restart, pause,
suspend, resize and delete them, open their console, take, revert and
delete snapshots, add and remove disks, make, attach, detach and delete
volumes, read its events and what its machines used, and, as the
tenant's administrator, manage the tenant's users and tokens.

It is not told on which node a machine is, and its events carry no node.

It may not, in this piece:

- **make or clone machines.** The provider makes them for the tenant
  until tenants have networks and quotas of their own;
- change which networks a machine is on;
- see or touch anything of the platform: nodes, stores, the SAN, DRS,
  networks, the firewall, backups, alerts, the audit, logs, links with
  other clusters, images to import.

## What is not here yet

- **No quotas.** A tenant's volumes, disks and snapshots take what the
  store has.
- **No isolation of networks.** A machine made for a tenant is on the
  network the provider put it on, with whatever else is there. Until
  tenants have networks of their own, put each tenant's machines on an
  internal network with a name of its own (`caimanos network create
  … --internal`).
- Backups, alerts and the audit are the provider's only.
- Users of a tenant are kept by Caimanos: no directory (LDAP, AD) gives
  users to a tenant yet.
- An account of a tenant does not reach linked clusters.
- Havana does not know of tenants: an account of a tenant that opens it
  finds most of its pages refused.

## Every node must know of tenants

The users and tokens of tenants are kept apart from the provider's, where
a version from before tenants does not look: on a node that runs one, no
account of a tenant comes in. And the first tenant is not made until
every node of the cluster has said that it runs a version that knows of
them. A node added later must run one too.
