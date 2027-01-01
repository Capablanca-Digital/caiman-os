# Stores, the SAN and volumes

Status: **works in a lab** of three nested nodes, on one NFS server and
one test iSCSI target (LIO) with two portals. **Not tried against a real
array, over Fibre Channel, or on physical servers.** This page uses
the command line (`caimanos`, see [cli.md](./cli.md)). The Storage page
of the Havana console does the same from a browser for volumes, stores
on NFS and on a LUN, and the SAN; replicated stores are not in the
console yet.

What this page covers:

- **Stores**: the places every node sees, where the disks of machines
  that any node may run are kept. A store is an NFS export or a LUN.
- **The SAN**: what the cluster sees of one, and logging in to iSCSI
  targets.
- **Volumes**: disks that exist apart from any one machine.

What high availability does with all of it is in
[cluster-ha.md](./cluster-ha.md).

## Stores on NFS

    caimanos store add nfs --name fast --server 10.0.0.5 --export /srv/fast
    caimanos store list
    caimanos store show fast

Every node mounts the export by itself at `/var/lib/caiman/stores/<id>`,
now and each time it starts, and `store show` says how it stands on each
node. Without `--options` it is mounted with `vers=4.2,hard,noatime`.

The export an administrator mounted by hand at `/var/lib/caiman/shared`
stays as it is. It is the store called `shared`, and what is used when
no store is named.

    caimanos vm create web-1 --storage fast ...
    caimanos volume create data-1 --backend shared --store fast --size 20G

A node that loses one store kills the machines that keep a disk on it,
and no others. When it has had the store back for a while, it starts
them again itself. While that node is still in the cluster no other node
takes them: on NFS the server keeps the lock on a disk for a node it
still hears from. Moves, recovery and balancing only go to nodes that
have every store a machine keeps a disk on.

    caimanos store remove fast

A store is removed only when nothing is kept on it. What is on the
server stays as it is.

## The SAN

    caimanos san nodes

shows what each node is to a SAN: its iSCSI initiator name and the WWPNs
of its Fibre Channel ports, which is what the array has to be told, and
the sessions it has.

    caimanos san target add --name array-1 --portal 10.0.1.10 --portal 10.0.2.10
    caimanos san target list

enters an iSCSI target for the whole cluster. Give `--portal` once for
each address the target listens on (`ADDRESS:PORT` when the port is not
3260). Every node logs in to it by each portal, now and after each
restart. `--iqn` names the target when the first portal offers more than
one. With CHAP: `--chap-user U --chap-secret-file FILE`, where the first
line of the file is the secret (`-` reads it from standard input). The
secret is kept in the cluster's record and no answer of the API carries
it.

    caimanos san luns
    caimanos san rescan

`san luns` lists every LUN any node sees, by its WWID, with the paths
each node has to it and whether every node sees it. `san rescan` has
every node rescan, after a LUN is given to it on the array or grown.

A node that has no `/etc/multipath.conf` is given a small one (names by
WWID; a LUN that lost every path fails after a minute) and multipath is
started. A file that is already there is never touched, and the one
Caimanos wrote is left in place afterwards.

The installer adds `open-iscsi`, `multipath-tools`, `sg3-utils` and
`lvm2`. A node installed by hand needs them.

`caimanos san target remove array-1` works only when nothing of the
target is in use, and not while a store is on one of its LUNs.

Fibre Channel LUNs are read the same way. That path has not been tried
on real hardware.

## Stores on a LUN

    caimanos store add lun --name array --wwid 36001405...

makes a store on a LUN that every node sees and none uses. Caimanos
makes an LVM volume group on it. A LUN that already holds something is
refused, unless `--erase` is given and the WWID typed again: that
destroys what the LUN holds.

On such a store every disk is a logical volume of its whole size:

    caimanos volume create data-2 --backend shared --store array --size 10G
    caimanos vm create db-1 --storage array ...

- A logical volume is active on one node only: where its machine runs,
  from just before it starts until a few seconds after it ends. Which
  node has it is in the cluster's record, and a second node is refused.
- The volume group is changed by one node at a time, under a lock in the
  cluster's record.
- A machine made on such a store has the disk it starts from copied into
  a logical volume block by block, so making it takes as long as writing
  the whole image to the LUN. Its cloud-init seed is in a second, small
  logical volume beside it.
- Such a machine is moved while it runs like any other: by hand, by
  balancing, and when its node is emptied. For the length of the move
  its logical volumes are active on both nodes, and only the node that
  has the machine writes.
- `caimanos volume space` counts what the logical volumes take, machines'
  disks included.

Not yet on a LUN: a machine there is not cloned, its disk is not grown,
a volume is not grown, and `caimanos vm disk add` gives it no disk of
its own. Make a volume on the store and attach it instead.

`caimanos store remove array` takes the volume group off the LUN when
the store holds nothing, and leaves the LUN with no key and no
reservation.

### Who may write to the LUN

Every node registers a key of its own on the LUN of each store, by every
path, with SCSI persistent reservations (`sg_persist`). Once every node
that uses the store has its key there, the LUN is reserved "write
exclusive, registrants only": only the cluster's nodes write to it.

- A machine that starts from a store on a LUN is given to another node
  when its node stops responding, or says it cannot use that store, after
  the same wait a node is given on a store of files. Only the leader
  decides this.
- The node that takes the machine first removes the other node's key
  from the LUN and sees it gone. Only then does it start the machine.
- A node that was put out kills everything it runs from that store, and
  registers again only once no machine is being taken from it.
- A node that cannot reach the LUN at all kills what it runs from it
  after that same wait, and starts again what stayed its own when the
  LUN is back.

Seen in the lab against the test target: a node whose paths to the LUN
were cut, every node losing the LUN at once, and a power cut. Not seen:
an array that keeps registrations across its own restart (the keys are
registered without asking for that), and Fibre Channel.

One case is different: a machine that starts from a store of files and
only has a *volume* on a LUN is not taken from a node that lost the LUN
and nothing else. Its node kills it and starts it again.

## Volumes

A volume is a disk that exists apart from any one machine.

    caimanos volume create data-1 --backend shared --size 20G     # on the store called shared
    caimanos volume create scratch --backend local --size 50G     # a file on one node
    caimanos volume create raw-1 --device /dev/vg0/data           # a block device of one node
    caimanos volume list
    caimanos volume attach data-1 --to web-1
    caimanos volume detach data-1
    caimanos volume delete data-1

- It is attached to a **stopped** machine, detached, and attached to
  another. It is deleted only when attached to nothing. A device is
  entered and forgotten, never made or deleted.
- The guest finds it by its id: `/dev/disk/by-id/virtio-vol-1a2b3c4d`.
- `--node` says which node a local or device volume is on. `--store`
  says which store a shared one is kept on.
- A machine whose disk is on a store takes only shared volumes, so that
  it keeps moving and being recovered.
- The disks given with `caimanos vm disk add` (up to eight per machine)
  are volumes too. They go with the machine when it is deleted; a volume
  made apart is detached and kept.
- The disk a machine starts from stays the machine's.

### Space

    caimanos volume space

Disk is counted by what was **promised** of it, in each place: every
node's own disk and every store. Promised is the size of every file
volume and of the disk every machine starts from. Making a volume,
giving a machine a disk and making a machine are refused when they would
promise more than the place holds. `caimanos drs set --disk-pct 150`
lets more be promised than there is (100 by default).

Not counted: devices of a node, and images, suspended machines and logs,
which take room all the same.

## What is not here yet

- Replicated stores in the Havana console.
- Adding a disk or a volume to a running machine.
- Growing a volume.
- For replicated stores, what the section below lists as not yet.

## Replicated stores: the nodes' own disks

A replicated store needs no server and no SAN. Each node that takes part
gives it one whole disk, and each volume of the store is kept on two or
three nodes at once, so it stays whole when one of them is lost.

    caimanos store add replicated --name own
    caimanos store pool add own --node node-1 --device /dev/sdb
    caimanos store pool add own --node node-2 --device /dev/sdb
    caimanos store show own
    caimanos volume create data --backend replicated --store own --size 10G
    caimanos volume show data
    caimanos volume attach data --to my-machine

What it rests on. Each volume is a DRBD 9 resource of its own, on a thin
logical volume of each node that keeps a copy (volume group
`caimanr-<store id>`), with its DRBD metadata on a small logical volume
beside it. The cluster's record says which nodes have each volume and
gives it its device (`/dev/drbd1000` and up) and its port (TCP 7900 and
up, between the nodes of the volume: it must be open between them).
Every node of a volume keeps it up at all times, whether or not a machine
uses it, so that the copies stay the same.

What a node needs. The DRBD 9 kernel module (9.x; the one in the Linux
tree is 8.4 and will not do) and `drbd-utils`. `caimanos store show`
tells, node by node, which DRBD it has or why it cannot take part.
Caimanos turns off the usage count the DRBD tools would otherwise send to
their maker.

Rules it keeps.

- Two copies and a third node with no copy that breaks the tie, or three
  copies with `--copies 3`. A cluster of two nodes cannot have one.
- Only the side that sees most of a volume's nodes may write to it. A
  node cut off from the others gets an error on its writes instead of
  going on alone.
- A write is answered when every copy within reach has it on its disk,
  flushed. This is always so; there is no setting to relax it.
- No overselling: a node's disk is promised no more than it holds. The
  copies are thin underneath, so what is not written takes no room.
- A copy that was away catches up by itself with what changed.

Machines on a replicated store.

    caimanos vm create web --storage own --image debian-12.img --firmware
    caimanos vm show web
    caimanos vm stop web --wait 120
    caimanos vm move web --to node-2

The machine's own disk is a volume of the store, named after the machine,
with a copy on the node it is made on: that node must have given the
store a disk. Its seed is kept on a second, small volume on the same
nodes. On each of those nodes the disk goes by
`/dev/caiman-repl/<store id>/<machine id>`. `caimanos vm show` tells
where the copies are and how each stands.

- The machine runs only on a node that keeps a copy of all it has: not
  on the node that only breaks the tie, though DRBD would allow it.
- It is moved, running or stopped, to another node with a copy
  (`caimanos vm move web --to node-2`). With two copies there is one
  such node; with three, two.
- A replicated volume is attached to it only when its copies are on the
  same nodes as the machine's disk; a volume of the shared store is
  attached as to any machine.
- Snapshots, clones, backups, more disks made by size and sending it to
  another cluster are refused for now.

Moving it while it runs.

While a running machine is moved its disk is open on two nodes at once
for a moment: on the node it leaves, which still writes, and on the node
it goes to, whose monitor has opened it and waits. DRBD refuses that
unless told, so Caimanos tells it (`allow-two-primaries`) for that
machine's volumes, between those two nodes, for the move alone, and
tells it otherwise when the move is over, however it ended. Only one of
the two ever writes: the monitor that waits runs nothing until the other
has stopped.

- The move begins only if both nodes are joined for each volume, the
  node the machine is on sees most of the volume's nodes and both copies
  are up to date. Otherwise it is refused with the reason and the
  machine goes on where it is.
- A node whose API was stopped in the middle of a move finds, when it
  runs again, what it left open to two nodes and closes it. A connection
  on which both ends still have the volume open is in a move and is left
  alone.
- If the two nodes are cut from each other during the move, what is said
  below of a lost node holds: the one left without most of the volume's
  nodes can no longer write and kills the machine.
- Emptying a node (`caimanos node drain`) takes its running machines to
  the other node with a copy, if they fit there; those that do not stay,
  and the drain says which and why. Before it begins it says how many
  replicated volumes the node leaves with one copy while it is away, and
  how many with nobody to break a tie. No copy is moved to another node.
- Balancing moves these machines too, only between the nodes with a
  copy: with two copies each has one other place to go.
- In a cluster with no shared store, which node is there to take a
  machine is told by DRBD: a node this one is joined to for some volume.

When a node is lost.

A replicated store has no beats: what tells who is there is DRBD, volume
by volume. Each node looks at its volumes every two seconds.

- A node that stops seeing most of the nodes of a machine's disk kills
  that machine within a few seconds. DRBD refuses its writes from the
  first moment, whatever the node does; the machine is killed so that it
  starts whole, and not with a disk that answers errors. The kernel
  watchdog covers a node whose API cannot do it.
- When the node sees them again, and nobody took the machine, it starts
  it again itself, after a short wait.
- A node that does not respond to the leader for as long as a node is
  given anywhere (45 s as the cluster comes, `caimanos cluster timing`)
  has its machines given to another node, but only to one that keeps a
  copy of the disk, says itself that it sees most of the disk's nodes,
  has its copy up to date and is no longer joined to the lost node. If no
  node can say all that, the machine waits and an event says why. A node
  that only stopped answering the leader, with its copies still joined,
  keeps its machines.
- The node that was lost joins the others again by itself when it is
  back, and its copy is brought up to date from the one that went on. If
  DRBD refuses to join two copies for a minute and a half, as it does
  when both were written to while apart, an event says so and nothing is
  done alone: a person decides which copy is kept (on the node whose
  copy is to be thrown away, `drbdadm secondary caiman-<volume id>` and
  `drbdadm connect --discard-my-data caiman-<volume id>`).
- A volume with a single copy up to date for a minute is told in an
  event, and again when it has more than one.
- A node gives another up 2 to 3 s after it goes silent (DRBD's
  `timeout 20; ping-int 3; ping-timeout 10; connect-int 5`); writes to a
  volume wait that long when one of its copies vanishes.

A DRBD command that never returns. Seen once in the lab: on the node
that only broke the tie, `drbdsetup down` of a deleted machine's volume
stayed inside the kernel for good, where it cannot be killed. Caimanos
gives DRBD one command at a time on a node, so that its own commands do
not meet, and if one is ever held like that an event says so and the
node asks nothing more of DRBD until it is restarted: machines running
there go on running, but the node no longer looks after replicated
volumes nor takes machines. Move them and restart the node. The cause
inside DRBD is not known.

What is not done yet.

- A replicated volume that is not a machine's own disk is attached to a
  machine whose own disk is on its node, or to one on the same
  replicated nodes.
- No carrying of a running machine to the node that only breaks the
  tie or to another cluster, no snapshots, clones or backups of these
  volumes, no moving a copy to another node, nothing in the console.
