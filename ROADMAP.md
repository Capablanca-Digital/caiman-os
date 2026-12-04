# Caimán OS — Roadmap

This document is the single source of truth for where Caimán OS is going and in
what order. It supersedes the short milestone list in the README. Where the two
disagree, this file wins, and the README will be updated to match.

Caimán OS is **alpha software**. The VMM runs real VMs without QEMU and boots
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
  Caimán a production destination, and we leave the self-service layer for last.

---

## Where we are now (alpha)

| Capability | State |
| --- | --- |
| caiman-vmm — KVM without QEMU: ACPI, PCI, virtio-blk / virtio-net, serial, SMBIOS | works |
| Boots unmodified cloud images from their own disk through UEFI firmware (Debian 12/13, Ubuntu 22.04/24.04, AlmaLinux 9, Rocky 8/9, Oracle Linux 10, FreeBSD 15.0) | works |
| Emulated NVMe disk and Intel e1000 card for guests without virtio drivers | works (Linux guests and Windows Server 2025) |
| cloud-init seed: host name, network, credentials | works |
| Guest reboot restarts the VM | works |
| Windows Server 2025 | boots from an imported disk: disk, network, serial management console (SAC). No graphical console, no installation from an ISO |
| DHCP on the node's bridge, with the address reserved for each VM | works |
| caiman-api — REST + JWT + WebSocket, VM lifecycle, disk import, administrator and read-only roles | works |
| Cluster — three or more nodes with one replicated record; a stopped member is detected; the console lists the nodes | works in a lab with three nodes; VMs are not in the shared record yet |
| caiman-ui — React dashboard, interactive console | works (no TLS) |
| caiman-cni — NAT + bridge networking, address fixed per VM | works |
| Installer ISO | works in a VM with UEFI; untested on physical hardware and in BIOS mode |
| Disk conversion from qcow2 (Proxmox, libvirt): compressed images, backing chains, extended L2 | works, checked against qemu-img; an official Debian cloud image converted and booted |
| Import — the API takes a qcow2 or raw disk copied to the node and creates the VM | works |
| Import from the console — discovery against Proxmox / vSphere / oVirt / Nutanix / Oracle | partial (discovery only; the console's import page does not call the API yet) |
| Distributed storage, live migration, DRS, micro-seg | scaffolding / skeleton |
| HA / auto-failover | in progress: membership and replicated state done; shared storage, fencing and the restart are next |

The runtime works on a single node, and nodes can form a cluster. What a
cluster is for (restarting the virtual machines of a failed node, moving and
balancing them) still needs implementation. That is what the phases below
sequence. Phase 4 was brought forward and is being worked on now.

---

## Phase 1 — Solidify the single-node core

**Goal:** everything we already claim actually works and holds up to scrutiny.
This is the credibility phase; nothing new is promised until the existing surface
is solid.

- [x] Guests boot from their own unmodified disk (UEFI firmware, ACPI, PCI,
      virtio over PCI). Networking works in VMs created through the API.
- [x] Real administrator authentication. The alpha default password is gone:
      an administrator password is required to change anything, and every
      other login is read-only. Not PAM; OS users are still to do.
- [x] ISO rebuild against the current VMM. Installs a working node; tested in
      a VM, not yet on physical hardware.
- [ ] More than one disk per VM, and a CD-ROM drive. Today a VM has exactly
      one disk.
- [ ] The ISO on physical hardware and in BIOS mode; firmware for network
      cards that need it.
- [ ] TLS for the node dashboard.
- [ ] Fix the boot-latency regression (HLT handler exits to userspace; the
      `sleep` in the vCPU loop breaks timing). Publish a *measured* boot time
      only after this lands.
- [ ] virtio-net in the small demo guest image (its kernel is built without
      `CONFIG_VIRTIO_NET`).
- [ ] LVM thin-pool local storage with snapshots.
- [ ] Internal cleanup: unify `state.json` vocabulary, normalise per-VM file
      layout, unify component versions, repository hygiene. `caiman-microseg`
      does not build and has to be finished or removed from the workspace.
- [x] Windows guests: Windows Server 2025, imported from Microsoft's
      evaluation disk, boots on the emulated NVMe and e1000 with the drivers
      it ships with and is managed over its serial console (SAC). Getting
      there fixed three defects Linux tolerated: the firmware dropped the
      FACS table, the serial port and clock were declared beside the PCI host
      bridge instead of under it, and the e1000 reported a link change on
      every control write.
- [ ] Windows guests, open work: graphical console, a CD-ROM or second disk
      to install from an ISO, MSI-X, virtio drivers, Hyper-V interfaces.

**Outcome:** a single-node hypervisor that is honest, reproducible, and safe to
hand to an evaluator.

---

## Phase 2 — Caimán Bridge: cold import (Proxmox, libvirt)

**Goal:** move real workloads off an existing hypervisor and onto Caimán, with a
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
- [ ] The console shows the real progress of an import. Today the transfer
      it shows is not real.
- [ ] Fetch the disk from the source over SSH, with the host key verified.
- [ ] End-to-end **cold** import of a virtual machine exported from a real
      **Proxmox** and from **libvirt/KVM**.

**Scope note:** this phase is *cold* migration only — power off at the source,
convert, boot on Caimán. Warm / continuous sync depends on live migration
(Phase 4). Cold migration with a maintenance window already covers the large
majority of real-world "move off my old hypervisor" needs.

**Outcome:** the first genuinely useful, demonstrable capability beyond the
single-node runtime — a migration path in, not just a place to create VMs.

---

## Phase 3 — Caimán Bridge: vSphere and broader sources

**Goal:** cover the migration sources people most urgently want to leave.

- [ ] Cold import for **vSphere** (VMDK / VDDK handling — harder than KVM-native
      sources, hence sequenced after Proxmox/libvirt).
- [ ] Then **Nutanix**, **OpenStack**, **Harvester**, **Oracle**, as demand
      dictates.

**Outcome:** Caimán Bridge becomes a credible "exit any hypervisor" tool. Still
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
- [ ] Virtual machines in the shared record: which node owns each one, seen
      from every node.
- [ ] TLS between members. Today they share a secret sent in clear.
- [ ] **HA / auto-failover**: VMs of a failed node restart on another one.
      Needs the VM's disk reachable from another node and fencing of the
      failed node. First version on shared storage (NFS), without live
      migration.
- [ ] Caimán Storage — distributed block storage (vSAN-style).
- [ ] Live migration end-to-end (pre-copy; dirty-page tracking; sub-second
      blackout target, to be *measured*).
- [ ] DRS active across nodes.

**Outcome:** Caimán graduates from "single-node, good for pilots and smaller
deployments" to a runtime that can carry production-scale, highly-available
workloads. This is also what enables warm and continuous Bridge sync.

---

## Phase 5 — Sovereign runtime: identity, audit, portability

**Goal:** make Caimán deployable in regulated and public-sector environments.

- [ ] Identity federation (Keycloak; SPID / CIE / eIDAS connectors for
      public-sector identity).
- [ ] Tamper-evident audit logging, per-tenant scoping.
- [ ] Workload portability (clean export/import, no lock-in).
- [ ] Service-level indicator and SLA reporting (built on the existing
      monitoring stack).
- [ ] Hardening to the security posture regulated deployments require.

**Outcome:** Caimán becomes a runtime that an operator can deploy on sovereign
infrastructure and stand behind in front of an auditor.

---

## Phase 6 — Self-service (PaaS): autodespliegue

**Goal:** the developer-facing layer — push code, get a running service — on top
of the now-hardened sovereign runtime.

- [ ] Git push / Dockerfile / buildpack -> build -> deploy.
- [ ] Managed data services (PostgreSQL, Redis) provisioned on-cluster.
- [ ] Self-service developer portal and environments.

This is intentionally **last**. Self-service deployment is greenfield
convenience; it depends on everything below it being solid, and it matters less
than migration and reliability for the environments Caimán targets first.

---

## Off the critical path (parallel / opportunistic)

These are real and wanted, but they do not gate the value sequence above and are
not on the critical path:

- **XDP networking** (`caiman_net.ko`) and **micro-segmentation** enforcement.
- **MCP / AI integration** (MCP server + embedded assistant). Compelling, but it
  does not move migration or reliability forward, so it is deliberately not
  pulled ahead of the phases above.

---

## Stable Release (v2.0) criteria

The project leaves alpha and makes production claims only when:

- Live migration, HA, and distributed storage are `works`, not `scaffolding`.
- Performance targets are replaced by **measured, published benchmarks**.
- A clean upgrade path exists and breaking changes are no longer expected.

Until then: pre-1.0, breaking changes expected, not for production.

---

## A note on honesty

Caimán is early. Established platforms are mature and battle-tested; Caimán is
not, yet. The one thing this project will not do is overstate where it is. Every
capability is labelled with its real state, performance numbers are targets until
measured, and this roadmap is sequenced by what actually delivers value rather
than by what demos well.

*Apache 2.0. Contributions welcome — start with the component README to
understand current vs. designed state.*
