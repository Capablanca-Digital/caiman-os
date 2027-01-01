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
    caimanos tenant give old-vm --to acme --network default    # a stopped machine of the provider becomes acme's, on acme's network
    caimanos tenant take old-vm --from acme --network default  # and the provider's again, on the machines' own network
    caimanos tenant network allow acme dmz   # acme's machines may be on the network of the site dmz
    caimanos tenant disable acme             # nobody of it comes in, on any node
    caimanos tenant enable acme
    caimanos tenant remove acme              # only one that has nothing

With `--tenant NAME` (or `CAIMANOS_TENANT`) any command is asked within
that tenant: what is listed is the tenant's, what is made is made for
it, and a machine or volume of another answers "not found".

A machine in groups of the firewall is not given or taken: its groups
are of whose it is. Take it out of them first.

Switching a tenant off ends its sessions and tokens on every node within
a couple of seconds, and nothing is made in it. Its machines go on as
they are.

## An account of a tenant

    caimanos auth login --username ana@acme

It may: list and read its machines, start, stop, restart, pause,
suspend, resize and delete them, open their console, take, revert and
delete snapshots, add and remove disks, make, attach, detach and delete
volumes, read its events and what its machines used, make and clone
machines on the tenant's networks, give them more cards on those
networks, and, as the tenant's administrator, make and delete the
tenant's networks and manage its users and tokens.

It is not told on which node a machine is, and its events carry no node.

When it makes a machine it says the name, the size, the image, the
keys and the network. Where the machine runs and where its disk is
kept are the provider's to say: a request that names a node, a store, a
kernel or a firmware file of the node is refused (403).

It may not:

- put a machine on a network that is not the tenant's or one the
  provider let it on, give it a trunk card, or capture what a card
  carries;
- see or touch anything of the platform: nodes, stores, the SAN, DRS,
  the networks of the site it was not let on, the groups of the
  firewall that are not the tenant's, backups, alerts, the audit, logs, links with other clusters, images to import.

## The firewall of a tenant

The machines of one network of a tenant all reach each other, until the
tenant says otherwise with groups and rules of its own (see
[firewall.md](firewall.md) for what a group and a rule are).

    caimanos --tenant acme firewall group create web
    caimanos --tenant acme firewall group create db
    caimanos --tenant acme firewall rule add db --from web --proto tcp --ports 5432
    caimanos --tenant acme firewall vm db-1 --group db
    caimanos --tenant acme firewall list
    caimanos --tenant acme firewall dropped db-1

- A group made within a tenant is the tenant's. Two tenants may both
  have a group named `web`: the provider reads them as `web@acme` and
  `web@beta`, each tenant as `web`. A tenant has 64 groups at most, and
  a group 10,000 rules, as any group.
- A rule of a tenant's group names a group of the same tenant, a range
  of addresses, or `any`. It does not name a group of another tenant or
  of the provider, and a rule of the provider does not name a group of
  a tenant: the name answers "there is no group".
- A machine is in groups of whose it is: a machine of a tenant in the
  tenant's groups, a machine of the provider in the provider's.
- Within the tenant it is the tenant's administrator who makes groups,
  writes rules and says which machine is in which group; its operator
  and its read-only accounts see them. An account of a tenant is told
  whether its rules are in force on the nodes, not on which nodes, and
  what was dropped on the way to one of its machines.
- A clone is in the groups of the machine it was made from.
- Removing a tenant removes its groups; it has no machines by then.
- The rules of every tenant are in one table on every node. A rule
  that lets in from `any` lets in what reaches the machine, and the
  networks decide that first: another tenant's machines do not.

## The networks of a tenant

A tenant has internal networks of its own. Its machines are on them and
nowhere else, unless the provider lets them on a network of the site.

    caimanos tenant create acme                          # acme is born with the network "default"
    caimanos --tenant acme network list
    caimanos --tenant acme network create web            # Caimanos picks a range that is free
    caimanos --tenant acme network create db --cidr 10.200.5.0/24
    caimanos --tenant acme vm create web-1 --image debian-12.img --firmware --network web
    caimanos --tenant acme network delete web
    caimanos tenant network allow acme dmz               # the provider: a network of the site
    caimanos tenant network disallow acme dmz
    caimanos tenant quota acme --networks 5

- Every tenant has a network named `default`, with a way out to the
  site (NAT), made when the tenant is. A machine made with no network
  said goes on it. A tenant made before this version is given its
  `default` by the leader, once every node runs a version that knows of
  these networks.
- A network of a tenant is an internal network as any other (see
  [networking.md](networking.md)): its own bridge and tunnel on the
  nodes that have machines on it, closed to every other network. Two
  tenants may both have a network named `web`: the provider reads them
  as `web@acme` and `web@beta`, each tenant as `web`.
- The range is picked by Caimanos, or asked by the tenant. No two
  networks of a cluster share addresses, whoever they belong to: a
  range that touches another is refused as "not free", and an account
  of a tenant is not told whose it is.
- **What a machine of a tenant reaches.** The other machines of its
  network, on any node, and the outside through the gateway. It does
  not reach the networks of other tenants, the other networks of its
  own tenant, the machines' own network of the provider, the nodes
  (neither their API nor their SSH, also not through the gateway of its
  own network; the gateway answers ping, DHCP and nothing else), nor
  the networks the nodes are on. A machine with a card on two networks
  of its tenant reaches both.
- A machine of a tenant is never on the machines' own network, and a
  machine of the provider is never on a network of a tenant.
- A network of the site (a VLAN) is the provider's. The provider may
  let a tenant on it; the tenant then sees it by its name and puts
  machines on it, and does not change or delete it. It is not taken
  back while machines of the tenant are on it.
- The tenant's administrator makes and deletes networks; its operator
  puts machines on them. A network with machines is not deleted.
- **Giving a machine.** A machine of the provider on the machines' own
  network is not given as it is: stop it and say the network of the
  tenant it goes on (`--network`); it gets an address there. The same
  the other way: taking it back says the provider's network (`--network
  default` is the machines' own). If it cannot be put there it stays
  whose it was.
- Networks are the fifth thing the provider may limit (`--networks`).
  A cluster holds 200 internal networks in all.
- Removing a tenant removes its networks; it must have no machines.

## What a tenant may be given

The provider says the most a tenant may be given, of five things:
machines, processors, memory, disk and networks.

    caimanos tenant quota acme --machines 10 --cpus 24 --memory 64G --disk 500G
    caimanos tenant quota acme                 # what it may have, and what it has
    caimanos tenant quota acme --disk none     # no limit on disk; the others stay
    caimanos --tenant acme tenant usage        # the same, as its own accounts read it

- It is counted by what was **given**, not by what is used: a stopped
  machine counts as much as a running one, and a disk counts whole from
  the day it is made. Processors and memory are those of every machine
  of the tenant; disk is the disk each machine was asked with, the disks
  added to it, and the tenant's volumes.
- A disk or a volume on a replicated store counts once, by its size as
  the tenant sees it, whether it is kept in two copies or three: how
  many copies there are is the provider's to decide and to pay for.
- It is looked at when something is made or grows: a machine made for
  the tenant, a clone, more processors or memory, one more disk, a
  volume, a machine of the provider given to the tenant. What does not
  fit is refused (403), saying what was asked and how much is given
  already, and nothing is made. It is the same for an account of the
  tenant and for the provider asking with `--tenant`.
- Two requests at once, on two nodes, do not both count on the same
  room: room is kept in the cluster's record while a thing is being
  made, and given back when it is made or failed.
- A limit that is set or changed reaches the other nodes in a moment
  (well under a second in a healthy cluster): what is asked of another
  node in that moment is still held against the limit as it was.
- A limit that is not set is no limit, and a tenant starts with none.
- A limit can be set below what the tenant has. Nothing is taken from
  it: it keeps what it has, and is given no more of that until it is
  under the limit again.
- An account of the tenant reads its limits and what it has
  (`caimanos tenant usage`, `GET /api/tenant`); only the provider
  changes them.

What is not counted: a machine made from an image with no disk size
asked takes the size of the image, and counts as no disk; a machine
restored from a backup, imported, or arrived from another cluster is
the provider's until it is given, and counts when it is; snapshots and
backups.

## What is not here yet

- Snapshots and backups are not counted in what a tenant may have.
- The groups of the firewall are not counted in what a tenant may be
  given: there is one ceiling, 64, the same for every tenant.
- No two networks of a cluster may share addresses, so a tenant cannot
  bring any range it likes.
- A machine a tenant's network was made for before this version, on
  the machines' own network, stays there until the provider moves it
  (`caimanos --tenant acme vm set NAME --network default`, stopped).
- An account of a tenant cannot ask for a store or a second disk
  layout: its machines go where the provider's defaults put them.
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
