# Caimanos — Roadmap

This document is the single source of truth for where Caimanos is going and in
what order. It supersedes the short milestone list in the README. Where the two
disagree, this file wins, and the README will be updated to match.

Caimanos is **alpha software**. The VMM runs real VMs without QEMU and boots
standard Linux distributions, but most higher-level subsystems are still
scaffolding. This roadmap is honest about that: each item is labelled with its
real state, and dates are directional, not commitments.

---

## How to read this

- **Milestones are capability-based, not version-numbered.** A milestone lands
  when the capability works, not when a tag is cut.
- **Release tags (ISO builds, container images) are decoupled from maturity
  milestones.** A `vX.Y.Z` tag is a build artifact for a given day; it does not
  imply the project as a whole has reached that maturity. The project as a whole
  remains pre-1.0 until the Stable Release criteria at the bottom are met.
- **State labels** follow the README convention: `works` · `partial` ·
  `scaffolding` · `skeleton` · `target`.
- **Ordering is deliberate.** We finish the things that deliver value first
  (migration off existing hypervisors), then the platform depth that makes
  Caimanos a production destination, and we leave the self-service layer for last.

---

## Where we are now (alpha)

| Capability | State |
| --- | --- |
| caiman-vmm — KVM without QEMU: ACPI, PCI, virtio-blk / virtio-net, serial, SMBIOS | works |
| Boots unmodified cloud images from their own disk through UEFI firmware (Debian 12/13, Ubuntu 22.04/24.04, AlmaLinux 9, Rocky 8/9, Oracle Linux 10, FreeBSD 15.0) | works |
| Emulated NVMe disk and Intel e1000 card for guests without virtio drivers | works (Linux guests and Windows Server 2025) |
| cloud-init seed: host name, network, credentials | works |
| Guest reboot restarts the VM | works |
| Windows Server 2025 | boots from an imported disk: disk, network, a screen with keyboard and mouse in the console, and its serial management console (SAC). No installation from an ISO; not moved while it runs with a screen |
| DHCP on the node's bridge, with the address reserved for each VM | works |
| caiman-api — REST + JWT + WebSocket, VM lifecycle, disk import, users with three roles | works |
| Cluster — three or more nodes with one replicated record that holds every VM; a stopped member is detected; any node answers for every VM | works in a lab with three nodes |
| Stores on NFS — one or several, mounted by every node by itself; a VM moves to another node, running or stopped | works in a lab, NFS 4.2 |
| Disks and volumes — up to eight disks per VM; volumes apart from any machine, attached and detached; disk counted by what was promised | works (command line, API and console) |
| SAN — iSCSI targets logged in to by every node with multipath; a LUN as a store (LVM), machines that start from it and move while they run; SCSI persistent reservations before a machine is taken from a lost node | works in a lab against one test iSCSI target; no real array, no Fibre Channel |
| Live migration — a running VM of the shared store moves to another node, stopped for some tens of milliseconds | works in a lab with three nested nodes; not measured on physical servers |
| caiman-ui — Havana, the console: machines, nodes, networks, storage, snapshots, backups, firewall, alerts, audit and logs, users and tokens, linked clusters; a manual in English and Spanish | works (no TLS; tenants and replicated stores are not in it) |
| caiman-cni — NAT + bridge networking, address fixed per VM | works |
| Installer ISO | works in a VM with UEFI; untested on physical hardware and in BIOS mode |
| Disk conversion from qcow2 (Proxmox, libvirt): compressed images, backing chains, extended L2 | works, checked against qemu-img; an official Debian cloud image converted and booted |
| Import — the API takes a qcow2 or raw disk copied to the node and creates the VM | works |
| Import from the console — a qcow2 or raw disk copied to the node, with its real progress; discovery against Proxmox / vSphere / oVirt / Nutanix / Oracle | partial (a machine cannot be brought straight from those yet) |
| Placement — a new or recovered VM goes to the node with most room; a node can be emptied before maintenance | works in a lab with three nested nodes |
| DRS — advice on evening the nodes out, applied by an administrator or by the cluster itself, at three levels; rules to keep machines apart or on some nodes | works in a lab; counts what machines were given, not what they use |
| Console for several clusters — one browser signed in to many, with joint lists of machines, nodes and events | works; seen against one real cluster only |
| Replicated stores — volumes kept on two or three nodes' own disks (DRBD 9), and machines that start from them | partial, in a lab: a machine is not yet started elsewhere by itself when its node is lost, nor moved while it runs; no snapshots or backups of it |
| Snapshots and clones — of a stopped or a running machine, with or without memory; whole copies on a LUN | works in a lab; a running machine only on XFS with reflink or btrfs |
| Backups — only changed blocks read, plans, a second copy elsewhere, locks, a vault (`caiman-vault`), encrypted stores | works in a lab; no single files, no S3; not measured against other products |
| Networks — several cards, trunks, limits, capture, mirror; internal networks with a name; encryption between nodes (WireGuard) | works in a lab; a node's bridge changed from Caimanos is not tried on a node installed from the ISO |
| Directories, tokens, audit, logs — LDAP, Active Directory, PAM; tokens for programs; a chained audit; logs of every node | works in a lab; seen against OpenLDAP and Samba, not a Microsoft domain; no OpenID Connect or SAML |
| Tenants — closed spaces with their machines, volumes, users, tokens and quotas | partial, in a lab: no networks of their own yet, not in the console |
| Links between clusters — two independent clusters asked with one account; a machine sent off, copied while running, or moved while running | works in a lab between a cluster of three nodes and one of a single node |
| History and alerts — thirty days of use per node and machine; rules, a silent node, a full store; a webhook | works in a lab |
| A screen, keyboard and mouse for a machine, in the console | works in a lab; not saved with the machine's memory or moved while it runs yet |
| Micro-segmentation — groups of machines and allow rules between them, API, CLI and console | works in a lab with three nested nodes, for what comes in and what goes out, up to 10,000 rules a group; what a machine has open goes with it on a live move |
| HA / auto-failover | works in a lab with three nested nodes on one NFS server; not tested on physical servers |

The runtime works on a single node, nodes form a cluster, and the virtual
machines of a node that dies start again on the others when their disks are
on shared NFS storage or on a LUN of a SAN. A running virtual machine moves
between nodes and to another, linked cluster; new ones are placed where
there is room. Around that there are snapshots, backups, a firewall between
machines, users from a directory, an audit, tenants and alerts.

**All of it is tested in a lab of three nested nodes, and none of it on
physical servers.** In features the phases below are well advanced; in
maturity nothing has moved until an official ISO runs on real hardware
under a real load. That is what weighs most now, more than another feature.

---

## Phase 1 — Solidify the single-node core

**Goal:** everything we already claim actually works and holds up to scrutiny.
This is the credibility phase; nothing new is promised until the existing surface
is solid.

- [x] Guests boot from their own unmodified disk (UEFI firmware, ACPI, PCI,
      virtio over PCI). Networking works in VMs created through the API.
- [x] Real administrator authentication. The alpha default password is gone:
      an administrator password is required to change anything. Not PAM;
      OS users are still to do.
- [x] Users with a name, a password and a role (viewer, operator, admin),
      kept by the cluster and good on every node. Nobody looks without an
      account. A session ends when its user is disabled or changed.
- [x] ISO rebuild against the current VMM. Installs a working node; tested in
      a VM, not yet on physical hardware.
- [x] More than one disk per VM: up to eight, files or block devices of the
      node, given to a stopped machine. Volumes that exist apart from any
      machine.
- [ ] A CD-ROM drive; a disk added to a running machine.
- [ ] The ISO on physical hardware and in BIOS mode; firmware for network
      cards that need it.
- [ ] TLS for the node dashboard.
- [ ] Fix the boot-latency regression (HLT handler exits to userspace; the
      `sleep` in the vCPU loop breaks timing). Publish a *measured* boot time
      only after this lands.
- [ ] virtio-net in the small demo guest image (its kernel is built without
      `CONFIG_VIRTIO_NET`).
- [x] Snapshots, of a stopped or a running machine, with or without its
      memory, and clones from them. By sharing blocks on XFS with reflink
      or btrfs, and as whole copies on a LUN; not with LVM thin pools,
      which were the first idea.
- [ ] Internal cleanup: unify `state.json` vocabulary, normalise per-VM file
      layout, unify component versions, repository hygiene. (`caiman-microseg`,
      which never built, has been removed.)
- [x] Windows guests: Windows Server 2025, imported from Microsoft's
      evaluation disk, boots on the emulated NVMe and e1000 with the drivers
      it ships with and is managed over its serial console (SAC). Getting
      there fixed three defects Linux tolerated: the firmware dropped the
      FACS table, the serial port and clock were declared beside the PCI host
      bridge instead of under it, and the e1000 reported a link change on
      every control write.
- [x] A screen for machines: a plain graphics card, a PS/2 keyboard and
      mouse, seen and used from the console. Windows needs no driver.
- [ ] A machine with a screen saved with its memory and moved while it
      runs (written, not merged).
- [ ] Windows guests, open work: a CD-ROM or second disk to install from an
      ISO, MSI-X, virtio drivers, Hyper-V interfaces.

**Outcome:** a single-node hypervisor that is honest, reproducible, and safe to
hand to an evaluator.

---

## Phase 2 — Caimanos Bridge: cold import (Proxmox, libvirt)

**Goal:** move real workloads off an existing hypervisor and onto Caimanos, with a
scheduled maintenance window.

The discovery layer already calls real source APIs, the converter reads the
disks, and the API turns a disk copied to the node into a running virtual
machine. What is missing is the console's side and fetching the disk from
the source.

- [x] Convert qcow2 disks to the raw disk the VMM takes: compressed images,
      snapshot and clone chains, extended L2. Checked byte for byte against
      qemu-img. A backing file is followed only inside the directory of the
      image, so a crafted image cannot pull other files of the node in.
- [x] A converted disk boots: the official Debian 12 cloud image, converted
      from qcow2, reaches a login prompt.
- [x] An import entry point in the API: take an image, convert it, create the
      virtual machine (`POST /api/imports`, with progress). Tested with a
      Debian cloud image and with Windows Server 2025.
- [x] The console imports a disk image copied to the node and shows the
      real progress of the conversion. `POST /api/import/vm` answers 501
      instead of pretending.
- [ ] Fetch the disk from the source over SSH, with the host key verified.
- [ ] End-to-end **cold** import of a virtual machine exported from a real
      **Proxmox** and from **libvirt/KVM**.

**Scope note:** this phase is *cold* migration only — power off at the source,
convert, boot on Caimanos. Warm / continuous sync depends on live migration
(Phase 4). Cold migration with a maintenance window already covers the large
majority of real-world "move off my old hypervisor" needs.

**Outcome:** the first genuinely useful, demonstrable capability beyond the
single-node runtime — a migration path in, not just a place to create VMs.

---

## Phase 3 — Caimanos Bridge: vSphere and broader sources

**Goal:** cover the migration sources people most urgently want to leave.

- [ ] Cold import for **vSphere** (VMDK / VDDK handling — harder than KVM-native
      sources, hence sequenced after Proxmox/libvirt).
- [ ] Then **Nutanix**, **OpenStack**, **Harvester**, **Oracle**, as demand
      dictates.

**Outcome:** Caimanos Bridge becomes a credible "exit any hypervisor" tool. Still
cold-only; live/continuous modes arrive with Phase 4.

---

## Phase 4 — Cluster, distributed storage, live migration, HA

**Goal:** turn the single-node runtime into something that can host production at
scale — and unlock the warm/continuous Bridge modes.

The order inside this phase is deliberate. High availability comes first: it
is what lets someone trust a cluster with a real workload, and it does not
need live migration. Balancing comes last: it is an optimisation and depends
on live migration.

- [x] Cluster membership and quorum (3+ nodes, Raft through the `openraft`
      library): found a cluster, join it, a replicated key-value record, a
      member that stops is detected, the console lists the nodes. Tested with
      three nodes in a lab, including the loss and return of the leader.
- [x] Virtual machines in the shared record: description, owner, whether it
      should be running, and an address unique in the cluster. Any node
      lists every VM and passes a change or a console on to its owner. A VM
      whose node does not answer is shown as unknown, never as running.
- [x] A shared store: an NFS export mounted on every node, checked by a mark
      the cluster knows. New VMs go there; a stopped VM moves to another node
      by a change of owner in the record.
- [x] **HA / auto-failover**: VMs of a node that dies restart on the others.
      The proof of life is on the store itself: a beat every node writes
      there. 45 s without it and a node's VMs are given away; a node that
      cannot write it for 20 s kills its own; a watchdog covers a hung API.
      A node cut off from the cluster that still writes to the store keeps
      its VMs. Tested in the lab: power cut (back in 55 s with the NFS
      server's lease at 30 s, 107 s with its default of 90 s), storage loss,
      hung API, partition.
- [ ] The same on physical servers, with a hardware watchdog.
- [x] TLS between members: a key per node, the fingerprints in the
      cluster's record, no certificate authority. A node joins with a token
      good once. Tested in the lab; the join with a token only locally.
- [x] A record of what the cluster did and why, the same from every node.
- [x] Timing profiles for the whole cluster, changed in two safe steps.
- [x] External networks: a machine on the site's own network, in a VLAN,
      with the same address on whichever node runs it. Tested in the lab:
      reachable again 66 s after its node lost power.
- [x] Fixed: the virtio network card looked at its queues before the
      guest had finished setting them up, and could return buffers the
      guest never gave; the guest's kernel hung. Provoked on purpose: 8
      hangs in 12 boots before the fix, none in 12 after.
- [x] The internal network is one for the whole cluster: a VXLAN tunnel
      between the nodes' bridges, the same gateway on every node. Not
      encrypted.
- [x] An address for the cluster that follows its leader, with one
      administrator password and one session for all nodes.
- [x] Recovery under a minute: 55 s in the lab once the NFS server's lease
      is set to 30 s instead of its default 90 s.
- [ ] Recovery faster than that. What is left is Caimanos's own wait of 45 s
      before a silent node counts as gone.
- [x] A VM whose monitor crashed is started again, three times at most.
- [x] A command line, `caimanos`, that does what the console does and can
      be driven by other programs (JSON, exit codes, profiles).
- [x] Fixed: a member put out of the cluster could keep its TLS key in the
      record if the cluster was choosing a leader at that moment. Taking the
      key out is now retried, and reported if it could not be done.
- [x] Restart or switch off an emptied node, and put a member lost for good
      out of the cluster, from the API, the command line and the console.
- [ ] Start order; a node in maintenance that dies.
- [ ] Put an existing local VM on the shared store.
- [x] Several stores, with the NFS ones mounted by Caimanos. A node that
      loses one store kills only the machines with a disk on it, and
      starts them again when it is back.
- [x] A SAN seen by the cluster: iSCSI targets every node logs in to,
      with multipath and CHAP. Tested against one test target with two
      portals.
- [x] Stores on a LUN (LVM on the LUN): volumes, the disk a machine starts
      from, live migration. Against the same test target.
- [x] SCSI persistent reservations on those LUNs: a machine is taken from a
      node that died or lost the LUN only after that node's key is
      removed. Tested in the lab with a power cut and a cut path.
- [ ] The same against a real array, and over Fibre Channel. Growing and
      cloning a disk on a LUN.
- [x] Stores, the SAN and volumes in the console.
- [x] Replicated stores, first pieces: volumes kept on two or three nodes'
      own disks with DRBD 9, and machines that start from one. In the lab.
- [ ] Replicated stores, what is left: a machine started on another node
      when its node is lost (written, not merged), moved while it runs,
      snapshots, backups, the console.
- [x] Backups: stopped and running machines, only the changed blocks
      read, plans, a second copy in another store, locks, a vault the
      cluster cannot delete from, encrypted stores with a key that is
      written out.
- [ ] Backups: single files, consistency inside the guest, object storage
      (S3), and a measure against other products.
- [x] Networks: up to eight cards a machine, trunk cards, a limit, a
      capture and a mirror per card; internal networks with a name;
      encryption between nodes with WireGuard; the nodes check that each
      VLAN reaches them; a node's bridge and bond changed with a guard.
- [x] A firewall between machines (micro-segmentation): groups and rules,
      IPv4 and IPv6, in the API, the command line and the console.
- [x] History of use for thirty days, and alerts with a webhook.
- [x] Links between independent clusters: one account for both, joint
      lists, and a machine sent switched off, copied while it runs, or
      moved while it runs on a network both clusters have.
- [ ] Links: a destination of several nodes seen in the lab; machines on
      LUN stores at either end.
- [x] Live migration end-to-end (pre-copy; dirty-page tracking). Measured in
      the nested lab: stopped for 6 to 20 ms; a 1 GiB machine moves in
      1.1 to 1.2 s. Memory goes straight between monitors, sealed and
      packed. Machines of the shared store, same processor on both
      nodes, one at a time.
- [ ] Live migration: measure on physical servers; not send the memory a
      guest has freed; several machines at once;
      machines on a local disk; nodes with different processors.
- [x] Placement: a VM made without naming a node, or recovered after a
      node died, goes where most room is left. Images on the shared
      store so any node can make the machine.
- [x] Empty a node: its machines of the shared store move away running,
      and nothing new is put on it until it is put back in service.
- [x] DRS: advice, or moves made by the cluster itself, at three levels
      (low, medium, high); rules to keep machines apart or on some nodes;
      limits on how full a node may be made.
- [x] The leader hands the lead over before it is emptied or removed.
- [x] Console: several clusters signed in to at once.
- [ ] DRS by what machines use (processor), not only by what they were
      given; machine rules from the console; a warning when a named
      node is filled past the limit.

**Outcome:** Caimanos graduates from "single-node, good for pilots and smaller
deployments" to a runtime that can carry production-scale, highly-available
workloads. This is also what enables warm and continuous Bridge sync.

---

## Phase 5 — Sovereign runtime: identity, audit, portability

**Goal:** make Caimanos deployable in regulated and public-sector environments.

- [x] People from a directory: LDAP, Active Directory and the nodes' own
      accounts (PAM), with groups mapped to roles. Tokens for programs.
- [ ] Identity federation (OpenID Connect, SAML; SPID / CIE / eIDAS
      connectors for public-sector identity).
- [x] An audit of every change, sign-in and refusal, chained on each node
      and verified on demand; the logs of every node read from any.
- [x] Tenants: closed spaces in a cluster, with quotas.
- [ ] Tenants: networks of their own (written, not merged); audit and
      backups by tenant; the console.
- [ ] Workload portability (clean export/import, no lock-in).
- [ ] Service-level indicator and SLA reporting (built on the existing
      monitoring stack).
- [ ] Hardening to the security posture regulated deployments require.

**Outcome:** Caimanos becomes a runtime that an operator can deploy on sovereign
infrastructure and stand behind in front of an auditor.

---

## Phase 6 — Self-service (PaaS): autodespliegue

**Goal:** the developer-facing layer — push code, get a running service — on top
of the now-hardened sovereign runtime.

- [ ] Workers: an OCI image run in a small virtual machine of its own.
      Designed; nothing built, and it waits for the official ISO.
- [ ] Git push / Dockerfile / buildpack -> build -> deploy.
- [ ] Managed data services (PostgreSQL, Redis) provisioned on-cluster.
- [ ] Self-service developer portal and environments.

This is intentionally **last**. Self-service deployment is greenfield
convenience; it depends on everything below it being solid, and it matters less
than migration and reliability for the environments Caimanos targets first.

---

## Off the critical path (parallel / opportunistic)

These are real and wanted, but they do not gate the value sequence above and are
not on the critical path:

- **Micro-segmentation**: rules per machine, by group, kept in the
  cluster's record and applied on each node with nftables on the
  machine's own interface. In the API, the CLI and the console, on the internal
  network and the site's networks, for what comes in and for what a
  machine opens, with a list of what was dropped. What a machine has open goes with it on a live
  move, over IPv4 and IPv6. There is no kernel
  module and no eBPF program: the skeletons of both (`caiman_net.ko`,
  `microseg/`) never worked and were removed.
- **Network speed of a machine**. The virtio card handed over one
  received frame per pass and then slept 100 µs: 68 Mbit/s received,
  whatever the hardware. It now wakes on events and works in batches: in
  the lab 2.5 to 4.4 Gbit/s inside a node, about 400 Mbit/s between nodes
  through the tunnel. Next, in this order: offloads for the guest
  (checksum, segmentation, merged buffers), which is what the tunnel
  lacks; then `vhost-net`; and figures from physical servers.
- **Tokens for programs**: done. A program signs in with a token of its
  own, with a role, good for 90 days unless told otherwise.
- **MCP / AI integration** (MCP server + embedded assistant). Compelling, but it
  does not move migration or reliability forward, so it is deliberately not
  pulled ahead of the phases above.

---

## Stable Release (v2.0) criteria

The project leaves alpha and makes production claims only when:

- Live migration, HA, and replicated storage work on physical servers, not
  only in a lab of nested nodes.
- Performance targets are replaced by **measured, published benchmarks**.
- A clean upgrade path exists and breaking changes are no longer expected.

Until then: pre-1.0, breaking changes expected, not for production.

---

## A note on honesty

Caimanos is early. Established platforms are mature and battle-tested; Caimanos is
not, yet. The one thing this project will not do is overstate where it is. Every
capability is labelled with its real state, performance numbers are targets until
measured, and this roadmap is sequenced by what actually delivers value rather
than by what demos well.

*Apache 2.0. Contributions welcome — start with the component README to
understand current vs. designed state.*
