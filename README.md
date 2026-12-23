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
> The VMM, REST API, and UI are functional and run real VMs without QEMU.
> A cluster with high availability, live migration, and storage on NFS or on
> a LUN of a SAN work in a lab.
> Higher-level subsystems (storage replicated between nodes, GPU)
> are in active development — most exist today
> as designed scaffolding (types, REST routes, algorithm sketches) and need
> further implementation before reaching the performance targets below.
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
| **caiman-ui** (React dashboard) | works | Havana: virtual machines with a serial console you can type into, and the nodes of the cluster with their state and what each is doing on the shared store. In a cluster: the node of each virtual machine, a choice of node when creating one, and moving one to another node, running or stopped. Every machine has one Actions menu: shut down, restart, pause, suspend to disk, move, clone, change processors and memory. The import page imports a qcow2 or raw disk copied to the node. An emptied node is restarted or switched off, and one lost for good removed, from Nodes; a stopped machine is renamed and given another network, address, kind of network card or disk bus. Stores, the SAN and volumes are not in the console yet. No TLS yet. Several clusters can be signed in to at once: each shows how it is, and virtual machines, nodes and events are listed together, with each action sent to the cluster the machine is in. |
| **caiman-cluster** | works | Three or more nodes keep one replicated record (Raft, through the `openraft` library) and carry on when a minority stops. Members are told apart as active or not responding. Every virtual machine is in that record: its description, the node that owns it, whether it should be running, and an address that is unique in the cluster. Tested with three nodes in a lab. Members talk to each other over TLS on a port of their own, each known by a key that never leaves it; the record holds their fingerprints, and a node joins with a token good once. |
| **Storage: stores on NFS** | works in a lab | A cluster has one or several stores. `caimanos store add nfs` enters an NFS export and every node mounts it by itself, again after each restart; the export an administrator mounted by hand at `/var/lib/caiman/shared` stays and is the store called `shared`. A new virtual machine's disk goes to the store it names, and the machine can be moved to another node, running or stopped. A node uses a store only if it holds the cluster's mark. A node that loses one store kills the machines that keep a disk on it and no others, and starts them again when the store is back. Tested on NFS 4.2 in a lab. See [docs/operations/storage.md](./docs/operations/storage.md). |
| **Storage: disks and volumes** | works | A stopped machine is given up to eight disks, files or block devices of its node. A volume is a disk apart from any machine: made on a store, on one node, or from a device; attached to a stopped machine, detached, attached to another. Disk is counted by what was promised, per node and per store, and what would promise more than there is is refused. From the command line and the API; not in the console yet. No snapshots. |
| **Storage: SAN and stores on a LUN** | works in a lab | `caimanos san` shows what each node is to a SAN and every LUN any node sees; an iSCSI target entered once is logged in to by every node, by each portal, with multipath, and CHAP if asked. A LUN every node sees becomes a store (`caimanos store add lun`): an LVM volume group, with each volume and each machine's disk a logical volume active only where its machine runs. Machines start from it and move while they run. Every node keeps a key on the LUN with SCSI persistent reservations, and a machine is taken from a node that died or lost the LUN only after that node's key is removed. **Tested with three nested nodes against one test iSCSI target (LIO) with two portals: not against a real array, and Fibre Channel has not been tried.** Disks there are not grown or cloned yet. See [docs/operations/storage.md](./docs/operations/storage.md). |
| **Networks** (`caiman-cni`, API) | works | Per-VM TAP on a bridge. **Internal network**, the default: NAT to the node's uplink, an address fixed per VM; in a cluster the nodes join their bridges with a VXLAN tunnel, so it is one network for all of them, with the same gateway on every node (not encrypted between nodes). **Networks of the site**: a VM on a bridge of the site, with a VLAN if wanted, its address from the site's DHCP or fixed, the same on whichever node runs it. See [docs/operations/networks.md](./docs/operations/networks.md). |
| **caimanos** (command line) | works | Machines, nodes, the cluster, networks, stores, the SAN, volumes, events, logging in and profiles for several clusters. A client of the API: JSON or YAML answers, bare values for scripts, an exit code for each kind of failure, so other tools can manage a cluster through it. See [docs/operations/cli.md](./docs/operations/cli.md). |
| **Installer ISO** | works | Installs a node on a blank disk. Tested inside a caiman-vmm VM with UEFI; not yet on physical hardware or in BIOS mode. |
| **Import: disk conversion** | works | qcow2 disks, as Proxmox and libvirt store them, are converted to the raw disk the VMM takes: compressed images, snapshot and clone chains, every layout current QEMU writes. Checked byte for byte against qemu-img. An official Debian cloud image converted this way boots to a login prompt. VMDK and VHDX are not read yet. |
| **Import: from the console** | partial | The console imports a qcow2 or raw disk copied to the node (`POST /api/imports`), following the real progress of the conversion. It also lists the virtual machines of Proxmox, vSphere, oVirt, Nutanix and Oracle through their APIs, but cannot move one straight from there: `POST /api/import/vm` answers 501 instead of pretending. |
| **Placement and DRS** (API) | works in a lab | **Placement**: a virtual machine made without naming a node, and one recovered from a node that died, goes to the node left with most room, counted by the memory and processors machines were given (memory is not overcommitted; four vCPU per core by default; both are settings). One that fits nowhere is not started, and the record says why. **Emptying a node** (`caimanos node drain`): its machines on the shared store move away while they run, nothing new lands on it, and what cannot go is listed with the reason. **DRS**: the cluster says how far apart its fullest and emptiest nodes are and which moves would bring them closer; an administrator applies them, or the cluster does by itself, at one of three levels of effort. A machine can be kept apart from others of a group or tied to some nodes. Tested with three nested nodes; it goes by what machines were given, not yet by what they use. See [docs/operations/placement-drs.md](./docs/operations/placement-drs.md). The earlier `drs/` crate (a Kubernetes extender) is not what does this. |
| **Live migration** (`caiman-vmm`, API) | works in a lab | A running virtual machine of the shared store moves to another node without being stopped: its memory is copied while it works, then what changed, and it stops only for the last of it. Measured with three nested nodes on one NFS server, a 2 vCPU / 1 GiB Debian guest, 2026-12-10: stopped for 6 to 20 ms, idle or under load; none to two pings lost of one every 10 ms; open connections survive. The memory goes straight from one node's monitor to the other's, sealed with a key made for that move and packed where it packs: an idle, freshly started machine of 1 GiB moves in 1.1 to 1.2 s over links of about 480 MiB/s. The hand-over is acknowledged, and a move that fails leaves the machine running where it was. Same processor on both nodes, virtio devices, one machine at a time. **Not measured on physical servers**, where every figure will differ. The `livemig/` directory is an earlier skeleton and is not what does this. See [docs/operations/cli.md](./docs/operations/cli.md). |
| **GPU passthrough** | not working | Handing a graphics card to a virtual machine does not work yet: the hypervisor cannot pass a real PCI device. What exists is the inventory: `caimanos gpu list` shows the graphics cards of every node and says, for each, whether it could be handed over and what is in the way. The `gpu/` crate is an earlier skeleton that has never run on a card; its MIG and vGPU code are stubs. |
| **Micro-segmentation** (API, CLI, Havana) | partial | A machine put in a group takes only what the rules of its groups allow, from another group, a range of addresses or anywhere; a machine in no group is not filtered. Kept in the cluster's record and applied on every node with nftables on the machine's own interface, by hardware address. On the internal network and on the site's networks, with or without a VLAN; a group can also limit what its machines open to what its rules let out, and each machine has a list of what was dropped for it. Up to 10,000 rules a group. A change of rules touches only what differs on each node. What a machine has open (TCP and UDP over IPv4) goes with it on a live move. See [docs/operations/firewall.md](./docs/operations/firewall.md). |
| **Backups** (API, CLI, Havana) | works in a lab | A machine is backed up to a store apart from its own: a directory of an NFS server that every node mounts. Disks are cut into pieces of 4 MiB kept once however many backups share them, so every backup restores by itself and only what is new is written; a backup reads only the pieces written since the one before, which the monitor notes, and reads whole when that note is not certain (first backup, killed monitor, snapshot put back) and every seventh time to check it. A stopped machine on any store, a LUN included; a running one only where the store shares blocks between files (it is held for some tens of milliseconds and what is kept is its disks at that moment, without memory). Restore as a new machine or over the original, verify, plans at a time of day with what to keep by day, week and month, protecting one, giving back the room, and an alert for a machine without a backup. Tested with three nested nodes and one NFS server; measured there, 4 GiB with 1.5 GiB new in 31 s. **Not there:** a copy outside the cluster, encryption, files one by one, consistency inside the guest. See [docs/operations/cli.md](./docs/operations/cli.md). |
| **HA / auto-failover** | works in a lab | The virtual machines of a node that dies, if their disks are on the shared store, start again on the other nodes by themselves. Every node writes a beat to the store; a node whose beat stands still for 45 s is no longer writing there and its machines are given to others. A node that cannot write its beat for 20 s kills its own machines, and a watchdog restarts a node whose API hangs. A node that only loses the cluster's network keeps its machines: nobody takes them while its beat goes on. Tested with three nested nodes on one NFS server: a power cut (the machine was running again 55 s later with the NFS server's lease set to 30 s, and 107 s later with its default of 90 s), loss of storage, a hung API, and a partition. **Not tested on physical servers.** The NFS server is a single point of failure, and members talk in clear. The cluster can have an address of its own that follows whichever node leads it, so the console stays reachable when a node dies, with one administrator password and one session for all nodes. The times are the default ones; the cluster can be set to act faster or to wait longer, and what it did and why can be read afterwards from any node (Activity, in Havana). A virtual machine can be put on one of the site's own networks, in a VLAN if wanted, so that it is reached from outside and keeps its address on whichever node runs it ([networks](docs/operations/networks.md)). How to set it up, and what happens when each thing fails: [docs/operations/cluster-ha.md](./docs/operations/cluster-ha.md). |
| **Suspend to disk** | works in a lab | A running machine is written to disk, memory and all, and goes on later from where it was. |
| **Network speed of a machine** | measured in a lab | The virtio card wakes on events and moves frames in batches. In the lab (nested nodes, 2026-12-09) a VM receives at 2.5 to 4.4 Gbit/s inside its node and at about 400 Mbit/s from a VM on another node through the tunnel; a ping between two VMs on a node takes 0.28 ms with the host's processors kept awake, 0.54 ms with them left to sleep. Before, everything received at 68 Mbit/s. Not measured on physical servers. The card offers the guest no offloads yet, and `vhost-net` is not used. See [docs/operations/networks.md](./docs/operations/networks.md#speed-and-latency). |
| **Storage replicated between nodes** | planned | Storage of Caimanos's own, with each node's disks replicated to the others (vSAN-style). Not built: the `storage/` directory holds only its design, as types and API routes. Today's storage is the three "Storage:" rows above. |

works = functional today · partial = partially working · planned = not built, at most a design · scaffolding = designed but not implemented · skeleton = stub · target = stated goal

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

Honest version. Caimanos is early-stage; established platforms are mature,
battle-tested, and have ecosystems we do not have yet.

|  | **Caimanos (alpha)** | Proxmox VE | vSphere | Nutanix AHV | Harvester |
|---|---|---|---|---|---|
| Stability | alpha | GA, ~15 years | GA, ~20 years | GA, ~10 years | GA, ~3 years |
| Shared storage: NFS, SAN LUN | lab only: NFS; iSCSI LUN with LVM and multipath, against a test target; Fibre Channel untried | yes | yes | no (its own DSF) | through CSI drivers |
| Volumes apart from a machine | yes; no snapshots, not grown on a LUN | yes | yes | yes | yes |
| Distributed storage of its own | planned | external Ceph | vSAN | DSF | Longhorn |
| Live migration | lab only, on NFS or a SAN LUN | yes | yes (vMotion) | yes | yes |
| HA / auto-failover | lab only, on NFS or a SAN LUN | yes | yes | yes | yes |
| Backup / DR | lab only: backups to NFS with plans; no copy off site, no encryption, no replication | PBS | SRM | Mine | external |
| GPU MIG / vGPU | no (passthrough planned) | passthrough | yes | yes | passthrough |
| Multi-tenant / SSO | planned | LDAP / SAML | AD / SAML | AD | OIDC |
| Open source | Apache 2.0 | GNU AGPL | proprietary | proprietary | Apache 2.0 |
| No QEMU | **yes** | no | n/a | no | no |
| Single Rust codebase | **yes** | mixed | proprietary | proprietary | Go + k8s |

The "no QEMU, single Rust codebase" column is what makes Caimanos worth
building. Everything else needs to be earned through implementation.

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
| **Storage** (in [api/](./api)) | works in a lab | Stores on NFS and on a LUN of a SAN, volumes, disk space, iSCSI with multipath, SCSI reservations: `api/src/stores.rs`, `shared.rs`, `volumes/`, `space.rs`, `san.rs`, `lvm.rs`, `pr.rs`. See [docs/operations/storage.md](./docs/operations/storage.md) |
| [vmm/](./vmm) | works | KVM VMM without QEMU. Live migration is here too (`vmm/src/moving.rs`) |
| [api/](./api) | works | REST API + WebSocket + JWT, and most of what a cluster does: high availability (`guard.rs`), placement and DRS, and storage (the row above) |
| [caiman-ui/](./caiman-ui) | works | Havana, the web console (React), with a serial console in the browser (xterm). Stores, the SAN and volumes are not in it yet |
| [cluster/](./cluster) | works | Membership and the replicated record (Raft, through `openraft`) |
| [cni/](./cni) | works | NAT + bridge networking |
| [drs/](./drs) | superseded | An earlier skeleton (k8s extender). Placement and DRS are in `api/src/placement.rs`, `drain.rs` and `drs.rs` |
| [livemig/](./livemig) | superseded | An earlier skeleton. Live migration is in `vmm/src/moving.rs` and the API |
| [gpu/](./gpu) | skeleton | An earlier skeleton, never run on a card. The inventory of cards is in `api/src/gpu.rs` |
| [mcp/](./mcp) | stub | AI / MCP server |
| [cli/](./cli) | works | The `caimanos` command line: machines, nodes, cluster, networks, stores, the SAN, volumes, events. A client of the API, for people and for other programs. See [docs/operations/cli.md](./docs/operations/cli.md) |
| [bridge/](./bridge) | works | Disk conversion from qcow2 for imports (`bridge/src/qcow2.rs`) |
| [firmware/](./firmware) | works | Build of the edk2 UEFI firmware guests boot with |
| [iso/](./iso) | works | Installer ISO |
| [storage/](./storage) | planned | The design of storage replicated between nodes (VSAN + vVols), as types and routes. Not built, and not where today's storage is: see the first row |

---

## Roadmap

The full, current roadmap is in [ROADMAP.md](./ROADMAP.md) — the single
source of truth. Summary below.

**Done**
- [x] KVM VMM without QEMU; virtio-blk / virtio-net / serial console
- [x] Guests boot from their own unmodified disk through UEFI firmware
- [x] NVMe and e1000 for guests without virtio drivers; cloud-init
- [x] REST API + JWT + WebSocket; single-node VM lifecycle; users with three roles
- [x] React dashboard with interactive console
- [x] Installer ISO that installs a working node
- [x] Disk conversion from qcow2 (Proxmox, libvirt), checked against qemu-img
- [x] Import wizard, discovery only, against 9 sources
- [x] More than one disk per VM, and volumes
- [x] The console imports a disk image copied to the node

**Next**
- [ ] **Phase 1** · Solidify the single-node core — boot latency, LVM thin-pool storage with snapshots, the ISO on physical hardware
- [ ] **Phase 2** · Caimanos Bridge — cold import for Proxmox / libvirt. The converter, the API entry point and the console's import page are done; what is left is fetching the disk from the source
- [ ] **Phase 3** · Caimanos Bridge — cold import for vSphere, then Nutanix / OpenStack / Harvester
- [ ] **Phase 4** · In progress. Cluster and HA / auto-failover are done and tested in a lab on shared NFS storage; live migration, placement, emptying a node and DRS work in the lab, and so do several stores, a SAN over iSCSI and stores on a LUN with SCSI reservations (against a test target); next storage in the console, distributed storage, and all of it on physical hardware
- [ ] **Phase 5** · Sovereign runtime — identity (SPID / CIE / eIDAS), audit logging, portability
- [ ] **Phase 6** · Self-service deploy (PaaS)

Windows Server 2025 boots and is usable over its serial management console.
A graphical console, installation from an ISO and virtio drivers are open
work, not scheduled yet.

Micro-segmentation (nftables on each machine's interface, loaded by the
API, with no kernel module and no eBPF) works in a lab; what is left of it
and MCP / AI integration are tracked but off the critical path.

- [ ] **v2.0** · First stable release · production claims with measured benchmarks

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
