# Placement, emptying a node, and DRS

Status: **works**, tested in a lab of three nested nodes on one NFS
server. Not yet tried on physical servers. It is part of `caiman-api`:
there is no separate service to install or to keep running.

Three things are covered here, and they share one rule for deciding
where a virtual machine fits:

- **Placement**: where a new or a recovered machine goes.
- **Emptying a node**: moving its machines away before maintenance.
- **DRS**: keeping the nodes evenly full.

The commands are in [cli.md](./cli.md). The same can be done from
Havana: the Nodes page empties a node and puts it back, and the DRS page
shows the advice and the settings.

## What "room" means

Every node publishes what it has: its memory and its processor cores.
The cluster counts against that what was **given** to the machines that
should be running there, not what they use at this minute.

- **Memory**: a node keeps one sixteenth of its memory for itself, and
  never less than 1 GiB. The rest is for machines, and by default it is
  not given out twice (limit 100 %).
- **Processors**: up to 4 vCPU per core by default.

Both limits are settings of the cluster:

    caimanos drs set --memory-pct 120 --vcpus-per-core 6

How full a node is, is the larger of the two: the share of its memory
for machines that was given out, or the share of its vCPU. A node with
half its memory given and a quarter of its vCPU is 50 % full.

`GET /api/cluster/placement` shows, node by node, what it has, what was
given and what is left.

### The limits hold wherever a machine is put

The same count is made when somebody names the node. A machine is
refused, with what is left on that node and which node has room, when it
would leave its node past the limits:

- made on a node that was named (`caimanos vm create --node`), cloned,
  restored from a backup or imported;
- started, since a machine that is off takes no room in the count;
- moved, running, to a node that was named.

A machine that is off can be moved anywhere: it is counted when it is
started. What the cluster does by itself (recovering the machines of a
lost node, emptying a node, evening the nodes out) already chose nodes
with room, and does not change.

An administrator of the cluster can do it all the same:

    caimanos vm start web-2 --force
    caimanos vm create big --memory 8G --node nodo-3 --force
    caimanos vm move web-1 --to nodo-3 --force

`--force` is refused to operators and to the administrators of a tenant,
and each use leaves an event that says who, which machine and by how
much. `vm clone` and `backup restore --as` take it too.

### A node past the limit

A node can be past the limit already: machines made there by name before
this was looked at, a use of `--force`, or a limit that was lowered.
Nothing is done to its machines. `caimanos drs status` marks it
(`OVER THE LIMIT by 768 MiB`), `GET /api/cluster/placement` and
`GET /api/drs` give `memOverMib` for it, and the rule of alerts
`node-over-limit` raises a warning until what its machines were given is
within the limit again. The rule has no mark of its own: the mark is
the limit (`caimanos drs set --memory-pct`).

## Placement

- A machine **made without naming a node**, with its disk and its image
  on the shared store, goes to the node that is left with most room once
  it has it. If it fits on no node, it is refused and the answer says
  what each node has left.
- A machine **made naming a node** goes there, even past the limits.
  Nothing warns about it yet.
- A machine whose disk or image is on one node only is made on that
  node. Put images on the shared store so any node can make the machine:
  `caimanos image share NAME`.
- When **a node dies**, each of its machines on the shared store goes to
  the node with most room. One that fits nowhere is not started, and
  Activity says what it needs.

Two rules can be set on a machine, and they are kept to in all of the
above and by DRS:

    caimanos vm set db-1 --apart db              # never with another machine of group "db"
    caimanos vm set big-1 --nodes nodo-1,nodo-2  # only on these nodes
    caimanos vm set db-1 --apart none --nodes any

## Emptying a node

    caimanos node drain nodo-2
    caimanos node resume nodo-2

From the moment it is asked, nothing new is put on the node: not a new
machine, not a recovered one, not one moved by DRS. Its machines on the
shared store then leave one after another, each to the node with most
room. Running machines move without being stopped; stopped ones change
owner.

What cannot go stays, and the answer lists each with its reason: a
machine whose disk is on the node, one suspended there, one that fits
nowhere else, one whose move failed. If the node leads the cluster, it
hands the lead to another member when it is done.

The node stays out, through restarts, until it is put back in service.
If its API restarts halfway, the emptying stops and has to be asked
again.

## DRS

DRS looks at how full each node is and at the distance between the
fullest and the emptiest. When they are too far apart it works out the
moves that bring them closer: always from the fullest node, the machine
that helps most, and none that would help only a little.

Two settings, apart from each other.

**Who makes the moves** (`caimanos drs set --mode`):

| Mode | |
|---|---|
| `off` | Nobody. Nothing is advised. |
| `recommend` | An administrator, from what is advised: `caimanos drs apply`, or `--all`. This is how a cluster starts. |
| `auto` | The cluster itself. |

**How hard the nodes are kept even** (`--level`):

| Level | Acts when the nodes are more than | Each move must close at least | In `auto`, waits | In `auto`, at most |
|---|---|---|---|---|
| `low` | 40 % apart | 10 % | 15 minutes | 2 moves an hour |
| `medium` | 20 % apart | 5 % | 5 minutes | 6 moves an hour |
| `high` | 10 % apart | 3 % | 1 minute | 20 moves an hour |

In `auto` the node that leads the cluster makes the moves, one machine
at a time, with 30 seconds between one and the next. It only acts on
what has stayed out of balance for the time in the table. A machine
whose move fails is left alone for an hour.

Every move is a live migration: the machine is not stopped. So DRS only
moves machines that can move that way, those of the shared store.

## What was seen in the lab

Three nested nodes of 4 cores and 8 GiB, machines of 2 vCPU and 1 GiB,
2026-12-10 and 11.

- Four machines put on one node made it 103 % full, 74 % apart from the
  emptiest. In `recommend`, three moves were advised and applied; the
  nodes ended 3 % apart. Each machine was stopped for 6 to 16 ms.
- By level, from the same start: `low` advised two moves and left the
  nodes 29 % apart; `medium` and `high` advised three.
- In `auto` at `high`: nothing for the first minute, then three moves
  35 seconds apart (machines stopped for 16 to 19 ms), then quiet at
  3 %.
- A machine tied to its node dropped out of the advice.
- Emptying a node with seven machines: three left running (stopped for
  5 and 10 ms), four stayed with their reasons, and a new machine asked
  for on that node went to another.
- A node cut off with a machine on the shared store: the machine went to
  the node with most room, not to the one with fewest machines.

## What it does not do yet

- It counts what machines were given. A node whose machines are idle and
  one whose machines are busy look the same to it.
- Rules for a machine cannot be set from Havana.
- Naming a node when making a machine can fill it past the limits, with
  no warning.
- Two machines made at the same instant can pick the same node.
- Not seen in the lab: `auto` at `low` and `medium`, the hourly cap, a
  change of leader during a move, the rule that keeps machines apart
  deciding a placement.
