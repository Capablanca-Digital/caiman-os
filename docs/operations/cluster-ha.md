# A cluster with high availability

How to put three nodes together so that the virtual machines of a node that
dies start again on the others, and what to expect when things fail.

> Everything here was done and tested in a lab: three nodes that are
> themselves virtual machines, on one NFS server, with a software watchdog.
> It has not been run on physical servers yet. The times below were measured
> there.

> The commands in this guide are written as `caiman-api cluster …`, which
> is how the node's own program offers them. The command line `caimanos`
> has the same ones (`caimanos cluster status`, `init`, `join`, `token`,
> `address`, `secure`, `timing`) and works from another machine too. See
> [cli.md](cli.md).

## What you need

- Three nodes that can reach each other on the API port (8765). Two is not
  enough: with one of two gone the other has no majority and changes nothing.
- An NFS export that all of them can mount (NFS 4.1 or later).
- The same network for virtual machines on every node. It is 10.100.0.0/24
  unless `CAIMAN_VM_NET` names another /24 in the API's environment. It has
  to be another one if the nodes' own network is 10.100.0.0/24.

## 1. Form the cluster

On the first node, with the address the others will reach it at:

```bash
caiman-api cluster init --addr http://10.0.0.1:8765
caiman-api cluster token
```

On each of the others, with its own address and that token:

```bash
caiman-api cluster join --addr http://10.0.0.2:8765 --token <token>
```

`caiman-api cluster status` on any node lists the members and says whether
there is a majority. The token is a secret: whoever holds it can join.
Members talk to each other in clear; keep that network private.

## 2. Give it a shared store

Mount the same export on every node, at this path:

```
nfs-server:/export  /var/lib/caiman/shared  nfs4  hard,noatime,_netdev  0 0
```

`hard` matters: with `soft` a slow server turns into write errors inside the
guests. Caimanos mounts nothing itself. The first node to use the store leaves
a mark in it; a node whose directory does not hold that mark is refused, so
one that forgot to mount cannot put disks on its own drive under a path that
says "shared". `GET /api/cluster/storage` on a node says whether it can use
the store and, if not, why.

From then on a new virtual machine's disk goes to the store, unless it is
created with `"storage": "local"`. A virtual machine with a local disk works
as before and is not covered by any of what follows.

### The NFS server's lease

When a node dies, the server keeps what that node held (its lock on each
image) for its lease time, and no other node can start those machines until
it lets go. On a Linux server the default is 90 seconds. Set it to 30:

```ini
# /etc/nfs.conf.d/caiman.conf, then restart nfs-server
[nfsd]
lease-time=30
grace-time=30
```

Do not go below 30 with the default timing. A node kills its own machines
after 20 seconds without reaching the store, and the lease has to be longer
than that and comfortably longer than a brief network stall. With the Fast
timing (see "Choosing how fast it acts") that limit is 15 seconds and the
lease can be 20. Other NFS servers have their own setting for this.

Restarting the server with machines running was tested: the nodes missed the
store for about 10 seconds and nothing was touched. A server that takes more
than 20 seconds to come back will make every node kill its machines from the
store (15 seconds with the Fast timing, 40 with Patient).

## 3. A watchdog on every node

```bash
modprobe softdog && echo softdog > /etc/modules-load.d/softdog.conf
```

Use the server's hardware watchdog instead if it has one. While a node runs
machines from the store the API holds `/dev/watchdog`; if the API hangs, the
kernel restarts the node within 30 seconds. Without a watchdog the API says
so in its log and carries on: a hung API is then the one case that is not
covered, and only the lock on the image stands between two nodes and one
disk.

## 4. The service

The API has to be able to restart without taking the machines with it, and
should log what it does:

```ini
[Service]
KillMode=process
Restart=always
Environment=RUST_LOG=info
```

## What happens when

| What fails | What Caimanos does | Measured |
|---|---|---|
| A node loses power | Its machines from the store are given to the other nodes and started there. A machine being brought back shows as Recovering | Running again 55 s after the cut, with a 30 s lease; 107 s with the default 90 s |
| A node loses the cluster's network but still reaches the store | Nothing. It shows as not responding and its machines as Unknown, and they go on running. Nobody takes them while the node still writes to the store | 90 s cut, same process before and after |
| A node loses the store | It kills its own machines from the store after 20 s. The other nodes take them 45 s after its last write | Killed at 24 s |
| The API of a node crashes | systemd restarts it. Its machines are not touched | |
| The API of a node hangs | The watchdog restarts the node; its machines are then taken by the others, or started by it when it is back | Restarted at 29 s |
| The API is stopped on purpose | The node is in maintenance: its machines go on running and nobody takes them, even if it then dies | |
| A node comes back | It lets go of the machines that were given to others and starts those that are still its own | |
| Two of three nodes go | The one left has no majority and changes nothing. Its machines go on running | |

## How it decides

Every node rewrites the time on a small file of its own on the store every
five seconds, and watches the others'. That file is the proof of life,
because the store is the one thing two nodes must both reach to damage a
disk. A node whose file has stood still for 45 seconds is not writing there
any more: it killed its machines itself at 20 seconds, or the watchdog
restarted it at 30, or it is dead. Each node measures those times on its own
clock; no two clocks are compared.

The node that takes a machine does not start it until it has seen for itself
that the old node is gone from the store, or that node answers and says it
is not running it. Under all of that, `caiman-vmm` takes a lock on the image,
and a second one is refused.

## Secure connections between members

Members talk to each other on a port of their own, the one after the API's
(8766), over TLS 1.3. Each node makes a key the first time it starts and
the key never leaves it. The cluster's record holds the fingerprint of each
member's certificate, and a member lets in only a connection that shows a
certificate with one of those fingerprints. There is no certificate
authority: no authority's key to guard, nothing that expires for the whole
cluster on one day, and a member that is removed is refused from that
moment.

A new cluster still starts in clear, and so does one upgraded from an
earlier version. To see where it stands, and this node's fingerprint:

```
caiman-api cluster secure
```

When it says every member has a secure port, move the cluster to it:

```
caiman-api cluster secure now
```

From then on members call each other on 8766 and the API port refuses
everything members say to each other. Open 8766 between the nodes, and to
a node you are about to add, and close it to everything else.

A cluster founded with this version talks over TLS from the start.

### Adding a node

On any member:

```
caiman-api cluster token
```

The token is good for one node, within the hour. It carries a code, the
address of the member's secure port and the fingerprint of that member's
key. On the new node:

```
caiman-api cluster join --addr http://THAT-NODE:8765 --token TOKEN
```

The new node connects to the member's secure port and goes on only if what
answers there shows the key the token names, so it cannot be led to join
something else. The cluster knows the new node by the key it proved it
holds in that same connection. Nothing of this travels in clear. A token
used once, or left for over an hour, is refused; ask for another.

Tokens of the older kind, which carried the cluster's secret, work only
with a cluster that still talks in clear.

The step is one way. If the secure port ever fails on every node at once,
start the API of each with `CAIMAN_CLUSTER_PLAIN=1` and they talk in clear
again until you remove it.

## An address for the cluster

Every node serves the console, each at its own address. Reach it through
one node and you lose it with that node, though the cluster carries on.
Give the cluster an address of its own, on any node:

```
caiman-api cluster address 10.0.0.50
```

The node leading the cluster holds it. When that node is lost, the cluster
elects another within a few seconds and the new one takes the address; the
console you had open carries on, with the same session. `caiman-api cluster
address` says where it is now, and `caiman-api cluster address none` removes
it.

Choose an address that no machine has and that nothing hands out: outside
your DHCP range, and on the same network as the nodes. It works by the new
holder announcing itself to that network, so the nodes must share it. Nodes
on separate routed networks, as with most rented servers, cannot move an
address this way.

The address is kept with a lifetime of ten seconds that its holder keeps
renewing. If the API of that node dies without a word, the kernel removes
the address by itself, so two nodes do not answer for it for long. Without
a majority no node holds it; each node's console is still there at its own
address, to look at.

## One password and one session for the whole cluster

In a cluster the administrator password is the cluster's, not each node's.
Set it on any node, as root:

```
echo 'a long password of your own' | caiman-api set-admin-password
```

It holds on every node at once. A session opened on one node is good on
every other, so a console reached through an address that moves between
nodes does not ask you to sign in again when it moves.

When a node that already had a password forms or joins a cluster, the
password of the node leading the cluster at that moment becomes the
cluster's, and the others stop being accepted. Activity says which node it
was. Set a new one afterwards if you are not sure which that is.

Without a majority the password cannot be changed; signing in still works.

## Choosing how fast it acts

Three times decide how soon a machine comes back and how much trouble the
cluster rides out without acting. They come as a profile, one for the whole
cluster:

| Profile | A node without the store kills its machines after | A hung node is restarted after | A silent node's machines are taken after |
|---|---|---|---|
| Patient | 40 s | 60 s | 90 s |
| Normal (default) | 20 s | 30 s | 45 s |
| Fast | 15 s | 20 s | 30 s |

Choose it in Havana, on the **Nodes** page, or:

```
curl -s -X PUT -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"profile":"fast"}' http://NODE:8765/api/cluster/timing
```

Two things to know before choosing Fast.

The first column is also how long your shared store may stall before every
node kills its machines. An NFS server that takes 15 s to restart or fail
over costs you all the machines on the store with Fast, and none with
Normal. Measure your store before you shorten this.

An NFS server keeps the locks of a dead node until its lease runs out
(90 s by default on Linux). A machine cannot start on another node before
that, whatever the profile says: the cluster keeps trying until the server
lets go. For the profile to be what decides, set the server's lease below
the last column: 30 s for Normal, 20 s for Fast.

A change takes effect in two steps, because two nodes on different times
could both run the same machine. First every node applies the careful side
of both profiles: the shorter limits for itself, the longer wait before it
takes from others. When every member has seen the change, the new profile
is applied whole. A member that is down holds the change at the careful
step until it returns; choosing the profile in use again drops the change.

## Reading what happened

The cluster writes down what it does to your machines and why: a move, a
node that stopped responding, a machine given to another node and running
again, a monitor that died and was started again, a node entering and
leaving maintenance.

Open **Activity** in Havana, or the detail of a machine for its own history.
From a shell:

```
curl -s -H "Authorization: Bearer $TOKEN" "http://NODE:8765/api/events?limit=50"
curl -s -H "Authorization: Bearer $TOKEN" "http://NODE:8765/api/events?vm=vm-1234abcd"
```

The events are kept in the cluster's record, so every node gives the same
list and a node that dies does not take its part with it. A node without a
majority cannot write there. It keeps its events, shows them when asked
(`unwritten` says how many) and writes them with their real time once the
majority is back. The last 500 events are kept.

Each event carries a level: `info` for what went as it should, `warn` for a
problem the cluster dealt with, `error` for one that needs a person.

## What is not there

- Storage that survives the loss of the NFS server. It is a single point of
  failure unless the server has high availability of its own.
- Encryption between members.
- Moving a virtual machine while it runs. A stopped one can be moved from
  the console or with `POST /api/vms/<id>/move`.
- Restarting a virtual machine whose monitor crashed on a healthy node.
- A record, in the console, of what high availability did and when. Today it
  is in each node's log, on lines that start with `cluster:` and `guard:`.
