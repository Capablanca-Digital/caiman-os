# Architecture Overview

## Design principles

Caimanos is built around three core principles:

1. **No QEMU** — Direct KVM ioctls in Rust. `caiman-vmm` is 1.8MB vs QEMU's 250MB.
2. **The kernel's own networking** — Machines are connected through the Linux bridge: NAT, VLANs and a VXLAN tunnel between nodes. There is no kernel module of Caimanos's. No network latency figure has been measured yet.
3. **API-first** — Everything is controlled via REST. The dashboard, CLI, and DRS scheduler all use the same API.

---

## Component diagram

```
┌─────────────────────────────────────────────────────────────┐
│  User interfaces                                            │
│  ┌──────────────┐  ┌───────────┐  ┌────────────────────┐   │
│  │  caiman-ui   │  │ caiman-cli│  │ caiman-mcp (Claude)│   │
│  │  :3000       │  │ terminal  │  │ :8767              │   │
│  └──────┬───────┘  └─────┬─────┘  └──────────┬─────────┘   │
└─────────┼────────────────┼─────────────────── ┼─────────────┘
          └────────────────┼────────────────────┘
                           │ HTTP + WebSocket
┌──────────────────────────▼──────────────────────────────────┐
│  caiman-api  :8765                                          │
│                                                             │
│  POST   /api/vms            spawn caiman-vmm process        │
│  GET    /api/vms            read /var/run/caiman/*.json      │
│  GET    /api/nodes          real metrics from /proc          │
│  GET    /api/cluster        nodes + VMs + sigma             │
│  POST   /api/vms/:id/stop   SIGTERM to caiman-vmm           │
│  POST   /api/vms/:id/migrate  spawn caiman-livemig          │
└──────────────────────────┬──────────────────────────────────┘
                           │ spawn processes
          ┌────────────────┼────────────────────┐
          │                │                    │
┌─────────▼──────┐ ┌───────▼──────┐ ┌──────────▼─────┐
│  caiman-vmm    │ │ caiman-drs   │ │ caiman-bts     │
│                │ │ :8766        │ │ :8768          │
│  /dev/kvm      │ │              │ │                │
│  GuestMemory   │ │  σ-balancer  │ │  Restic backup │
│  vCPU loop     │ │  K8s sched   │ │  COW snapshots │
│  virtio-net    │ │  extender    │ │  Tera templates│
│  virtio-blk    │ └──────────────┘ └────────────────┘
│  serial ttyS0  │
└───────┬────────┘
        │ /dev/kvm ioctls
┌───────▼────────────────────────────────────────────────────┐
│  Linux kernel                                              │
│  ┌────────────────────┐  ┌─────────────────────────────┐  │
│  │  KVM subsystem     │  │  Linux bridge               │  │
│  │  KVM_CREATE_VM     │  │                             │  │
│  │  KVM_RUN           │  │  NAT, VLANs                 │  │
│  │  irqchip + PIT2    │  │  VXLAN between nodes        │  │
│  │  dirty page ring   │  │  (policy: not enforced yet) │  │
│  └────────────────────┘  └─────────────────────────────┘  │
└────────────────────────────────────────────────────────────┘
```

---

## caiman-vmm internals

The VMM speaks directly to `/dev/kvm` without any emulation layer:

### Boot sequence

```
caiman-vmm --kernel /boot/vmlinuz --mem-mib 512 --cpus 2
    │
    ├── 1. GuestMemory::new()
    │      mmap(512MiB, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS)
    │      KVM_SET_USER_MEMORY_REGION → registers with kernel
    │
    ├── 2. load_bzimage()
    │      parse boot header (offset 0x1F1)
    │      copy kernel to guest address 0x100000 (1 MiB)
    │      build E820 memory map
    │      write zero page (boot_params) at 0x7000
    │      write GDT at 0x5000
    │      write cmdline at 0x20000
    │
    ├── 3. Vm::new()
    │      KVM_CREATE_IRQCHIP
    │      KVM_CREATE_PIT2
    │
    ├── 4. Vcpu::new() × N
    │      KVM_CREATE_VCPU
    │      set CPUID (hypervisor bit)
    │      set MSRs (SYSENTER_CS/ESP/EIP)
    │      set registers (rip=entry, rsi=boot_params)
    │      set sregs (CR0=PE, CR4=PAE, EFER=LME)
    │      mmap kvm_run at vcpu_fd offset 0
    │
    ├── 5. KVM_RUN loop (per vCPU thread)
    │      VcpuExit::Io     → read port/data from kvm_run mmap → Serial
    │      VcpuExit::Mmio   → route to virtio-net or virtio-blk
    │      VcpuExit::Hlt    → sleep 100µs
    │      VcpuExit::Shutdown → exit thread
    │
    ├── 6. virtio-net dataplane thread
    │      Tap::new("tap0") → /dev/net/tun
    │      loop: TX queue → tap.send() / tap.recv() → RX queue → irqfd
    │
    └── 7. virtio-blk dataplane thread
           file.read_at(offset) / file.write_at(offset)
           per request: header(16B) + data + status(1B)
```

### Memory layout (guest physical)

```
0x0000_0000  reset vector, BDA
0x0000_5000  GDT (4 entries: null, code32, data32, code64)
0x0000_7000  boot_params (zero page, E820, cmdline ptr)
0x0002_0000  kernel cmdline
0x0009_F000  end of conventional RAM (640 KiB)
0x000A_0000  VGA/ROM (reserved, not mapped)
0x0010_0000  kernel image (1 MiB = load address)
0x????_????  initrd (optional)
0x3000_0000  initrd max address
```

---

## Networking

Each machine has a TAP interface on a bridge of its node.

- **Internal network** (the default): the bridge `caiman0`, the node as
  gateway, NAT to go out. In a cluster the nodes join their bridges with a
  VXLAN tunnel, so it is one network for all of them.
- **External networks**: a bridge of the site (`vmbr0`), with a VLAN per
  network if wanted.

The packets of a machine pass through the virtio card that `caiman-vmm`
emulates in its own process. That card is today what limits the speed of a
machine's network, not the host: it looks at its queues every 100 µs and
copies each packet. Making it event-driven and moving it to `vhost-net` is
planned; no figure is claimed until it is measured.

An earlier design had a kernel module (`caiman_net.ko`) attach an XDP
program to the host's card, and this document gave 8 µs for it. That module
never worked and the figure was never measured; both are gone.
Micro-segmentation is not enforced yet. The plan is an eBPF program on each
machine's interface, loaded by the API.

See [docs/operations/networks.md](../operations/networks.md).

---

## Live migration (caiman-livemig)

Pre-copy algorithm with 3 phases:

```
Phase 1: Pre-copy (VM running)
  ─ Enable KVM_MEM_LOG_DIRTY_PAGES
  ─ Iterate: GET dirty log → send pages over TCP :7777
  ─ Until: dirty_pages < threshold OR iterations > 5

Phase 2: Stop-and-copy (VM paused, <200ms)
  ─ Pause vCPUs (SIGSTOP to caiman-vmm)
  ─ Copy remaining dirty pages
  ─ Transfer vCPU register state (kvm_regs + kvm_sregs)
  ─ Send DONE to destination

Phase 3: Switchover
  ─ Destination starts vCPUs
  ─ Source sends gratuitous ARP
  ─ Delete source VM
```

Wire protocol (TCP port 7777):
```
[4B type][4B len][len bytes payload]

Types: HELLO(1) READY(2) PAGE(3) PAUSE(4) VCPU_STATE(5) DONE(6) RUNNING(7)
PAGE payload: [8B GPA][4096B data]
```

---

## Placement and DRS

Works in a lab of three nested nodes. It lives in `caiman-api`.

Each node publishes its memory and cores. A node's fullness is the
larger of two shares, both counted by what its machines were given:

```
memory  = memory given / (memory of the node - what the node keeps) x limit
vcpus   = vCPU given   / (cores x vCPU per core)
fullness(node) = max(memory, vcpus)

distance = fullness(fullest) - fullness(emptiest)

if distance > what the level allows (40 %, 20 % or 10 %):
    advise moving, from the fullest node, the machine that closes most
```

The advice is at `GET /api/drs`, and `POST /api/drs/apply` makes the
moves, each a live migration. In `auto` mode the leader of the cluster
makes them by itself, one at a time. The same fullness decides where a
new or a recovered machine goes. See
[../operations/placement-drs.md](../operations/placement-drs.md).

It does not read what machines use, and it does not speak the
Kubernetes scheduler protocol: the `drs/` crate that sketched both is
not used.
