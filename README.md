# 🐊 Caimanos

**Open-source hyperconverged infrastructure without QEMU.**

[![CI](https://github.com/Capablanca-Digital/caiman-os/actions/workflows/ci.yml/badge.svg)](https://github.com/Capablanca-Digital/caiman-os/actions)
![Status](https://img.shields.io/badge/status-alpha-orange)
[![License](https://img.shields.io/badge/license-Apache%202.0-22c55e)](LICENSE)
[![Demo](https://img.shields.io/badge/demo-live-22c55e)](https://caimanos.com)

[**Live Demo**](https://caimanos.com) · [**Documentation**](./docs) · [**Install**](#install)

---

> **Project status: Alpha.** Latest build: [v1.4.1](https://github.com/Capablanca-Digital/caiman-os/releases/tag/v1.4.1).
> A version tag is a build, not a maturity level (see [ROADMAP.md](./ROADMAP.md)).
> In a lab of three nested nodes Caimanos runs a cluster with high
> availability and live migration; storage on NFS, on a LUN of a SAN and
> replicated on the nodes' own disks; snapshots and backups; a firewall
> between machines; users from a directory, an audit, tenants; and links
> between independent clusters. **None of it has run on physical servers
> yet, and what is on `main` is in no ISO yet.** The table below says, part
> by part, what was seen and what was not.
> Alpha = breaking changes expected.

---

## What is Caimanos?

Caimanos is a **hyperconverged infrastructure (HCI) platform under
active development** that aims to collapse compute, storage, and networking
into a single Rust codebase running on commodity x86 hardware — without
QEMU, without a SAN, without a separate network controller.

The key technical bet is **no QEMU**: Caimanos's VMM speaks directly to
`/dev/kvm` via ioctls in Rust. The current VMM is about 8,500 lines of Rust.
It boots unmodified cloud images of the common server distributions from
their own disk, through UEFI firmware. This is the part that exists and
works today.

---

## What works today (v0.x alpha)

| Component | State | Notes |
|---|---|---|
| **caiman-vmm** (KVM without QEMU) | works | ACPI, PCI, virtio-blk and virtio-net (MMIO and PCI), serial console, SMBIOS. Boots a prepared kernel directly or an unmodified disk through UEFI firmware (edk2). A guest reboot restarts the VM. One disk per VM, no graphical console. |
| **Guests** | works | Reach a login prompt from their own unmodified disk: Debian 12 and 13, Ubuntu 22.04 and 24.04, AlmaLinux 9, Rocky Linux 8 and 9, Oracle Linux 10, FreeBSD 15.0. Rocky 8 needs the `compat` firmware variant. **Windows Server 2025** boots from an imported disk (NVMe and e1000, the drivers it ships with), with disk, network and its serial management console (SAC); it cannot be installed from an ISO yet. |
| **Compatibility devices** | works | Emulated NVMe disk and Intel e1000 network card, for guests without virtio drivers. Tested with Linux guests and with Windows Server 2025. |
| **cloud-init** | works | Host name, network and credentials handed to the guest on a seed disk. |
| **DHCP on the node's bridge** | works | A guest that does not read cloud-init gets the address reserved for it, the one the console shows. Unknown MACs get no answer. |
| **caiman-api** (REST + JWT + WebSocket) | works | VM lifecycle: create / start / stop / delete / console. Imports a qcow2 or raw disk as a new VM. Founds or joins a cluster (`caiman-api cluster init | join | status`). In a cluster any node answers for every virtual machine and passes a change, or a console, on to the node that runs it. Serves the console itself at `http://<node>:8765/`. Administrator password required to change anything; other logins are read-only. |
| **caiman-ui** (React dashboard) | works | Havana, the console in a browser: machines with their serial console and, for a machine that has one, its screen with keyboard and mouse; one Actions menu for each machine (shut down, restart, pause, suspend to disk, move, clone, edit, send to another cluster); snapshots; nodes, their network, restarting, switching off and removing them; networks of the site and internal ones; Storage (volumes, stores, the SAN); Backups; Firewall; Alerts; Audit and Logs; users, roles and tokens; Import. Several clusters can be signed in to at once, each with a label and a colour, with their machines, nodes and events listed together. A manual with pictures, in English and Spanish, is in [docs/manual](./docs/manual). **Not in the console yet:** tenants and replicated stores. No TLS yet. |
| **caiman-cluster** | works | Three or more nodes keep one replicated record (Raft, through the `openraft` library) and carry on when a minority stops. Members are told apart as active or not responding. Every virtual machine is in that record: its description, the node that owns it, whether it should be running, and an address that is unique in the cluster. Tested with three nodes in a lab. Members talk to each other over TLS on a port of their own, each known by a key that never leaves it; the record holds their fingerprints, and a node joins with a token good once. |
| **Storage: stores on NFS** | works in a lab | A cluster has one or several stores. `caimanos store add nfs` enters an NFS export and every node mounts it by itself, again after each restart; the export an administrator mounted by hand at `/var/lib/caiman/shared` stays and is the store called `shared`. A new virtual machine's disk goes to the store it names, and the machine can be moved to another node, running or stopped. A node uses a store only if it holds the cluster's mark. A node that loses one store kills the machines that keep a disk on it and no others, and starts them again when the store is back. Tested on NFS 4.2 in a lab. See [docs/operations/storage.md](./docs/operations/storage.md). |
| **Storage: disks and volumes** | works | A stopped machine is given up to eight disks, files or block devices of its node. A volume is a disk apart from any machine: made on a store, on one node, or from a device; attached to a stopped machine, detached, attached to another. Disk is counted by what was promised, per node and per store, and what would promise more than there is is refused. From the command line, the API and the console's Storage page. |
| **Storage: SAN and stores on a LUN** | works in a lab | `caimanos san` shows what each node is to a SAN and every LUN any node sees; an iSCSI target entered once is logged in to by every node, by each portal, with multipath, and CHAP if asked. A LUN every node sees becomes a store (`caimanos store add lun`): an LVM volume group, with each volume and each machine's disk a logical volume active only where its machine runs. Machines start from it and move while they run. Every node keeps a key on the LUN with SCSI persistent reservations, and a machine is taken from a node that died or lost the LUN only after that node's key is removed. **Tested with three nested nodes against one test iSCSI target (LIO) with two portals: not against a real array, and Fibre Channel has not been tried.** Disks there are not grown or cloned yet. See [docs/operations/storage.md](./docs/operations/storage.md). |
| **Storage: replicated on the nodes' own disks** | partial, in a lab | A store with no server and no SAN: each node gives it a disk, and every volume is kept on two nodes at once, or three, with a write answered when every copy that can be reached has it on disk. It rests on DRBD 9, a kernel module the node must have. Data volumes, and machines that start from such a store; stopped, such a machine moves between the nodes that keep its copies. **Not yet:** starting it on another node by itself when its node is lost (written, not merged), moving it while it runs, snapshots, clones, backups, sending it to another cluster, the console. Code in `api/src/replicated.rs`; the `storage/` directory is an earlier design and is not this. See [docs/operations/storage.md](./docs/operations/storage.md). |
| **Networks** (`caiman-cni`, API) | works | Per-VM TAP on a bridge. **Internal network**, the default: NAT to the node's uplink, an address fixed per VM; in a cluster the nodes join their bridges with a VXLAN tunnel, so it is one network for all of them, with the same gateway on every node (in clear between nodes unless the cluster's encryption is turned on). **Networks of the site**: a VM on a bridge of the site, with a VLAN if wanted, its address from the site's DHCP or fixed, the same on whichever node runs it. **More internal networks**, each with a name, its own range and its own tunnel, with or without a way out. **Encryption between nodes** of what the internal networks carry, with WireGuard, off until turned on. **Cards**: a machine takes up to eight; a trunk card carries several VLANs; a card can be held to a speed, captured to a pcap file and mirrored to another machine on its node, and each shows what it carries. The nodes ask each other every minute whether each VLAN truly reaches them. A node's bridge, a second card under it and the size of its frames are changed from Caimanos with a guard that undoes the change if the node loses the cluster: **not tried on a node installed from the ISO.** See [docs/operations/networks.md](./docs/operations/networks.md). |
| **caimanos** (command line) | works | Machines, nodes, the cluster, networks, stores, the SAN, volumes, events, logging in and profiles for several clusters. A client of the API: JSON or YAML answers, bare values for scripts, an exit code for each kind of failure, so other tools can manage a cluster through it. See [docs/operations/cli.md](./docs/operations/cli.md). |
| **Installer ISO** | works | Installs a node on a blank disk. Tested inside a caiman-vmm VM with UEFI; not yet on physical hardware or in BIOS mode. |
| **Import: disk conversion** | works | qcow2 disks, as Proxmox and libvirt store them, are converted to the raw disk the VMM takes: compressed images, snapshot and clone chains, every layout current QEMU writes. Checked byte for byte against qemu-img. An official Debian cloud image converted this way boots to a login prompt. VMDK and VHDX are not read yet. |
| **Import: from the console** | partial | The console imports a qcow2 or raw disk copied to the node (`POST /api/imports`), following the real progress of the conversion. It also lists the virtual machines of Proxmox, vSphere, oVirt, Nutanix and Oracle through their APIs, but cannot move one straight from there: `POST /api/import/vm` answers 501 instead of pretending. |
| **Placement and DRS** (API) | works in a lab | **Placement**: a virtual machine made without naming a node, and one recovered from a node that died, goes to the node left with most room, counted by the memory and processors machines were given (memory is not overcommitted; four vCPU per core by default; both are settings). One that fits nowhere is not started, and the record says why. **Emptying a node** (`caimanos node drain`): its machines on the shared store move away while they run, nothing new lands on it, and what cannot go is listed with the reason. **DRS**: the cluster says how far apart its fullest and emptiest nodes are and which moves would bring them closer; an administrator applies them, or the cluster does by itself, at one of three levels of effort. A machine can be kept apart from others of a group or tied to some nodes. Tested with three nested nodes; it goes by what machines were given, not yet by what they use. See [docs/operations/placement-drs.md](./docs/operations/placement-drs.md). The earlier `drs/` crate (a Kubernetes extender) is not what does this. |
| **Live migration** (`caiman-vmm`, API) | works in a lab | A running virtual machine of the shared store moves to another node without being stopped: its memory is copied while it works, then what changed, and it stops only for the last of it. Measured with three nested nodes on one NFS server, a 2 vCPU / 1 GiB Debian guest, 2026-12-10: stopped for 6 to 20 ms, idle or under load; none to two pings lost of one every 10 ms; open connections survive. The memory goes straight from one node's monitor to the other's, sealed with a key made for that move and packed where it packs: an idle, freshly started machine of 1 GiB moves in 1.1 to 1.2 s over links of about 480 MiB/s. The hand-over is acknowledged, and a move that fails leaves the machine running where it was. Same processor on both nodes, virtio devices, one machine at a time. **Not measured on physical servers**, where every figure will differ. The `livemig/` directory is an earlier skeleton and is not what does this. See [docs/operations/cli.md](./docs/operations/cli.md). |
| **GPU passthrough** | not working | Handing a graphics card to a virtual machine does not work yet: the hypervisor cannot pass a real PCI device. What exists is the inventory: `caimanos gpu list` shows the graphics cards of every node and says, for each, whether it could be handed over and what is in the way. The `gpu/` crate is an earlier skeleton that has never run on a card; its MIG and vGPU code are stubs. |
| **Micro-segmentation** (API, CLI, Havana) | works in a lab | A machine put in a group takes only what the rules of its groups allow, from another group, a range of addresses or anywhere; a machine in no group is not filtered. Kept in the cluster's record and applied on every node with nftables on the machine's own interface, by hardware address. On the internal network and on the site's networks, with or without a VLAN; a group can also limit what its machines open to what its rules let out, and each machine has a list of what was dropped for it. Up to 10,000 rules a group. A change of rules touches only what differs on each node. What a machine has open (over IPv4 and IPv6) goes with it on a live move. See [docs/operations/firewall.md](./docs/operations/firewall.md). |
| **Backups** (API, CLI, Havana) | works in a lab | A machine is backed up to a store apart from its own: a directory of an NFS server that every node mounts. Disks are cut into pieces of 4 MiB kept once however many backups share them, so every backup restores by itself and only what is new is written; a backup reads only the pieces written since the one before, which the monitor notes, and reads whole when that note is not certain (first backup, killed monitor, snapshot put back) and every seventh time to check it. A stopped machine on any store, a LUN included; a running one only where the store shares blocks between files (it is held for some tens of milliseconds and what is kept is its disks at that moment, without memory). Restore as a new machine or over the original, verify, plans at a time of day with what to keep by day, week and month, protecting one, giving back the room, and an alert for a machine without a backup. Tested with three nested nodes and one NFS server; measured there, 4 GiB with 1.5 GiB new in 31 s. A backup is copied to a second store, by hand or by its plan, with only the pieces that store lacks; it can be locked against deletion until a date; it can be kept in a vault (`caiman-vault`, a program of its own on a machine apart, which has no request that deletes); and a store of backups can be encrypted (AES-256-GCM, sealed on the node before anything leaves it), with a key that is written out to a file and brings the backups back after the cluster is lost. **Not there:** files one by one, consistency inside the guest, object storage (S3), machines on replicated stores. **Not measured against any other backup product.** See [docs/operations/cli.md](./docs/operations/cli.md). |
| **HA / auto-failover** | works in a lab | The virtual machines of a node that dies, if their disks are on the shared store, start again on the other nodes by themselves. Every node writes a beat to the store; a node whose beat stands still for 45 s is no longer writing there and its machines are given to others. A node that cannot write its beat for 20 s kills its own machines, and a watchdog restarts a node whose API hangs. A node that only loses the cluster's network keeps its machines: nobody takes them while its beat goes on. Tested with three nested nodes on one NFS server: a power cut (the machine was running again 55 s later with the NFS server's lease set to 30 s, and 107 s later with its default of 90 s), loss of storage, a hung API, and a partition. **Not tested on physical servers.** The NFS server is a single point of failure. Members talk over TLS, each with a key of its own. The cluster can have an address of its own that follows whichever node leads it, so the console stays reachable when a node dies, with one administrator password and one session for all nodes. The times are the default ones; the cluster can be set to act faster or to wait longer, and what it did and why can be read afterwards from any node (Activity, in Havana). A virtual machine can be put on one of the site's own networks, in a VLAN if wanted, so that it is reached from outside and keeps its address on whichever node runs it ([networks](docs/operations/networks.md)). How to set it up, and what happens when each thing fails: [docs/operations/cluster-ha.md](./docs/operations/cluster-ha.md). |
| **Suspend to disk** | works in a lab | A running machine is written to disk, memory and all, and goes on later from where it was. |
| **Snapshots and clones** | works in a lab | A snapshot of a stopped machine or of a running one, of every disk, with or without its memory; put back, deleted, and listed in Havana. A running machine only where its store shares blocks between files (XFS with reflink, btrfs); on a store on a LUN a snapshot is a whole copy of each disk, taken with the machine stopped. A clone copies every disk, from the machine or from one of its snapshots. |
| **A screen, a keyboard and a mouse** | works in a lab | A machine that starts from its own disk can be given a screen: a plain graphics card that the firmware and the machine's system draw on (1280 x 800; Windows needs no driver), with a PS/2 keyboard and mouse. Seen and used from Havana, in the machine's Console tab, with a protocol of its own (no VNC); `caimanos vm screenshot`, `vm key`, `vm type` and `vm mouse` from the command line. **Not yet:** moving a machine with a screen while it runs, or a snapshot of it with its memory (written, not merged); the keyboard in the firmware's own menus. |
| **Users, directories and tokens** | works in a lab | Users with one of three roles (viewer, operator, admin). People from an LDAP directory, from an Active Directory domain and from the nodes' own accounts (PAM) sign in, with groups mapped to roles, always over LDAPS or StartTLS. Tokens for programs, good for 90 days unless told otherwise. Seen against an OpenLDAP of test and a Samba acting as a domain controller, **not against a domain of Microsoft's**. No OpenID Connect and no SAML. |
| **Audit and logs** | works in a lab | Every request that changes something, every sign-in and every refusal is noted on the node it came in by: who, with which role, by which door, from where, and how it ended. Each node's record is chained, and Verify says where it breaks. Written out as CSV or JSON. The logs of the API, the kernel and each machine's monitor are read from any node. No forwarding to syslog yet. |
| **Tenants** | partial, in a lab | A cluster shared by tenants: each has its machines, its volumes, its users (`ana@acme`) and its tokens, and sees nothing of another's. The provider sets the most each may be given in machines, processors, memory and disk. **Not yet:** networks of a tenant's own (written, not merged), and until then a tenant's account does not make machines, the provider makes them for it; backups and audit by tenant, directories by tenant, the console. See [docs/operations/tenants.md](./docs/operations/tenants.md). |
| **Links between clusters** | works in a lab | Two independent clusters are linked with an invitation good once; each says what it lets the people of the other do. From one cluster the other is asked with your own account, and machines, nodes and events of both are listed together. A machine is sent to the other cluster switched off, as a copy while it goes on running, or moved as it runs; moved as it runs only on a network of the site that both clusters have, with the same VLAN. Tested between the lab's cluster of three nodes and a second one of a single node; a destination of several nodes has not been seen. |
| **History and alerts** | works in a lab | Each node keeps what it and its machines used of processor and memory for thirty days, drawn in Havana. Rules raise an alert when a node or a machine is at too much for too long, when a node is silent, when a store fills, when a machine has no backup; alerts are marked as seen and posted to an address of yours (a webhook). |
| **Network speed of a machine** | measured in a lab | The virtio card wakes on events and moves frames in batches. In the lab (nested nodes, 2026-12-09) a VM receives at 2.5 to 4.4 Gbit/s inside its node and at about 400 Mbit/s from a VM on another node through the tunnel; a ping between two VMs on a node takes 0.28 ms with the host's processors kept awake, 0.54 ms with them left to sleep. Before, everything received at 68 Mbit/s. Not measured on physical servers. The card offers the guest no offloads yet, and `vhost-net` is not used. See [docs/operations/networks.md](./docs/operations/networks.md#speed-and-latency). |

works = functional today · works in a lab = seen working in our lab of nested nodes, never on physical servers · partial = partially working · planned = not built, at most a design · scaffolding = designed but not implemented · skeleton = stub · target = stated goal

---

## Why no QEMU?

QEMU is a brilliant emulator covering 30+ architectures, dozens of devices,
and decades of compatibility. Caimanos does not need most of that. We support:

- One architecture (x86_64)
- Modern KVM-only acceleration (no software emulation fallback)
- A small fixed set of devices: 16550 UART, virtio-blk, virtio-net, and for
  guests without virtio drivers an NVMe controller and an Intel e1000 card

The result is a VMM in roughly 8,500 lines of Rust instead of hundreds of
thousands of lines of C. Firmware is not ours: guests boot through edk2. The trade-off is intentional: less compatibility,
more auditability and a smaller attack surface.

---

## Performance targets (not yet measured at scale)

Stated targets the project is built toward. Real benchmarks will be
published as features land and stabilize.

| Metric | Target | Status |
|---|---|---|
| VM boot time (Alpine, direct kernel) | < 500ms | ~1.3s in an earlier measurement; not re-measured on the current VMM |
| VMM binary size | < 5 MB | 1.8 MB in earlier builds; current binary larger |
| Network of a machine | to be set on physical servers | Lab figures above. What limits it now: one packet at a time (no offloads) and a wake-up of the card's thread per batch |
| Live migration blackout | < 1s | 6 to 20 ms in a nested lab (see above). To be measured on physical servers |
| Micro-segmentation overhead | to be set on physical servers | In a nested lab, new connections a second between two nodes were the same with no rules, 6 rules and 10,000 rules in a group (about 1,020 to 1,050). Done with nftables, not eBPF |

Please do not quote these as benchmarks — they are stated design goals.

---

## Comparison vs. the market

Honest version. In features Caimanos is now close to the others on paper.
In maturity it is far from all of them: it is alpha, it has only run in a
lab of three nested nodes, and nothing has been measured on a physical
server. The others have years in production, support and hardware
certification, which no feature list makes up for.

|  | **Caimanos (alpha)** | Proxmox VE | vSphere | Nutanix AHV | Harvester |
|---|---|---|---|---|---|
| Stability | alpha; a lab of nested nodes only | GA | GA | GA | GA |
| Shared storage: NFS, SAN LUN | lab only: NFS; iSCSI LUN with LVM and multipath, against a test target; Fibre Channel untried | yes: NFS, iSCSI, LVM [1] | yes ° | its own storage; an external array (Pure Storage FlashArray) since December 2025 [4] | Longhorn; other storage through CSI drivers since 1.5 [5] |
| Replicated storage of its own | partial, lab only: volumes and machines on DRBD 9; no restart on another node yet when a node is lost | Ceph, built in [1] | vSAN ° | yes (its own) ° | Longhorn ° |
| Snapshots | lab only; of a running machine only on XFS or btrfs | yes [1] | yes ° | yes ° | yes ° |
| Live migration | lab only, on NFS or a SAN LUN | yes [1] | yes (vMotion) ° | yes ° | yes ° |
| A running machine to another, independent cluster | lab only, on a site network both clusters have | yes, with Proxmox Datacenter Manager [2] | yes (cross-vCenter vMotion) ° | not looked up | not looked up |
| HA / auto-failover | lab only, on NFS or a SAN LUN | yes [1] | yes ° | yes ° | yes ° |
| Evening the nodes out | by what machines were given, not by what they use | by what nodes and guests use, since 9.2 (May 2026) [3] | yes, by use (DRS) ° | yes ° | not looked up |
| Backup | lab only: only changed blocks read, encrypted stores, a second copy elsewhere, locks, a vault; no single files, no S3; not measured against anyone | Proxmox Backup Server: incremental, encrypted at the client [1] | through other products ° | through other products ° | built in, to NFS or S3 ° |
| Firewall between machines | lab only: groups and rules, IPv4 and IPv6 | built in, IPv4 and IPv6 [1] | NSX, a separate product ° | Flow, a separate product ° | not looked up |
| Directories and single sign-on | LDAP, Active Directory, PAM; no OpenID Connect, no SAML | PAM, LDAP, Active Directory, OpenID Connect [1] | Active Directory, SAML ° | Active Directory, SAML ° | through Rancher ° |
| Tenants | partial, lab only: tenants with quotas; no networks of their own yet | pools and roles; multitenancy in its SDN [1] | through other products ° | projects ° | through Rancher ° |
| A graphical console | lab only: screen, keyboard and mouse in the browser | yes ° | yes ° | yes ° | yes ° |
| Windows installed from an ISO | no: brought in already installed | yes ° | yes ° | yes ° | yes ° |
| GPU for machines | no (an inventory of the cards only) | passthrough ° | passthrough and vGPU ° | passthrough and vGPU ° | passthrough ° |
| Open source | Apache 2.0 | GNU AGPL | proprietary | proprietary | Apache 2.0 |
| No QEMU | **yes** | no | n/a | no | no |
| Single Rust codebase | **yes** | mixed | proprietary | proprietary | Go + k8s |

Where the other columns come from. Cells with a number were read on the
vendor's own page on 2026-12-31. Cells with ° are common knowledge of
those products, **not read that day**: check them before relying on them.
Nothing here is a side-by-side test.

1. [Proxmox VE features](https://proxmox.com/en/products/proxmox-virtual-environment/features)
2. [Proxmox Datacenter Manager](https://proxmox.com/en/products/proxmox-datacenter-manager/overview)
3. [Proxmox VE 9.2, press release](https://www.proxmox.com/en/about/company-details/press-releases/proxmox-virtual-environment-9-2)
4. [Nutanix with FlashArray now generally available](https://www.nutanix.com/blog/nutanix-with-flasharray-now-generally-available)
5. [Harvester: third-party storage through CSI drivers](https://docs.harvesterhci.io/v1.8/advanced/csidriver)

The "no QEMU, single Rust codebase" rows are what makes Caimanos worth
building, with nothing in it that ties you to another vendor. What it
still has to earn is what the others already have: an official ISO on
physical servers under a real load, measured.

---

## Install

> Alpha software — not for production. Run on a test host.

**From the ISO.** Download `caiman-os-<version>-x86_64.iso` from the
[latest release](https://github.com/Capablanca-Digital/caiman-os/releases/latest),
write it to a USB drive and boot it. The installer asks for a disk, a host
name, an administrator password and the network, and installs a node. See
[docs/operations/iso.md](./docs/operations/iso.md).

```bash
dd if=caiman-os-<version>-x86_64.iso of=/dev/sdX bs=4M conv=fsync status=progress
```

**On an existing Linux host.** See
[docs/operations/install.md](./docs/operations/install.md).

**Requirements:** x86_64 · VT-x / AMD-V · 4 GiB RAM minimum.

---

## Quick start

On a node installed from the ISO the dashboard is at `http://<node address>`.
Sign in as `admin` with the administrator password chosen during
installation. The same over the API:

```bash
# On a host set up by hand, choose the administrator password first:
#   caiman-api set-admin-password

TOKEN=$(curl -s -X POST http://localhost:8765/auth/token \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"<administrator password>"}' | jq -r .token)

# Fetch an unmodified cloud image (on an ISO node)
caiman-fetch-image debian-12

# Create a VM that boots it through UEFI firmware
curl -X POST http://localhost:8765/api/vms \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"name":"web-01","cpus":2,"memMib":2048,"firmware":"default",
       "baseImage":"debian-12.img","sshKeys":["ssh-ed25519 AAAA... you@host"]}'
```

Everyone else signs in as a user with a role: `viewer` looks, `operator`
runs machines and their disks, `admin` changes anything
(`caimanos user add ana --role operator`). Nobody gets in without an account.

---

## Components

| Component | State | Description |
|---|---|---|
| **Storage** (in [api/](./api)) | works in a lab | Stores on NFS and on a LUN of a SAN, volumes, disk space, iSCSI with multipath, SCSI reservations: `api/src/stores.rs`, `shared.rs`, `volumes/`, `space.rs`, `san.rs`, `lvm.rs`, `pr.rs`; volumes replicated on the nodes' own disks, in part: `replicated.rs`. See [docs/operations/storage.md](./docs/operations/storage.md) |
| [vmm/](./vmm) | works | KVM VMM without QEMU. Live migration is here too (`vmm/src/moving.rs`) |
| [api/](./api) | works | REST API + WebSocket + JWT, and most of what a cluster does: high availability (`guard.rs`), placement and DRS, storage (the row above), snapshots, backups (`backups.rs`, `backup_*.rs`), the firewall between machines (`firewall.rs`), networks and cards, users, directories and tokens (`auth/`), the audit (`audit.rs`), tenants (`tenants.rs`), links between clusters (`links.rs`, `everywhere.rs`), history and alerts (`usage_history.rs`, `alerts.rs`), the screen of a machine (`screen.rs`) |
| [caiman-ui/](./caiman-ui) | works | Havana, the web console (React): every page named in the table above, with a serial console (xterm) and a machine's screen in the browser |
| [cluster/](./cluster) | works | Membership and the replicated record (Raft, through `openraft`) |
| [cni/](./cni) | works | NAT + bridge networking |
| [drs/](./drs) | superseded | An earlier skeleton (k8s extender). Placement and DRS are in `api/src/placement.rs`, `drain.rs` and `drs.rs` |
| [livemig/](./livemig) | superseded | An earlier skeleton. Live migration is in `vmm/src/moving.rs` and the API |
| [gpu/](./gpu) | skeleton | An earlier skeleton, never run on a card. The inventory of cards is in `api/src/gpu.rs` |
| [mcp/](./mcp) | stub | AI / MCP server |
| [cli/](./cli) | works | The `caimanos` command line: machines and their cards, snapshots and screen, nodes, cluster, networks, stores, the SAN, volumes, backups, firewall, users, tokens, tenants, links, alerts, audit, logs, events. A client of the API, for people and for other programs. See [docs/operations/cli.md](./docs/operations/cli.md) |
| [bridge/](./bridge) | works | Disk conversion from qcow2 for imports (`bridge/src/qcow2.rs`) |
| [vault/](./vault) | works in a lab | `caiman-vault`: backups kept on a machine apart, where the cluster cannot delete them |
| [pam/](./pam) | works in a lab | `caiman-pam`: the small program through which a node checks its own accounts |
| [firmware/](./firmware) | works | Build of the edk2 UEFI firmware guests boot with |
| [iso/](./iso) | works | Installer ISO |
| [storage/](./storage) | superseded | An earlier design of replicated storage (VSAN + vVols), as types and routes, never built. Replicated stores are in `api/src/replicated.rs`, on DRBD 9 |

---

## Roadmap

The full, current roadmap is in [ROADMAP.md](./ROADMAP.md) — the single
source of truth. Summary below.

**Done** (in a lab of nested nodes unless said otherwise)
- [x] KVM VMM without QEMU; guests boot from their own unmodified disk through UEFI firmware; NVMe and e1000 for guests without virtio drivers; cloud-init
- [x] REST API, the `caimanos` command line and the Havana console, with a manual
- [x] Installer ISO that installs a working node (v1.4.1; what is on `main` since is in no ISO yet)
- [x] Disk conversion from qcow2 (Proxmox, libvirt), checked against qemu-img; the console imports a disk image copied to the node
- [x] A cluster of three or more nodes with high availability, live migration, placement, emptying a node and DRS
- [x] Storage on NFS and on a LUN of a SAN (iSCSI, multipath, SCSI reservations); several disks, volumes, snapshots and clones
- [x] Networks of the site with VLANs, internal networks with a name, several cards, encryption between nodes, a firewall between machines
- [x] Backups: only what changed is read, plans, a second copy elsewhere, locks, a vault, encryption
- [x] Users with roles, LDAP, Active Directory and PAM, tokens, an audit, logs, history and alerts
- [x] Links between independent clusters, and a machine sent or moved running from one to the other
- [x] A screen, keyboard and mouse for a machine, in the console

**In hand** (written, in pull requests, not merged)
- [ ] Replicated stores: a machine started on another node when its node is lost
- [ ] Tenants: networks of their own (tenants and their quotas are merged)
- [ ] A machine with a screen saved with its memory and moved while it runs
- [ ] The official ISO with all of the above

**Next**
- [ ] **Phase 1** · Single-node core — mostly done. Left: the ISO on physical hardware and in BIOS mode, TLS for the console, boot latency, a CD-ROM drive
- [ ] **Phase 2** · Caimanos Bridge — cold import for Proxmox / libvirt. The converter, the API entry point and the console's import page are done; what is left is fetching the disk from the source
- [ ] **Phase 3** · Caimanos Bridge — cold import for vSphere, then Nutanix / OpenStack / Harvester. Not started
- [ ] **Phase 4** · Cluster, storage, live migration, HA — done in the lab, replicated storage in part. Left: three physical servers under a real load, a real array and Fibre Channel, DRS by what machines use, GPU
- [ ] **Phase 5** · Sovereign runtime — directories, the audit and tenants are done or in hand. Left: SPID / CIE / eIDAS, OpenID Connect, audit and backups by tenant
- [ ] **Phase 6** · Self-service deploy (PaaS). Designed (workers: an OCI image in a microVM of its own); nothing built, and it waits for the ISO

Windows Server 2025 boots from an imported disk and is used through its
screen in the console, or over its serial management console. Installing
it from an ISO and virtio drivers are open work; it is not moved while it
runs with a screen yet.

---

## Contributing

This is an ambitious, early-stage project and contributions are very
welcome — especially in storage, networking, and live migration.

See [CONTRIBUTING.md](./CONTRIBUTING.md). Start by reading the relevant
component README to understand current state vs. designed state.

```bash
git clone https://github.com/Capablanca-Digital/caiman-os
cargo build --workspace
cd caiman-ui && npm install && npm run dev
```

---

## License

Apache 2.0 — see [LICENSE](./LICENSE)

---

**Named after the Cuban crocodile 🐊**

[caimanos.com](https://caimanos.com) · [GitHub](https://github.com/Capablanca-Digital/caiman-os)
