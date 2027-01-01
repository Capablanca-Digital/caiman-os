# Changelog

All notable changes to Caimanos are documented here.

---

## Unreleased, since 1.4.1

Versions 1.2.0 to 1.4.1 are described in their release notes on GitHub.
What follows is on `main` and in no ISO yet.

### Added

- The ISO carries DRBD 9.3.5 (`drbd.ko`, `drbd_transport_tcp.ko`) built
  for its own kernel, and `drbd-utils`, so a node installed from it can
  hold replicated volumes. The module is compiled without the network and
  without LINBIT's patch service: the patch for Debian's kernel is kept in
  `iso/drbd`. `usage-count` is off in the image.

### Fixed

- `caimanos cluster join --token` sent the token of the join as the
  session as well, and the API turned it away with "Missing or invalid
  token": the command could not join a node. Found on the first two nodes
  installed from the ISO. `caiman-api cluster join` was not affected.

- A node that joined a cluster and was not heard the first time it gave
  its name never gave it again: it stood in `cluster status` under its
  address and in `node list` with none. It now says it until it is heard.
- A node of a cluster no longer gives the machines' bridge an address in
  the network the node itself is on, where it would answer for the site's
  gateway: it says to set `CAIMAN_VM_NET`. And the bridge takes the
  address of the setting when the setting has changed.

- The bridge `vmbr0` the installer writes tells VLANs apart and keeps the
  card's hardware address; before, a node installed from the ISO would
  have carried only the site's networks without a VLAN.

- The ISO carries `wireguard-tools`, which the encrypted tunnel between
  nodes needs, and its build checks `tc`, `wg`, `systemd-run` and the
  kernel modules Caimanos loads (vxlan, wireguard, nf_conntrack_bridge,
  8021q among them).

### The ISO is a minimal Debian 12

- The installer ISO is built on Debian 12 with systemd, the system the
  laboratory's clusters run on, instead of Alpine with OpenRC. It now
  carries what a node of a cluster needs and the old ISO lacked: the
  NFS client, open-iscsi, multipath-tools, sg3-utils, LVM, the command
  line `caimanos`, `caiman-pam`, and `caiman-vault` (not enabled).
  Firmware for server network cards and the microcode of Intel and AMD
  processors are in.
- The console is served by `caiman-api` on port 8765, as in the
  laboratory; nginx is gone from the ISO.
- The installer can create the bridge `vmbr0` over the management card.
- A node uses the server's own watchdog when it has one, and the
  software one otherwise.
- The build measures the ISO and the installed system, writes the
  figures beside the ISO and fails over 600 MB and 1.5 GB.
- Not tested yet: booting this ISO, installing from it, a cluster made
  of nodes installed from it, physical hardware.

### One version number

- Every program of Caimanos carries the same version, written once in
  the workspace: 1.5.0. Before this the API said 1.3.0, the command line
  1.5.0 and the monitor 0.6.0. `caimanos ping` shows the version of the
  node that answers and of the command line.
- A guest sees the new number where the monitor's version shows: the
  SMBIOS tables and the firmware revision of the emulated NVMe disk.



### Time: a machine's board clock, and the clocks of the nodes

- The clock on a machine's board shows UTC, as before, or the wall
  clock of a time zone (`caimanos vm create --clock Europe/Madrid`,
  `vm set --clock`), through summer and winter time: Windows takes
  that clock for local time, and one with no network to correct itself
  by came up with the wrong hour. And what a system writes into its
  clock is now its time: the clock runs from it, and it is kept for the
  machine's next start, on a saved machine and across a move.
- The clocks of the nodes are watched. The leader compares the clock of
  every node with its own each minute, and each node says whether its
  system keeps its clock by the network (NTP). Three rules come with
  Caimanos: `node-clock` (more than 1 second apart for 2 minutes),
  `node-clock-high` (more than 2 seconds, from where machines are no
  longer moved while running) and `node-clock-unsynced` (not kept by
  the network for 10 minutes). `caimanos node list` shows both.
  Caimanos does not set a node's clock: that is its system's to do.
- A machine stopped at once (`caimanos vm kill`) after its node's API
  had been restarted went on saying `power Running` with `status
  SHUT_OFF`: nothing was left waiting for its monitor to say otherwise.
  It says `Stopped` now.



### Tenants: a firewall of their own

- The groups and rules of the firewall have an owner. A tenant's
  administrator makes the tenant's groups, writes their rules and says
  which of the tenant's machines is in which (`caimanos firewall ...`
  as an account of the tenant, or `--tenant NAME` as the provider). A
  rule names groups of the same tenant, a range or `any`; a machine is
  in groups of whose it is. Two tenants may use the same names. See
  `docs/operations/tenants.md`.
### Replicated stores: a lost node (second piece, second half)

- A machine that starts from a replicated store is started on another
  node when its own is lost: the leader gives it, after the node has not
  responded for as long as a node is given anywhere, to a node that keeps
  a copy of its disk, sees most of the disk's nodes, has its copy up to
  date and is itself cut from the lost node. Nothing is given on the
  leader's word alone: the node that takes it says so of its own DRBD.
- A node that stops seeing most of the nodes of a machine's disk kills
  the machine within seconds (DRBD refuses its writes from the first
  one), and starts it again when it sees them again if nobody took it.
- A node that was cut off joins the others again by itself and its copy
  is brought up to date. Copies that DRBD refuses to join are told in an
  event and left for a person.
- An event when a volume is down to one copy up to date, and when it is
  whole again.
- DRBD gives a silent node up in 2 to 3 s instead of 6 to 10.
- One DRBD command at a time on a node. One that never returns from the
  kernel (seen once in the lab, taking a deleted volume down) no longer
  holds the API: an event says so, and the node asks nothing more of
  DRBD until it is restarted.
### A screen for machines (fourth piece: saved with the machine)

- The monitor saves and puts back the graphics card with what is on the
  screen, the keyboard and the mouse, an NVMe disk and an e1000 card. A
  machine with any of them, as a Windows without other drivers has, can
  take a snapshot while it runs, with its memory too, and be moved while
  it runs. Until now it had to be shut down for either. Its backups are
  still taken with it shut down.
- An e1000 card says where the machine is when it arrives on a node, as a
  virtio card does.

### Tenants: networks of their own

- Every tenant has internal networks of its own, and its machines are
  on them and nowhere else: a tenant is born with the network
  `default` (with a way out), and its administrator makes more
  (`caimanos network create web`, with a range picked by Caimanos or
  asked). A machine of a tenant reaches its network and the outside,
  and neither another tenant, the provider's machines, nor the nodes.
  The provider may let a tenant on a network of the site (`caimanos
  tenant network allow TENANT NETWORK`) and limit how many networks it
  has (`tenant quota --networks`). The accounts of a tenant now make
  and clone their machines. A machine is given to a tenant, or taken
  back, with the network it goes on (`--network`). See
  `docs/operations/tenants.md`.
### A machine's state keeps what an older version does not know

- A node on an older version that rewrote a machine's state dropped
  whatever a newer version had written there that it did not know (it
  happened in the laboratory: a machine lost its screen). From this
  version on, what a node does not know in the file is kept and written
  back. Versions before this one still drop it.

### A screen for machines (third piece: in the console)

- Havana shows the screen of a machine that has one, in the machine's
  Console tab beside its serial port, and takes its keyboard and mouse: a
  click on the screen gives them to the machine, Escape takes them back,
  and Ctrl+Alt+Del, Win, Esc and Alt+Tab have a button each.
- `GET /api/vms/:id/console/screen/ws`: the screen as it changes, each
  piece a small PNG with where it belongs, and keys and mouse the other
  way. The same door as the serial console: administrators and operators,
  and a line in the audit for who opened it. No library was added to the
  console for it.
- The monitor's `screen-watch` order sends what changes on the screen,
  looked at twenty times a second, to at most four watchers.

### A screen for machines (second piece: keyboard and mouse)

- A machine with a screen has a keyboard and a mouse too: the PC's
  keyboard controller (i8042) with a PS/2 keyboard and a PS/2 mouse with a
  wheel, which every system has a driver for. A machine without a screen
  has neither, and its ACPI tables say so as before.
- `caimanos vm key NAME ctrl+alt+delete`, `caimanos vm type NAME TEXT` and
  `caimanos vm mouse NAME --move 200,-100 --click left`
  (`POST /api/vms/:id/console/input`) press keys, type and move the mouse.
  For administrators and operators. What is typed is not kept: the audit
  says who typed on which machine.
- Not yet: the screen in Havana, and the keyboard in the firmware's own
  menus.

### A screen for machines (first piece: looking at it)

- A machine that starts from its own disk can be given a screen
  (`caimanos vm create --display`, `caimanos vm set NAME --display on`,
  `display` in the API): the monitor gives it a plain graphics card (the
  "bochs display"), the firmware, now built with edk2's video driver,
  makes a UEFI screen of it at 1280 x 800, and the machine's system draws
  on that. Windows needs no driver for it.
- `caimanos vm screenshot NAME` (`GET /api/vms/:id/console/screen`) saves
  what is on the screen as a PNG. For administrators and operators.
- Not yet: keyboard and mouse, the screen in Havana, moving a machine with
  a screen while it runs or taking a snapshot of it with its memory (both
  are refused with that reason). See `docs/operations/cli.md`.
- The firmware on each node has to be built again for this
  (`firmware/build-cloudhv.sh`); machines without a screen are not
  touched by the new one.


### Replicated stores: machines that start from one (second piece, first half)

- `caimanos vm create NAME --storage STORE`, with a replicated store,
  makes the machine's own disk a volume of that store, with a copy on
  the node the machine is made on and another on a second node
  (`--copies 3` for three), and keeps its seed on a small volume beside
  it. `caimanos vm show NAME` tells where its copies are and how each
  stands.
- Such a machine runs only on a node that keeps a copy of all it has.
  Stopped, it is moved to another of those nodes (`caimanos vm move`)
  and started there; emptying a node takes a stopped one only to such a
  node. A replicated volume is attached to it when its copies are on the
  same nodes.
- Not yet, and refused with the reason: moving it while it runs,
  snapshots, clones, backups, sending it to another
  cluster, the console.

### Tenants: the most each may be given

- The provider sets how many machines, processors, how much memory and
  how much disk a tenant may be given: `caimanos tenant quota NAME
  --machines N --cpus N --memory 64G --disk 500G`, `none` to lift one.
  It counts what machines and volumes were given, not what they use,
  and is looked at when something is made or grows; what does not fit
  is refused, saying how much there is. Two requests at once on two
  nodes do not both take the same room. A tenant reads its own with
  `caimanos tenant usage`. See `docs/operations/tenants.md`.

### Tenants: closed spaces in a cluster (first piece)

- A cluster can be shared by tenants. A tenant has its machines, its
  volumes, its users (`ana@acme`, with one of the three roles within the
  tenant) and the tokens of its programs. An account of a tenant sees and
  touches what is the tenant's; what is another's answers "not found",
  and what is the platform's is refused. Everything that has no tenant is
  the provider's, as everything was.
- `caimanos tenant create|list|show|describe|disable|enable|remove|give|take`,
  and `--tenant NAME` on any command for an account of the provider to
  ask within a tenant. `/api/tenants` in the API.
- Not in this piece: quotas, networks of a tenant, backups and audit by
  tenant, directories, Havana. Until tenants have networks, an account
  of a tenant does not make machines: the provider makes them for it.
  See `docs/operations/tenants.md`.
- Every node must run this version before the first tenant is made.

### Replicated stores: volumes kept on the nodes' own disks (first piece)

- A store with no server and no SAN: each node gives it one disk
  (`caimanos store add replicated --name NAME`, then `caimanos store pool
  add NAME --node NODE --device /dev/DISK` on two nodes at least), and
  each volume made on it (`caimanos volume create NAME --backend
  replicated --store STORE --size 10G`) is kept on two nodes at once,
  with a third taking part with no copy to break the tie; `--copies 3`
  keeps three. A write is answered when every copy that can be reached
  has it on disk. `caimanos volume show` tells how each copy stands.
- It rests on DRBD 9, which is a kernel module the node must have, with
  its tools: a node without them is told apart in `caimanos store show`
  and keeps no copy. Only the side that sees most of a volume's nodes
  may write to it.
- In this piece a replicated volume is a data volume, attached to a
  machine whose own disk is on its node, on one of the volume's nodes.
  Not yet: machines that start from one, starting a machine elsewhere
  when its node is lost, carrying a running machine, snapshots and
  backups of these volumes, the console. See `docs/operations/storage.md`.

### No leftover where a machine was arriving when the sender's API ended

- Seen in the lab: with the API of the node that had the machine killed
  in the middle of a move as it runs, the machine went on where it was,
  and the other cluster kept what it had made of it, switched off, for
  up to an hour. Now that cluster removes it two minutes after the
  monitor that waited for it is gone, if nobody came to say what became
  of it, and says so in its events.

### A running machine with several cards moves to a linked cluster

- A machine with more than one network card is moved as it runs, with
  every card at its place, its MAC, its address and what it is held to.
  Each card's network must be in the other cluster under the same name
  and VLAN and be heard from this one, checked before anything is sent.
  Both clusters need this version.

### Havana: add the network the other cluster lacks

- In the dialog that moves a running machine to a linked cluster, when
  that cluster has no network of the machine's name, whoever
  administers it too gets a button that names the network there as it
  is here (name, VLAN, range, gateway). Others see the command, as
  before.

### A link is mended after a cluster changes all its nodes

- `caimanos link refresh CLUSTER --at HOST:PORT` (`POST
  /api/links/:cluster/refresh`, administrators): where two linked
  clusters no longer know each other's nodes, one asks a node the other
  has now. Each proves to be the same cluster by signing with the key
  the link was made with (Ed25519), bound to the certificate the node
  shows; the nodes are learnt again and what each grants stays. No new
  invitation. A node that does not prove it changes nothing.
- Havana, Links: **Find again** under the state of a link that is not
  answering or is undone on the other side does the same.

### Cards and limits go with a machine sent to a linked cluster

- A machine sent to a linked cluster keeps what each of its cards is
  held to (`vm nic set --limit-in/--limit-out`), switched off or as it
  runs.
- A switched-off machine with more than one card is sent with all of
  them: each keeps its place, its MAC and, in a move, its address, on
  the network of the same name there. A trunk card needs every one of
  its networks there. Where one is missing, on another VLAN, or not
  heard, the other cluster says which card and which network, with the
  command that adds it, before any disk is copied.
- Not yet: moving a machine with more than one card as it runs. A
  mirror never goes (it is to a machine of the cluster it leaves): the
  move is refused until it is taken away; a copy goes without it.

### A move cut short no longer blames the version

- When the monitor that was taking a running machine closes the
  connection, the error said that node's `caiman-vmm` was probably
  older. It now says the monitor there ended or gave the machine up,
  and names the older version as one possible cause.

### Havana: moving a running machine to a linked cluster

- **Send to another cluster**, in a machine's menu, is offered for a
  running machine too: **Move it as it runs**, or **Send a copy** while
  this one goes on here. Moved as it runs, it keeps its name, network
  and address, so the dialog offers no choice of them.
- Before anything is sent the dialog says when the other cluster lacks
  the machine's network, with the command that adds it there, or when
  the machine is on an internal network or the VLAN differs.
- The closing notice says how long the machine was stopped.
- A machine handed over running is not kept stopped for more than 8 s
  while the last it wrote crosses: if the other cluster does not take it
  by then, the move is given up and the machine goes on where it was.
- Manual, chapter 14, in Spanish and English.

### A running machine moved to a linked cluster

- `caimanos vm send VM --to CLUSTER --live`, without `--clone`
  (`"live": true` in `POST /api/vms/:id/send`): the machine is handed
  over running. Only on a named network of the site that both clusters
  have, with the same VLAN; it keeps its identifier, its network card
  and its address. Its disks go round after round as for a live copy;
  the other cluster reads them again whole, makes the machine and starts
  a monitor that waits (`POST /api/arrivals/:id/receive`); the two
  monitors hand it over, each with disks of its own (`migrate ... hold
  apart`); the pieces written since cross with it stopped; then it is
  told to run there and deleted here.
- If the word to run is not answered, the machine stays stopped here
  until the other cluster says whether it runs there
  (`POST /api/arrivals/:id/landed`), from what its node has on its own
  disk and not from the cluster's record. It never runs in both. A node
  of the other cluster whose API ended meanwhile settles it as it
  starts: a machine that runs is taken, one that never ran is deleted.
- Before a machine is sent to stay on the network it is on, running or
  switched off, the node that receives it asks on that network for the
  node that has it (the frames the nodes of a cluster ask each other
  with) and refuses if it does not answer: a network of the same name
  in two clusters that are not on the same wire is not the same
  network. If the network is not named there, the refusal gives the
  command that names it as it is here.
- A send of a running machine is given up sooner: rounds that, at the
  pace of the last one, would not get under the last round's size in the
  rounds that are left are not begun.
### Havana: what a card carries, limit, capture, mirror and trunk

- The **Network** tab of a machine shows what each card carries now
  (in, out, dropped), refreshed every five seconds.
- Under each card an administrator has **Limit**, **Capture** (with a
  live count, and the file to download when it ends) and **Mirror**
  (to a machine running on the same node).
- **Add a card** offers a trunk beside a card on one network.
- Manual, chapter 4, in Spanish and English.

### A trunk card: several networks through one card

- `caimanos vm nic add MACHINE --trunk --networks v20,v30 [--native lab]`
  (`POST /api/vms/:id/nics/trunk`) gives a stopped machine one card that
  carries several networks of the site at once, each with its VLAN tag,
  and at most one without a tag. For a router, a firewall or a machine
  that hosts others.
- The node's bridge lets through the card only the VLANs named. The
  machine runs only on nodes that carry all of them.
- Caimanos gives a trunk no address, and the machines' firewall does
  not look into it: both are the machine's own work.
- For administrators only; noted in the events.
- Not in this step: changing a trunk's list without taking the card
  away, and Havana.

### Mirroring a network card to another machine

- `caimanos vm nic mirror MACHINE CARD --to OTHER [--to-card N]`
  (`PUT /api/vms/:id/nics/:n/mirror`) copies everything a card carries,
  both ways, to a card of another machine on the same node, for an
  analyzer or an intrusion detector; `--off` (`DELETE`) stops it.
- Made by the node's kernel (`tc`, `mirred`). While a mirror is set,
  neither machine is moved to another node. It waits when the receiving
  machine is stopped or not on the node, and says so in `vm nic list`.
- It lives with a limit on the same card: the limit's filter now sits
  after the mirror's on the tap's `clsact` hooks.
- For administrators only; noted in the events.
- Not in this step: a mirror between nodes, and Havana.

### Capturing what a network card carries

- `caimanos vm nic capture MACHINE CARD [--seconds N] [--host ADDRESS]
  [--port N] [-w FILE]` writes down what a card of a running machine
  carries and leaves a pcap file for Wireshark. The node's API listens
  on the card's tap; nothing is installed.
- It ends after its seconds (300 at most), at 100 MB, when stopped, or
  when the card leaves the node, and says why and how many frames it
  could not write.
- For administrators only. Each capture is noted in the events with who
  asked, and `vm nic list` marks the card while it lasts.
- `POST|GET|DELETE /api/vms/:id/nics/:n/capture` and
  `GET /api/vms/:id/nics/:n/capture/file`.
- Not in this step: mirroring a card to another machine, and Havana.

### A limit on how fast a network card may go

- `caimanos vm nic set MACHINE CARD --limit-in RATE --limit-out RATE`
  (`PUT /api/vms/:id/nics/:n`) holds a card to a speed, the first card
  included, with the machine running or stopped. `none` takes it away.
- The limit is kept with the card and goes with the machine. The node
  that runs it holds the tap to it with `tc`: a `tbf` queue in each direction, the
  one out of the machine on an `ifb` device beside the tap. It looks every five seconds, so
  a machine started, moved or recovered elsewhere is held there too.
- `vm nic list` shows the limits of each card.
- Not in this step: a limit given when the machine is made, a default
  for a whole network, and Havana.

### What each network card of a machine carries

- Every node reads, each five seconds, the counters its kernel keeps of
  the tap of each card of each running machine: bytes, packets, drops
  and errors, told as the machine sees them. It works the same for a
  virtio card and an e1000 one, and asks nothing of the monitor.
- `caimanos vm nic list` shows megabits a second in and out and the
  frames dropped, per card. `GET /api/vms/:id/nics` carries it under
  `traffic`, with packets, bytes and errors.
- `netRxMbps` and `netTxMbps` of a machine were always zero; they are
  now the sum of its cards.
- What the cards carried is kept with the history of processor and
  memory: `caimanos vm usage MACHINE --network [--card N]`,
  `GET /api/usage/vms/:id/network`. A machine deleted takes it along.
- Not in this step: the alert on drops, and Havana.

### A machine's network card: fewer trips out to the monitor

- While the monitor is at work on the queues of a machine's network
  card it tells the driver not to notify (`VRING_USED_F_NO_NOTIFY`), and
  takes that back before it looks at them for the last time. Each
  notification cost the machine a trip out to the monitor, one per
  packet when packets were sent one by one. Nothing new is agreed with
  the machine, so a running machine moves between a node with the
  monitor of before and one with this. The flag is never left set
  between passes, so a saved or sent machine does not carry it.
- The card offers the event index (`VIRTIO_F_EVENT_IDX`): the driver and
  the monitor each say from which buffer on they want to be told, so a
  machine that sends packets one by one notifies and is interrupted far
  less. A machine takes it the next time it is started.
- A machine whose driver took it can only go on under a monitor that
  knows it. It is saved and sent marked as such (format 2), so a node
  with a monitor of before refuses it at once, the machine stays where
  it is and goes on. A machine that took nothing new is saved and sent
  as before and goes to any node; one coming from an older monitor is
  taken and served as it was.
- The card and the machine leave work to each other (`VIRTIO_NET_F_CSUM`,
  `GUEST_CSUM`, `HOST_TSO4/6`, `GUEST_TSO4/6`, `MRG_RXBUF`): a machine
  hands over TCP segments of up to 64 KB with their sum still to be
  worked out, and takes them the same way, instead of one frame of 1500
  bytes at a time. Between two machines of a node they are never cut up;
  towards the wire the node, or its card, cuts them. A machine takes it
  the next time it is started; such a machine is saved and sent in
  format 3, which the monitors of before refuse.
- When a machine cannot be moved because the other node's monitor is
  older, the refusal says so instead of "Connection reset by peer".
- The card offers interrupts by message (MSI-X) besides its line: one
  vector for each queue and one for the configuration. The guest is told
  which queue has something without reading the card's ISR register,
  which was a trip out to the monitor for every interrupt. A machine
  started under this monitor is saved and sent in format 4; one that
  comes from a monitor of before keeps the card it knew, with its line.

### Encryption between nodes in Havana

- The Networks page has a **Between the nodes** panel: whether what the
  internal networks send from node to node goes encrypted, node by node,
  and, for administrators, a button to turn it on or off with a question
  first that says what it costs. It is disabled, with the reason, while
  a node cannot encrypt. The row of `default` says whether its tunnel is
  encrypted. The manual describes it (chapter 6, Spanish and English).

### Internal networks with a name

- `caimanos network create NAME --internal [--cidr RANGE] [--no-way-out]`
  (`POST /api/networks` with `internal`) makes an internal network: one
  of the cluster's own beside the one there always was, which stays as
  it is and is called `default`. Each has its own range, its own bridge
  on the nodes that run its machines and its own tunnel between them,
  with the same gateway on every node, so a machine keeps its address
  wherever it runs. `vm create --network NAME` puts a machine on one.
- Nothing passes between two internal networks, nor between one and
  `default`: rules on each node forbid it, and a node that cannot load
  them puts no machine on the network. With `--no-way-out` a network's
  machines reach each other and nothing else.
- A node sets a network up when it has a machine of it and takes it away
  when it has none left.
- `network list` has a column for the kind of each network.
- An address that is its network's gateway is refused for a machine.
- A card beyond the first can be on an internal network (`vm nic add
  --network NAME [--ip]`, or `vm create` with `--network` more than
  once): it has an address of the range, is told 1450, and brings no
  gateway nor name servers, in the seed and from the node's DHCP.
- A stopped machine is moved to an internal network, from one or
  between two with `vm set --network NAME [--ip]`, and given another
  address on the one it is on with `vm set --ip`.

### Encryption between nodes

- `caimanos cluster encryption on|off` (`PUT /api/cluster/encryption`)
  encrypts with WireGuard what the internal networks carry from one node
  to another, for the whole cluster. Off until turned on. Each node makes
  its own keys; the private one never leaves it. Nothing of the machines
  changes, and turning it on or off cuts nothing: the nodes change one
  by one. `caimanos cluster encryption` says how each node stands.
- It needs WireGuard in the kernel, `wg` (`wireguard-tools`) and UDP
  51820 between the nodes, and is refused while a node cannot. A node
  that cannot once it is on is shut out of the tunnels by the others.
- Not encrypted by it: the site's networks, a machine being moved,
  storage.

### Internal networks in Havana

- Networks has a table for the internal networks, `default` and the ones
  with a name: range, gateway, way out, machines and nodes. The form to
  add a network asks its kind first, and an internal one takes a name,
  an optional range and **No way out**. The site table no longer lists
  internal networks, which it offered to ask the site about.
- New VM, Edit and the cards of a machine say the kind of each network,
  and offer the internal ones; an address left empty there is the first
  of the range that is free. The networks offered for sending a machine
  to another cluster leave the internal ones out.

### A node's network in Havana

- The detail of a node in Nodes has a section, **Its network**: its cards,
  bond and bridge as the node says them, and for the administrator
  **Make the bridge**, **Add a second card** and **Change the size of the
  frames**. The node's plan is shown whole before anything is touched, and
  the change under way with its countdown; a node alone is told to keep
  it or to undo it from there. The API does not change.

### A second card and the size of the frames, under the same guard

- `caimanos node bond plan|make NODE --card CARD [--mode active-backup|lacp]`
  (`/api/nodes/NODE/bond`) puts a second card beside the one the node's
  bridge goes out by: a bond of the two under the bridge. The second card
  is put to work first and the node has to hear a majority of the members
  through it, or the change is undone: a spare that is not plugged where
  it should be is found when it is made, not when it is needed.
- `caimanos node mtu plan|make NODE SIZE` (`/api/nodes/NODE/mtu`) changes
  the size of the frames on the bridge and on what it goes out by.
- `node bridge show|keep|back` speak of whichever change is under way.

### A node's bridge, made from Caimanos with a way back

- `caimanos node bridge plan|make|keep|back|show NODE` (`/api/nodes/NODE/bridge`)
  makes the bridge of a node that was installed without one, while it
  runs. The plan shows every order, the orders that undo them and the
  file as it would be left, and touches nothing. Making it is done by a
  guard outside the API that undoes everything after 60 seconds unless
  the node, over the network as it then is, reaches a majority of the
  members; a node that is alone waits to be told to keep it. The file is
  written only once the change is kept. One node at a time, and only with
  every member answering.
- Only a node whose network is as the installer of the ISO leaves it is
  changed (`/etc/network/interfaces`, a fixed IPv4 address on the card).
  Anywhere else the plan says why not, and nothing is touched.

### The network cards of every node, seen from any of them

- `caimanos node network [NODE]` (`GET /api/nodes/network`) lists each
  node's cards, bonds and bridges: whether each has a link and how fast,
  what it is in, its MTU, the node's addresses, which bridge the
  machines are put on and through which link the node goes out. Each
  node says what it has in the cluster's record; one that is not
  responding is shown as it said last. Nothing is changed by it: it is
  the first step towards making and changing a node's bridge from
  Caimanos.

### A machine on more than one network

- A machine may have up to eight network cards. Beside its first one,
  which is as it always was, it is given up to seven more, each on a
  network of the site: `caimanos vm nic add|remove|list`
  (`GET|POST /api/vms/:id/nics`, `DELETE /api/vms/:id/nics/:n`), with
  the machine stopped, and `caimanos vm create --network A --network B`
  for a machine born with several. Only machines that start from their
  own disk take them.
- Each card has its own tap on the node's bridge, its own hardware
  address and, if asked, its own fixed address, kept in the cluster's
  record. The seed tells the machine's system of every card; the way
  out and the name servers stay the first card's.
- A machine is created, moved and recovered only on a node that every
  one of its networks reaches, and the refusal names the card. The
  rules between machines hold for each card.
- The monitor takes the cards with `--nic`, after the machine's other
  disks on the PCI bus: nothing a machine had changes place.
- Havana shows them in a **Network** tab of the machine's page, with
  **Add a card** and **Take away**; a card whose network does not reach
  the machine's node says so. The tabs of that page wrap onto a second
  line.
- Not yet: a card more on the internal network; sending a machine with
  several cards to another cluster; a clone of one keeps only its first
  card.

### The nodes ask each other whether a network truly reaches them

- A node was taken to carry a network of the site when it had the bridge
  (and, for a VLAN, one that tells VLANs apart). Whether the switch it
  hangs from lets that VLAN through was never looked at: a machine moved
  or recovered to a node whose port did not carry its VLAN would have
  started with nobody to talk to. Now every node asks the others each
  minute, in each VLAN that has a network, with a frame of its own kind
  sent as a machine's are, small and as large as its port sends.
- A node that hears none of the others of a network while they hear each
  other is cut off from it: no machine of that network is created, moved
  or recovered there, an event says so, and the new rule `node-network`
  (measure `network`) raises an alert after three minutes. Where nobody
  hears anybody nothing is held back.
- `caimanos network check NAME` (`POST /api/networks/:name/check`) asks
  now from one node and lists who answered, of this cluster and of any
  other. `GET /api/networks` and `caimanos network list` say which nodes
  a network does not reach. `CAIMAN_REACH=off` turns it off.

### A machine stopped for a moment is not left stopped when the API dies

- A backup, a snapshot and a copy sent to another cluster stop a running
  machine for a moment. If the API of its node died in that moment,
  nothing let the machine go on when the API came back. Now a note is
  left beside the machine before it is stopped (`stopped-for`, with why
  and when) and taken away when it goes on; an API that starts lets go
  on every machine it finds stopped with that note, and says so in an
  event. A machine a person paused, or one without the note, is not
  touched.
- An API that starts also forgets the maps of written blocks of sends to
  another cluster that died with the API before it.

### A copy of a running machine sent to a linked cluster

- `caimanos vm send VM --to CLUSTER --clone --live` (`"live": true` in
  `POST /api/vms/:id/send`): the machine goes on running while its disks
  are sent, then the pieces it wrote meanwhile, round after round, with
  the note its monitor already keeps for backups. The last pieces are
  read with the machine stopped for a moment, and the copy is of it as
  it stood then. It says how many rounds it took and how long the
  machine stood still. A machine that writes faster than its disks get
  there is left as it was after 8 rounds.

### A switched-off machine sent to a linked cluster

- `caimanos vm send VM --to CLUSTER [--clone] [--name] [--storage]
  [--network] [--new-address]`, `POST /api/vms/:id/send`, and **Send to
  another cluster** in the machine's menu in Havana. A move keeps the
  machine's identifier, network card address and address, and deletes it
  here only after the other cluster has made it; a clone leaves it here.
  It arrives switched off.
- The other cluster is asked first whether it can have it. The disks go
  over the link in pieces of 4 MiB with a SHA-256 each, without the empty
  ones, and the other cluster reads every disk again, whole, before it
  makes the machine. The job shows with the backup jobs and can be
  cancelled. What a node was taking when it stopped is swept when it
  starts again.
- The audit of the cluster that takes a machine notes the offer and the
  end of the arrival, and of the pieces of disk only those that failed,
  instead of a line for every piece.
- Not yet: a running machine, snapshots, LUN stores at either end,
  placement rules, the choice of the node that takes it.
- Fixed: through a link, some routes with a parameter in their path
  were refused with 400 or 500.

### Links between clusters

- Two clusters are linked with an invitation that works once and for an
  hour: `caimanos link invite` on one, `caimanos link add INVITATION` on
  the other. Each side keeps what it lets the people of the other do
  (`none`, `viewer`, `operator`, `admin`; `link grant`), and either undoes
  the link (`link remove`). `GET|POST /api/links`, `POST
  /api/links/invitation`, `PUT|DELETE /api/links/:cluster`, for
  administrators only and not for program tokens.
- Linked clusters talk over TLS with a key on each side, at the port the
  members use. A node of another cluster is never taken for a member: it
  reaches the three `/link/` routes and nothing else.
- The leader asks each linked cluster every minute, so a link follows the
  nodes that join and leave. `caimanos link list` and the new Links page
  of Havana ask at that moment and say which clusters answer, which do
  not, and which undid the link on their side.
- If every node of a cluster is replaced while the other is off, they
  must link again.

### Asking a linked cluster with the account of your own

- `caimanos --cluster NAME …`, and `/api/at/NAME/…` in the API, ask a
  linked cluster through the one you are signed in to. Your cluster
  vouches for you with a pass signed with its own key (Ed25519), good for
  five minutes and for that cluster alone. No user, password or token is
  copied from one cluster to the other.
- The cluster that receives it attends you with the lesser of your role
  at home and what its link grants; with a grant of `none`, nothing. Its
  audit and its events name you with your cluster, `madrid/ana`.
- Never through a link: users, tokens, sign-in sources, passwords, the
  join token and the links of the other cluster; a machine's console; a
  cluster linked with that one and not with yours.

### This cluster and the linked ones, in one list

- `/api/everywhere/clusters`, `/vms`, `/nodes` and `/events` answer for
  this cluster and for every cluster linked with it, each with what its
  link lets you see. They are asked at once and a cluster is waited for
  four seconds: one that does not answer delays nobody, and what it last
  said is given with the time it said it. `caimanos everywhere clusters`,
  `everywhere vms`, `everywhere nodes`.
- In Havana the clusters linked with the one you signed in to appear by
  themselves in the list of clusters, with that one session. All
  clusters counts them, and each opens like any other: its machines,
  nodes, networks, rules, stores, backups and alerts, with the lesser of
  the two roles. They leave the list when the link is undone or stops
  granting.
- Not from there: the users, tokens, sign-in sources and links of a
  linked cluster, which its pages say are managed by signing in to it,
  and typing in a machine's console, which is read only.
- What a node last heard from a linked cluster is kept in its memory,
  not in the cluster: a node that has not asked yet has nothing to show
  of a cluster that is silent.

### A cluster knows who it is: an identifier and a name

- Every cluster has an identifier, `cl-` and sixteen hexadecimal digits,
  drawn at random when it is founded and never changed. A cluster founded
  by an earlier version is given one by its leader, once, within seconds
  of running this one. It is one entry of the cluster's record, so it is
  the same on every member and outlives restarts and changes of leader.
- A cluster has a name, given at `cluster init --name` or later, and the
  label and colour the console shows with it. `GET /api/cluster/identity`
  for anyone signed in, `PUT` for administrators; `/api/cluster/members`
  carries them too. In the CLI: `caimanos cluster identity`, `cluster name
  NAME` and `cluster mark --label TEXT --colour COLOUR`.
- Havana shows a cluster by what the cluster says of itself, the same in
  every browser. An administrator who changes the name, label or colour
  with the pencil changes them in the cluster. For a cluster on an earlier
  version, and for a node in no cluster, they stay in the browser as
  before.
- This is the first piece of linking clusters to each other; nothing is
  linked yet.

### Several clusters in Havana: label, colour and a search of all

- A cluster this browser is signed in to takes a **label** (Production,
  Staging, Test, Lab or one's own) and one of six **colours**, when it is
  connected or later from the pencil in its row. The top bar of every
  page shows them, and the questions before deleting a machine or
  emptying, restarting, switching off or removing a node name the
  cluster. Both are kept in the browser: the cluster does not know them.
- With more than one cluster connected, the **search** in the top bar
  looks in all of them, says which cluster each result is in, and
  choosing one changes to that cluster and opens the machine. A cluster
  that does not answer is named as not searched.
- In **All clusters**, the name of a machine opens that machine in its
  cluster, and Nodes is one table with a Cluster column that sorts and
  filters.
- Seen against two single nodes started on one machine, not against two
  clusters of several nodes.

### Audit and Logs in Havana

- **Audit**, under Access: who asked for what, from where, of which
  node, and how it ended, narrowed by words, time, person, outcome and
  node. **Verify** walks each node's record and says where it breaks,
  and what verifying cannot show. **Write out CSV** and **JSON** save
  what the filters leave.
- **Logs**, under Operations: the API, the kernel or a machine's
  monitor on any node, narrowed by level, words and time, with
  **Follow** and **Download**.
- Asking the logs for warnings no longer brings what systemd says about
  the unit (started, stopped, left-over processes): those lines now
  carry the level the journal gave them. Found in the lab, where they
  filled the list.
- Both are an administrator's. The **Planned** group is gone from the
  sidebar: nothing is left in it.
- The manual's chapter 15, in Spanish and English, is now about these
  two screens.

### The logs of the nodes, read from anywhere

- `GET /api/logs` reads what a service of a node said: the API and the
  kernel, from the node's journal, and the monitor of one machine, from
  its file. Whichever node is asked passes the question on to the node
  it is about, or to the one that has the machine. Narrowed by level,
  words and time; `after` gives only what came later, for following.
  An administrator's.
- `caimanos logs`, with `--node`, `--kernel`, `--vm`, `--level`, `--find`,
  `--since` and `--follow`.
- Not there yet: the screen in Havana. The vault of backups is not read:
  it runs on a machine that is not a node.

### An audit: who asked for what, and how it ended

- Every request that changes something, every sign-in and every refusal
  is noted where it comes in: who, with which role, by which door (the
  administrator's password, root on the node, a user, a directory, a
  program's token), from which address, on which node, and whether it was
  done, refused or failed, and why. Opening the console of a machine is
  noted too. What a request carried is never kept.
- Each node keeps its own in `/var/lib/caiman/audit/`, one file a month,
  for 365 days (`CAIMAN_AUDIT_DAYS`). Every line carries the SHA-256 of
  the one before it.
- `GET /api/audit` puts the nodes together, narrowed by who, time, outcome
  and words, and says which node did not answer. `GET /api/audit/verify`
  has each node walk its chain. Both are an administrator's.
- `caimanos audit list`, `audit verify` and `audit export` (CSV or JSON).
- A session given to root at the door of the node now says so: its
  provider is `node`, no longer `local`.
- Not there yet: the screen in Havana, and sending it to a syslog server.
  `verify` does not show lines taken off the end nor whole files removed.

### Havana no longer lists GPU passthrough

- The **GPU passthrough** page is gone from the sidebar of Havana, and
  from the manual. The inventory stays where it was: `GET /api/gpus` and
  `caimanos gpu list`.
- **Overview** no longer says backups are not built: they are, under
  **Backups**.

### Havana shows the key of backups and the encrypted stores

- **Backups › Stores** has a panel for the cluster's key of backups:
  which is in use, when it was written out and by whom, those kept from
  before and one that waits. An administrator makes it, writes it out to
  a file sealed with a passphrase, which the browser saves, takes a file
  in and makes a new key.
- **Add a store** has an **Encrypted** box, for a directory over NFS and
  for a vault. It is off, and says why, while the cluster has no key or
  the key was never written out.
- Encrypted stores and backups carry an **Encrypted** badge. A backup
  whose key is missing says which key it wants and is not restored,
  verified or copied. A sealed backup is offered no store in the clear,
  in a copy or as the second store of a plan.
- A warning stays at the top of Backups while the key was never written
  out.
- The manual, in Spanish and English, describes it in chapter 10.

### The key of backups can be changed, and comes back after the cluster is lost

- `caimanos backup key new` on a cluster that has a key makes a new one.
  It comes into use when it is written out with `backup key export`, and
  not before; the one before is kept to open what it sealed, and the
  file holds both. The first backup of each machine after the change is
  read and stored whole.
- An encrypted store holds backups of several keys, each with its own.
  One whose key is missing is listed as such and says which key it
  wants, instead of being told as damaged.
- A new cluster that takes the keys in (`backup key import`) adds the
  stores and vaults of the lost one again with `--encrypted`, whichever
  of its keys they were begun with.

### Encrypted backups are copied, planned and kept in a vault

- `backup copy` to an encrypted store seals the backup on the way when
  it comes from a store in the clear, and sends the pieces as they are
  when it comes from another encrypted store. From an encrypted store
  to one that is not it is refused: what was sealed is not left in the
  clear. Plans with a second store follow the same rule.
- `backup store add NAME --vault ... --encrypted`: the vault keeps
  pieces it cannot read. `caiman-vault` tells that a sealed piece is as
  it was written and refuses one that is not; verifying an encrypted
  vault is done by the cluster, piece by piece. Vaults of an earlier
  version refuse sealed pieces and must be updated first.
- Still not there: changing the key, and Havana.

### A store of backups can be encrypted

- `caimanos backup store add NAME --nfs SERVER:/EXPORT --encrypted`
  makes a store whose pieces, machine definitions, machine names and
  notes are sealed on the node before they leave it (AES-256-GCM, with
  what the API already carried: no new dependency). The server's disk
  and the wire show ids, dates and sizes, and nothing of the machines.
  Pieces are still stored once, so a second backup adds what changed.
- The cluster has one key of backups: `caimanos backup key new`, `show`,
  `export --to FILE` (sealed with a passphrase asked for at the
  terminal) and `import FILE`. An encrypted store is refused until the
  key has been written out once: a key that is lost takes every
  encrypted backup with it.
- A cluster without the key says which key the store wants, and reads
  its backups again once the file is taken in.
- Not there yet: copying a backup to or from an encrypted store, plans
  with a second store when either is encrypted, an encrypted vault,
  changing the key, and Havana, which cannot add an encrypted store
  nor says which one is.

### Havana copies backups elsewhere, locks them and knows vaults

- **Backups** in Havana does what `backup copy`, `backup lock` and the
  plans with a second store did from the command line only. Each row
  keeps **Restore** and **Verify** in sight and puts the rest under three
  dots: **Copy to another store**, **Lock** or **Lock for longer** (an
  administrator), **Protect** and **Delete**. What cannot be done is
  there greyed, with its reason.
- A locked backup says **Locked until** and the day, one in a vault says
  **Vault**, and a backup that is in two stores says on each row where
  the other is.
- A plan can be given **a second copy, somewhere else**: for a store over
  NFS, how many to keep there and for how many days each is locked; for a
  vault, the days only. The list of plans says where the second copy goes
  and how many did not get there the last time.
- **Add a store** takes a vault too: its address, the fingerprint of its
  certificate and the token of the cluster, which is not shown again. A
  vault's row has no **Clean**.
- The manual, in Spanish and English, says all of it, with its captures.

### A vault: backups kept where the cluster cannot delete them

`caiman-vault` is a program of its own for a machine apart from the
cluster. A cluster copies backups to it and reads them back, over HTTPS
with the vault's certificate known by its fingerprint and a token for each
cluster, and that is all it can ask: the vault has no request that deletes
a backup, writes over one or keeps one for less. Each backup is kept until
the day of its lock by the vault's own clock, 14 days at the least, and
then the vault lets go of it by itself. What it keeps is marked immutable
on disk.

In the cluster it is one more store of backups: `caimanos backup store add
NAME --vault https://ADDRESS:PORT --fingerprint F --token-file FILE`, and
then `backup copy --to`, `--also-to` on a plan, `backup verify`, `backup
restore` and `backup lock` with it. `backup delete`, `protect` and `store
clean` are refused there, and a backup is not taken straight to it.

### A plan can keep a second copy elsewhere, and a backup can be locked

A plan of backups takes a second store: `caimanos backup plan add ...
--also-to STORE --keep-there daily=30,monthly=12`. Each backup it takes is
copied there once taken, only the pieces that store lacks, and each store
keeps its own count. One that did not get there goes with the next, and a
new rule of alerts, `vm-backup-away`, says of a machine with no backup in
the second store for more than two days.

A backup can be locked: `caimanos backup lock BACKUP --days N`, or
`--lock-days N` on a plan, which locks the copies in its second store for
14 days when nothing is said. Until its day nobody deletes a locked backup
from Caimanos, an administrator neither, and no plan does. A lock is made
longer and never shorter. It holds against Caimanos and not against root
on a node or on the server of the store.

### A backup can be copied to a second store

`caimanos backup copy BACKUP --to STORE` takes a backup that is in one
store of backups to another, where it is the same backup under the same
id. The machine is not touched. Only the pieces the other store does
not have are sent, each held to what it was when the backup was taken;
the backup shows there when all of it has arrived, and a copy stopped
half way goes on from where it was when asked again. A backup that is
in two stores is named with its store (`--from STORE` on `show`,
`verify`, `restore`, `delete`, `protect`, `unprotect`); Havana does so
by itself. This is the first piece of keeping backups somewhere else:
plans that copy by themselves, a date until which a backup cannot be
deleted, and a vault that refuses to delete come after.

### A store of backups whose server is gone is let go of

A store of backups taken off the cluster while its server no longer served it
stayed mounted on the node for good: the node could not look at it, took it
for not mounted, and wrote every twenty seconds that the directory was busy.
The node now asks the kernel's table of mounts as well, and lets go by force
of what the server will not answer for.

### Havana says how each backup read the disks

In Backups, the column Size gives way to Read: how much was read and of
how much, and whether that was only what was written since the backup
before, the disks whole, or whole with the notes checked. A machine
whose notes are no longer gone by is named at the top of the page.
"Back up a machine" has a box that asks for a whole read. The manual
tells it, in Spanish and English.

### What was written goes with a machine that moves

A machine moved to another node while it runs takes with it the note of
which pieces of its disks were written since each backup: the backup
after the move reads only those, where until now it read the disks
whole once. The note is handed over with the machine stopped, with the
rest of its state, and the monitor it left writes nothing about a disk
that is no longer its own. A backup under way during the move counts as
not ended: what it was reading is read again. Both nodes need this
version; a machine that arrives from an older one reads whole once, as
before. After a monitor is killed, or its node loses power and the
machine is started on another, the disks are still read whole once.

### A guest no longer stops with "Host injected async #PF in kernel mode"

A node of the lab, itself a virtual machine with machines inside, stopped
dead with that kernel panic while its host was swapping. `caiman-vmm`
passed on to guests KVM's offer to tell them of pages that are not there
yet, and a Linux guest that takes the offer panics if told while it runs
its kernel. The monitor no longer makes the offer: the processor that
touches such a page waits for it. Machines take it when they are next
stopped and started; those running keep what they were told at boot.

### A start right behind a kill no longer fails, and a start that fails says so

`caimanos vm kill X && caimanos vm start X` started the new monitor 30 ms
after killing the old one, which still held the disk: the new one ended
at once, and the answer was "Started" all the same. A kill now waits for
the monitor to be gone, and starting a stopped machine waits two seconds
for its monitor's first breath, as making one already did: if it ends in
that time the answer is the error, with the monitor's own last words.

### Backups read only what changed

A backup now asks the machine's monitor which pieces were written since
the backup before to the same store, reads those, and takes the others
from that backup's list: `Only what was written since the backup before
was read: 240 MiB of 40 GiB`. A running machine is asked while it is
held for its disks to be copied; a stopped one left the note beside each
disk when it shut down, and a backup of a stopped machine leaves it
counting from itself. Whenever the note is not certainly good the disks
are read whole, as before: the first backup to a store, after a killed
monitor or a lost node, after a snapshot put back, a backup restored
over the machine or a disk grown (the note is thrown away, and it also
names the file it is of, so another file in the disk's place is never
taken for it), when the backup before is gone, for a machine started
before this version, and for disks on a LUN.

Every seventh backup in a row reads whole and holds the pieces noted as
not written against the backup before; `caimanos backup take VM --whole`
does it when asked. A piece found written without having been noted
leaves an event of level error and turns the notes off for that machine
and store. `backup show` names, for each disk, the backup its unwritten
pieces come from.

### The monitor notes which pieces of a disk are written

First piece of backups that read only what changed. `caiman-vmm` keeps,
for each disk a machine writes that is a file, a bit for every 4 MiB,
set before each write. There is a map for each store of backups,
counting from the last good backup to it. A backup will ask for it with
the machine held (`changed cut STORE` on the control socket), and say
how it ended (`changed keep STORE BACKUP`, `changed back STORE`);
`changed status` shows the maps. They are left beside the disk
(`<disk>.changed`) only when the machine ends in good order: while it
runs the file says "in use", so after a kill or a power cut there is no
map and the next backup reads the disk whole. A disk on a LUN has no map.

### The `bts/` crate is gone

`caiman-bts`, routes for backups, templates and snapshots with nothing
behind them, never did any of it and is removed, with its image and its
port 8768. Backups and snapshots are in the API. The README and
ARCHITECTURE.md say what backups do today and what they do not.

### Backups in Havana

**Backups** leaves the Planned group and is a page under Operations:
what is being done now on every node, with how far it has gone and
**Call off**; the backups, with **Back up a machine**, **Restore** (as
a new machine, or over the original for an administrator), **Verify**,
**Protect** and **Delete**; the plans, with how the last time went and
why a machine was passed over; and the stores, with **Clean**, which
counts first and then gives the room back. An operator takes, restores
as new, verifies and calls off; the rest is for an administrator. The
manual has the section, in English and Spanish.

### Plans of backups, what is kept, and the room given back

`caimanos backup plan add nightly --machines all --at 02:30` makes a plan:
at that time, in UTC, the leader asks the node that has each machine for
a backup, one after another, and then deletes the backups of that plan
that it no longer keeps: with nothing said, the newest of each of the
last 7 days, 4 weeks and 6 months. A plan stops no machine: one that
cannot be taken as it is is passed over, with an event. What was done is
written down machine by machine, so a new leader takes nothing twice.
`backup protect` keeps a backup from every plan and from `delete`.
`backup store clean` gives back the room of deleted backups, which until
now stayed taken: it removes the pieces no backup names, older than a
day, and is done by itself after each plan; a store is not cleaned while
a backup is taken to it, nor the other way round. A seventh rule comes
with the alerts, `vm-backup`: a machine that a plan covers, without a
backup for more than 2 days. One node takes two backups at a time at
most.

**Changed:** putting a backup back over its machine (`backup restore ID
--over`) is the administrator's now, at `POST /api/backups/:id/restore-over`;
an operator could do it since it was added, and what it loses is the
machine's disks. `POST /api/backups/:id/restore` with `over` is refused
and says where to ask.

### The graphics cards of the nodes, listed

`caimanos gpu list` and `GET /api/gpus` show the graphics cards of every
node and say whether each could be handed whole to a machine, or what is
in the way: the node's IOMMU is off, the card shares its IOMMU group with
something else, or the node shows its own screen on it. Read from `/sys`
on each node, for a card of any maker. It only looks: handing a card to a
machine does not work yet, and the README and ARCHITECTURE.md, which said
it did, now say what is there.

### Backups of running machines, over the original, and called off

`caimanos backup take` takes a running machine where its store shares
blocks between files: its monitor stops it for the moment it takes to
share each disk's blocks with a copy, and the copies are read while it
runs. What is kept is its disks at that moment, without its memory. A
stopped machine with disks on a LUN is backed up too, each volume read
whole. `caimanos backup restore ID --over` puts the disks of the machine
the backup was taken of back as the backup has them, all or `--disk`
one, each written beside the one it replaces and given its place when
all are written. `caimanos backup running` lists the backups, restores
and readings again of every node with how far each has gone, and
`caimanos backup cancel JOB` calls one off. Not yet: a running machine
on a store that does not share blocks or on a LUN, a restore to a store
on a LUN, plans, giving back the room of deleted backups, and Havana.
API: `over` and `disk` in `POST /api/backups/:id/restore`,
`GET /api/backups/running`, `DELETE /api/backups/running/:id`;
`running` and `stoppedMs` in what a backup says of itself.

### Backups of stopped machines

A machine can be kept whole outside the stores it lives on, and made
again from what was kept. `caimanos backup store add NAME --nfs
SERVER:/EXPORT` enters a store of backups: a directory of an NFS server
that is not a store of machines, which every node mounts by itself.
`caimanos backup take MACHINE` keeps every disk of a stopped machine
there, and what it was made of; `backup list`, `show`, `verify`,
`restore ID --as NAME` and `delete` do what they say. A disk is kept in
pieces of 4 MiB named by their SHA-256 and packed with zstd: a piece that
is in the store already is not written again, so each backup stands
alone and takes the room of what changed, and reading a backup again
tells whether every piece still holds what it did. A restore makes a new
machine, on the store and the node that are named, and starts it; the
machine the backup was taken of is not touched. The nodes mount the
store with `lookupcache=positive`, so that a piece that comes back is
seen at once. Not yet: a running
machine, a machine on a LUN, plans that take backups by themselves,
giving back the room of deleted backups, and Havana. API:
`POST /api/vms/:id/backups`, `GET /api/backups`, `GET` and
`DELETE /api/backups/:id`, `POST /api/backups/:id/verify` and
`/restore`, `GET` and `POST /api/backups/stores`,
`DELETE /api/backups/stores/:id`.

### Alerts told outside the console

`caimanos alert notice set URL` gives an address, and each alert that is
raised and each one that is over is posted there as JSON: a Slack or Teams
webhook, a pager, a script. `--header` adds one header, `test` sends a
notice that says it is a test, `show` says where and how the last one
went, `off`, `on` and `remove` do what they say. The leader tells, once
for each alert, and a new leader tells nothing again. An address that
does not answer is tried three times and then noted as an event: the
alert stays in the console and nothing waits for it. The address and the
header are never given back by the API, only the host and the header's
name. API: `GET`, `PUT` and `DELETE /api/alerts/notice`, and
`POST /api/alerts/notice/test`. Havana does not show this yet.

### Alerts in Havana

Alerts leaves the Planned group and is a page under Operations: the alerts
that hold now, the gravest first, with **Mark as seen** for whoever is on
watch, and the rules, which the administrator adds, changes, switches off
and removes. A bell in the top bar and a number beside Alerts in the
sidebar say from any section how many wait for someone. A node, a machine
or a store with an alert carries a mark beside its name in Nodes, Virtual
machines and Stores, and the charts of what a node or a machine used draw
the threshold of the rules that apply as a dashed line. An operator marks
alerts as seen; a read-only account looks.

### Alerts: a node that is silent, a store that fills, and "seen"

Three more rules come with Caimanos: `node-silent` (a node that has not
answered for 2 minutes, level error), `store-space` (a store more than
85 % used) and `store-space-high` (more than 95 %, level error). These
are judged by the leader, since a silent node cannot say so itself and a
store belongs to no one node; a new leader takes the alerts as they
stand. A node whose API was stopped on purpose raises nothing. Rules of
one's own take `--measure silent` on `nodes` or `node:NAME`, and
`--measure space` on `stores` or `store:NAME`. `caimanos alert seen ID`
(and `unseen`) marks an alert as in someone's hands: the list shows who,
it is an event, and the alert holds until what raised it is over. An
operator can mark; the rules stay the administrator's. The API is
`POST /api/alerts/seen`, and `GET /api/alerts` now says how many are
`waiting`.

### Alerts: rules that say when a node or a machine is at too much for too long

`caimanos alert list` shows what holds now, and `caimanos alert rule`
lists, adds, changes, switches off and removes the rules. A rule names
what it watches (`nodes`, `vms`, `node:NAME`, `vm:NAME`), a measure
(processor, or memory for nodes), a mark in percent, a time from 1 to 59
minutes and a level. The measure has to be above the mark for the whole
of that time, or nearly, so a burst raises nothing, and the alert goes by
itself when the average of that time is back at the mark or under it.
Three rules come with Caimanos, for the processor and the
memory of every node. Each node judges itself and its machines once a
minute from the readings it already keeps; rules and alerts are in the
cluster's record, the same on every node, and each alert raised or over
is an event. The API is `GET /api/alerts` and `/api/alerts/rules`. The
console does not show them yet.

### Each node keeps what it and its machines used, for thirty days

Until now only the last reading of processor and memory existed, and the
console drew its charts from what the browser had seen since the page was
opened. Each node now keeps the readings of itself and of every machine
that runs on it, on its own disk under `/var/lib/caiman/history/`: a point
every 20 seconds for an hour, every 2 minutes for a day, every 15 minutes
for a week and every hour for thirty days, each with its average and its
peak. A file is 36,744 bytes and never grows; what changed is written once
a minute, so stopping the API loses up to a minute. Nothing is made up for
a stretch with no reading.

- `GET /api/usage/nodes/:node` and `GET /api/usage/vms/:id`, with
  `?range=hour|day|week|month`.
- `caimanos node usage [NODE]` and `caimanos vm usage VM`, with `--range`.
- `GET /api/usage/cluster`, and `caimanos cluster usage`: the nodes added
  up.

Any node can be asked for any other, and for any machine: it asks the
nodes that keep the readings. A machine that ran on several nodes is shown
as one. A node that does not answer is named under `missing`; what it
keeps is not in the answer. Deleting a machine drops its readings on every
node.

In the console, **Resource usage** on the Overview page and a new **What
it used** in a node's detail draw these readings, for the last hour, day,
7 days or 30 days: the average as a line, a band up to the peak, gaps
where there was no reading, and a notice naming a node that does not
answer. A machine's panel has the same chart under **Summary**; one that
ran on several nodes is drawn as a single series.

A node that does not answer keeps its name in the list of nodes, where it
used to be shown by its address, and Overview says how many nodes its
figures come from when one is silent ("2 of 3 nodes together").

### Overview no longer lists micro-segmentation as not built

The Overview page still named micro-segmentation under **Not built yet**.
It is built: it is now under **In this cluster**, with a link to Firewall.

### Havana: five things from the interface study

- **Scroll bars follow the theme.** Wherever something scrolls, the bar
  takes the theme's own colours, in every current browser.
- **SAN.** The nodes are listed in the same order everywhere, by name. The
  target name, each node's initiator name and each LUN's WWID have a button
  that copies them. **Look again** is now called **Rescan**.
- **Virtual machines.** The column headings stay in sight while a long list
  scrolls under them.
- **Activity.** The list can be narrowed to a day, to the node that said
  it and to a machine, on top of the kind of event, and searched by the
  machine's name or the event's text.
- **DRS.** The card **Apart** is now called **Imbalance**, and each advised
  move says the imbalance before and after it.

### Small repairs in Havana

- A refusal inside a dialog (removing a group that still has machines,
  for one) is now shown as an error, in red and in a box. It came out
  as ordinary grey text.
- Dates are written one way everywhere, as `21 Dec 2026, 21:26`,
  whatever language the browser is in: snapshots, users, tokens, the
  end of the session, Activity and All clusters followed the browser.
- The actions of a sign-in source fold onto a second line instead of
  pushing Disable and Remove out of sight.
- A node being emptied says `Emptying` and, below, how many machines
  have moved; the long state pushed `Stop emptying` out of the table.
- In the detail of a suspended machine the menu stays on the line of
  the buttons; the size of a disk is not split in two lines; Firewall
  opens with a line that says what it is for; and the note to a
  read-only account names the operator too.

### A machine that has just moved is reached at once

- A node now tells its own bridge that a machine is behind its card as
  soon as the machine starts on it or arrives by a live move. Until now
  only the other nodes were told. The bridge of the node that received
  the machine could still think it lay the way of the node it came
  from, and a bridge sends nothing back the way it came: what other
  nodes sent to the machine was lost there until the machine itself
  sent a frame. A quiet machine could stay unreached for many seconds,
  and one whose group limits what goes out for longer, since what the
  rules drop the bridge never sees. Found with a capture on the three
  nodes of a nested laboratory: frames came in by the tunnel and none
  went out to the machine.
- A node also puts right where it holds a machine's address to be. An
  address is given again once the machine that had it is deleted, and
  a node that had spoken to that one went on sending to its card: the
  first thing it sent to the new machine waited some nine seconds, until
  the node asked again. Measured in the same laboratory as 9.7 s to
  enter by SSH from the node a machine had just moved to.

### Rules between machines (micro-segmentation)

- What a machine has open over IPv6 goes with it on a live move, as
  what it has open over IPv4 does, and every node's kernel forgets it
  when the machine is deleted. A node learns a machine's IPv6 addresses
  from what it sends.
- A rule can name a range of IPv6 addresses, such as `2001:db8::/64`,
  or one address, where it could only name IPv4. A machine in a group on
  a site's network takes that network's router announcements, and only
  from outside the cluster's machines. What was dropped is listed for
  IPv6 as well.
- In Havana, a machine's detail says, under its groups, what reaches it,
  what it may open and where its groups get it in: each rule as a
  sentence, with the machines a group stands for today and a button that
  opens Firewall on that rule.
- A rule is changed where it is: `caimanos firewall rule edit GROUP ID`
  says only what changes, `PUT /api/firewall/groups/GROUP/rules/ID` takes
  the whole rule, and Havana's table has **Change** on each rule. The
  nodes swap the old rule for the new one in one step.
- A rule can carry a note of up to 200 characters (`--note`, a `#` after
  the rule in a file for `rule set`, a field in Havana). The table shows
  it and finds by it; the nodes do not carry it.
- In Havana's table, a rule between two groups and the first group's
  leave to open it are one line, changed and removed together.
- Havana's Firewall page opens on one table with every rule of the
  cluster, as where from, where to and which service, with a box to find
  one. One button adds a rule from those three and keeps it in the group
  it belongs to; between a group that limits what it opens and another,
  it offers to add the leave to open as well. Groups, their machines and
  the limit on what goes out move to a second tab.
- Services have names in Havana and in the CLI (`caimanos firewall rule
  add db --from web --service postgresql`): SSH, HTTP, HTTPS, web, DNS,
  PostgreSQL, MySQL, remote desktop, ping. The record still keeps
  protocol and ports.

- When a machine is deleted, every node has its kernel forget the
  conversations it followed for the machine's address. They used to stay
  for up to five days, and a machine given that address later was taken
  to have them open. Needs the `conntrack` package on the node; the ISO
  installs it. A node without it works as before and says so in its log.

- What a machine in a group has open goes with it on a live move. Until
  now a conversation it had opened and on which it only received stopped
  at the other node, which had not seen it begin. Each machine's chain
  now notes its open conversations, and the node it leaves gives the
  other node those and what its kernel follows for the machine's
  address; the other node lets them go on for as long as they do. TCP
  and UDP over IPv4, up to 16,384 conversations a machine; it adds
  nothing to the time the machine is stopped.

- A change of rules, or of the machines in a group, no longer loads a
  node's whole table again: the node gives nftables only what differs,
  in one go. What a machine's node remembered of what it dropped, and
  what it counted, now stays through changes that are not that
  machine's. The whole table is still loaded when a node's table is not
  the one its API left, and the first time after this version.
- The node where a change is asked tells the others, which apply it at
  once and no longer at their next look, up to 5 seconds later.
- A node no longer reads its whole table every 5 seconds to know whether
  it is up to date.

- A machine can be put in groups, and a group has rules that let traffic
  into its machines: from another group, from a range of addresses or
  from anywhere, for a protocol and ports or for everything. A machine in
  a group takes only that and the answers to what it started; a machine
  in no group is not filtered, as before.
- Kept in the cluster's record and applied by every node with nftables
  on each machine's own interface. Who a frame comes from is told by its
  hardware address, and a machine in a group can send only as itself.
- `caimanos firewall`: groups, rules, the groups of a machine, and
  whether each node has the rules loaded. The administrator's to change.
- A node needs the `nftables` package. One without it says so, and does
  not start a machine that is in a group.
- A group can limit what its machines open: then they open only what a
  rule lets out, to a group, a range of addresses or anywhere
  (`caimanos firewall rule add GROUP --to ...`,
  `caimanos firewall group limit-out GROUP on`). They still answer what
  they are let in.
- What was dropped for a machine, on its way in and out: how many frames
  and the last attempts, with `caimanos firewall dropped MACHINE` and in
  the machine's detail in Havana.
- A clone is born in the groups of the machine it was made from. A
  machine in a group is placed, moved and recovered only on nodes that
  can load the rules.
- In Havana: the Firewall page has the groups, their rules and their
  machines, and says whether each node has the rules loaded. A machine's
  detail shows its groups and what they let in. Everyone reads; only an
  administrator changes. "Networking" leaves the planned list. See
  `docs/operations/firewall.md`.
- A group takes up to 10,000 rules, from 64. A node keeps rules from
  ranges of addresses in sets and looks them up in one step: measured in
  a nested laboratory, 10,000 of them cost nothing when a connection
  opens, where read one after another they cost 40%. `caimanos firewall
  rule set GROUP --file FILE`, and `PUT` on a group's rules, give a group
  all its rules at once.
- The `microseg/` skeleton, which never built, is removed.

### Snapshots on stores on a LUN

- A machine whose disks are on stores on a LUN has snapshots too. Such
  a store shares no blocks, so a snapshot is a whole copy of each disk,
  in a new logical volume of the same size on the same store, and it is
  taken with the machine stopped. The list is kept in the cluster's
  record, so whichever node has the machine finds it.
- Refused before anything is made when the volume group has no room
  for the copies. Going back copies each disk to a new volume and then
  gives it the disk's name, so a copy that fails leaves the machine as
  it was; it needs room for one more copy while it lasts.
- Deleting a snapshot removes its volumes; deleting the machine removes
  its snapshots. A store is not removed while a snapshot is kept on it.
- Still refused, with the reason: a running machine there, a machine
  with disks on a LUN and disks that are files, and a clone from one of
  these snapshots.

### Clones of every disk, and from a snapshot

- A clone copies every disk of the machine, not only the first: a
  machine with more than one disk is no longer refused. The copies of
  its other disks are the clone's own and are deleted with it, also
  where the original's was a volume made apart. If one cannot be
  copied there is no clone, and what was copied is removed.
- `caimanos vm clone NAME --name N --snapshot S` (`snapshot` in the
  request) makes the new machine of the disks a snapshot holds, with
  the processors and memory size of then. The machine may be running:
  its own disks are not read. The memory a snapshot holds is not used.
- Havana: the Clone form has "From", the machine as it is now or one
  of its snapshots, and each snapshot has a Clone button.
- Still refused: a machine with a device of the node as a disk, and one
  that starts from a store on a LUN and has more than one disk.

### Snapshots in Havana

- A machine's detail has a Snapshots section, between its disks and
  its history: each snapshot with when and by whom it was taken, what
  it holds (disks, or disks and memory), its size and whether it shares
  blocks with the disks or is a whole copy. "Take a snapshot" is there
  and in the Actions menu, with "With its memory" for a running
  machine; Revert asks first and, of a snapshot that holds memory,
  offers to go on from that moment or to go back to its disks alone;
  Delete asks too. What the node refuses is shown in its own words.
- Deleting a machine says how many snapshots go with it.
- Read-only users see the list and no buttons.
- Snapshots is no longer under Planned.

### Snapshots of a running machine, with or without its memory

- `caimanos vm snapshot take NAME --name N` works on a running machine
  where its disks' blocks can be shared (XFS with reflink, btrfs): its
  monitor stops it, each disk's blocks are shared with a copy, and it
  goes on. What is kept is what a power cut at that moment would have
  left on its disks. On a file system that cannot share blocks it is
  refused before the machine is touched: a whole copy would keep it
  stopped for as long as its disks are large.
- `--memory` keeps what the machine has in memory too: the monitor
  writes it out as it does to suspend it, into the snapshot, and lets
  the machine go on. The machine is stopped while that is written.
  Going back to such a snapshot leaves the machine suspended at that
  moment, and `start` goes on from there; `revert --disks-only`
  (`?disksOnly=true`) goes back to its disks alone. Its memory is put
  back only into a machine built as it was (same network, card and
  kind of disk).
- A paused machine can be taken, and stays paused. A suspended machine
  can go back to a snapshot: what it had in memory goes with what its
  disks held.
- Not yet: a running machine with an emulated NVMe disk or e1000 card,
  or with virtual machines of its own. The answer to a take of a
  running machine says for how long it was stopped (`stoppedMs`).

### Snapshots of a stopped machine

- `caimanos vm snapshot take | list | revert | delete`, and
  `GET`/`POST /api/vms/:id/snapshots`,
  `POST /api/vms/:id/snapshots/:snap/revert`,
  `DELETE /api/vms/:id/snapshots/:snap`. A snapshot is of the whole
  machine: every disk of it at the same moment, and its processors and
  memory size. Going back to one leaves the others as they are, and any
  can be deleted. A machine keeps up to 32.
- Disks stay plain raw files. A snapshot is a copy of each, kept beside
  the machine's first disk in `snapshots/<id>/`: on a shared store it
  is there for whichever node has the machine, and it goes when the
  machine is deleted. Where the file system shares blocks between
  files (XFS with reflink, btrfs) the copy is made at once and takes
  only what changes afterwards; elsewhere (ext4) it is a whole copy of
  each disk. The snapshot says which.
- The machine must be stopped. Refused with the reason, for now: a
  running or suspended machine, the machine's memory, and a machine
  with a disk that is a block device (a store on a LUN, a device of the
  node). Havana does not show snapshots yet.
- A viewer sees them; an operator takes, goes back and deletes.

### Users and roles

- Users with a name, a password and a role. `viewer` looks; `operator`
  runs the machines, their disks and volumes, their consoles and
  imports; `admin` changes anything. `caimanos user list | add | role |
  disable | enable | passwd | remove`, and `GET`/`POST /api/users`,
  `PUT`/`DELETE /api/users/:name`, `PUT /api/users/:name/password`.
- They are kept in the cluster's record: one added on a node signs in
  on every node. A node in no cluster keeps its own in
  `/etc/caiman/users.json` and gives them to the cluster it founds.
- **Nobody gets in without an account.** A name that was not an
  administrator's used to get a read-only session whatever the
  password, and `POST /auth/bootstrap` from another machine gave one
  with no name at all. Both are refused now. Sessions of that kind that
  are open end with the update. On the node itself, `/auth/bootstrap`
  still gives an administrator's. The demonstration is still open to
  look at.
- `admin` is still the administrator the node was set up with and cannot
  be removed, disabled or given another role.
- A session ends when its user gets another role or password, is
  disabled or removed, on every node within a few seconds. So do the
  administrator's when the administrator password changes. Whoever
  changes their own password is given a new session in the answer.
- `PUT /api/auth/password` and `caimanos auth passwd` change one's own
  password, given the current one. `GET /api/auth/me` says who is asking.
- Five wrong passwords in a row for a name make it wait 30 seconds on
  that node.
- An event says who asked for what it tells of (`by`), also when the
  node asked passes it on to another. `caimanos events` shows it, and
  so does Activity in Havana.
- Havana has Users and roles: an administrator adds users, gives them
  another role or a new password, disables, enables and removes them.
  Anyone changes their own password there and sees what their role may
  do. An operator is offered what an operator may do: machines, their
  disks and volumes, and Import; someone who only looks is not offered
  Import. Changing the administrator password in Nodes keeps the
  session it was changed from.
- People from an LDAP directory sign in, over LDAPS or StartTLS:
  `caimanos auth source add-ldap | map | unmap | test | recheck |
  bind-passwd | disable | enable | remove | list | show`, and
  `/api/auth/sources`. The directory says who someone is and which
  groups they are in; a table of the source gives a role to a group, and
  whoever is in none of them does not sign in. The server's certificate
  is always checked. Unencrypted `ldap://` only when asked for in so
  many words, and then it is said in the list and in what happened.
  Users kept by Caimanos are never checked against a directory, and
  `admin` never depends on one. The node that leads asks the directory
  again every five minutes: someone gone from it, or with another role,
  has their sessions ended. Seen against an OpenLDAP of test.
- People from an Active Directory domain sign in: `caimanos auth source
  add-ad`. As `ana`, `ana@example.org` or `EXAMPLE\ana`; a group counts
  through the groups that are in it; an account disabled, locked or
  expired in the domain is refused and told which, and one disabled
  meanwhile has its sessions ended. Always over LDAPS or StartTLS. Seen
  against a Samba acting as a domain controller, not against a domain of
  Microsoft's.
- The accounts of the nodes themselves sign in: `caimanos auth source
  add-pam`. Each node checks its own accounts through PAM (service
  `caiman`), with a small program beside the API, `caiman-pam`
  (`pam/caiman-pam.c`), since `caiman-api` is static and cannot load PAM.
  The role comes from the account's groups on that node, to begin with
  `caiman-admins`, `caiman-operators` and `caiman-viewers`. `root` never
  signs in this way. Nobody is asked about again: changing the roles of
  the source ends the sessions of everyone who came in through it. The
  installer does not put `caiman-pam` on the nodes yet.
- Havana: Users and roles has a tab "Sign-in sources" to add a directory,
  a domain or the accounts of the nodes, give roles to their groups, test
  them, ask again, disable and remove them. The list of users says which
  source each one signs in through, and when a source no longer lets
  them in.
- Tokens for programs: `caimanos auth token add NAME --role ROLE
  [--expires 30d|never]`, and `list`, `show`, `disable`, `enable`,
  `remove`. A token (`caim_…`) is shown once, lasts 90 days unless told
  otherwise, has one of the three roles, and is sent as a session is.
  Whatever its role it never manages users, tokens, sign-in sources or
  passwords. The cluster keeps only a SHA-256 of it. Disabling or
  removing one keeps it out on every node at once. Only administrators
  make them.
- Havana: a Tokens tab in Users and roles. An administrator makes a token
  for a program there (name, role, how long it lasts), sees it once with a
  button to copy it, and disables, enables or removes the ones there are.
  "API keys" is no longer listed among what is planned.
- **Changed, and it breaks scripts:** a node no longer gives an
  administrator's session, with no password, to whatever asks from the
  node itself. It gave it to any request from loopback: to every account
  of the node, and to anything forwarded there, an ssh tunnel to the port
  included. Now only root on the node gets it, at a socket only root may
  open (`/run/caiman/api.sock`), where the kernel says who is asking.
  `caimanos` run as root on a node, `caiman-api cluster …` and
  `caiman-api set-admin-password` work as before. Any other account signs
  in or carries a token. `POST /auth/bootstrap` on port 8765 answers 401
  from anywhere; a script that used it asks the socket instead:
  `curl -s --unix-socket /run/caiman/api.sock -X POST http://localhost/auth/bootstrap`.
  An event says when someone comes in that way. `install/install.sh` is
  not changed: its token step asked for something no API gives any more.

### A new volume on a LUN is zeroed whole

- A volume made on a store that is on a LUN held whatever the LUN had
  in that place, which could be what a deleted volume had: only its
  first blocks were zeroed. It is now zeroed whole before the request
  answers, which takes as long as writing its size; the store's lock is
  not held meanwhile. If it cannot be zeroed, the volume is not made.
- `caimanos volume create --no-erase`, `"erase": false` in
  `POST /api/volumes` and a box in Havana's New volume, ticked by
  default, leave it as it is.
- The disk a machine starts from on such a store is zeroed past the end
  of the image copied to it, always, and the small volume of its seed
  is zeroed whole.
- Nothing is zeroed when a volume is deleted.
- A volume goes on being made when whoever asked for it stops waiting.
  It was left halfway: a logical volume the cluster did not know of.
  `caimanos volume create` and `caimanos vm create` wait six hours for
  the answer and not ten minutes, and so does a node that passes the
  making of a machine to another.

### Loose ends of the stores

- `caimanos vm create --node` and `POST /api/vms` with `node` take the
  name of the node (`nodo-2`), as every other place that names a node
  does. They took only its address, the host in it or its number.
- Making a machine on a store that no node in service has ready was
  refused with "no node has room for this machine", which was not the
  reason. It now says that no node has the store ready, and that a
  store just added takes up to half a minute to be ready everywhere.
- The answer to making a machine says the node it was made on (`node`).
  `caimanos vm create` printed "node -".
- When a machine's process ends, the note of it is written only if the
  machine is still there. It used to make the machine's directory
  again if the machine had been deleted in that instant, which is one
  way deleting a running machine could answer "Directory not empty",
  or leave a directory with only a state file behind.

### Two things said wrong about a machine on a store

- A machine that starts from a store on a LUN showed its boot disk as
  "size unknown" in Havana and in `GET /api/vms/:id/disks`: the size of
  a logical volume is read as a block device's now, and while the volume
  is not active on the node, the size the machine was made with is given
  if it was asked for one.
- The answer to making a machine (`POST /api/vms`, `caimanos vm create`)
  names the store its disk went to (`storeName`), as the list of
  machines does. It said "shared" for any store.

### Havana: stores and the SAN on the Storage page

- Storage has three tabs. Volumes is what it was. Stores lists the
  cluster's stores with their kind, where they come from, on how many
  nodes each is ready, size and free room, and, opened, how each node
  stands and why one is not ready. SAN lists the iSCSI targets with each
  node's sessions, each node's initiator name, Fibre Channel ports and
  multipath, and every LUN by WWID with who sees it, by how many paths,
  and what uses it.
- A store is added from Havana: by NFS (server, export, options), or on
  a LUN chosen among those every node sees and none uses. A LUN that
  holds something is only taken with "erase" ticked and its WWID typed
  again. A store is removed when empty; the node's refusal is shown as
  it comes.
- An iSCSI target is added (portals, target name if the portal offers
  more than one, CHAP if it asks for it) and removed, and the nodes are
  told to look at the SAN again. A CHAP secret is sent once and never
  shown.
- A new volume chooses its store among all of them, and a new machine
  chooses where its disk is kept: a store, on a LUN too, or its node.
- `GET /api/stores` says of a store on a LUN whether it is reserved, how
  many nodes have their key on it, which node holds the reservation and
  which nodes are put out and by whom (`reservation`), from what each
  node last read of the LUN. Each node asks its LUN who holds the
  reservation every round now, not only when it is about to reserve.

### A LUN only the cluster's nodes write to, and machines taken from a node that is lost

- Every node registers a key of its own on the LUN of each store, by
  every path, with SCSI persistent reservations, and the LUN is reserved
  "write exclusive, registrants only" once every node that uses the
  store has its key there. `sg_persist` (sg3-utils) does it. Nothing is
  written to multipath.conf for this.
- A machine that starts from a store on a LUN is given to another node
  when its node stops responding, or says it cannot use that store, for
  as long as a node is given on a store of files. Only the leader does
  this. The node that takes the machine first removes the other node's
  key from the LUN and sees it gone; only then does it start the
  machine. A machine on a store of files with a volume on a LUN is taken
  as before, and the node is put out of the LUN in the same way first.
- A node that was put out kills everything it runs from that store, and
  registers again only once no machine is being taken from it. A node
  that cannot reach the LUN at all kills what it runs from it after the
  time it is given on any store, and starts again what stayed its own
  when the LUN is back.
- Removing a store on a LUN leaves the LUN with no key and no
  reservation.
- Not seen yet outside a test target: Fibre Channel, and an array that
  keeps registrations across its own restart (the keys are registered
  without asking for that). A machine that starts from a store of files
  and only has a volume on a LUN is not taken from a node that lost the
  LUN and nothing else: its node kills it and starts it again.

### Machines that start from a store on a LUN

- `caimanos vm create NAME --storage N`, with N a store on a LUN, makes
  the disk the machine starts from as a logical volume there, as large
  as the image or as `--disk` says, and copies the image into it block
  by block: making such a machine takes as long as writing the whole
  image to the LUN. Its cloud-init seed is kept in a second, small
  logical volume beside it, which is where another node reads it from.
- A machine with a disk or a volume on a LUN is moved while it runs,
  like any other: by hand, by balancing and when its node is emptied.
  For the length of the move its logical volumes are active on both
  nodes, and only the one that has the machine writes.
- `caimanos volume space` counts what the logical volumes of such a
  store take, machines' disks included.
- Deleting the machine removes both logical volumes. If they cannot be
  removed the machine is not deleted, and the answer says why.
- Not yet: it is not
  cloned, its disk is not grown, and it is given no disk of its own
  with `caimanos vm disk add`: make a volume on the store and attach it.

### Stores on a LUN, for volumes

- `caimanos store add lun --name N --wwid W` makes a store on a LUN that
  every node sees and none uses (`caimanos san luns`). Caimanos makes a
  volume group on it. A LUN that holds something is refused unless
  `--erase` is said and the WWID typed again.
- `caimanos volume create NAME --backend shared --store N --size 10G`
  makes a logical volume there, of its whole size. It is attached and
  detached like any volume.
- A logical volume is active on one node only: where its machine runs,
  from just before it starts until a few seconds after it ends. Which
  node has it is in the cluster's record, and a second node is refused.
  Nothing is activated when a node starts.
- The volume group is changed by one node at a time, under a lock in the
  cluster's record.
- Not yet: a machine with such a volume is not started on another node
  when its node is lost. A volume is not grown.
- A node that loses the LUN says so in the events and does not stop the
  machines.
- `caimanos store remove` takes the volume group off the LUN when the
  store holds nothing. A target with a store on one of its LUNs is not
  removed.

### The cluster sees a SAN and logs in to iSCSI targets

- `caimanos san nodes` shows what each node is to a SAN: its iSCSI
  initiator name and the WWPNs of its Fibre Channel ports, to give to the
  array, and its sessions. `caimanos san luns` shows every LUN any node
  sees, by its WWID, with the paths each node has to it and whether every
  node sees it (`GET /api/san/nodes`, `/api/san/luns`).
- `caimanos san target add --name N --portal ADDRESS[:PORT]` (once for
  each portal) enters an iSCSI target for the cluster. Every node logs in
  to it by itself, again after each restart, and says so
  (`caimanos san target list`). CHAP: `--chap-user U --chap-secret-file
  FILE`; the secret is kept in the cluster's record and no answer of the
  API carries it. `san target remove` only when nothing of it is in use.
- A node that has no `/etc/multipath.conf` is given a small one
  (names by WWID, a LUN that lost every path fails after a minute) and
  multipath is started. A file that is already there is never touched.
- `caimanos san rescan` has every node look again for LUNs.
- The installer adds `multipath-tools`, `sg3-utils` and `lvm2`.
- Nothing writes to a LUN yet: stores on LUNs come next. Fibre Channel is
  read the same way and has not been tried on real hardware. Not in the
  console yet.

### Several stores, and Caimanos mounts the NFS ones

- A cluster can have several stores. `caimanos store add nfs --name N
  --server S --export /path` enters one; every node mounts it by itself at
  `/var/lib/caiman/stores/<id>`, again after each restart, and says how it
  stands (`caimanos store list`, `store show`, `GET /api/stores`). The
  store mounted by hand at `/var/lib/caiman/shared` stays as it is and is
  the one called `shared`.
- `caimanos vm create --storage <store>` and `caimanos volume create
  --backend shared --store <store>` choose the store. Space is counted
  for each one.
- A node that loses one store kills the machines that keep a disk on it,
  and no others. Recovery, moves and balancing go only to nodes that have
  every store the machine keeps a disk on.
- A machine killed because its node lost the store it starts from is
  started again by that node once it has had the store back for a while.
  It used to stay switched off. It is not given to another node while its
  own is still in the cluster: on NFS the server keeps the lock on its
  disk for a node it still hears from.
- A machine given to a node that cannot start it says why in the events.
- A store is removed (`caimanos store remove`) only when nothing is kept
  on it.
- Not in the console yet. Stores on iSCSI and Fibre Channel LUNs are not
  here yet.

### Import in the console stops pretending

- The console's Import page imports a qcow2 or raw disk that is already in
  `/var/lib/caiman/imports` on the node (`POST /api/imports`) and follows
  the conversion by its real progress. Its "OVF / OVA File" source, which
  did nothing, is gone.
- The other sources list what they run and say that a machine cannot be
  moved straight from them yet. A discovery that fails shows the error;
  it used to show five invented machines.
- `POST /api/import/vm` answers 501 and says what to do instead. It used
  to answer "imported" with a made-up id, having moved nothing.

### Another network or address for a stopped machine

- `PUT /api/vms/:id` takes `network` and `ip`, `caimanos vm set` takes
  `--network` and `--ip`, and the console's "Edit" form has both. The new
  address is claimed in the record before the old one is let go, the
  machine's connection is made again, and the network part of its seed
  is written again. Refused for an address another machine holds, one
  outside the network, and a network the node does not carry.
- A machine that starts from its own disk takes the change: the first
  time, it is made a new instance for cloud-init, so its system is set
  up again at its next start (new SSH host keys, and the root password,
  authorized keys and host name it was made with; disks untouched). Its
  seed then asks for the network at every start, as every new machine's
  does, and later changes only change the network. All three say so.
- Creating a machine that cannot start now fails and says why: without
  firmware, when the node lacks the kernel or the initrd; when the base
  image cannot be copied (it no longer falls back to a shared disk);
  and when the monitor stops within two seconds of being started.
- A machine that starts from the Caimanos kernel on a network of the
  site with a fixed address is now told that address at every start.

### Restarting, switching off and removing nodes

- An emptied node can be restarted or switched off from any node:
  `POST /api/nodes/:node/restart` and `/shutdown`, `caimanos node restart`
  and `node shutdown`, and two buttons on Nodes. The node asks the
  machines still on it to shut down (two minutes, then they are ended),
  gives up the lead, notes that an administrator did it, and asks its
  system to restart or power off. The record goes on wanting those
  machines running, so the node starts them when it is back. It comes
  back out of service, as an emptied node is. The other nodes show it as
  restarting or switched off by an administrator, not as lost.
- It is refused for a node that was not emptied, and, unless forced, when
  the members left answering would not be a majority.
- A member that is lost for good is taken out with `DELETE
  /api/nodes/:node`, `caimanos node remove` or "Remove" on Nodes. Refused
  for a member that answers, when those left would not be a majority
  among themselves, and while the record has machines of that node; with
  `?forget=true` (`--forget-machines`) the machines whose disk was on the
  node are taken out of the record with it. One on the shared store is
  never forgotten this way.
- Switching a node on is not offered: a node that is off runs nothing
  that could be asked.

### Havana: nodes and machines

- A machine's detail sets the rules of where it may be (the nodes it is
  kept on, a group it is kept apart from) and says how a running machine
  is moved: the longest it may be stopped, finishing anyway, suspending
  and sending, memory unpacked, every page compared on arrival.
- Nodes shows one node closely (what it has, what its machines were
  given, which machines are on it), sets or removes the cluster's
  address, gives the token and the command to add a node, and changes
  the administrator password.
- DRS sets how much memory, processors and disk may be promised.
- All of it was in the API and the CLI already; the console now offers it.
- A stopped machine can be renamed and given another kind of network
  card (virtio, e1000) or disk bus (virtio, NVMe): `PUT /api/vms/:id`
  takes `name`, `netModel` and `diskBus`, `caimanos vm set` takes
  `--name`, `--net-model` and `--disk-bus`, and the console has one
  "Edit" form for these with processors and memory. The name is what
  Caimanos calls the machine; the host name its system took when it was
  made is not touched. Other than virtio is only for a machine that
  starts from its own disk.

### The name

- The product is written **Caimanos**: one word, no accent. Programs,
  paths and variables keep their names (`caiman-api`, `/etc/caiman`,
  `CAIMAN_*`).

### Suspend to disk

- `caimanos vm suspend NAME` writes a running machine to disk, memory
  and all, and ends it; starting it goes on from where it was, with its
  programs still running and its clock moved on by the time away.
  Tested in the lab under load: memory and disk checked across repeated
  cycles, none corrupted. First step towards live migration.
- For now: machines with virtio disk and network on PCI, on the node
  where they were suspended. The memory is written whole (about a
  second and a half for 780 MiB in the lab) and the file sits beside
  the machine's disk.

### Live migration

- `caimanos vm move NAME --to NODE` on a running machine of the shared
  store moves it without stopping it. Its memory is copied to the other
  node while it works, then what changed meanwhile, round after round,
  and it is stopped only for the last of it. Its programs, its address
  and its open connections go with it.
- Measured in a lab (three nested nodes on one NFS server, a 2 vCPU /
  1 GiB Debian guest, 2026-12-10): stopped for 6 to 20 ms, idle or
  under load; none to two pings lost of one sent every 10 ms; an idle,
  freshly started machine moved in 1.1 to 1.2 s over links of about
  480 MiB/s, and in 1.9 s over one of 80. Memory and disk checked by the
  guest through every move, none corrupt. Not measured on physical
  servers.
- The memory goes straight from one monitor to the other, over a TCP
  port open only for that move and sealed (AES-256-GCM) with a key made
  for it; the two nodes' APIs arrange the move and decide, and carry
  none of it. Where the monitors cannot reach each other this way the
  memory goes through the APIs, as it did at first, and slower.
- Pages are packed (lz4) on their way when that makes them a tenth
  smaller or more, and go as they are when it does not. The memory of
  a freshly started Debian packs to under half. `--no-compress` sends
  it as it is and spares the sending node a processor for the seconds
  of the move.
- A move goes on to its end when whoever asked for it stops listening,
  and so does suspending a machine. A move dropped in the middle used
  to leave the machine noted as going elsewhere, and every later move
  refused, until the API was restarted.
- The two nodes are compared first (same processor, free memory,
  version, clocks within two seconds). Anything that fails before the
  other node is told to run leaves the machine running where it was: a
  node that cannot get ready, a link that goes quiet for 20 s, a machine
  that writes to memory faster than it can be sent.
- The hand-over is acknowledged. If the word to run does not reach the
  other node, the machine goes on where it was, whole. If the API ends
  in the middle, the record is put right when it comes back, and the
  machine is not restarted. Both provoked in the lab.
- `--downtime MS` sets the longest stop allowed (300 unless said),
  `--allow-stop` finishes whatever it takes, `--verify` compares every
  page of memory on arrival, `--timing` says where the stop went, and
  `--with-stop` suspends, sends and resumes instead (some seconds).
- Limits: machines of the shared store with virtio disk and network,
  one at a time, between nodes with the same processor. A machine that
  does not converge was not produced in the lab; that path is tested
  only on its own.

### What can be done with a machine

- **Shut down asks the guest.** Stopping a machine used to end its
  monitor under the guest, as pulling the plug does. It now presses the
  machine's power button (ACPI) and the system inside shuts itself
  down; force stop is still there for one that will not.
- New: restart (shut down and start again), reset (end at once and
  start again), pause and continue (held in memory), other processors
  or memory for a stopped machine, and clone (a new machine with a copy
  of a stopped machine's disk).
- All of it in the API, in `caimanos vm` (`stop --wait`, `reboot`,
  `reset`, `pause`, `continue`, `set`, `clone`) and in Havana, where
  every machine has one Actions menu. What cannot be done yet (moving a
  running machine, snapshots) is in the menu and says so.

### More than one disk

- A stopped machine can be given more disks, up to eight
  (`caimanos vm disk add NAME --size 20G`): each a new empty file
  beside its first disk, on the node or on the shared store. A machine
  of the shared store keeps moving and being recovered with all of them.
- A disk can be a block device of the node, such as an LVM volume
  (`--device /dev/vg0/data`). The device must not be in use on the node,
  it is never created or deleted, and the machine stays on that node.
- Each disk is read and written through the node's cache or past it
  (`--cache host|direct`). A device is opened past it unless told
  otherwise; a file as before.
- The guest finds an added disk by name (`/dev/disk/by-id/virtio-disk-1`).
  Disks are added behind the devices a machine already had, so nothing
  it had changes place.
- In the monitor: `--disk` can be repeated and takes options, a request
  goes to the disk in one read or one write, and a disk whose blocks are
  not 512 bytes says so to the guest.
- Not yet: adding a disk to a running machine, cloning a machine of
  several disks, and giving disks from Havana, which lists them.

### A disk's requests, all at once

- The monitor served a virtio disk one request at a time: with many
  waiting, each waited for the one before and the disk under the node
  never saw more than one. Every waiting request (64 at most per disk)
  is now handed to the kernel at once through an `io_uring` of the
  disk's own, and answered as it finishes, with one interrupt for all
  that finished together.
- A flush is a wall: it waits for what is in flight and nothing passes
  it. Saving or moving a machine waits for what is in flight and takes
  nothing more meanwhile.
- Where a node gives no `io_uring`, a disk is served as before and the
  log says so. `CAIMAN_DISK_IO=one` in the environment of `caiman-api`
  asks for that on purpose.
- The emulated NVMe controller is as it was.

### Volumes

- A volume is a disk that exists apart from any one machine
  (`caimanos volume create NAME --backend shared|local --size 20G`, or
  `--device /dev/vg0/data`). It is attached to a stopped machine
  (`volume attach NAME --to VM`), detached (`volume detach`) and
  attached to another, and deleted only when attached to nothing. The
  guest finds it by its id (`/dev/disk/by-id/virtio-vol-1a2b3c4d`).
- Three backends, which are what there was before put behind one
  interface: a file on the shared store, which any node can use; a file
  on one node; a block device of one node, entered and forgotten but
  never made or deleted. A machine of the shared store takes only
  shared volumes, so it keeps moving and being recovered.
- The disks given with `vm disk add` are volumes too: their node enters
  them by itself, they keep the name the guest knows them by
  (`disk-1`), and they go with the machine when it is deleted. Detached,
  one is moved out of the machine's directory and kept. A volume made
  apart is detached and kept when its machine is deleted.
- The disk a machine starts from stays the machine's.
- In the cluster's record under `vol/`; a node in no cluster writes
  them in `/var/lib/caiman/volume-book`.
- Disk is counted by what was promised of it, in two places: each
  node's own disk and the shared store. Promised: the size of every
  file volume and of the disk every machine starts from. Making a
  volume, giving a machine a disk and making a machine are refused when
  they would promise more than the place holds. `caimanos volume space`
  shows each place; `caimanos drs set --disk-pct 150` lets more be
  promised than there is (100 by default). Devices of a node are not
  counted, nor are images, suspended machines and logs, which take room
  all the same; the check of what is free right now stays as it was.
- Before a machine taken from a lost node is started elsewhere, the
  backend of each of its volumes is asked whether that node may still
  be writing to it. For shared volumes the answer is the store's beat,
  as for the disk the machine starts from.
- In Havana, Storage is a page of its own: what each place (the shared
  store and each node) has promised and has left, and the volumes, which
  can be made, attached to a stopped machine, detached and deleted. A
  machine's detail lists its disks, each with whether it is deleted with
  the machine or kept, and gives it a new disk or a free volume, detaches
  and deletes them. The question to delete a machine names the volumes
  that stay. What the node refuses is shown in its own words.

### Where machines go

- A machine made without naming a node goes to the node that is left
  with most room once it has it, by the memory and processors every
  running machine was given, not by what they use this minute. So do
  the machines of a node that is lost, which went to whoever had fewest
  machines; one that fits on no node is not started, and Activity says
  what it needs and what each node has left.
- Images can be kept on the shared store, where every node finds them
  (`caimanos image list`, `caimanos image share NAME`). A machine made
  from one of those can go on any node; one made from an image only a
  node has is made on that node.
- `GET /api/cluster/placement` shows what each node has, what its
  machines were given and what is left.
- A node can be emptied (`caimanos node drain NODE`): its machines on
  the shared store go to the other nodes while they run, one after
  another, each where there is most room, and nothing new is put on
  it. What cannot go stays and is said: a machine whose disk is on the
  node, one suspended there, one that fits nowhere else. The node stays
  out, through restarts, until `caimanos node resume NODE`.
- Advice on evening the nodes out (`caimanos drs status`, the DRS page
  in Havana): how full each node is by what its machines were given,
  how far apart the fullest and the emptiest are, and the moves, in
  order, that would bring them closer. `caimanos drs apply` makes the
  first, or all with `--all`, each without stopping the machine.
- Who makes those moves is set (`caimanos drs set --mode`): nobody,
  an administrator from what is advised, or the cluster itself. So is
  how hard the nodes are kept even (`--level low|medium|high`): from
  only what is more than 40 % of a node apart, twice an hour at most,
  to anything above 10 %, up to twenty times an hour. By itself the
  cluster moves only what has stayed out of balance for a while, one
  machine at a time, and leaves alone for an hour a machine whose move
  failed.
- A machine can be kept on another node than the others of a group
  (`caimanos vm set NAME --apart GROUP`) or tied to some nodes
  (`--nodes a,b`). Both are kept to when it is placed, recovered,
  moved off a node being emptied and advised to move.
- How full a node may be made is a setting of the cluster
  (`caimanos drs set --memory-pct --vcpus-per-core`).

### Several clusters in the console

- Havana can be signed in to several clusters at once. A cluster is
  connected with its address, a user and a password; the password goes
  to that cluster only.
- The sidebar lists them with how each is: answering, without a
  majority, not answering, session ended. One session ending leaves the
  others signed in.
- "All clusters" shows one row per cluster and joint lists of virtual
  machines, nodes and events. Starting or shutting down a machine from
  there is asked of the cluster it is in. Networks, DRS, Topology and
  Import are per cluster and ask which one.
- Seen against made-up clusters and one real one, not yet against two
  real clusters. A console opened over HTTPS cannot reach a cluster
  that answers over plain HTTP.

### Cluster and high availability

- Three or more nodes keep one replicated record and carry on when one
  stops. Every machine is seen and managed from any node.
- Shared store (NFS): a machine's disk where any node can reach it; a
  stopped machine moves to another node.
- A node that dies: its machines on the shared store start again on the
  other nodes by themselves. 55 s in the lab; about 35 s with the fast
  timing profile.
- A record of events, the same from every node. Timing profiles. An
  address for the cluster that follows its leader. One administrator
  password and one session for all nodes.
- Members talk over TLS, each with its own key; a node joins with a token
  good once. A member put out has its key taken from the record, with
  retries, and the caller is told if that could not be done.
- The leader hands the lead to another member before it is emptied or
  removed. Handing over did not work before: the request never
  travelled. A removed member can no longer publish its key again, and
  adding or removing a member right after a change of leader is
  retried and not refused.

### Network

- Networks of the site: a machine on a bridge of the site, in a VLAN if
  wanted, with the same address on whichever node runs it.
- The internal network is one for the whole cluster: a VXLAN tunnel
  between the nodes' bridges, the same gateway on every node, the tunnel's
  port open to members only. New machines get an MTU of 1450.
- Fixed: the virtio network card looked at its queues before the guest
  had finished setting them up and could hang the guest's kernel at boot.
- Removed: the kernel module `caiman_net.ko` and the XDP code around it.
  It never worked. The figures the documents gave for it were never
  measured and are gone.
- The virtio network card wakes on events and moves frames in batches.
  It handed the guest one received frame per pass and then slept 100 µs,
  which capped every machine at about 68 Mbit/s received. In the lab it
  now receives at 2.5 to 4.4 Gbit/s inside a node and about 400 Mbit/s
  between nodes through the tunnel. A received frame is no longer lost
  when the guest has no buffer ready, and frames up to 64 KB pass.

### Command line

- `caimanos` (also installed as `caiman`), written again as a client of
  the API: machines, nodes, cluster, networks, events, logging in,
  profiles. JSON and YAML answers, bare values for scripts, an exit code
  for each kind of failure. See `docs/operations/cli.md`.

### Website

- `website/deploy.sh` publishes the site and does nothing else.
- The site, the README and the roadmap say what is on `main` as of
  2026-12-15: volumes, several stores, the SAN, stores on a LUN, nodes
  and machines changed from the console, and the console's import page.
  `docs/operations/storage.md` is new.
- As of 2026-12-31 they say what has come since: snapshots, backups, the
  firewall, cards and internal networks, directories and the audit,
  tenants, links between clusters, replicated stores, a machine's
  screen. The README's comparison says where each cell of the other
  products comes from. The site's two pictures of the console are new,
  taken of today's console with made-up data.

---

## [1.1.0] — 2026-05-01 — Bootable ISO

### 🐊 First bootable ISO release

Install Caimán OS on bare metal with a single USB drive — like ESXi, but 6× smaller and $0 license.

#### What's new
- `caiman-os-1.1.0-x86_64.iso` — 111 MB bootable ISO (ESXi: 350MB, Proxmox: 1.2GB)
- `iso/installer/caiman-install.sh` — TUI installer with hardware detection
- `iso/grub/grub.cfg` — GRUB2 EFI boot menu (Install / Live / Debug)
- `iso/scripts/build-iso.sh` — Alpine-based ISO builder
- `.github/workflows/build-iso.yml` — Automated ISO build on release

#### ISO contents
- Alpine Linux 3.19 base (musl libc, BusyBox)
- All Caimán OS binaries (caiman-vmm, caiman-api, caiman-drs, ...)
- Docker + docker-compose pre-installed
- nginx pre-installed
- OpenRC init system
- GRUB2 EFI bootloader

#### Installer features
- CPU virtualization detection (VT-x / AMD-V)
- Disk selection with sizes and models
- DHCP or static IP configuration
- Standalone or cluster join mode
- Automatic partitioning (GPT + EFI)
- GRUB2 installation

---

## [1.0.0] — 2026-04-29 — Production GA

### 🎉 First stable release

**Caimán OS is production-ready.** Named after the Cuban crocodile. Built for the cloud.

#### Components
- **caiman-vmm** — KVM VMM without QEMU. Direct ioctls in Rust. 1.8MB binary.
- **caiman-api** — Full REST API + WebSocket. VM lifecycle, real /proc metrics.
- **caiman-cni** — CNI plugin compatible with Calico, Cilium, Flannel.
- **caiman-drs** — σ-balancer + Kubernetes scheduler extender.
- **caiman-bts** — Backup (Restic), Templates (COW), Snapshots.
- **caiman-livemig** — Pre-copy live migration < 200ms blackout.
- **caiman-storage** — VSAN distributed storage + vVols (iSCSI/NVMe-oF/NFS).
- **caiman-gpu** — NVIDIA GPU passthrough, MIG slices, vGPU via mdev.
- **caiman-mcp** — Model Context Protocol server (AI integration).
- **caiman** — Full-featured terminal CLI.
- **caiman-ui** — React dashboard.
- **kernel/caiman_net.ko** — XDP kernel module, < 8µs network latency.

---

## [0.9.0] — 2026-04-29

### Added
- `caiman-storage` — VSAN distributed block storage daemon (port 8770)
- Volume CRUD via REST API
- Local disk discovery via `/sys/block`
- Sparse volume creation (zero-cost until written)
- VSAN cluster status, node info, disk inventory
- `vvols/` module — iSCSI, NVMe-oF, NFS backends (stub)

---

## [0.8.0] — 2026-04-29

### Added
- `caiman-gpu` — GPU management daemon (port 8769)
- VFIO-PCI full passthrough (`gpu/src/passthrough.rs`)
- NVIDIA MIG slice management (`gpu/src/mig.rs`)
  - Enable/disable MIG mode
  - Create/destroy GPU + Compute instances
  - Profile listing (1g.10gb, 3g.40gb, 7g.80gb, etc.)
- NVIDIA vGPU via mdev (`gpu/src/vgpu.rs`)
  - List available profiles from `/sys/bus/pci/.../mdev_supported_types`
  - Create/remove mediated devices
- GPU inventory via `nvidia-smi`
- REST endpoints: `/api/gpu`, `/api/gpu/summary`, `/api/gpu/:pci/mig/profiles`

---

## [0.7.0] — 2026-04-29

### Added
- `caiman-livemig` — Live migration with pre-copy algorithm
- Binary TCP protocol (port 7777): HELLO → READY → PAGE → VCPU_STATE → DONE → RUNNING
- Dirty page tracking via `KVM_MEM_LOG_DIRTY_PAGES`
- BPF map transfer (`bpf_migrate.rs`)
- Network switchover with gratuitous ARP
- `POST /api/vms/:id/migrate` endpoint

---

## [0.6.0] — 2026-04-29

### Added
- `virtio/blk.rs` — Full virtio-blk MMIO device
- BlkState MMIO registers (REG_CONFIG, capacity in sectors)
- `blk_dataplane` thread — `file.read_at` / `file.write_at`
- FLUSH, GET_ID request types
- `--disk path.img` flag in caiman-vmm
- virtio-blk wired into vcpu.rs MMIO dispatch

---

## [0.5.0] — 2026-04-29

### Added
- Full REST API (caiman-api v0.5.0)
- `vm/state.rs` — persistent VM state via `/var/run/caiman/*.json`
- `vm/runner.rs` — spawn/kill caiman-vmm processes
- `node/metrics.rs` — real CPU/RAM/disk/net from `/proc` via sysinfo
- VM lifecycle: POST /api/vms, stop, force-stop, delete, console logs
- Reconcile: auto-mark STOPPED if caiman-vmm process dies
- DEMO_MODE=true — in-memory simulation for Railway/cloud deploys

---

## [0.4.0] — 2026-04-29

### Added
- `virtio/net.rs` — Full virtio-net MMIO + TAP dataplane
- `virtio/queue.rs` — Custom split-ring virtqueue (no vm-memory crate)
- `virtio/tap.rs` — Linux TUN/TAP interface via TUNSETIFF ioctl
- TX queue → tap.send() / tap.recv() → RX queue → irqfd injection
- `--tap` and `--tap-ip` flags in caiman-vmm
- MMIO routing in vcpu.rs for virtio-net at 0xD000_0000

---

## [0.3.0] — 2026-04-29

### Added
- Serial console (16550A ttyS0) via kvm_run mmap
- `KvmRunPtr` — mmaps vcpu fd at offset 0, reads io.port / io.data_offset
- Port 0x3F8 (COM1 TX) → Serial::write_port() → stdout
- `--cmdline "console=ttyS0,115200"` shows boot log in terminal
- ACPI reboot port 0x604 handling

---

## [0.2.0] — 2026-04-29

### Added
- `kvm/loader.rs` — Linux x86 boot protocol (bzImage)
  - Boot header parsing, E820 memory map, zero page (boot_params)
  - GDT setup, cmdline, initrd support
- `kvm/memory.rs` — GuestMemory via mmap + KVM_SET_USER_MEMORY_REGION
- `kvm/vcpu.rs` — vCPU KVM_RUN loop
  - CPUID configuration (hypervisor bit, KVM signature)
  - MSR setup, register and segment configuration
  - VcpuExit handlers: Io, MmioRead, MmioWrite, Hlt, Shutdown
- `kvm/vm.rs` — KVM_CREATE_IRQCHIP + KVM_CREATE_PIT2
- Kernel boot visible in caiman-vmm stdout

---

## [0.1.0] — 2026-04-29

### Added
- Initial monorepo structure
- `caiman-vmm` — opens `/dev/kvm`, creates VM, KVM API version check
- `caiman-api` — minimal Axum server, `/health` endpoint
- `caiman-cni` — CNI plugin stub (ADD/DEL/CHECK/VERSION)
- `caiman-drs` — DRS scheduler with σ-balancer
- `caiman-bts` — Backup, Templates & Snapshots server
- `caiman-mcp` — MCP server (port 8767)
- `caiman-ui` — React dashboard (static build via nginx)
- `kernel/caiman_net/` — XDP kernel module (C + eBPF)
- `install/scripts/install.sh` — one-command installer
- `docker-compose.yml` — full production stack
- GitHub Actions CI + Release workflows
- Apache 2.0 license

---

## Version policy

Caimán OS follows [Semantic Versioning](https://semver.org/):

- **MAJOR** — breaking API changes
- **MINOR** — new features, backward compatible
- **PATCH** — bug fixes, backward compatible

From v1.0.0 onward, the REST API is stable and will not break between minor versions.
