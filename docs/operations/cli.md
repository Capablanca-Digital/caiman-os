# The command line

`caimanos` does from a terminal what the Havana console does from a
browser. It is a client of the API and nothing else, so it works the same
on a node, on your own computer, or inside another program that manages
the cluster from outside. The same program is also installed under the
short name `caiman`.

Contents: [where to connect](#where-to-connect) ·
[getting the program](#getting-the-program) ·
[first steps](#first-steps) · [machines](#machines) ·
[cluster and nodes](#cluster-and-nodes) · [networks](#networks) ·
[events](#events) · [logging in and profiles](#logging-in-and-profiles) ·
[for other programs](#for-other-programs) ·
[when it does not work](#when-it-does-not-work)

## Where to connect

The command line talks to the API of a node. Every node runs it.

| | |
|---|---|
| Port | **8765**, TCP |
| Address | `http://<node or cluster address>:8765` |
| Protocol | HTTP. Not HTTPS yet: see the warning below |

Which address to give depends on where you are:

**On a node itself.** Give nothing. With no address the program talks to
`http://127.0.0.1:8765`, the node it is running on. Run as root, it is let
in as administrator without a password: the node gives that session at a
socket only root may open, `/run/caiman/api.sock`, and nowhere else. Any
other account of the node signs in like everyone (`caimanos auth login`),
or carries a token in `CAIMANOS_TOKEN`, and gets the role it has. A script
that used to ask `POST http://localhost:8765/auth/bootstrap` for a session
now asks the socket, as root:
`curl -s --unix-socket /run/caiman/api.sock -X POST http://localhost/auth/bootstrap`.

**From another machine, to a cluster.** Use the cluster's own address if
it has one (`caimanos cluster address show` on any node says). That
address follows the node that leads the cluster, so it goes on answering
when a node is down. Without one, the address of any member works: every
node shows the whole cluster and passes a request on to the node that has
to carry it out. The only difference is that a node that is down does not
answer.

**From another machine, to a single node.** Its address.

Port **8766** is not for the command line. It is where the members of a
cluster talk to each other, with certificates, and it refuses everyone
else.

> **The connection is not encrypted.** The API speaks plain HTTP on 8765,
> so the password at `auth login` and the token on every command cross the
> network as they are. Until the API has HTTPS, use the command line from
> another machine only over a network you trust, or through an SSH tunnel:
>
>     ssh -N -L 8765:127.0.0.1:8765 root@a-node &
>     caimanos --api http://127.0.0.1:8765 vm list
>
> Through this tunnel the API sees the request arrive from the node
> itself, so there is nothing to log in to: you are let in as on the node.
> Being able to SSH to a node is being an administrator of the cluster.

What must be open between your machine and the nodes: TCP 8765, and
nothing else.

## Getting the program

It is one file with no dependencies. Build it from the repository:

    cargo build --release -p caiman
    install -m 755 target/release/caimanos /usr/local/bin/caimanos
    ln -sf caimanos /usr/local/bin/caiman

To copy the same file to machines with other Linux distributions, build it
static:

    rustup target add x86_64-unknown-linux-musl
    cargo build --release --target x86_64-unknown-linux-musl -p caiman

It is not on the installer ISO yet.

## First steps

On a node:

    caimanos ping
    caimanos cluster status
    caimanos vm list

From your own computer:

    caimanos config set http://10.0.0.250:8765 --name prod
    caimanos config use prod
    caimanos auth login
    caimanos vm list

`config set` saves which API a profile talks to. `auth login` asks for the
administrator password (the user is `admin` unless `--username` says
otherwise) and saves the token in that profile. After that, commands need
neither.

Every command and every group of commands has `--help`:

    caimanos --help
    caimanos vm --help
    caimanos vm create --help

## Machines

A machine is named by its id (`vm-c5d33c27`) or by its name (`web-1`). If
two machines have the same name, the command lists their ids and does
nothing.

    caimanos vm list

     ID           NAME          STATUS  NODE    IP            CPUS  MEMORY MIB  NETWORK  STORAGE
     vm-524ce1ca  compartida-1  ACTIVE  nodo-3  10.101.0.4    1     1024        -        shared
     vm-af06d7d0  web-1         ACTIVE  nodo-3  10.100.0.201  1     1024        lab      shared
     vm-c5d33c27  prueba-1      ACTIVE  nodo-1  10.101.0.2    1     1024        -        -

    caimanos vm show web-1

**Create.** Only the name is required; what is not said is left to the
API's defaults.

    caimanos vm create web-2 \
        --cpus 2 --memory 4G \
        --image debian-12.img --firmware \
        --ssh-key ~/.ssh/id_ed25519.pub

| Option | |
|---|---|
| `--cpus N` | Default 1 |
| `--memory SIZE` | `1024` (MiB), `512M`, `4G`. Default 1024 |
| `--image FILE` | The base image, by its file name: one on the shared store (`caimanos image list`), or in the node's own image store (`/var/lib/caiman/base-images`) |
| `--firmware` | Boot through UEFI from the image's own disk. What a cloud image such as Debian's needs |
| `--disk GIB` | Grow the disk to this size |
| `--network NAME` | A named network of the site. Without it, the internal network |
| `--ip ADDRESS` | A fixed address on that network |
| `--node NODE` | The node to make it on. Without it, the one that is asked |
| `--storage shared\|local` | Where the disk goes. Only machines on the shared store are recovered when their node dies |
| `--ssh-key KEY\|FILE` | A public key allowed in as root. May be repeated |
| `--root-password-file FILE` | A file holding the root password. There is no option to give it on the command line, where others on the machine could read it |
| `--nested` | Let the machine run virtual machines of its own |
| `--display` | Give the machine a screen (see [A machine's screen](#a-machines-screen)). Needs `--firmware` |
| `--clock utc\|ZONE` | What the clock on the machine's board shows: `utc` (the usual, what Linux expects) or a time zone such as `Europe/Madrid`, whose wall clock it then shows, summer and winter (what Windows expects). `vm set --clock` changes it on a stopped machine. Either way, the time the system sets the clock to is kept for its next start |
| `--disk-bus`, `--net-model` | `nvme` and `e1000` in place of virtio, for guests without virtio drivers. Need `--firmware` |

**Where a new machine goes.** With `--node`, there. Without it, in a
cluster, on the node that is left with most room once it has the
machine, counting the memory and processors every running machine was
given. That needs the machine's disk to go to the shared store and its
image to be there too, so that any node can make it:

    caimanos image list                       # what is shared, and what only this node has
    caimanos image share debian-12.img        # copy one of this node's to the shared store

A machine made from an image only one node has is made on that node,
and its history says so. If it fits on no node the command says what
each node has left; `--node` makes it there all the same.


**Start, stop, delete.**

    caimanos vm stop web-2          # asks its system to shut down; --wait 60 waits for it
    caimanos vm start web-2
    caimanos vm start web-2 --force # an administrator: even past the cluster's limits
    caimanos vm reboot web-2        # asks it to shut down and starts it again
    caimanos vm kill web-2          # at once, as pulling the plug
    caimanos vm reset web-2         # at once, and started again
    caimanos vm pause web-2         # held in memory where it is
    caimanos vm continue web-2
    caimanos vm suspend web-2       # to disk as it is; start goes on from there
    caimanos vm delete web-2        # the machine and its disk

`stop` presses the machine's power button: its system shuts down in its own
time, and the machine is stopped when it has. A system that is still
starting, or that ignores the button, stays running; `kill` ends it. A
paused machine is only in memory: it is lost if its node is.

**Change and copy a stopped machine.**

    caimanos vm set web-2 --cpus 4 --memory 8G
    caimanos vm set web-2 --name web-front   # what Caimanos calls it; its own system keeps its host name
    caimanos vm set win-1 --net-model e1000 --disk-bus nvme   # only for a machine that starts from its own disk
    caimanos vm set web-2 --ip 10.100.0.50   # another address on the network it is on
    caimanos vm set web-2 --network lab --ip 10.9.0.7   # another network; "default" is the internal one
    caimanos vm clone web-2 --name web-3     # a copy of every disk of it, same node and store
    caimanos vm clone web-2 --name web-4 --snapshot before-upgrade   # of what a snapshot holds; web-2 may be running

A system that lacks the driver for the new card starts with no network,
and one that lacks the driver for the new disk bus does not start: the
cloud images of Linux, for one, often carry no e1000. Setting it back to
`virtio` undoes it.

The new address is claimed in the cluster's record before the old one is
let go. Another network without `--ip` takes what that network gives: an
address of the cluster's range on the internal network, an address of
its range on an internal network with a name, the site's DHCP on a
network of the site. A machine that starts from the Caimanos kernel is told
its address at its next start. One that starts from its own disk reads it
from its seed, and cloud-init reads a seed's network once for each
instance. So the first change of network or address makes the machine a
new instance: at its next start its system is set up again, with new SSH
host keys (whoever connected to it before is warned that they changed)
and the root password, the authorized keys and the host name it was made
with, whatever was changed inside it since. Its disks and what is on
them are not touched. From then on its seed asks for the network at
every start, as the seed of every machine made from this version does,
and later changes only change its network.

**A machine that cannot start is not made.** Without `--firmware` a
machine starts from the kernel and the initrd in
`/var/lib/caiman/kernels` on its node: where they are missing, creating
it is refused and says which file is missing. A base image that cannot
be copied fails the creation instead of leaving the machine on a disk
shared with others. And a machine whose monitor stops within two
seconds of being started is not listed as created: the creation fails
with the monitor's last lines, and nothing of the machine is left.

The clone starts as any new machine does, with a new address and a new
identity for cloud-init. With `--snapshot` it is made of the disks a
snapshot of the machine holds, with the processors and memory size of
then, and the machine may be running meanwhile; the memory a snapshot
holds is not used, since the clone is another machine on the network.

**Snapshots.**

    caimanos vm snapshot take web-2 --name before-upgrade --description "1.4 to 1.5"
    caimanos vm snapshot take web-2 --name mid-migration --memory   # running, with what it has in memory
    caimanos vm snapshot list web-2
    caimanos vm snapshot revert web-2 before-upgrade   # what its disks hold now is lost
    caimanos vm snapshot revert web-2 mid-migration --disks-only
    caimanos vm snapshot delete web-2 before-upgrade

A snapshot keeps every disk of the machine as it is at that moment, and
its processors and memory size. Going back to a snapshot needs the
machine stopped, does not use the snapshot up, and leaves the others as
they are.

Disks stay plain raw files, and a snapshot is a copy of each, beside the
machine's first disk. On a file system that shares blocks between files
(XFS made with reflink, btrfs, or NFS 4.2 in front of one of them) it
is made at once and takes only what changes afterwards: the list says
`shared blocks`. On ext4 it is a whole copy of each disk, takes as long
as that takes and as much room as the disks hold: the list says `whole`.

A stopped machine can be taken anywhere. A running one only where blocks
are shared: it is stopped for the moment that takes and goes on, and
what is kept is what a power cut at that moment would have left on its
disks. Elsewhere it is refused, and nothing is done to the machine.

With `--memory` the snapshot also keeps what the running machine has in
memory. The machine is stopped while that is written, which grows with
its memory. Going back to it leaves the machine suspended at that
moment: `caimanos vm start` goes on from there, with the clock moved to
now and the connections it had open gone. `--disks-only` goes back to
its disks alone, and the machine starts afresh from them. Memory is put
back only into a machine built as it was then: the same network, card
and kind of disk.

A store on a LUN has no files and shares no blocks. A snapshot of a
machine whose disks are there is a whole copy of each disk, in a new
logical volume of the same size on the same store, taken with the
machine stopped; the list of them is kept by the cluster. It is refused
when the store has no room for the copies. Going back copies each disk
again before the machine's own is replaced, so it needs room for one
more copy while it lasts.

Not yet: a machine with a block device of the node as a disk, or with
disks on a LUN and disks that are files; a running machine on a LUN,
or one that may run virtual machines of its own; a clone from a snapshot
kept on a LUN.
A disk taken away from the machine after a snapshot cannot be put back
by it, and going back to that snapshot is refused. Deleting a machine
deletes its snapshots.

**More network cards for a stopped machine.**

    caimanos vm nic list web-2
    caimanos vm nic add web-2 --network v20                  # asks that network's DHCP
    caimanos vm nic add web-2 --network lab --ip 10.100.0.210
    caimanos vm nic set web-2 0 --limit-in 200M --limit-out 50M   # running or stopped; none takes it away
    caimanos vm nic capture web-2 0 --seconds 30 --port 443       # a pcap file for Wireshark; administrators
    caimanos vm nic mirror web-2 0 --to ids-1 --to-card 1         # copy all it carries to an analyzer on the same node; --off stops
    caimanos vm nic add fw-1 --trunk --networks v20,v30 --native lab   # one card carrying several networks with their VLAN tags; administrators
    caimanos vm nic remove web-2 2                           # by its number in the list
    caimanos vm create fw-1 --firmware default --network default --network lab --network v20

A machine has up to eight network cards. Its first one is the one it
always had, on the internal network or on a network of the site; each
card more goes on a network with a name, of the site or internal, one
card on each network, and
only a machine that starts from its own disk (`--firmware`) takes them.
The machine's way out and its name servers stay the first card's: the
others are given their address and nothing else. A card keeps its
number, its hardware address and its place in the machine when another
is taken away. Cards are given and taken away with the machine stopped;
its system learns of the change at its next start, from its seed.
A machine goes only to a node that every one of its networks reaches:
a move there is refused naming the card and the network, and the
machine is not recovered there. The rules between machines hold for
each of its cards. A card on an internal network with a name always
has an address of its range. Not yet: a card more on the machines' own
network (`default`), a
machine with several cards sent to another cluster (take them away
first), and a clone of one, which is made with the first card only.

**More disks for a stopped machine.**

    caimanos vm disk list web-2
    caimanos vm disk add web-2 --size 20G            # a new empty disk
    caimanos vm disk add db-1 --device /dev/vg0/db1  # a block device of its node
    caimanos vm disk remove web-2 disk-1

A machine has up to eight disks. A disk made with `--size` is a file
beside the machine's first disk, on the node or on the shared store,
wherever the machine is, and it is deleted when it is taken away or the
machine is deleted. A device is something you made on the node, an LVM
volume for instance: it is never created or deleted for you, it must
not be in use on the node, and only a machine whose first disk is on
the node takes one, because the machine cannot leave the node after.

Inside the guest each added disk is found by its name, whatever order
the system lists them in: `/dev/disk/by-id/virtio-disk-1`.

`--cache direct` reads and writes past the node's memory, `--cache
host` through it. A device is direct and a file goes through the cache
unless you say otherwise. Through the cache, what the guest has written
and not yet asked to be put on disk is in the node's memory.

A clone copies every disk of the machine. The copies of its other disks
are the clone's own and are deleted with it, also where the original's
was a volume made apart; that volume is not touched. A machine with a
device of the node as a disk, or one on a LUN with more than one disk,
cannot be cloned yet.

`kill` and `delete` ask you to type the machine's name. `--yes` skips the
question.

**Move** a machine whose disk is on the shared store to another node:

    caimanos vm move web-1 --to nodo-2

A stopped machine arrives stopped. A running one keeps running: its
memory is copied to the other node while it works, then what changed
meanwhile, and it is stopped only for the last of it, a fraction of a
second. Its programs, its address and its open connections go with it.
The command says how long it was stopped and how long the move took.

    caimanos vm move web-1 --to nodo-2 --downtime 500   # may stop for up to 500 ms
    caimanos vm move web-1 --to nodo-2 --allow-stop     # finish whatever it takes
    caimanos vm move web-1 --to nodo-2 --timing         # say where the stop went
    caimanos vm move web-1 --to nodo-2 --verify         # compare every page on arrival
    caimanos vm move web-1 --to nodo-2 --no-compress    # send its memory as it is

In the lab the stop is some tens of milliseconds, well under the 300 ms
allowed by default: rounds go on while they keep making what is left
smaller, and the limit is only what must not be passed.

The machine's memory travels straight between the two nodes' monitors,
on a TCP port the receiving node picks for that move alone, sealed with a
key of its own. If a firewall between the nodes lets only the cluster's
ports through, the move still works, through the APIs and slower;
`--timing` says which way it went.

Memory is packed on its way (lz4) wherever that makes it smaller, which
takes one processor of the node the machine is on while it is copied.
What does not pack, such as data that is already compressed or
encrypted, goes as it is. `--no-compress` turns the packing off.

If the command ends with an error because the node it was talking to
stopped answering in the middle, look at `caimanos vm list` a few seconds
later. The machine is running on one node or the other, and the record
is put right by itself.

A machine that writes to memory faster than it can be sent never gets to
"little enough left". The move is then given up and the machine goes on
where it was, with a message saying how long a stop it would have taken;
`--allow-stop` finishes anyway. `--with-stop` moves it the older way:
suspended, sent and resumed, stopped for some seconds.

Before anything is touched the two nodes are compared: same processor,
enough free memory on the other, same version, and clocks within two
seconds of each other. If one of these fails the command says which and
the machine is left alone. If the move fails later, the machine goes on
where it was.

**Empty a node** before updating it or switching it off:

    caimanos node drain nodo-2             # move its machines away, and wait
    caimanos node drain nodo-2 --status    # how it stands
    caimanos node drain nodo-2 --stop      # move nothing more
    caimanos node resume nodo-2            # back in service

Its machines on the shared store go to the other nodes while they run,
one after another, each to the node left with most room. Machines that
are off change hands at once. From the first moment nothing new is put
on the node: not a machine that is made, not one of a node that is lost.

What cannot go stays, and the command says which and why: a machine
whose disk is on the node, one suspended to the node's disk, one that
fits on no other node. The emptying runs on the node itself and goes on
if the command is interrupted. If that node's API is restarted in the
middle, the node stays out and the emptying does not go on by itself:
ask again.

An emptied node stays out, through restarts, until it is resumed.
Resuming brings no machine back.

**Restart or switch off a node**, once it is emptied:

    caimanos node restart nodo-2           # asks for the node's name, or --yes
    caimanos node shutdown nodo-2

The node asks the machines still on it to shut down, gives them two
minutes and ends those that have not, gives up the lead, and asks its
system to restart or power off. Those machines are still wanted running:
the node starts them when it is back. It comes back out of service; resume
it. Meanwhile the other nodes show it as restarting or switched off by an
administrator, and take none of its machines.

It is refused for a node that is in service, and when the members left
answering would not be a majority: `--force` goes ahead all the same, and
until the node is back nothing in the cluster can be changed. A node that
is off is switched on at the machine itself; Caimanos cannot.

**Take a lost node out of the cluster**, for good:

    caimanos node remove nodo-2
    caimanos node remove nodo-2 --forget-machines

Only a member that does not answer, and only if those left are a majority
among themselves. While the record has machines of that node it is
refused. `--forget-machines` takes out of the record those whose disk was
on the node, which are gone with it; a machine on the shared store is
never forgotten this way: move or delete it first. To come back, that
machine joins again as a new node.

**Even the nodes out.**

    caimanos drs status          # how full each node is, and what is advised
    caimanos drs apply           # make the first move advised
    caimanos drs apply --all     # go on until the nodes are close enough

A node counts as full by the memory and processors its running machines
were given. When the fullest and the emptiest are too far apart, the
moves that would bring them closer are advised, in order: always out of
the fullest node, each the one that helps most. Only machines on the
shared store that are running are moved, and each keeps running while it
does.

Two things are set, apart from each other. Who makes the moves:

    caimanos drs set --mode recommend    # you, from what is advised (as it comes)
    caimanos drs set --mode auto         # the cluster itself
    caimanos drs set --mode off          # nobody; nothing is advised

And how hard the nodes are kept even:

| `--level` | Moves when nodes are more than | Each move must bring them closer by | By itself: after it has lasted | By itself: at most |
|---|---|---|---|---|
| `low` | 40 % of a node apart | 10 % | 15 minutes | 2 moves an hour |
| `medium` (as it comes) | 20 % | 5 % | 5 minutes | 6 moves an hour |
| `high` | 10 % | 3 % | 1 minute | 20 moves an hour |

In `auto` it is the member that leads the cluster that moves, one
machine at a time, with half a minute between two moves. A machine
whose move fails is left alone for an hour, and `drs status` says which
and why. The moves of the last hour are in the cluster's record, so the
count holds whoever leads; a member that has just taken the lead waits
again for the imbalance to have lasted before it moves.

How full any node may be made, whoever places the machine:

    caimanos drs set --memory-pct 120 --vcpus-per-core 6

100 never promises more memory than a node has for machines, which is
what it has less a sixteenth it keeps.

**Rules of where a machine may be.**

    caimanos vm set db-1 --apart db       # not on a node with another machine of the group "db"
    caimanos vm set db-2 --apart db
    caimanos vm set big-1 --nodes nodo-1,nodo-2
    caimanos vm set db-1 --apart none --nodes any     # no rules

A rule moves nothing when it is set. It is kept to from then on: when
the machine's node is lost or emptied, and in what is advised. After a
node is lost, a machine that could only start beside one of its group
starts there all the same: running comes first.

**See what it is doing.**

    caimanos vm log web-1 -n 50     # the last 50 lines of its console
    caimanos vm history web-1       # what has happened to it

### A machine's screen

A machine that starts from its own disk can have a screen: a plain
graphics card, with no acceleration, that its firmware and its system draw
on. It is what a system that says nothing on its serial port needs, Windows
above all: Windows has no driver for the card and needs none, it goes on
drawing on the screen the firmware made, at 1280 x 800.

```
caimanos vm create win --firmware --display ...   # made with one
caimanos vm set win --display on                  # given one, stopped
caimanos vm screenshot win                        # what is on it, in win.png
caimanos vm screenshot win -f /tmp/now.png
```

`vm screenshot` is for administrators and operators, as the serial console
is. A machine without a screen is exactly what it was.

With the screen come a keyboard and a mouse, the plain ones every system
has a driver for (PS/2). From the command line:

```
caimanos vm key win ctrl+alt+delete          # keys held together
caimanos vm key win tab tab enter            # one after another
caimanos vm type win 'Passw0rd!' --enter     # a text, and Enter
caimanos vm mouse win --move 200,-100        # right and up
caimanos vm mouse win --click left
caimanos vm mouse win --wheel 3              # three notches down
```

`vm type` presses the keys a keyboard with the US layout has for each
character: the machine reads keys, not letters, so a system set to another
layout reads some signs as others. What is typed is kept nowhere: the audit
says who typed on which machine, not what. The mouse only knows how far it
moved, not where the pointer is, and a system speeds a fast pointer up:
look with `vm screenshot` where it ended.

The screen is in Havana too, in the machine's Console tab: live, with the
keyboard and the mouse (see the manual).

What is not there yet:

- The firmware does not read the keyboard: its own menus, before the
  system starts, cannot be used.
- A machine with a screen is saved whole, and so is one with an NVMe disk
  or an e1000 card, which is what a Windows without other drivers uses: it
  takes snapshots while it runs, with its memory too, and is moved while
  it runs. A monitor from before this cannot receive such a machine: stop
  and start the machines of a node once after updating it. A backup of
  such a machine is still taken with it shut down.
- The node's firmware (`/var/lib/caiman/firmware/CAIMAN-UEFI.fd`) must be
  one built with the video driver (`firmware/build-cloudhv.sh` since this
  was added). With an older one the machine starts as before and its
  screen stays off.

## Cluster and nodes

    caimanos cluster status

    3 members, all answering.
     ID                NAME    ADDRESS                  LEADER  VOTES  RESPONDING  MAINTENANCE  STORE SILENT SECS
     3977237025378269  nodo-2  http://10.100.0.44:8765  no      yes    yes         no           2
     3977267601303407  nodo-3  http://10.100.0.45:8765  no      yes    yes         no           2
     3977339700464495  nodo-1  http://10.100.0.43:8765  yes     yes    yes         no           2

    caimanos node list
    caimanos node show nodo-2

**The network cards of the nodes.**

    caimanos node network            # every node
    caimanos node network nodo-2     # one

     NODE    LINK   KIND    STATE    SPEED    MTU   IN     ADDRESS         NOTES
     nodo-2  eno1   card    up       10 Gb/s  1500  vmbr0  -               -
     nodo-2  eno2   card    no link  -        1500  -      -               -
     nodo-2  vmbr0  bridge  up       -        1500  -      10.100.0.44/24  the machines' bridge, tells VLANs apart; way out via 10.100.0.1

One line for each card, bond and bridge of a node: `up`, `no link` (set
up, with nothing answering at the other end of the cable) or `down`, the
speed where the card says it, the bond or bridge it is in, and the node's
addresses. The notes say which bridge the machines of the site's
networks are put on and through which link the node goes out. The
machines' own taps and the internal network between nodes are left out.
Each node tells the others what it has; a node that is not responding is
shown as it said last, with when. It only looks: nothing is changed
(`GET /api/nodes/network`).

**Making a node's bridge.** On a node installed without the bridge the
machines of the site's networks hang from:

    caimanos node bridge plan nodo-4            # the orders and the file, nothing touched
    caimanos node bridge plan nodo-4 --card eno2
    caimanos node bridge make nodo-4            # do it, and wait to see it kept or undone
    caimanos node bridge show nodo-4            # what became of the last change
    caimanos node bridge keep nodo-4            # only on a node that is alone
    caimanos node bridge back nodo-4            # undo it now

`make` moves the node's address from the card to the bridge under a guard
that undoes everything after 60 seconds unless the node hears a majority
of the members by then (a node that is alone waits for `keep`). It ends
with an error when the bridge was not kept. A node whose network is not
set up as the installer leaves it is not changed: `plan` says why. See
the networks guide, "Making the bridge from Caimanos" (`GET` and `POST
/api/nodes/NODE/bridge`, `POST /api/nodes/NODE/bridge/keep` and `/back`;
making, keeping and undoing are an administrator's).

**A second card and the size of the frames.** On a node that has its
bridge:

    caimanos node bond plan nodo-4 --card eno2                # nothing touched
    caimanos node bond make nodo-4 --card eno2 [--mode lacp]  # a bond of the two under the bridge
    caimanos node mtu plan nodo-4 9000
    caimanos node mtu make nodo-4 9000

Both are done under the guard of `node bridge make`, and `node bridge
show`, `keep` and `back` speak of whichever change is under way. See the
networks guide, "A second card: a bond under the bridge" and "The size of
the frames" (`GET` and `POST /api/nodes/NODE/bond` and `/mtu`).

**What was used, over time.** Each node keeps, on its own disk, how busy
its processors were and how much memory was in use, for itself and for each
machine that runs on it: a point every 20 seconds for the last hour, every
2 minutes for the last day, every 15 minutes for the last week and every
hour for thirty days. Each point is the average and the peak of its
stretch; a stretch with no reading (the node was off, the machine was
stopped) stays empty.

    caimanos node usage                     # this node, the last hour
    caimanos node usage nodo-2 --range day  # hour, day, week or month
    caimanos vm usage web-1 --range week
    caimanos vm usage web-1 -n 0            # every point, not the last 20
    caimanos vm usage web-1 --network       # what its cards carried, in megabits a second
    caimanos cluster usage --range month    # all the nodes added up
    caimanos node usage --range month -o json

Any node can be asked: it asks the node that keeps the readings. A machine
that has run on several nodes, because it was moved or restarted elsewhere,
has a piece on each, and they are shown as one. A node that does not answer
is named on a line that starts `NOT ANSWERING`: what it keeps is missing
from the answer until it is back, since nothing is copied between nodes.
For the cluster, processor is the share of all the processors of the nodes
that answered and memory is their sum; its peaks are the nodes' peaks added
up, which is the most it can have been.

Times are UTC. A machine's memory is what the node has given it, not what
is in use inside it. The files are under `/var/lib/caiman/history/`,
36,744 bytes each. When a machine is deleted every node drops its piece;
a node that was off then drops it once it is thirty-one days old.

**Make a cluster.** These three run on the node concerned, each with the
address the other nodes will reach it at:

    # on the first node
    caimanos cluster init --addr 10.0.0.1:8765

    # on a member, for each node that will join: good once, for an hour
    caimanos cluster token

    # on the node that joins
    caimanos cluster join --addr 10.0.0.2:8765 --token <the token>

**Who the cluster is.** Every cluster has an identifier, `cl-` and
sixteen digits, drawn once and never changed, and the name its
administrators give it: letters, digits, `.`, `_` and `-`, at most forty.
`cluster init` takes it with `--name`, or it is given later. A cluster
founded by an earlier version is given its identifier by its
leader, within seconds of running this one, and has no name until it is
given one. The label and the colour are what the console shows beside the
name, the same for everyone who opens it:

    caimanos cluster identity
    caimanos cluster name madrid
    caimanos cluster mark --label Production --colour red
    caimanos cluster mark --label "" --colour none

Anyone signed in reads them; only an administrator changes them.

What the internal networks carry between nodes can go encrypted, for the
whole cluster (see [networks.md](networks.md#encrypting-what-goes-between-nodes)):

    caimanos cluster encryption          # on or off, and each node's state
    caimanos cluster encryption on       # refused while a node cannot
    caimanos cluster encryption off

A node is `clear`, `changing`, `encrypted`, or `cannot` with the reason.
Machines notice nothing while it changes.

**Links with other clusters.** Two clusters are linked by an invitation:
an administrator of one asks for it and an administrator of the other
presents it. An invitation works once and for an hour. Each side says
what it lets the people of the other do here, `none`, `viewer`,
`operator` or `admin`, and changes it when it likes.

    caimanos link invite --grant viewer      # on one cluster: prints the invitation
    caimanos link add INVITATION --grant operator    # on the other
    caimanos link list
    caimanos link grant lisboa admin
    caimanos link refresh lisboa --at 10.0.0.5:8766   # after one of the two changed all its nodes
    caimanos link remove lisboa

`link refresh` mends a link when one cluster changed every node it had
while the other could not hear of it: neither knows the other's nodes
by their keys any more, and the one that changed sees the link as undone
on the other side. Say where a node of the other cluster listens at its
secure port now. That node is believed only if it signs with the key
the link was made with, and for the certificate it shows; this cluster
is believed there the same way. What each grants stays. Either side can
run it.

`link list` asks each linked cluster how it is at that moment: answering,
answering without a majority, not answering, or undone on the other
side. Either side undoes a link; the other sees it cut and nothing passes
between the two until they link again. Both clusters must have their
members talking over TLS (`cluster secure show`). Only an administrator
uses these, and a token made for a program cannot.

**Asking a linked cluster.** With `--cluster NAME` any command goes to a
linked cluster through the one you are signed in to:

    caimanos --cluster lisboa vm list
    caimanos --cluster lisboa vm stop web-1
    caimanos --cluster lisboa auth whoami

Your own cluster vouches for you with a pass it signs, good for five
minutes and for that cluster alone; no user, password or token is copied.
There you are `madrid/ana`, and its audit and events say so. What you may
do is the lesser of your role at home and what that cluster grants: an
operator at home is never an administrator there, and with a grant of
`none` nothing is answered. A token for a program goes through the same
way, with its own role.

Not through a link, whatever the roles: the users, tokens, sign-in
sources, passwords, join token and links of that cluster, which are
managed by signing in to it; the console of a machine; and a cluster
linked with that one but not with yours. `caimanos ping` and `auth login`
always speak to the cluster you connect to.

**This cluster and the linked ones together.**

    caimanos everywhere clusters
    caimanos everywhere vms
    caimanos everywhere nodes

The cluster you are signed in to asks every cluster linked with it at
once and answers with all of them, each row saying which cluster it is
of. A cluster is waited for four seconds. One that does not answer is
listed with what it last said and the time it said it, and the command
says so under the list; one that grants you nothing is named and nothing
of it is listed. These are asked of your own cluster: `--cluster` with
`everywhere` is refused.

**Sending a switched-off machine to a linked cluster.**

    caimanos vm send web-1 --to lisboa
    caimanos vm send web-1 --to lisboa --clone --name web-1-copy --new-address
    caimanos vm send web-1 --to lisboa --storage shared --network dmz

Asked of the cluster that has the machine, by an operator, of a cluster
that grants at least operator. Without `--clone` it is a move: the
machine keeps its identifier, its network card address and, unless
`--new-address` is given, its address, and it is deleted here once the
other cluster has it. With `--clone` the one here stays and what arrives
is a new machine. Either way it arrives switched off.

The other cluster is asked first whether it can have it (name, processors
and memory, room, network, address, firewall groups of the same names)
and nothing is sent if it cannot. The disks go over the link in pieces
of 4 MiB, each with its SHA-256; pieces that are all zeros are not sent.
The other cluster then reads every disk again, whole, and makes the
machine only if they match. The job shows in `caimanos backup running`
and `caimanos backup cancel JOB` calls it off; until it ends the machine
cannot be started or changed. If anything fails, the machine stays here
as it was and nothing is left there.

**The network must reach both clusters.** A machine that stays on the
network it is on (a move, switched off or running, without `--network`)
is sent only if that network is truly the same one in both clusters.
The node that receives it asks on that network, in its VLAN, for the
node that has it, with a frame of its own, and waits a few seconds for
the answer; nothing is sent if none comes, and the refusal says who did
answer. If the other cluster has no network of that name, the refusal
gives the command that names it there with the same VLAN, range and
gateway; the check is made when the machine is sent again. A machine
sent to another network (`--network`) is not checked: it does not need
the two clusters on one wire. `CAIMAN_REACH=off` on a node turns the
asking off.

**A copy of a machine that is running.**

    caimanos vm send web-1 --to lisboa --clone --live --name web-1-copy --new-address

The machine goes on running. Its disks are sent whole while it does,
and then, round after round, the pieces it wrote meanwhile: for each
round it is stopped for a moment, as for a backup, to take the note its
monitor keeps of what was written. When 32 pieces of 4 MiB or fewer are
left they are read with the machine standing still, and that moment is
what the copy is of: it starts there as a machine does after a power
cut. The command says how many rounds it took and for how long the
machine stood still for the last. A machine that writes faster than its
disks get there is given 8 rounds and then left as it was, with nothing
kept there. Rounds that, at the pace of the last one, would not get
there in the rounds that are left are not begun.

**Moving a machine that is running.**

    caimanos vm send web-1 --to lisboa --live

Only for a machine on a named network of the site that the other
cluster has too, with the same VLAN: it keeps its identifier, its
network card and its address, and what speaks to it must find it on the
same wire. `--network` and `--new-address` do not go with it.

Its disks are sent as for a copy, round after round. Then the other
cluster reads every disk again, whole, makes the machine and starts a
monitor that waits for it; the monitor it runs on stops it and hands its
memory and devices straight to that one, over a connection with a key
of this move alone; the pieces written since the last round cross and
are read again there one by one; and only then is it told to run there.
It is deleted here once it runs there. The command says how many rounds
it took and for how long the machine was stopped.

If anything fails before the word to run, the machine goes on here and
nothing is left there. If the word to run is sent and not answered,
nothing here can tell which side has it: it stays stopped here, never
running in both, and this cluster asks the other every few seconds. It
goes on here only once the other cluster says, from what its node has on
its own disk, that it does not run there and what was made is gone; an
event says that it waits and for what.

Refused: a machine that is running and sent without `--live`, or suspended, one with snapshots, one
with a disk on a LUN store or a device, a LUN store as the destination,
and `--cluster` together with `vm send`. Placement rules and backups do
not go with the machine.

**The cluster's address**, the one to connect to from outside:

    caimanos cluster address show
    caimanos cluster address set 10.0.0.250
    caimanos cluster address clear

**How fast a silent node is given up for lost** (`patient`, `normal`,
`fast`). A change takes effect when every member has confirmed it:

    caimanos cluster timing show
    caimanos cluster timing set fast

**The rest.**

    caimanos cluster storage        # the shared store, as this node sees it
    caimanos cluster network        # the machines' internal network between nodes
    caimanos cluster secure show    # whether members talk over TLS

See [cluster-ha.md](cluster-ha.md) for what these mean.

## Networks

The networks of the site that machines can be connected to. The internal
network needs no naming: it is there, and `cluster network` shows it.

    caimanos network list
    caimanos network create lab --cidr 10.100.0.0/24 --gateway 10.100.0.1
    caimanos network create v20 --vlan 20 --cidr 10.20.0.0/24
    caimanos network delete v20
    caimanos network check v20               # who answers on it, asked now from this node
    caimanos network create dev --internal                 # an internal network: Caimanos carries it
    caimanos network create big --internal --cidr 10.130.0.0/20
    caimanos network create vault --internal --no-way-out  # its machines reach each other and nothing else

With `--internal` the network is the cluster's own, not the site's: a
range of its own, kept apart from every other network, and the same on
whichever node a machine of it runs. `network list` says which kind each
is. See the networks guide.

Without `--cidr`, machines on the network take their address from the
site's DHCP. See [networks.md](networks.md).

## Rules between machines

What each machine may be reached by. A machine in no group is not
filtered; one in a group takes only what the rules of its groups allow.

    caimanos firewall group create db
    caimanos firewall rule add db --from web --proto tcp --ports 5432
    caimanos firewall rule add db --from 10.20.0.0/24 --proto icmp
    caimanos firewall vm db-1 --group db
    caimanos firewall vm db-1 --none        # out of every group
    caimanos firewall list                  # groups and their machines
    caimanos firewall rules [GROUP]
    caimanos firewall rule delete db r-2a8018b3
    caimanos firewall rule set db --file rules.txt   # all its rules at once
    caimanos firewall rule add web --to db --proto tcp --ports 5432   # let web open it
    caimanos firewall group limit-out web on   # web opens only what its rules let out
    caimanos firewall dropped web-1         # what was dropped for a machine
    caimanos firewall group delete db
    caimanos firewall status                # whether each node has them loaded

`--from` takes a group, a range, an address or `any`. Only an
administrator changes these. See [firewall.md](firewall.md).

## Events

What has happened in the cluster, oldest first.

    caimanos events                 # the last 50
    caimanos events -n 200
    caimanos events --vm web-1
    caimanos events --follow        # and go on showing them; Ctrl-C stops

## Audit

Who asked for what, and how it ended. The events tell what happened; the
audit is the other account: one line for every request that changes
something, for every sign-in and for every refusal, with who asked, with
which role, by which door, from which address, of which node, and whether
it was done, refused or failed, and why. Only an administrator reads it.

    caimanos audit list                          # the last 50, oldest first
    caimanos audit list -n 500 --since 24h
    caimanos audit list --who ana --outcome refused
    caimanos audit list --who token:pipeline --since 2026-12-01 --until 2026-12-08
    caimanos audit list --find "delete web-1"
    caimanos audit verify
    caimanos audit export --since 30d --out audit.csv
    caimanos audit export --format json --who ana

- **What is noted.** Every `POST`, `PUT`, `PATCH` and `DELETE` that someone
  with a session or a token made, however it ended. Every sign-in, and
  every wrong password. Everything refused for the role, a read too.
  Every console of a machine that was opened or asked for. A request that
  only reads, and is let, is not noted.
- **BY** is the door: `local` is the administrator's password, `node` is
  root on the node itself, `user` a user's own password, `source:NAME` a
  directory, `token` a program's token (its name is under WHO, as
  `token:NAME`). Root on a node asks for a session with every command: the
  audit notes that once every ten minutes, and each change root makes has
  its own line.
- **What is never kept**: what a request carried. No password, no secret,
  no passphrase, no token. Names only.
- **Where it is.** Each node keeps what was asked of it, in
  `/var/lib/caiman/audit/`, one file a month, readable by root alone. The
  list puts the nodes together and says which did not answer: what was
  asked of a node that is off is not in the list until it is back.
- **How long.** 365 days; a month is removed whole when it ended longer
  ago than that. `CAIMAN_AUDIT_DAYS` in the environment of `caiman-api`
  changes it, node by node.
- **`verify`.** Every line carries the SHA-256 of the line before it. Each
  node walks its own and says whether it holds; if not, the file and the
  line where it breaks, and the command ends with an error. This shows a
  line that was changed, or lines taken out of the middle. It does not
  show lines taken off the end, nor whole files removed, and root on the
  node can do both: keep a copy elsewhere if that matters to you.
- Requests of nobody known (no session, a wrong password) are noted up to
  60 a minute on each node; past that one line says the rest of the
  minute was not noted.
- `--since` and `--until` take a day (`2026-12-26`), a time
  (`2026-12-26T10:00:00Z`) or how long ago (`30m`, `24h`, `7d`).
- `export` writes every entry asked for, oldest first, as CSV or JSON, and
  ends with an error if a node did not answer.

## Logs

What the services of a node said, read without signing in to the node.
Only an administrator reads it.

    caimanos logs                          # the API of the node that is asked, last 100 lines
    caimanos logs --node nodo-2 -n 500
    caimanos logs --level warn --since 1h
    caimanos logs --find "heartbeat failed"
    caimanos logs --kernel --node nodo-3   # what that node's kernel said: KVM, disks, the network
    caimanos logs --vm web-1               # the monitor of a machine
    caimanos logs --node nodo-2 --follow   # and go on showing them; Ctrl-C stops

- Three things can be read: the API (`caiman-api`, from the node's
  journal), the kernel (`--kernel`, from the journal too) and the monitor
  of one machine (`--vm`). Each node reads its own; whichever node is
  asked passes the question on. A node that is off cannot be read.
- The monitor of a machine is read on the node that runs it, or ran it
  last. It starts a new file each time the machine starts, so what it
  said before the last start is not there. What the machine itself
  prints is its console: `caimanos vm log`.
- `--level` keeps that level and the ones above it. A line with no level
  of its own is kept: what a monitor says as it dies has none.
- How far back the API and the kernel go is what the node's journal
  keeps, which is the node's to set (`journald.conf`).
- With `-o json` the answer has a `cursor`; `after=CURSOR` on
  `GET /api/logs` gives only what came later.
- Not read here: the vault of backups, which runs on a machine that is
  not a node; its own journal is on that machine.

## Alerts

An alert is a rule that holds right now for one node, one machine or one
store: "the memory of nodo-2 has been above 90 % for ten minutes", "nodo-3
has not answered for two minutes", "the store shared is more than 85 %
used". A rule looks at the
whole of the time it names, not at one reading: the measure has to be
above the mark for that time (four readings in five at least), so a burst
raises nothing, however high, and the alert goes away by itself when the
average of that same time is back at the mark or under it. Each alert raised and each one over is also
an event.

    caimanos alert list                     # what holds now, the gravest first
    caimanos alert seen node-cpu/nodo-2     # someone has it in hand
    caimanos alert unseen node-cpu/nodo-2
    caimanos alert rule list
    caimanos alert rule add --on nodes --measure memory --above 85 --for 15m
    caimanos alert rule add --on vm:web-1 --measure cpu --above 95 --for 30m --level error
    caimanos alert rule add --on node:nodo-3 --measure silent --for 5m
    caimanos alert rule add --on store:fast --measure space --above 70
    caimanos alert rule add --on vm:db-1 --measure backup --above 1 --level error
    caimanos alert rule edit node-cpu --above 80 --for 5m
    caimanos alert rule disable node-memory-high
    caimanos alert rule enable node-memory-high
    caimanos alert rule delete a-57ae2a62

`--on` is `nodes`, `vms`, `stores`, `node:NAME`, `vm:NAME` or `store:NAME`;
`--measure` is `cpu`, `memory`, `silent`, `network`, `given`, `clock`, `unsynced`, `space` or `backup`; `--for` is from 1 to 59
minutes; `--level` is `warn` or `error`. These rules come with Caimanos:
`node-cpu` (processor of every node above 90 % for 10 minutes),
`node-memory` (memory above 90 % for 10 minutes), `node-memory-high`
(memory above 97 % for 5 minutes, level error), `node-silent` (a node that
has not answered for 2 minutes, level error), `node-network` (a node that
a network of the site has not reached for 3 minutes, level error; see
[Networks](networks.md#whether-a-network-truly-reaches-a-node)), `node-over-limit` (a node whose
machines were given more memory than the cluster's limit allows; see
[Placement](placement-drs.md#a-node-past-the-limit)), `node-clock` (a node whose clock is more than 1 second from the leader
for 2 minutes), `node-clock-high` (more than 2 seconds, level error: from
there on no machine is moved to or from it while running),
`node-clock-unsynced` (a node whose system says its clock has not been
kept by the network, NTP, for 10 minutes), `store-space` (a store more
than 85 % used), `store-space-high` (more than 95 % used, level error) and
`vm-backup` (a machine that a plan of backups covers, without a backup for
more than 2 days).
They can be changed and switched off, not removed.

`silent` and `network` are of nodes and have no mark: a node answers or it
does not, a network reaches it or it does not. A node
whose API was stopped on purpose (maintenance) raises nothing. `space` is
of stores and has no time: how full a store is does not come in bursts, so
it is judged as it is read, from what the store itself says is used, and
the alert is over one point under the mark, so that a store sitting at the
mark does not raise and clear all day. `backup` is of machines, and its
mark is a whole number of days: only the machines that a plan of backups
that is on covers are looked at, the leader looks every few minutes, any
backup of the machine counts, and one that has none yet is counted from
when its plan was made. A store of backups that cannot be read raises
nothing.

`alert seen` says someone has the alert in hand: `alert list` shows who,
it is noted as an event, and the alert no longer counts as waiting. It
holds all the same until what raised it is over, and one raised again later
is a new alert that nobody has seen.

There is no rule on the memory of a machine: what is measured is the
memory the node has handed it, not what its system uses, and an idle
machine already shows nearly all of it.

Each node judges itself and the machines that run on it, once a minute.
What a node cannot say of itself, and what belongs to no one node, the
leader judges: who is silent and how full the stores are. If the leader
changes, the new one takes the alerts as they stand. The rules and the
alerts are the same on every node. Rules are the administrator's to
change; an operator can mark an alert as seen; anyone who is in can list
them.

### Telling about alerts outside the console

An alert that is only in the console tells nobody at night. Give Caimanos
an address and it posts there, as JSON, each alert that is raised and each
one that is over: a Slack or Teams webhook, a pager, ntfy, a script of
your own.

    caimanos alert notice set https://hooks.example.com/services/T0/B0/abc
    caimanos alert notice set http://10.0.0.5:9000/alerts --header "Authorization: Bearer abc"
    caimanos alert notice test      # one notice that says it is a test, now
    caimanos alert notice show      # where, and how the last one went
    caimanos alert notice off       # stop telling, keep the address
    caimanos alert notice on
    caimanos alert notice remove

What is posted:

    {
      "state": "raised",                  // or "over", or "test"
      "text": "Alert on nodo-2: memory above 90 % for 10 min, now 94 %.",
      "id": "node-memory/nodo-2", "rule": "node-memory", "level": "warn",
      "kind": "node", "subject": "nodo-2", "name": "nodo-2",
      "measure": "memory", "above": 90.0, "forSecs": 600, "value": 94.1,
      "since": 1797973985, "at": 1797974000,
      "node": "nodo-2",                   // who judges it
      "from": "nodo-1"                    // who sent this
    }

`text` is the whole of it in one line, which is where Slack and Teams
look. One that is over carries `lastedSecs` too. Times are seconds since
1970. Any answer from 200 to 299 counts as taken.

One node tells: the leader, or the node itself when it is in no cluster.
It looks every 30 seconds at the alerts that hold and at those it has told
about, both in the cluster's record, so a new leader goes on where the
last one was and tells nothing twice. Marking an alert as seen tells
nothing.

Telling holds nothing back. An address that does not answer in 8 seconds,
or answers anything but 2xx, is tried three times within some 25 seconds;
then it is noted as an event, the alert counts as told and stays in
`alert list` and in Havana as it was. It is not tried again later: a
notice that arrives an hour late says something that may no longer be
true. While the address stays down only the first failure is noted, and
one more event says when notices reach it again.

When telling is switched on, or an address is given, the alerts that hold
at that moment are told then. `off` and `remove` forget what was told.

The address and the header can carry a secret, and the address of a Slack
webhook is one. They are kept in the cluster's record, where root on a
node can read them, and no answer of the API or event gives them back:
`show` gives the host and the header's name, nothing else. To change the
header, give the address again. Redirects are not followed, and an
`https://` address needs a certificate signed by a public authority.
`test` is sent from the node that is asked, which is not always the
leader: where nodes do not reach the same networks, try it on each.
Setting, trying and removing are the administrator's; anyone who is in
can see where alerts are told.

## Graphics cards

    caimanos gpu list

The graphics cards of every node, and whether each one could be handed
whole to a machine. This only looks. Handing a card to a machine is not
there yet.

Each node reads its own `/sys`, so a card of any maker is seen, with or
without its driver. A card stands in one of three ways:

- `the node's`: the node's own system uses it, and nothing is in the way
  of handing it over.
- `free`: it was taken from the node's system (`vfio-pci` holds it).
- `cannot`: something is in the way, and the last column says what. The
  node's IOMMU is off (VT-d or AMD-Vi in its firmware, and
  `intel_iommu=on` or `amd_iommu=on` when it starts); the card shares its
  IOMMU group with a device that would have to go with it; or the node
  shows its own screen on it.

What shares the card's slot, its sound output mostly, goes with it and is
in nobody's way: `-o json` lists it under `with`. A node whose IOMMU is
off is named above the list even when it has no card, and so is a node
that did not answer. A node that is a virtual machine itself has no card
to hand over.

## Backups

A backup keeps a machine whole outside the stores it lives on: every
disk of it, and what it was made of. A snapshot is beside the disk it
was taken of and is lost with it; a backup is somewhere else.

Backups go to a store of backups, a directory that an NFS server exports
and that is not a store of machines. It is entered once, and every node
mounts it by itself:

```
caimanos backup store add copias --nfs 10.0.0.5:/srv/copias
caimanos backup store list
```

The directory must be empty, or have been a store of backups before: then
it comes back with the backups it holds. `caimanos backup store remove
copias` takes it off the list and leaves what is on the server as it is.
The nodes mount it with `lookupcache=positive`, so that a piece another
node wrote, or one put back on the server by hand, is seen at once;
`--options` with a `lookupcache` of its own is taken as given.

```
caimanos backup take web --note "before the upgrade"
caimanos backup list
caimanos backup list web
caimanos backup show bk-1a2b3c4d
caimanos backup verify bk-1a2b3c4d
caimanos backup restore bk-1a2b3c4d --as web-back --store shared --node nodo-2
caimanos backup restore bk-1a2b3c4d --over
caimanos backup restore bk-1a2b3c4d --over --disk disk-1
caimanos backup running
caimanos backup cancel job-5e6f7a8b
caimanos backup delete bk-1a2b3c4d
caimanos backup protect bk-1a2b3c4d
caimanos backup unprotect bk-1a2b3c4d
caimanos backup store clean copias --dry-run
caimanos backup store clean copias
```

- `take` of a stopped machine takes its disks as they are, whether they
  are files or volumes on a LUN; a volume on a LUN is read whole, as
  nothing says which of it was ever written. It waits until the backup
  is whole, which takes as long as reading the machine's disks. `--to`
  names the store when there is more than one.
- `take` of a running machine needs its disks on a store that shares
  blocks between files (XFS made with reflink, btrfs, NFS 4.2 in front of
  one of them): its monitor stops it for the moment it takes to share
  each disk's blocks with a copy beside its first disk, it goes on, and
  the copies are what is read. What is kept is the disks at that moment,
  as after a power cut: nothing of what the machine had in memory. A
  running machine on a store that does not share blocks, on a LUN, with
  a disk on another store than its first, or with an emulated NVMe disk,
  an e1000 card or nested virtualization is refused, with its reason,
  and so is a suspended one and one with a device of its node.
- A disk is kept in pieces of 4 MiB, each named by the SHA-256 of what it
  holds. A piece that is in the store already, from an earlier backup or
  from another machine, is not written again, and zeros are not kept. So
  every backup stands alone, any of them can be deleted, and each takes
  the room of what changed: `added` in the list says how much.
- A backup reads only what was written since the one before to the
  same store. The machine's monitor notes every piece of 4 MiB it writes;
  the backup reads those and takes the others from the backup before.
  It is still a backup that stands alone. `show` says, for each disk,
  which backup the unwritten pieces were taken from.
- The disks are read whole when there is nothing certain to go by: the
  first backup to a store; after the machine's monitor was killed or its
  node lost power or was taken for dead; after a snapshot was put back,
  a backup was restored over the machine or a disk was grown; when the
  backup before is gone; when the machine was started before its node
  had this version (stop it and start it once); and always for a disk on
  a LUN. A machine moved while running takes what was noted with it:
  the backup after the move reads only what was written, when both nodes
  have this version.
- After six backups in a row by what was noted, the seventh reads the
  disks whole and holds every piece noted as not written against the
  backup before. `take --whole` does the same when asked. If a piece was
  written without being noted, the backup is whole all the same, an
  event of level error says so, and from then on the backups of that
  machine to that store read its disks whole: it is a fault of Caimanos
  to report.
- `verify` reads every piece again and holds it to its name. It ends with
  an error, and leaves an event, when a piece is missing or changed.
- `restore` makes a new machine with the processors, memory, firmware,
  network and firewall groups the backup's had, new addresses, and the
  name given with `--as`. It is started, as any new machine is. The
  machine the backup was taken of is not touched: if it is running with
  an address set inside it, the two will have the same. Without
  `--store` it goes where a new machine would; `--store local` puts it on
  the node's own disk. A store on a LUN is refused for now.
- `restore --over` makes no machine: it puts the disks of the machine the
  backup was taken of back as the backup has them. That machine must be
  there, stopped and not suspended, with each of those disks a file of
  the size it had; `--disk` puts back one alone. Each disk is written
  whole beside the one it replaces and takes its place when all are
  written, so a restore that fails or is called off leaves the machine
  as it was; there must be room for both for that moment. The machine
  keeps the processors, memory and networks it has now, its snapshots
  stay, and it is left stopped. What its disks held since the backup is
  gone: the CLI asks before it does it.
- `running` lists the backups, restores and readings again that any node
  is doing now, and how far each has gone. `cancel` calls one off: it
  stops within a piece, nothing of it is kept, and whoever was waiting
  for it is told.
- `delete` takes one backup out of the list. The room it took comes back
  when its store is cleaned.
- `protect` marks a backup so that no plan deletes it and `delete` refuses
  it, until `unprotect`.
- `store clean` gives back the room of the backups that were deleted: it
  takes away the pieces that no backup names any more, and what was left
  of a backup that never got to its end. It leaves alone the pieces
  newer than a day (`--older-than HOURS` says otherwise): one that new
  may be of a backup this node does not see whole yet. `--dry-run` only
  says what would go. A store is not cleaned while a backup is taken to
  it, from any node, and no backup is taken while it is cleaned: each is
  refused with that reason. A plan cleans its store by itself when it has
  been carried out.
- One node takes two backups at a time at most, as each reads a disk
  whole; a third is refused until one ends.

### A second copy in another store

```
caimanos backup store add fuera --nfs 192.168.50.9:/volume1/caimanos
caimanos backup copy bk-1a2b3c4d --to fuera
caimanos backup list --store fuera
caimanos backup verify bk-1a2b3c4d --from fuera
caimanos backup restore bk-1a2b3c4d --as web-back --from fuera
caimanos backup delete bk-1a2b3c4d --from copias
```

- `copy` takes a backup that is in one store to another, where it is the
  same backup under the same id. The machine is not touched: nothing of
  its disks is read again, and it is not stopped.
- Only the pieces the other store does not have are sent, so the second
  backup of a machine to a store far away sends what changed. Each piece
  is held to what it was when the backup was taken as it leaves; one
  that is gone or changed stops the copy, and nothing of the backup
  shows in the other store.
- The backup shows there when all of it has arrived. Stopped half way,
  what arrived stays, and asking again sends the rest. `backup running`
  says how far it has gone, in pieces, and `backup cancel` calls it off.
- A backup that is in two stores is named with its store: `--from STORE`
  on `show`, `verify`, `restore`, `delete`, `protect` and `unprotect`.
  Without it those are refused, saying which stores it is in. Deleting
  it from one leaves the other whole.
- Protection, and the plan a backup belongs to, are said store by store:
  the copy starts unprotected and belongs to no plan. `show` says which
  store it was copied from.
- If the cluster is lost, the other store is a store of backups like any
  other: add it to a new cluster and restore from it.
- Whoever runs machines may copy; deleting stays the administrator's.

Not yet: a plan that copies by itself, a date until which a backup
cannot be deleted, and a place to keep backups that refuses to delete
them even to the cluster.

### Plans

A plan takes backups by itself and says how many are kept.

```
caimanos backup plan add nightly --machines all --at 02:30
caimanos backup plan add web --machines web-1,web-2 --at 23:00 --days mon,wed,fri --keep-last 3 --keep-daily 0 --keep-weekly 0 --keep-monthly 0
caimanos backup plan add n3 --machines node:nodo-3 --at 04:00 --to copias
caimanos backup plan list
caimanos backup plan show nightly
caimanos backup plan edit nightly --at 03:00 --keep-daily 14
caimanos backup plan run nightly
caimanos backup plan disable nightly
caimanos backup plan enable nightly
caimanos backup plan remove nightly
```

- `--machines` is `all`, `node:NAME` for the machines a node has when the
  time comes, or names with commas between. `--at` is a time of day in
  UTC, as every time Caimanos writes; `--days` keeps it to some days of
  the week (`mon`...`sun`), and `--days every` in `edit` puts it back to
  every day.
- When the time comes, the leader of the cluster asks the node that has
  each machine for a backup, one machine after another. It writes down
  each machine it has done, so a node that becomes leader half way goes
  on where the other was and takes nothing twice. A time that passed
  with no leader to carry it out is made up for within twelve hours, and
  left for the next one after that. A node in no cluster carries out its
  own plans.
- A plan stops no machine. One that cannot be taken as it is, such as a
  running machine on a store that does not share blocks, is passed over
  with an event that says why, and the plan's last time says `passed
  over`. `plan show` says what happened with each machine.
- What a plan keeps is said per machine: the newest `--keep-last`
  backups, and the newest of each of the last `--keep-daily` days,
  `--keep-weekly` weeks (from Monday) and `--keep-monthly` months that
  have one. With nothing said it is 7 days, 4 weeks and 6 months. After
  each backup the plan deletes those of its own, of that machine, that
  it no longer keeps. It never deletes a protected backup, one taken by
  hand, or one of another plan; and a machine whose backup failed or was
  passed over loses none.
- `plan run` carries it out now, whatever its time, and answers at once.
- `plan remove` leaves the backups it took, and nothing deletes them by
  itself any more.
- The rule `vm-backup` (see Alerts) raises an alert for a machine that a
  plan covers and has had no backup, of any kind, for more than two days.

The administrator adds and removes stores of backups, deletes and
protects backups, puts one back over its machine (`restore --over`),
cleans a store and keeps the plans. An operator takes, verifies and
restores backups as new machines, and calls off what is going on. A
read-only account sees them.

### A plan with a second store

```
caimanos backup plan add nightly --machines all --at 02:30 --to near \
    --also-to far --keep-there daily=30,monthly=12 --lock-days 14
caimanos backup plan edit nightly --also-to none
```

- With `--also-to STORE`, each backup the plan takes is copied to that
  store as soon as it is taken, as `backup copy` does: only the pieces
  that store lacks. The leader of the cluster does it. A backup that did
  not get there is sent with the next one of that machine; an event says
  so, and `backup plan show` says, machine by machine, whether the last
  one got there.
- `--keep-there` says what the second store keeps, as
  `last=N,daily=N,weekly=N,monthly=N` with those that are wanted; what
  the first keeps when it is not said. The usual is few near and many
  far. Each store is thinned and cleaned by its own count.
- The rule of alerts `vm-backup-away` raises one for a machine that a
  plan with a second store covers and that has had no backup there for
  more than two days. Others are added with
  `caimanos alert rule add --on vms --measure backup-away --above DAYS`.

### A lock

```
caimanos backup lock bk-1a2b3c4d --days 30
caimanos backup lock bk-1a2b3c4d --days 30 --from far
```

- A locked backup is deleted by nobody from Caimanos until its day,
  whatever their role, and by no plan whatever it keeps; if it is
  protected it stays so. `backup show` says until when.
- A lock is made longer and never shorter, and nothing takes it off. Only
  an administrator locks.
- A plan locks by itself with `--lock-days N`: the copy in its second
  store, for N days from when the backup was taken, or the backup itself
  in a plan with one store. A plan with a second store locks for 14 days
  when nothing is said; `--lock-days 0` is no lock. A backup the plan
  would keep no longer waits for its day and goes with the next run.
- It holds against Caimanos: a mistake, a plan set wrong, an
  administrator's account in other hands. It does not hold against
  whoever is root on a node or on the server of the store, who can still
  remove the files.

### A vault

A vault is a store of backups on a machine of its own, kept by the program
`caiman-vault`. Backups are copied to it and read back from it, and it has
no request that deletes one, writes over one or keeps one for less: a
cluster in the wrong hands, with its administrator's account and root on
every node, cannot take away what the vault holds.

On the vault's machine, which mounts nothing of the cluster (the unit is
`vault/caiman-vault.service`, and says how it is installed):

```
caiman-vault fingerprint            # what the cluster knows the vault by
caiman-vault token add lab          # the token of the cluster "lab", shown once
caiman-vault list                   # what it holds, and until when
caiman-vault token remove lab       # that cluster sends no more; what it sent stays
```

On the cluster, with the token in a file:

```
caimanos backup store add away --vault https://10.0.0.9:8770 --fingerprint 3f9a...c1 --token-file /root/vault.token
caimanos backup copy bk-1a2b3c4d --to away
caimanos backup plan add nightly --machines all --at 02:30 --also-to away --lock-days 30
caimanos backup verify bk-1a2b3c4d --from away
caimanos backup restore bk-1a2b3c4d --from away --as web-back
```

- The cluster talks to the vault over HTTPS and accepts the one
  certificate whose fingerprint it was given, and no other. The token is
  kept in the cluster and is not shown again; the vault keeps its SHA-256.
- A backup is taken to a store of the cluster and copied to the vault,
  by hand or by a plan (`--also-to`). Only the pieces the vault lacks
  travel, the vault checks each against its name, and a backup shows
  there once all of it is there.
- The vault keeps each backup until the day of its lock, by its own
  clock, and for `--min-lock-days` (14) at the least whatever the cluster
  asks. Then it lets go of it by itself, and of the pieces no other
  backup names a day later. `caimanos backup lock ID --days N --from away`
  makes it longer. So a plan says `--lock-days` for a vault, and not
  `--keep-there`; `backup delete`, `protect` and `store clean` are
  refused there.
- What it keeps is marked immutable on disk (`chattr +i`), so that an
  ordinary mistake on the vault's machine does not remove it either.
  Whoever is root there can still take the mark off: the vault's machine
  is the one to keep apart, with its own password and nobody's key from
  the cluster.
- It takes nothing more with less than `--keep-free-gib` (5) free, and
  says so to the cluster. There is no limit for each cluster: a stolen
  token cannot delete, and can fill the disk up to that.
- Verifying is done by the vault, which reads its own pieces again.
  Restoring reads the pieces from the vault one by one.
- `backup store remove` takes the vault off the cluster's list and
  deletes nothing there.

### An encrypted store

A store of backups can be encrypted: every piece, and what is said of
each machine, is sealed on the node before it leaves, with a key that
only the cluster has. Whoever reads the disk of the NFS server, or the
wire to it, reads nothing of the machines.

```
caimanos backup key new                          # the cluster's key of backups; kept in the cluster, never shown
caimanos backup key export --to /root/backups.key   # asks for a passphrase twice; the file is sealed with it
caimanos backup key show                         # which key, and when it was last written out
caimanos backup store add safe --nfs 10.0.0.5:/srv/safe --encrypted
caimanos backup take web --to safe
caimanos backup key import /root/backups.key     # on a cluster that has lost the key, or on a new one
```

- **A key that is lost takes every encrypted backup with it.** Nobody
  can open them again, we neither. So an encrypted store is refused
  until the key has been written out once with `backup key export`.
  Keep that file and its passphrase away from the cluster, and not
  together: the two open every encrypted backup of this cluster.
- The passphrase has 12 characters or more. It is asked for at the
  terminal and kept nowhere; `--passphrase-stdin` reads it from standard
  input instead. The file is written for its owner alone, and one that
  is there is not written over.
- A store is encrypted from its first day and for good: `--encrypted` is
  said when it is added, and a store that holds backups in the clear is
  not made encrypted, nor the other way round. Stores added before stay
  as they are.
- What is sealed: the content of every disk, the machine's definition
  (`machine.json`), its name, the note, who took the backup and on which
  node. What stays readable on the server: the id of the machine and of
  the backup, the date, sizes, how many pieces and their names (which
  say nothing of what is in them), the plan, the lock.
- The same piece is stored once, as in any store: what a second backup
  adds is still only what changed. Verifying reads every piece again and
  opens it; a piece that was changed on the server by one bit is said to
  be changed.
- A cluster without the key says so of the store ("is encrypted with the
  key bkk-…, which this cluster does not have") and reads none of its
  backups until `backup key import`.
- The key lives in the cluster's own registry, with the rest of what the
  cluster keeps: whoever is root on a node can read it. Encryption
  guards the backups where they are stored and on the way there, not
  against the cluster's own administrators.
- Copying follows one rule: what was sealed is never left in the clear.
  From a store in the clear to an encrypted one the backup is sealed on
  the way; every piece is read for that, since its sealed name is told
  only by its content and the key, and those the other store has are
  not sent. Between two encrypted stores the pieces go as they are.
  From an encrypted store to one that is not, `backup copy` is refused,
  and so is a plan whose first store is encrypted and whose second is
  not.
- A vault can be encrypted too, and is the one that most should be: it
  is the machine kept furthest from you.
  `caimanos backup store add away --vault URL --fingerprint F --token-file FILE --encrypted`.
  The vault then holds pieces it cannot read; it still tells that each
  is as it was written, and refuses one that is not. That a piece is
  the one its name says, only the cluster can tell: so
  `backup verify --from away` fetches every piece of an encrypted vault
  and opens it here, which takes longer than in a vault in the clear,
  where the vault reads its own. A vault needs `caiman-vault` of this
  version or later to take sealed pieces; an older one refuses them.
- A vault that holds encrypted backups of the cluster is added again
  with `--encrypted`, and one that holds them in the clear without it.
- **Changing the key.** `caimanos backup key new` on a cluster that has
  a key makes a new one, which waits: nothing is sealed with it until
  it is written out with `backup key export --to FILE`. From then on
  backups are sealed with the new key. The one before is kept in the
  cluster, and in the file just written, to open what it sealed: that
  file holds every key and takes the place of the files written before.
  Nothing already stored is sealed again. The first backup of each
  machine after the change is read whole and stored whole, since no
  piece sealed with the old key is reused; an encrypted store grows by
  that much until the plans let go of the old backups and
  `backup store clean` is run. `backup key show` names the key in use,
  those kept, and one that waits.
- A store holds backups of several keys then, each saying its own. A
  backup whose key the cluster does not have is listed as
  `(sealed, bkk-… missing)` and is not verified, copied or restored
  until that key is taken in.
- **After losing the cluster.** On the new one: `backup key import
  FILE` with the passphrase, and then each store is added again as it
  was, with `--encrypted`. A store is taken for the cluster's own when
  the key it was begun with is any of those the cluster has. A cluster
  with no key takes the file's key in use as its own; one that has a
  key keeps sealing with its own and reads the others. Encrypted
  backups in a vault come back the same way.
- Only an administrator makes, writes out or takes in a key.

## Logging in and profiles

    caimanos auth login             # asks for the password
    caimanos auth whoami
    caimanos auth logout
    caimanos auth login -u ana      # as a user
    caimanos auth passwd            # change your own password

`admin` (also `root`) is the administrator the node was set up with, and
needs the administrator password. Everyone else is a user, with a
password of their own. A name that is neither gets nothing: nobody looks
without an account. A token lasts 24 hours (`auth whoami` shows until
when); after that, log in again.

On the node itself the commands need no login: there they are the
administrator's.

## Users and roles

    caimanos user list
    caimanos user add ana --role operator     # asks for her password, twice
    caimanos user role ana admin
    caimanos user disable ana                 # cannot sign in; stays in the list
    caimanos user enable ana
    caimanos user passwd ana                  # a new password, when she forgot hers
    caimanos user remove ana

Tenants (see [tenants.md](tenants.md)): closed spaces with their own
machines, volumes, users and tokens. `--tenant NAME` on any command asks
within one.

    caimanos tenant create acme
    caimanos tenant list
    caimanos --tenant acme user add ana --role admin    # she signs in as ana@acme
    caimanos --tenant acme vm list
    caimanos tenant give web-1 --to acme --network default
    caimanos --tenant acme network create web           # a network of acme's own
    caimanos tenant network allow acme dmz              # acme may use the network of the site dmz
    caimanos --tenant acme firewall group create db     # a group of acme's own, and its rules
    caimanos tenant quota acme --machines 10 --cpus 24 --memory 64G --disk 500G --networks 5
    caimanos --tenant acme tenant usage
    caimanos tenant disable acme

| Role | May |
|---|---|
| `viewer` | Look at machines, nodes, stores, networks, DRS and events. Not at the consoles of machines, nor at what waits to be imported. |
| `operator` | What a viewer may, and run the machines: create, start, stop, move, clone, change and delete them, their disks and volumes, their consoles, and import. |
| `admin` | Everything: besides the above, nodes, stores and the SAN, networks, DRS, the cluster's settings and the users. |

Users are the cluster's: one added on a node signs in on every node. A
node in no cluster keeps its own, and gives them to the cluster it founds.

A name has 2 to 32 lower-case letters, digits, `.`, `-` and `_`. A
password has 12 characters or more. With `--password-stdin` it is read
from standard input; `auth passwd` as a user reads the current one on the
first line and the new one on the second.

Another role, another password, or being disabled ends what that user has
open, on every node within a few seconds. Whoever changes their own
password goes on with a new session, which `caimanos` keeps. Nobody can
remove, disable or change the role of themselves, and `admin` cannot be
removed, disabled or given another role.

Five wrong passwords in a row for a name make that name wait 30 seconds
on that node.

`caimanos events` says in the `by` column who asked for what happened.
What the cluster does by itself has nobody there.

### People from a directory (LDAP, LDAPS)

A source is a directory that Caimanos asks whether a password is someone's
and which groups they are in. What they may do is still decided here: each
source has a table that gives a role to a group.

    caimanos auth source add-ldap office \
        --server ldaps://directory.example.org \
        --base ou=people,dc=example,dc=org \
        --bind-dn cn=reader,dc=example,dc=org \
        --ca /root/authority.pem          # asks for the reader's password
    caimanos auth source test office ana  # does it answer, who is ana, what role
    caimanos auth source map office platform-team admin
    caimanos auth source map office operations operator
    caimanos auth source map office everyone viewer
    caimanos auth source list
    caimanos auth source recheck office
    caimanos auth source disable office
    caimanos auth source remove office

- **Three ways to connect.** `ldaps://host[:port]` is encrypted from the
  start. `ldap://host[:port]` with `--start-tls` encrypts before anything
  is sent. `ldap://` with `--passwords-in-the-clear` sends the password of
  everyone who signs in as it is typed; it has to be asked for in those
  words, the list marks the source `encrypted NO`, and an event says who
  asked for it. The server's certificate is always checked: `--ca` gives
  the authority that signs it when it is not one the node already trusts.
  There is no way to skip the check.
- **The account that looks people up** (`--bind-dn`) should be one that can
  only read. Its password is kept in the cluster's record, readable by
  root on a node, and the API never gives it back. `auth source bind-passwd`
  changes it.
- **Groups.** `--groups-by memberof` (the default) reads them from the
  person's `memberOf`; `--groups-by search` looks under `--group-base` for
  the groups that name the person (`member`, `uniqueMember`, `memberUid`).
  A group is named in the table by its short name or by all of its DN.
  Someone in several groups has the highest role among them. **Someone in
  no group of the table does not sign in**, and is told the account is
  valid but has no role.
- **Who is asked.** A user Caimanos keeps itself is checked here and nowhere
  else: that password is never sent to a directory. Anyone else is looked
  for in the sources in their order, and the first that knows the name
  decides. `name@source` asks one source only. `admin` never depends on a
  directory.
- **Their user.** The first time someone signs in through a source they get
  a user, shown in `caimanos user list` with the source. An administrator
  can disable or remove it. Its role and its password are not changed here:
  the role comes from the groups, the password is the directory's.
- **When a session ends.** The node that leads asks the directory again
  every five minutes about whoever signed in during the last 24 hours.
  Someone gone from the directory, or left with no group of the table, has
  their sessions ended; someone whose groups now give another role signs in
  again with it. `auth source recheck` asks at once, and changing the table
  does too. A directory that does not answer ends nobody's session; nobody
  new signs in through it meanwhile, and users kept here are not affected.
- Removing a source removes the users that came in through it.

A plain LDAP directory has no standard way to say an account is disabled,
so Caimanos sees someone as gone only when the entry is.

### People from an Active Directory domain

    caimanos auth source add-ad corp \
        --domain example.org \
        --server ldaps://dc1.example.org --server ldaps://dc2.example.org \
        --bind-user reader@example.org \
        --ca /root/authority.pem          # asks for the reader's password
    caimanos auth source test corp ana
    caimanos auth source map corp "Platform Team" admin

A domain is a source like the one above, asked the way domains are:

- Someone signs in as `ana`, `ana@example.org` or `EXAMPLE\ana` (the short
  name is the first part of the domain, or what `--netbios` says). Here
  she is the user `ana` whichever she types.
- A group counts for whoever is in it directly **or through another
  group**. The group a domain puts everyone in ("Domain Users") is not a
  membership it lists, and cannot be given a role.
- An account that is disabled, locked or expired in the domain, or whose
  password has expired there, does not sign in, and is told which. A
  disabled account is told only with its right password. Asking again
  ends the sessions of an account that was disabled meanwhile; one that
  was locked or expired meanwhile keeps its session until it ends and is
  refused the next time it signs in.
- Always encrypted: `ldaps://`, or `ldap://` with `--start-tls`. A domain
  is never asked in the clear, and always through an account
  (`--bind-user`), one that can only read.
- People and groups are looked for in all of the domain; `--base` narrows it.

Seen against a Samba acting as a domain controller, not against a domain
of Microsoft's. Not there: signing in without a password (Kerberos),
several domains of a forest through their trusts, joining the node to the
domain.

### The accounts of the nodes themselves (PAM)

    caimanos auth source add-pam              # the source is called "node"
    caimanos auth source test node ana        # what this node says of ana
    caimanos auth source map node wheel admin # another group of the node

Whoever has an account on a node signs in to that node with the password
the system checks there, however the node checks it (PAM, as the service
`caiman`: `/etc/pam.d/caiman`, written the first time with the system's
usual checks and left alone if you write your own).

- **Each node has its own accounts.** Someone signs in on the nodes where
  they have one; the session they get is good on every node. To have the
  same people on all nodes, make the same accounts on all of them.
- The role comes from the groups the account is in on that node. To begin
  with: `caiman-admins`, `caiman-operators`, `caiman-viewers`. Make those
  groups on the nodes (`groupadd caiman-viewers; usermod -aG
  caiman-viewers ana`) or give a role to the groups there are with `auth
  source map`. An account in none of them does not sign in.
- `root` never signs in this way, whatever its groups.
- An account the node keeps out (expired, or locked by the system) is
  refused. But nobody is asked about again: a node cannot ask another
  about its accounts. A session lasts until it ends by itself (a day),
  or until you disable the user (`caimanos user disable`), or change the
  roles of the source, which ends the sessions of everyone who came in
  through it.
- There is one such source, and it needs `caiman-pam` on each node, the
  small program that asks PAM for `caiman-api` (which is one static
  executable and cannot load PAM itself). It is looked for in
  `/usr/local/bin`, `/usr/libexec` and `/usr/lib/caiman`. On a node
  without it nobody signs in through this source; everything else goes on.
  Built with `cc -O2 -o caiman-pam pam/caiman-pam.c -l:libpam.so.0`, and
  published with each release for Debian 12 and Ubuntu 22.04 or later.
  The installer does not put it on the nodes yet.

All of this is also in Havana, under Users and roles, in the tab "Sign-in
sources": adding a source of each kind, the roles of its groups, testing
it, asking again, disabling and removing it. Changing the servers or the
certificate of a source is only here.

A profile is an API and the token for it. One per cluster:

    caimanos config set http://10.0.0.250:8765 --name prod
    caimanos config set http://192.168.7.10:8765 --name lab
    caimanos config list
    caimanos config use prod
    caimanos --profile lab vm list      # the other one, for one command

They are kept in `~/.config/caimanos/config.json`, readable by you only
(`caimanos config path` prints where). A saved token is only ever sent to
the API that gave it.

Which API a command talks to, in order: `--api`, then `CAIMANOS_API`, then
the profile's, then this node.

## For other programs

A program that manages the cluster through this command line (a script, a
scheduler, another management platform) needs three things, and they are
meant to stay as they are.

**Settings from the environment.**

| Variable | Same as |
|---|---|
| `CAIMANOS_API` | `--api` |
| `CAIMANOS_TOKEN` | `--token` |
| `CAIMANOS_PROFILE` | `--profile` |
| `CAIMANOS_CONFIG` | where the profiles file is |

To give a program a token of its own, an administrator makes one:

    caimanos auth token add backup --role operator          # lasts 90 days
    caimanos auth token add monitor --role viewer --expires never
    caimanos auth token list

`add` prints the token once (`caim_…`); nobody can read it again, an
administrator included. With `-q` it prints nothing else:

    export CAIMANOS_API=http://10.0.0.250:8765
    export CAIMANOS_TOKEN=$(caimanos -q auth token add pipeline --role operator)

Any other program sends it as `Authorization: Bearer caim_…`, to any node.

- A token has one of the three roles and does what that role does, with
  one limit whatever the role: it never manages who comes in. Users,
  tokens, sign-in sources, passwords and the token that joins a node are
  refused to it, so a token that leaks cannot make itself another way in.
- It lasts 90 days unless `--expires` says otherwise: `30d`, `12h`, `45m`,
  or `never`. The list marks the ones that never expire.
- `caimanos auth token disable NAME` and `remove NAME` keep it out on
  every node at once. A removed token cannot be brought back: make another.
- What a token does is noted in the events as done by `token:NAME`, and
  the list says when each was last used, to within ten minutes.
- The cluster keeps a SHA-256 of the token, never the token.

Only administrators make tokens. Finer permissions than the three roles
are not there yet.

Without a token of its own a program can still log in as a person:
`caimanos auth token`, alone, prints the saved token of your own session,
and `printf '%s\n' "$PASSWORD" | caimanos auth login --password-stdin`
logs in with no person involved. That session lasts 24 hours.

**Answers a program can read.** `-o json` and `-o yaml` print the API's
answer whole, with no sentence before or after it. `-o value -c a,b`
prints only those values, separated by a space, one line a row. A column
is named by its heading or by a field of the JSON answer.

    caimanos vm list -o json | jq '.[] | select(.status == "ACTIVE") | .name'

    for id in $(caimanos vm list -o value -c id); do
        caimanos vm show "$id" -o value -c name,ip
    done

    ip=$(caimanos vm create build-7 --image debian-12.img --firmware -o value -c ip)

**An exit code that says what happened.** The message for a person goes
to standard error; standard output holds only the answer.

| Code | Meaning | What a program may do |
|---|---|---|
| 0 | Done | |
| 1 | Something else went wrong | Report it |
| 2 | The command line is wrong, or the API said the request is | Fix the request; trying again will not help |
| 3 | The API did not answer | Try again, or another node |
| 4 | Not allowed: no token, an expired one, or one whose role may not do this | Log in again, or ask an administrator |
| 5 | There is no such machine, network, node or profile | |
| 6 | Not now: it conflicts with how things stand (the machine is running, another node owns it), or the cluster has no majority | Try again later |

**`--yes` for what cannot be undone.** A program has no terminal to type
a name at. Without `--yes`, `vm delete`, `vm kill`, `network delete`,
`cluster address clear` and `cluster secure now` are refused, with code 2,
before the API hears of them.

## When it does not work

**"cannot reach the API at …" (3).** Nothing answers at that address and
port. On the node: `systemctl status caiman-api`. From outside: is TCP
8765 open to you, and is the address right (`caimanos config list`)?

**"Missing or invalid token" or "Sign in with a user name and a password"
(4).** You are not logged in, or the token has run out, or your user was
changed since you logged in. `caimanos auth login`.

**"This account is read-only" or "… this is for an administrator" (4).**
Your role may not do this. Logging in again changes nothing: an
administrator can give you another role with `caimanos user role`.

**"the cluster has no majority" (6).** More than half of the members are
not answering. Machines go on running; nothing can be changed until
members come back. `caimanos cluster status` from a node that answers.

**It talks to the wrong cluster.** `caimanos ping` prints the address in
use. A variable `CAIMANOS_API` left set in the shell wins over the
profile.

**A column shows `-`.** The API did not give that field. `-o json` shows
everything it did give.

## What is not here yet

The command line covers what the API does today. Not here yet: backups
of running machines and backups taken by themselves on a plan, which
come with the API for each; the interactive console of a machine,
imports from other platforms, and managing the node's own service.
