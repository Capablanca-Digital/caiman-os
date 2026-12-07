# Networks for virtual machines

A virtual machine goes on one of two kinds of network.

**Its node's own, behind NAT.** The default. The machine reaches the
outside through its node and nothing outside reaches it. Two machines on
different nodes do not see each other. Good for a machine that only makes
connections; no use for a server.

**An external network.** One of your site's networks, as a port group is
elsewhere. The machine has an address of its own on it, is reached from
outside, and keeps that address on whichever node runs it. This is what a
machine that the cluster moves or recovers needs in order to stay
reachable.

## What a node needs

A bridge named `vmbr0` with the node's physical interface in it, and the
node's own address on the bridge instead of on the interface. Caimán
attaches machines to that bridge; it does not make it, because making it
means moving the node's address while the node is running, and a mistake
there cuts the node off.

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

### A node that is itself a Caimán virtual machine

A lab made of nodes that run as virtual machines on Caimán must not make
the bridge at boot. The virtio network card Caimán gives a guest can hand
back, on its transmit queue, a buffer the guest never gave it, when the
guest brings the card up as a port of a bridge during boot. Linux then
marks the queue broken and spins in `virtnet_open` for ever
(`virtio_net virtio1: output.0:id 0 is not a head!`, then soft lockups in
`systemd-network`). It does not happen at every boot. It was seen on a
Debian 12 node, kernel 6.1, and it is a fault in Caimán's monitor, still
open.

Until it is fixed, let such a node boot with its address on the interface
and make the bridge once the network is up: keep the bridge's netplan file
out of `/etc/netplan`, and have a service that runs after
`network-online.target` and before `caiman-api.service` copy it to
`/run/netplan` and run `netplan apply`. A node on a physical server, with a
physical card, is not affected.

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

Caimán runs no DHCP on your networks.

## When a machine changes node

After a move or a recovery the new node announces the machine's hardware
address through the bridge's physical ports, in its VLAN, so that your
switches send its traffic to the new place at once and not when their
tables expire.

## Limits

- One network card per machine.
- No firewall between machines yet.
- A machine behind NAT cannot be changed to an external network, or back;
  make a new one.
- IPv4 only for fixed addresses.
