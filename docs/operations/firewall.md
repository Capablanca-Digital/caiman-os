# Rules between virtual machines

Micro-segmentation: what each virtual machine may be reached by, decided
per machine and not per network. Two machines on the same network, on the
same node or on two, see each other only if a rule says so.

It is in the API, in `caimanos firewall` and in Havana: the Firewall page has the groups, their rules and machines, and whether each node has them loaded; a machine's detail shows its groups. Only an administrator changes any of it.

## How it works

- A **group** is a name: `web`, `db`. It belongs to the cluster.
- A **machine** is in no group or in several. Its groups are kept with it
  and go where it goes: a move, a recovery on another node.
- A **rule** belongs to a group and lets traffic into the machines of that
  group. It says where from (another group, a range of addresses such as
  `10.20.0.0/24` or `2001:db8::/64`, or anywhere), and optionally a protocol (`tcp`, `udp`,
  `icmp`) and ports. A rule only allows; there is no rule that denies and
  no order among rules.

What follows from that:

- **A machine in no group is not filtered.** Nothing changes for a cluster
  until a machine is put in a group.
- **A machine in a group takes only what a rule of one of its groups
  allows**, and the answers to what it started itself. What it opens is
  not restricted, unless one of its groups limits what goes out (below).
- Always let in to a machine in a group: ARP, IPv6 neighbour discovery,
  what its node's DHCP answers, and on a site's network what that
  network's router announces of IPv6. A router's announcement is taken
  only from outside the cluster's machines: another machine cannot pass
  for the router, whatever the rules let in from it. A rule with no protocol lets in every kind of frame;
  without one, anything that is not IP is dropped like the rest.
- **IPv6 is filtered as IPv4 is.** A rule from a group, or from anywhere,
  holds for both. A rule from a range holds for the addresses it names,
  of one or of the other. A rule for `icmp` lets ping through in both.
  What differs: Caimanos gives a machine its IPv4 address and holds it
  to it, while a machine takes its IPv6 addresses itself, so a machine
  in a group can send with any IPv6 address as its source. It still
  cannot pass for another machine of the cluster, since rules between
  groups go by the card, not the address.
- **A group with no rules isolates its machines**: they take answers only.

## An example

A database that only the web machines reach, and web machines open to
everyone on two ports:

```bash
caimanos firewall group create web
caimanos firewall group create db
caimanos firewall rule add web --proto tcp --ports 80,443
caimanos firewall rule add db --from web --proto tcp --ports 5432
caimanos firewall vm web-1 --group web
caimanos firewall vm db-1 --group db
```

`caimanos firewall list` shows the groups and who is in each,
`caimanos firewall rules` the rules, and `caimanos firewall status` whether
every node has them loaded. `caimanos firewall vm db-1 --none` takes a
machine out of every group.

A service that has a name can be said by it, in place of `--proto` and
`--ports`: `ssh`, `http`, `https`, `web` (80 and 443), `dns`,
`postgresql`, `mysql`, `rdp`, `ping`. The record keeps protocol and
ports all the same; `dns` is two rules, one for UDP and one for TCP.

```bash
caimanos firewall rule add db --from web --service postgresql
```

A rule is changed where it is, by its id, saying only what changes; the
rest stays. The nodes swap the old rule for the new one in one step, so
there is no moment with neither. A rule can carry a note, a line of up
to 200 characters to remember why it is there; the nodes' table does not
carry it, so changing a note changes nothing in what they filter.

```bash
caimanos firewall rule add db --from web --service postgresql --note "the shop's database"
caimanos firewall rule edit db r-6527dd77 --ports 5432-5440
caimanos firewall rule edit db r-6527dd77 --from 10.20.0.0/24
caimanos firewall rule edit db r-6527dd77 --note ""        # takes the note away
```

Over the API that is `PUT /api/firewall/groups/GROUP/rules/ID` with the
whole rule, as `POST` takes it.

In Havana, **Firewall** lists every rule of the cluster in one table, as
where from, where to and which service, with a box to find one; **Add a
rule** asks for those three and keeps the rule in the group it belongs
to. **Change** on a rule opens the same dialog with the rule in it. A
rule between two groups and the leave of the first to open it, when it
has one, are one line of the table, changed and removed together. The
groups, their machines and whether a group limits what goes out are
under **Groups**. The detail of a machine, in Virtual machines, has the
rules worked out for that one machine: what reaches it, what it may
open, and where it is let in for being in its groups.

To log in to a machine in a group from its own node, as before, there has
to be a rule for it. On the internal network the node is the gateway, the
first address of the network:

```bash
caimanos firewall rule add db --from 10.100.0.1 --proto tcp --ports 22
```

## What a machine may open

A group is made with its machines free to open anything. A group can
**limit what goes out**; a machine in any group that does opens only what
a rule of one of its groups lets out.

```bash
caimanos firewall rule add web --to any --proto udp --ports 53
caimanos firewall rule add web --to db --proto tcp --ports 5432
caimanos firewall rule add web --to 10.30.0.0/16 --proto tcp --ports 443
caimanos firewall group limit-out web on
```

- A rule that lets out says where to: a group, a range of addresses or
  anywhere, and a protocol and ports as the others. Adding one changes
  nothing until the group limits what goes out, so the rules can be
  written first and the limit turned on after.
- Always let out of a limited machine: the answers to what it was let
  in, ARP, IPv6 neighbour discovery, and asking for and renewing its
  address by DHCP. **Looking up names is not**: it needs its rule, as the
  first one above.
- `caimanos firewall group limit-out web off` lets its machines open
  anything again; the rules stay.
- A rule to a group holds between machines on the same network, as a rule
  from a group does.
- The 10,000 rules a group takes count those that let in and those that
  let out together. In a file for `rule set`, a line that begins with
  `out` lets out: `out any udp 53`.

## What was dropped

`caimanos firewall dropped MACHINE` (and a machine's detail in Havana, and
`GET /api/firewall/machines/ID/dropped`) shows what the node that runs a
machine dropped on its way to it, and on its way out if it is limited:
how many frames in all, and the last attempts over TCP and UDP, each with
the address at the other end, the port, how many frames and how long ago.
Anyone who can see the machine can read it.

- A node remembers 256 attempts for each machine each way, each for an
  hour after it was last seen. When that is full, a new attempt is counted
  in the total and not listed.
- Ping, and anything that is neither TCP nor UDP, is counted in the
  total and not listed.
- The list and the counts of a machine stay through changes that are not
  its own: a rule more or less in any group, another machine in or out of
  a group. They start again when the groups of that machine change, when
  one of its groups starts or stops limiting what goes out, when the
  machine moves to another node, and when its node loads the whole table
  again (see "How it is applied").

## Many rules

A group takes up to 10,000 rules. A list that long is not typed rule by
rule: `caimanos firewall rule set GROUP --file FILE` gives a group all
its rules at once, in place of the ones it had, one rule a line:

    10.20.0.0/24 tcp 5432
    10.30.0.0/16 udp 53,123
    web          tcp 8000-8100
    any          icmp
    web          tcp 5432    # the shop's database

The same through the API: `PUT /api/firewall/groups/GROUP/rules` with
`{"rules": [{"from": ..., "protocol": ..., "ports": ...}]}`.

A node does not read a group's rules one after another. Rules from
ranges of addresses are kept in sets, looked up in one step; rules from
a group or from anywhere are one line for each group and protocol,
whatever their ports. Rules whose ranges of addresses and of ports lie
over one another go into sets of their own.

Measured in a nested laboratory (Debian 12, kernel 6.1, nftables 1.0.6,
two machines on one node, connections opened one after another): with
no rules, about 2,000 new connections a second; behind a set of 10,000
ranges of addresses and ports, about 2,000; behind 10,000 rules read one
after another, as before this change, about 1,150. Loading a set of
10,000 ranges took 0.7 s, and one of 50,000 took 14 s, which is why the
limit is where it is. Havana shows the first 200 rules of a group.

With the whole of it in the same laboratory (three nodes, the two
machines on different nodes, about 1,040 new connections a second with
no rules): 10,000 rules given to a group at once were taken in 0.7 s and
were on the three nodes 6 s later; a node loaded that table in 0.6 s;
new connections went on at about 1,020 a second, and what should pass
and what should not was the same as with six rules. That was when every
change loaded the whole table again; now a node changes only what
differs. With nft alone on one node of that laboratory, and 10,000
ranges in a group: one rule more took 0.03 s and one less 0.07 s, where
loading the whole table took 0.47 s; with 50,000, 0.03 s and 0.06 s
where the whole table took 9.5 s.

With the whole of it again (three nodes, timed from before the order is
given over ssh on one node, which is about 0.3 s of it): a rule more or
less, a machine in or out of a group, or a group limiting what goes out
was on the node that took the order 0.35 s later and on the other two
0.35 to 0.75 s later, where it used to be 5 to 6.5 s; 9,998 rules given
at once were on the three nodes in 1.4 to 1.9 s, and 120 new connections
opened meanwhile all got through; with those in place, one rule more or
less was on the three nodes in 1.0 s. A table changed piece by piece
through all of that was the same, line for line, as the one a node
loaded whole.

## Who may change it

Groups, rules and which machines are in a group are the administrator's.
An operator runs machines but does not decide what reaches them; operators
and read-only accounts see the groups and rules.

In a cluster shared by tenants each tenant has groups of its own, which
its administrator keeps; see [tenants.md](tenants.md).

## What a node needs

The `nftables` package (`nft`) and a Linux kernel with
`nf_conntrack_bridge`, 5.3 or later. Debian 12 has the module and does
not install `nft` by default: `apt-get install nftables`. The
`nftables` service must stay disabled: started, it would empty the node's
other rules.

The `conntrack` package too (`apt-get install conntrack`, about 120 KB
and two small libraries): with it a node's kernel forgets what a machine
had open when the machine is deleted. A node without it works as before
and says so in the API's log each time; see "Limits".

A node without `nft` says so (`caimanos firewall status`), and a machine
that is in a group does not start there: it is refused, with the reason,
rather than started unfiltered.

## How it is applied

Every node turns the cluster's record into one table of nftables,
`bridge caiman_microseg`. `nft list table bridge caiman_microseg` on a
node shows it, with a counter on every rule and on what each machine
dropped.

- The first time, the node loads the table whole. After that it works
  out what differs between the table it loaded and the one the record
  asks for now, and gives nft only that, in one go: a rule more or less
  is an element more or less in a set; a machine more or less is its own
  chains, its own list of what was dropped and its line in the map of
  network cards. All of a change goes in or none of it does.
- The table says which record it was made from in the name of an empty
  chain, `m_` and sixteen digits; a node reads that, not the table, to
  know whether it is up to date.
- A node loads the whole table again, as the first time, when its table
  is not the one its API left there (the name of that chain is another,
  or there is no table), when a change piece by piece is refused, and
  when the table was loaded by a version before this one. The API's log
  says when a change piece by piece was refused. Restarting the API does
  not load the table again if it is the one the record asks for.

- Who a frame comes from is told by its hardware address, which the
  record has for every machine and which crosses the tunnel between nodes
  unchanged. A machine in a group can send only with its own hardware
  address, and with its own IPv4 address when the cluster gave it one; no
  other machine on a node can send with the hardware address of a machine
  that is in a group.
- The table names every machine of the cluster that is in a group, on
  every node, by the name its tap will have. Wherever a machine starts,
  lands after a move or is recovered, its rules are already there.
- The node where a change is asked sees to its table at once and tells
  the other nodes, which do the same. Every node also looks at the
  record every 5 seconds, so a node that did not hear it has the change
  within 5 seconds all the same.
- A node whose API is stopped keeps the table it had. A node with no
  majority keeps applying what it last saw.
- With no machine in any group the table is removed.
- A machine that is in a group is placed, moved and recovered only on
  nodes that can load the rules.
- A clone is born in the groups of the machine it was made from, and its
  rules are loaded before it starts.
- On an external network, what the site's DHCP answers a machine is let
  in when it comes from outside the node, not from another machine of the
  node.

## What a machine has open, on a live move

The node a machine moves to did not see its conversations begin, and
would take a frame of one of them for a new one and ask the rules. So
that they go on, each machine in a group has two more sets in the table:

- `op_<tap>`: its own chain notes there every conversation already open
  on which a frame reaches it (the other's address, the protocol, the
  other's port, its own port). An entry lasts 120 seconds after the last
  frame. This set lets nothing in.
- `mv_<tap>`: what it had open on the node it came from. A frame of one
  of those is let in, and out of a machine whose groups limit what it
  opens, for as long as the conversation goes on.

When a live move has the machine stopped and whole on both nodes, the
node it leaves reads what its chain noted, what the machine had itself
brought along, and what the kernel follows for its address
(`/proc/net/nf_conntrack`: TCP that is established, and UDP), and gives
all of it to the other node. Nothing waits for that: it adds nothing to
the time the machine is stopped. A TCP conversation that only the kernel
knew of, quiet for longer than the chain remembers, is kept for an hour
without a frame; the rest for 120 seconds.

Measured in a nested laboratory of three nodes (`lab-microseg6.sh`), a
machine that takes only SSH, moved to another node and back with three
conversations it had opened and on which it only receives: a TCP one
and a UDP one with a line every 0.2 s went on both times (largest gap
0.4 s), and so did a TCP one that had been quiet for 130 s when the
machine moved and on which the other end spoke 60 s later. What was not
open was still refused after each move. A machine whose group limits
what it opens went on sending on a connection it had been let in.

What the note costs, in the same laboratory, a machine in a group
downloading 300 MB ten times with the line of its chain that notes and
ten times with that line taken out by hand, in turns: from a machine
of another node, median 49 MB/s with it and 49 without (45 to 57 and
39 to 53); from a machine of the same node, 300 MB/s with it and 314
without (255 to 332 and 279 to 358). New connections a second were the
same with and without, about 1,040.

The kernel's list is not read in one go, and was seen to leave out a
conversation that was open, in the laboratory; that is why the
chain keeps its own note, and why the list is read twice.

## Limits

- A recovery after a node is lost carries nothing of what the machine had
  open: it starts again on another node.
- What a machine has open goes with it on a live move for TCP and UDP,
  over IPv4 and IPv6, up to 16,384 conversations a machine of each. Ping
  is not carried.
- A machine takes its IPv6 addresses itself, so a node learns them from
  what the machine sends: up to 16, each for an hour after it last sent
  from it. An IPv6 conversation the machine has kept quiet for more than
  two minutes goes with it only if the machine sent from that address in
  the last hour. The same addresses are what every node's kernel is told
  to forget when the machine is deleted; for IPv6 that is done even if
  another machine has the same address on another network.
- A node that loads its whole table again (see "How it is applied")
  forgets what its machines had brought along and what their chains had
  noted. What its kernel follows is not lost.
- The kernel's list of conversations goes by address. When a machine is
  deleted, every node has its kernel forget the conversations of that
  address (`conntrack -D`), unless another machine has the same address
  on another network. On a node without the `conntrack` package they
  stay for as long as the kernel keeps them (up to five days for TCP): a
  machine given that address later is taken to have them open, and on a
  live move they are let in at the other node for up to an hour, from
  the same address and ports only. A node that is down when the machine
  is deleted does not hear of it; its kernel's list is empty when it
  starts again.
- Between two networks, traffic arrives with the hardware address of
  whatever routed it. There a rule's source can only be a range of
  addresses, not a group.
- On an external network, anything on that network segment outside the
  cluster can send with any hardware address. Rules from a group are only
  as good as that segment.
- What was dropped is forgotten whenever the rules are loaded again; see
  above.
- The node itself is not protected from its machines by this.
- A node that is in no cluster has no rules: they are kept in a cluster's
  record.
