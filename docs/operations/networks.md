# Networks for virtual machines

A virtual machine goes on one of two kinds of network.

**The internal network, behind NAT.** The default. The machine reaches
the outside through the node it is on and nothing outside reaches it. In a
cluster this is one network for all the nodes: machines on different nodes
see each other, and a machine keeps its address and its neighbours when it
moves or is recovered elsewhere. Good for machines that talk to each other
and make connections out; no use for a server others must reach.

**An external network.** One of your site's networks, as a port group is
elsewhere. The machine has an address of its own on it, is reached from
outside, and keeps that address on whichever node runs it. This is what a
machine that the cluster moves or recovers needs in order to stay
reachable.

## What a node needs

A bridge named `vmbr0` with the node's physical interface in it, and the
node's own address on the bridge instead of on the interface. Caimanos
attaches machines to that bridge. The installer of the ISO offers to make
it; on a node installed without it, Caimanos can make it later (see
"Making the bridge from Caimanos" below). On a node set up by hand it is
yours to make.

On a node set up with `/etc/network/interfaces`:

```
auto vmbr0
iface vmbr0 inet static
    address 10.0.0.11/24
    gateway 10.0.0.1
    bridge-ports eno1
    bridge-stp off
    bridge-fd 0
    bridge-vlan-aware yes
    bridge-vids 2-4094
```

`bridge-vlan-aware` is what lets the bridge tell VLANs apart; without it
the node carries only networks that have no VLAN. The switch port the node
hangs from has to carry those VLANs tagged.

A bridge with another name: start the API with
`CAIMAN_EXTERNAL_BRIDGE=name`.

What each node has is seen from any of them, without logging in to
each: `caimanos node network` lists every node's cards, whether each has
a link and how fast, the bond and the bridge it is in, and where the
node's address sits. A node with no bridge for the machines is named
under the list.

### Making the bridge from Caimanos

A node installed from the Caimanos ISO whose installer was told not to
make the bridge can be given it later, running, from any node:

    caimanos node bridge plan nodo-4     # what would be done; changes nothing
    caimanos node bridge make nodo-4     # do it

The plan lists the orders that would be given, the orders that undo
them, and `/etc/network/interfaces` as it would be left. Making it moves
the node's address from the card to the bridge, which is the one moment a
mistake cuts the node off, so it is done under a guard:

- The orders are given by a process of its own (`caiman-api net-guard`),
  not by the API. It needs neither the API nor the network to undo them.
- It waits 60 seconds. In a cluster, the node writes to the cluster's
  record over the network as it now is; that only succeeds when it talks
  to a majority of the members, and only then is the change kept. Nobody
  has to confirm anything, and it cannot be kept by hand.
- A node in no cluster, or the only member of one, has nothing to hear:
  it waits for `caimanos node bridge keep NODE`, given from where the node
  is reached.
- Otherwise the guard undoes every order and the node is as it was.
  `caimanos node bridge back NODE` undoes it at once.
- The file is written only when the change is kept (what it held stays
  beside it as `interfaces.before-caimanos`). Until then a restart of the
  node also brings it back as it was.

The bridge is made as the section above asks: the card's hardware
address, no spanning tree, VLANs told apart. In the file that is
`bridge_vlan_aware yes` and an `up bridge vlan add dev CARD vid 2-4094`
line, which is what the `ifupdown` and `bridge-utils` of Debian 12
understand (they do nothing with `bridge-vids`).

**Caimanos changes only a node whose network is set up as its installer
leaves it**: `/etc/network/interfaces`, the card with a fixed IPv4
address, and in the card's part of the file nothing but address, gateway,
DNS and MTU. On any other node (netplan, an address by DHCP, IPv6 on the
card, lines of somebody's own such as `post-up`, routes of one's own
through the card, a VLAN hanging from it) the plan says why not and
nothing is touched; make the bridge by hand as above. The network of one
node is changed at a time, and only while every member answers.

`caimanos node bridge show NODE` says what became of the last change.

### A second card: a bond under the bridge

A node whose bridge goes out by one card loses the network when that
card, its cable or its switch port fails. With a second card:

    caimanos node bond plan nodo-4 --card eno2
    caimanos node bond make nodo-4 --card eno2
    caimanos node bond make nodo-4 --card eno2 --mode lacp

A bond of the two (`bond0`) takes the first card's place under the
bridge, with the first card's hardware address. `active-backup`, the
default, uses one card and changes to the other when it fails; the
switch needs nothing, and the two cards can go to two switches. `lacp`
(802.3ad) uses both, and the switch ports have to be set up as one LACP
group.

It is done under the same guard as the bridge, and here the guard checks
something worth checking: the second card is put to work first, and the
node has to hear a majority of the members **through it**. A second card
with no link stops the change before the first card is touched; one
plugged into the wrong network, or an `lacp` bond on a switch that is not
set up for it, leaves the node unheard, and the guard undoes it after 60
seconds. The bond is never in the bridge beside the first card, which
would be a loop.

The node has no `ifenslave`: in the file the bond is made by the same
`ip link` orders, as `pre-up` lines of `bond0`.

### The size of the frames (MTU)

    caimanos node mtu plan nodo-4 9000
    caimanos node mtu make nodo-4 9000

Changes it on the bridge and on what the bridge goes out by (a bond tells
its cards), from 1500 to 9216, and writes `mtu` in the bridge's part of
the file once kept. The guard undoes it if the node is left unheard, **but
a node is heard with small frames**: that the switch really carries the
bigger ones is not proved by this. `caimanos network check` says it once
two nodes have the new size ("only small frames" when it does not).
Change every node, and the switch first. The machines keep the size they
have.

Both need the node to have its bridge already, with one way out, set up
as Caimanos or its installer writes it.

### A node that is itself a Caimanos virtual machine

Versions before the fix of 2026-12-07 could hang such a node at boot when
it made the bridge then (`virtio_net virtio1: output.0:id 0 is not a
head!`, then soft lockups in `systemd-network`). The monitor looked at the
network card's queues before the guest had finished setting them up. It is
fixed; a node made of a virtual machine can have its bridge at boot like
any other.

The Networks page of the console says which nodes can carry each network.
A machine on an external network is created, moved and recovered only to
nodes that can.

## Making a network and using it

In the console, on **Networks**, or:

```
curl -s -X POST -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"name":"servers","vlan":20,"cidr":"10.0.20.0/24","gateway":"10.0.20.1"}' \
  http://NODE:8765/api/networks
```

Only the name is needed. Without a VLAN the machines are on the bridge's
untagged network, the one the node itself is on. Without a range the
machines ask your DHCP for an address.

When you create a virtual machine, choose the network. With a range you can
give the machine a fixed address inside it; the cluster refuses an address
another of its machines has. The address reaches the guest through
cloud-init, so the guest has to read it. A guest that does not, such as an
imported Windows, asks DHCP or is set by hand.

Caimanos runs no DHCP on your networks.

## Whether a network truly reaches a node

That a node has the bridge says what the node is set up for. It does not
say that the switch the node hangs from lets a VLAN through to it. So the
nodes ask each other: every minute each one sends, out of the physical
ports of its bridge and in each VLAN that has a network, a small frame of
Caimanos' own (Ethernet type `0x88B5`), and every node that hears it
answers. It asks once more with a frame as large as its port sends, to
learn whether whole frames pass.

- A node that **hears none of the other nodes** of a network, while those
  hear each other, is **cut off** from it. No machine of that network is
  created, moved or recovered there, an event says so, and the rule
  `node-network` raises an alert after three minutes. Look at the port of
  the switch that node hangs from: the VLAN is most likely not carried
  on it.
- Where **nobody hears anybody** nothing is held back and nothing is
  raised: some sites keep the nodes from seeing each other on purpose,
  and a cluster of one node has nobody to ask.
- A node that hears the others **only with small frames** is told so in
  an event: something on the way has a smaller frame size than the node's
  port. Machines are still placed there.

`GET /api/networks` says how each network stands on each node (`reach`:
`reached`, `small-frames`, `cut-off`, `unknown`, `not-asked`), and

```
caimanos network check servers
```

asks now from the node it is said to and lists who answered, of this
cluster and of any other that is on the same network.

What it proves is that frames pass between the nodes at that moment. It
does not prove that the network's gateway answers, nor that the switch
will take the hardware address of one machine in particular.

`CAIMAN_REACH=off` on every node turns the asking off, and the set-up
alone decides again.

## When a machine changes node

After a move or a recovery the new node announces the machine's hardware
address through the bridge's physical ports, in its VLAN, so that your
switches send its traffic to the new place at once and not when their
tables expire.

## The internal network between nodes

On a node alone the internal network is a bridge, `caiman0`, with the node
as gateway. In a cluster every node joins its bridge to the others' with a
VXLAN tunnel over the cluster's network, and keeps the list of far ends as
members come and go. There is nothing to set up.

- **The gateway is the same on every node**, address and hardware address,
  and never crosses the tunnel. A machine goes out through the node it is
  on, so losing another node does not cut it off.
- **UDP port 4789 between the nodes** has to be open. Each node takes
  packets on it from members only.
- **Frame size.** The tunnel adds 50 bytes. New machines on this network
  are given an MTU of 1450 (by cloud-init, or by DHCP). Machines made
  before keep 1500: between nodes the kernel tells them to send smaller
  (TCP adapts by itself) or splits the packet in two.
- **Not encrypted, unless you turn it on.** What two machines on different
  nodes say to each other crosses the cluster's network as they sent it.
  Keep that network to the nodes, or see
  [Encrypting what goes between nodes](#encrypting-what-goes-between-nodes).
- **Turning it off:** start the API with `CAIMAN_OVERLAY=off` on every
  node. Each node's machines are then alone again.

`GET /api/cluster/overlay` and the Networks page say which nodes the
network reaches, and why not for one that it does not.

## Internal networks with a name

The internal network above is one for the whole cluster, with room for
253 machines. An internal network with a name is another like it, made on
purpose: its own range, kept apart from every other, and the same on
whichever node a machine of it runs.

    caimanos network create dev --internal                       # Caimanos picks a free /24
    caimanos network create big --internal --cidr 10.130.0.0/20
    caimanos network create vault --internal --no-way-out
    caimanos vm create web-1 --image debian-12.img --firmware --network dev
    caimanos vm create web-2 --image debian-12.img --firmware --network dev --ip 10.110.0.20

The one that was always there stays as it is and is called `default`.

- **The range** is a private one (10.x, 172.16 to 172.31, 192.168.x), from
  /16 to /28. It may not run into another internal network, into
  `default`, into a network of the site that says its range, or into the
  network any node is on: the refusal says which. The gateway is the first
  address of the range, the same on every node, as on `default`.
- **A machine always has an address of the range**: the one asked for with
  `--ip`, or the first that nobody has. It is told by cloud-init, and by
  DHCP to a system that reads no seed. The address and the hardware
  address stay with the machine when it is moved or recovered.
- **Kept apart.** Nothing passes between two internal networks, or between
  one and `default`, in either direction, and nothing comes into one from
  outside that was not asked for from inside. The node holds the gateway
  of them all and would route between them by itself: rules of each node
  (the nftables table `caiman-inner`) forbid it. If a node cannot load
  those rules, it puts no machine on the network and says so.
- **The way out.** A machine goes out through the node it is on, behind
  that node's address, as on `default`. With `--no-way-out` the network
  has no gateway: its machines reach each other and nothing else, the
  node included, which only answers their DHCP.
- **Set up where it is needed.** A node makes a network's bridge (`cibrN`),
  its tunnel to the other nodes (`civxN`, VXLAN on the same UDP port 4789)
  and its DHCP when it is about to run a machine of it, and takes them
  away when it has none left. N is a number the cluster gives each
  network, from 1000.
- **Frame size.** Machines are told 1450, as on `default`.
- **Not encrypted**, as `default`.
- **Deleting one** is refused while a machine is on it.

**A card beyond the first** can be on an internal network too
(`caimanos vm nic add web-1 --network vault`, or `--network` more than
once when the machine is made). It always has an address of the range,
the one asked for with `--ip` or the first nobody has, is told 1450, and
brings no gateway nor name servers: those are the first card's, in the
seed and in what the node's DHCP answers.

**A stopped machine is moved** to an internal network, from one, or
between two, as between any other networks: `caimanos vm set web-1
--network dev [--ip ADDRESS]`, and `--network default` for the machines'
own. It takes an address of the network it goes to and lets go of the one
it had. `caimanos vm set web-1 --ip ADDRESS` gives it another address on
the network it is on.

**The rules between machines** (the firewall's groups) hold on these
networks as on any other: they are about each machine's card, whatever
bridge it is on.

What is not there yet: sending a machine of an internal network to
another cluster, or receiving one onto it. A cluster has at most 200 of
them. With `CAIMAN_OVERLAY=off` they have no tunnel either: each node's
machines of a network are then alone.

A node running a version from before this cannot carry these networks:
it is not chosen for their machines, and a move to it is refused.

## Encrypting what goes between nodes

    caimanos cluster encryption          # how it stands, node by node
    caimanos cluster encryption on
    caimanos cluster encryption off

Turned on, everything the internal networks carry from one node to
another, `default` and the ones with a name alike, crosses the cluster's
network encrypted with WireGuard. It is for the whole cluster and it is
off until an administrator turns it on.

- **What a node needs:** WireGuard in its kernel and the tool `wg`
  (package `wireguard-tools`), and **UDP port 51820 between the nodes**
  (another with `CAIMAN_CRYPT_PORT`, the same on every node). It is turned
  on only when every node can; the answer names the ones that cannot.
- **Keys.** Each node makes its own pair the first time. The private key
  stays in `/var/lib/caiman/crypt/private` on that node, for root alone;
  the public one is in the cluster's record. There is nothing to copy.
- **Nothing of the machines changes**: same addresses, same gateway, same
  frame size. Each node gets an interface, `ciwg0`, with the other nodes as
  its peers, and the tunnels' packets (UDP 4789) bound for a node go
  through it. A packet that no longer fits once encrypted (WireGuard adds
  60 bytes) leaves in two pieces and the other node puts it together. That
  costs processor; where the cluster's network carries frames of 1580
  bytes or more (see [The size of the frames](#the-size-of-the-frames-mtu))
  nothing is split.
- **Turning it on or off cuts nothing.** The nodes change one by one, in
  seconds: a node sends encrypted to another once that one is ready to
  hear it, and stops taking the tunnels' packets in the clear from a node
  once that node says it encrypts. `cluster encryption` says `changing`
  meanwhile, and `encrypted` or `clear` when it is done.
- **A node that cannot** while it is on (one added later without `wg`, or
  running a version from before this): the others close the tunnels with
  it, nothing is sent to it and nothing taken from it, no machine of an
  internal network with a name is placed there, and Activity says so on
  that node. Machines of `default` are still placed there, and would not
  reach the others: install `wireguard-tools` on it.
- **What it costs.** In the lab of virtual nodes, on 2026-12-28, the
  tunnel gave 0.76 Gbit/s in the clear and 0.32 Gbit/s encrypted with the
  packets split, with about ten points more of processor. Not figures for
  physical servers.
- **What it does not encrypt:** the site's networks (they are yours), a
  machine being moved between nodes, storage, and what leaves a node for
  the outside. The API between nodes has its own TLS.
- **Changing the keys:** turn it off, delete
  `/var/lib/caiman/crypt/private` on the node, restart its API, turn it
  on. There is no order for it yet.

## Speed and latency

Measured in a lab where the nodes are themselves virtual machines, on
2026-12-09, with `iperf3` and 300 pings per case. These are not figures
for physical servers; they are what the same lab gave before and after
the network card of the monitor was changed to wake on events.

| | received before | received after | ping before | ping after |
|---|---|---|---|---|
| node to node | 70 Mbit/s | 890 to 4,100 Mbit/s | 0.47 ms | 0.14 ms |
| machine to its node | 68 Mbit/s | 4,400 Mbit/s | 0.20 ms | 0.14 ms |
| two machines on a node | 67 Mbit/s | 2,500 Mbit/s | 0.54 ms | 0.28 ms |
| two machines on different nodes | 63 Mbit/s | 400 Mbit/s | 0.96 ms | 0.46 ms |

The "ping after" column is with the host's processors kept from sleeping
deeply. Left alone they give 0.25 ms and 0.54 ms for the two middle rows:
an idle machine's network card now sleeps until there is something to do,
the processor under it goes into a power-saving state, and coming out of
that state costs about a tenth of a millisecond per wake-up.

**If you need the lowest latency when idle** and accept the power it
costs, keep the node's processors out of deep sleep states. Any one of:

- the kernel parameter `processor.max_cstate=1` (or `intel_idle.max_cstate=1`);
- a `tuned` profile such as `network-latency`;
- a program that holds `/dev/cpu_dma_latency` open with the value 0.

Under load it makes no difference: busy processors do not sleep.

What limits speed now: the card offers the guest no offloads, so every
packet is handled one at a time (this is what holds the tunnel at about
400 Mbit/s), and each batch still wakes a thread of the monitor.

## A machine on more than one network

A machine may have up to eight network cards: its first one, and up to
seven more, each on a network of the site and no two on the same one.

    caimanos vm nic add fw-1 --network v20 --ip 10.20.0.1
    caimanos vm nic list fw-1
    caimanos vm create fw-2 --firmware default --network default --network lab --network v20

They are given with the machine stopped, to a machine that starts from
its own disk. Each card has a tap of its own on the node's bridge
(`caim`, six characters of the machine's id, a dash and the card's
number), in its network's VLAN. The machine's seed tells its system of
every card by its hardware address; only the first one brings a default
route and name servers, so that the machine does not end with two ways
out. A system that reads no seed sees the card and is set up from
inside.

The node that runs the machine must be reached by all of its networks:
that is asked when it is created, moved and recovered, with what the
nodes hear of each other (above).

## What each card carries

The node counts what goes through every card of every machine that runs
on it, whatever the card is to the machine's system. It is told as the
machine sees it: `in` is what the machine received.

    caimanos vm nic list web-1
    caimanos vm usage web-1 --network
    caimanos vm usage web-1 --network --card 1 --range day

`vm nic list` shows megabits a second in and out over the last five
seconds, and the frames the node had to drop since the card was put on
this node: `dropped in` are frames for the machine that it was not
taking fast enough. `-o json` adds packets, bytes and errors. A machine
that is not running shows dashes. The counts start again when the
machine moves to another node or is started again.

`vm usage --network` is what was kept of it: the same hour, day, week
and thirty days as processor and memory, joined from every node the
machine ran on. A machine with one card keeps one series; with more,
one for each card as well (`--card`). `GET /api/vms/ID` now gives
`netRxMbps` and `netTxMbps`, which were always zero.

## How fast a card may go

A card may be held to a speed into the machine, out of it, or both:

    caimanos vm nic set web-1 0 --limit-in 200M --limit-out 50M
    caimanos vm nic set web-1 0 --limit-out none
    caimanos vm nic list web-1

The card is named by its number in `vm nic list`; 0 is the first. A
rate is written `200M`, `1G`, `500K`, or `none` to take it away, and a
direction that is not named stays as it is. The least is 64 kilobits a
second. It is set with the machine running or stopped and takes effect
at once; no restart, and nothing is asked of the machine's system.

The limit is kept with the card, so it goes with the machine: the node
that runs it holds the card's tap to it with the kernel's traffic
control, and looks again every five seconds. A machine that is started,
moved or recovered on another node is held there within one look.

Both directions are queued and let out at the rate, so traffic arrives
smooth and TCP settles close under the limit; a sender that does not
slow down (UDP) loses what is over. What goes into the machine is
queued on its tap. What comes out of it is sent through a small device
of its own beside the tap (`cifb…`, made and taken away by Caimanos),
because the kernel cannot queue traffic where it comes in. That needs
the kernel's `ifb` device and `flower` classifier on the node.

## Capturing what a card carries

An administrator can have the node write down what a card of a running
machine carries, and read it with Wireshark:

    caimanos vm nic capture web-1 0 --seconds 30
    caimanos vm nic capture web-1 0 --host 10.0.0.5 --port 443 -w web-1.pcap
    caimanos vm nic capture web-1 0 --stop

The command waits for the capture to end and leaves a pcap file where
it was run (`MACHINE-nicN.pcap` when `-w` is not given). With no
filter every frame is kept, both ways; `--host` keeps what goes to or
from one address, `--port` what goes to or from one TCP or UDP port.

A capture ends by itself: after its seconds (30 when not said, 300 at
most), when its file reaches its size (100 MB at most), when it is
stopped, or when the card leaves the node because the machine stopped
or was moved. It always says why it ended, and how many frames came
faster than they could be written: those are not in the file. Four may
run on a node at once, one for each card.

Nothing is installed on the node and nothing is asked of the machine:
the node's API listens on the card's tap. The file stays on the node
that made it for an hour after it ends, and is lost if that node's API
restarts; a new capture of the same card replaces it.

Two things to know when reading it. Frames are seen as the node hands
them over, so TCP segments may be far longer than 1500 bytes and their
checksums may look wrong; that is the cards sharing work, not a fault.
And a capture shows what a machine says to others: only administrators
may ask for one or fetch one, each is noted in the cluster's events
with who asked, and `vm nic list` marks the card while it lasts.

## Mirroring a card to another machine

To have an analyzer or an intrusion detector see everything a machine
says and hears, an administrator copies what one of its cards carries
to a card of the machine that runs the analyzer:

    caimanos vm nic mirror web-1 0 --to ids-1 --to-card 1
    caimanos vm nic list web-1
    caimanos vm nic mirror web-1 0 --off

Every frame of the card, both ways, is copied until the mirror is taken
away. `vm nic list` shows where each card is copied to and whether it
is copying or waiting, and why.

The copy is made by the kernel of the node, between the two cards'
taps, so **both machines must be on the same node**. Setting a mirror
between machines on different nodes is refused; and while one is set
neither machine is moved to another node, by hand, by the balancer or
when a node is emptied: take the mirror away first. If the node fails
and the machines are started elsewhere, the mirror waits until both are
on one node again. It also waits while the receiving machine is
stopped, and comes back by itself.

The receiving card gets frames that are not addressed to it: the
analyzer must listen in promiscuous mode, as they all do. Give that
machine a card of its own for this (`vm nic add`), on a network it
needs for nothing else.

A mirror and a limit may be on the same card: the copy is taken before
the limit, so the analyzer sees what the machine tried to send. A
mirror costs the node the copying, for as long as it is set.

Like a capture, a mirror shows what a machine says to others: only
administrators may set or remove one, and each is noted in the
cluster's events with who did it.

## A trunk: several networks through one card

A router, a firewall or a machine that hosts others may need many
networks of the site, more than the eight cards a machine can have. A
trunk is one card that carries several of them at once, each with its
VLAN tag, as a switch port set to trunk does:

    caimanos vm nic add fw-1 --trunk --networks v20,v30,dmz
    caimanos vm nic add fw-1 --trunk --networks v20,v30 --native lab

`--networks` names networks of the site that have a VLAN: their frames
reach the machine with the tag, and the machine tags what it sends.
`--native` names at most one network more whose frames go without a
tag. Without it, what the machine sends untagged goes nowhere. The card
carries those networks and no other VLAN: a tag that was not named is
dropped at the node's bridge.

What differs from an ordinary card:

- The machine is set up from inside: an interface per VLAN
  (`ip link add link eth1 name eth1.20 type vlan id 20`) with its
  address. Caimanos gives a trunk no address and does not tell the
  machine about it at first boot.
- The machines' firewall does not look into tagged frames, so a trunk
  stays out of it: the groups a machine is in do not hold its trunk.
  Filtering there is the machine's own work.
- It runs only on a node that carries every one of its networks, the
  native one included, and whose bridge tells VLANs apart; moving,
  restarting after a failure and balancing all keep to that.
- A trunk is not changed: take the card away and give it again with
  the other list. None of its networks is deleted while it carries them.
- The machines' own network and the internal networks with a name are
  not carried by a trunk; give the machine an ordinary card on those.
- Only administrators may give one (`POST /api/vms/:id/nics/trunk`),
  and it is noted in the cluster's events. Taking it away is as for any
  card.

`vm nic list` shows it as `trunk: v20,v30 + lab untagged`. Counters, a
limit, a capture and a mirror work on a trunk as on any card: they see
the frames with their tags.

## Limits

- Up to eight network cards per machine; those beyond the first only on
  networks of the site, not on the internal one.
- What a machine had open through a card beyond its first is not carried
  along when it moves to another node while running in a group: those
  conversations are made again.
- What a machine may be reached by is decided apart from its network:
  see [Rules between virtual machines](firewall.md).
- A machine behind NAT cannot be changed to an external network, or back;
  make a new one.
- IPv4 only for fixed addresses.
