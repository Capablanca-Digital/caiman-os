# Havana manual: the Caimanos console

This manual teaches how to use Havana, the Caimanos web console, one screen at a time. It is written for someone who administers or operates a cluster and has not seen the console before.

- Console version: 1.3.0 (shown in the menu of your account, at the foot of the sidebar).
- The screenshots were taken on a three-node lab cluster (`nodo-1`, `nodo-2`, `nodo-3`). The names, addresses and figures in them belong to that lab.
- The manual names each button and label as it appears on screen, in **bold**.
- Dates are shown in the language and format of the browser of whoever is looking. In these screenshots that is Italian.

> **Draft.** The parts marked *Screenshot pending* describe what the console does according to its code, but have not yet been walked through in the lab for this manual.

Also available in [Spanish](../es/README.md).

## Contents

1. [Signing in to Havana](#1-signing-in-to-havana)
2. [The screen at a glance](#2-the-screen-at-a-glance)
3. [Overview](#3-overview)
4. [Virtual machines](#4-virtual-machines)
5. [Nodes](#5-nodes)
6. [Networks](#6-networks)
7. [Firewall: rules between machines](#7-firewall-rules-between-machines)
8. [Storage: volumes, stores and SAN](#8-storage-volumes-stores-and-san)
9. [DRS: spreading machines across nodes](#9-drs-spreading-machines-across-nodes)
10. [Activity: what has happened](#10-activity-what-has-happened), [Alerts: what needs attention now](#alerts-what-needs-attention-now) and [Backups: copies of the machines kept apart](#backups-copies-of-the-machines-kept-apart)
11. [Topology: the cluster as a drawing](#11-topology-the-cluster-as-a-drawing)
12. [Import: bringing a machine in](#12-import-bringing-a-machine-in)
13. [Users and roles: who signs in and what they may do](#13-users-and-roles-who-signs-in-and-what-they-may-do)
14. [Several clusters in one console](#14-several-clusters-in-one-console)
15. [Audit and Logs: who did what, and what the nodes said](#15-audit-and-logs-who-did-what-and-what-the-nodes-said)
16. [What each role sees](#16-what-each-role-sees)
17. [The command line: caimanos](#17-the-command-line-caimanos)

---

## 1. Signing in to Havana

Havana opens in a browser at the address of any node, port 8765. If the cluster has an address of its own (see [Nodes](#5-nodes)), open the console there: it keeps answering when a node stops.

![Sign-in screen](../img/01-entrada.jpg)

Nobody gets in without an account. The sign-in screen asks for **Username** and **Password**; **Sign In** signs you in. The account can be:

- `admin`, the administrator the cluster was set up with;
- a user created in **Users and roles**;
- an account from a directory, a domain or the nodes themselves, if the administrator added that source (see [Sign-in sources](#sign-in-sources-other-places-where-the-password-is-checked)).

Five wrong passwords in a row make that name wait half a minute.

A session lasts one day. When it expires, the console returns to the sign-in screen with the notice "Your session ended. Sign in again."

To leave, press your name, at the foot of the sidebar, and **Sign out**.

### Light theme and night theme

The moon button (or the sun, depending on the active theme), on the right of the top bar, switches between the two themes, **Havana Light** and **Havana Dark**. The entry in the menu of your account does the same. The choice is remembered in that browser. Every screenshot in this manual uses the light theme; this is the night theme:

![Overview in the night theme](../img/01-tema-nocturno.jpg)

---

## 2. The screen at a glance

Every screen shares the same frame.

![Overview, with the parts of the screen](../img/03-overview.jpg)

**Sidebar (left).** From top to bottom:

- **The mark**, Caimanos Havana, and beside it the button that folds the sidebar down to a strip of icons. The browser remembers how you left it.
- **The cluster**: the name of the cluster you are in, with a green dot if it answers and its number of nodes. Pressing it opens the list of clusters this browser is connected to, and **Connect a cluster** to add another (see [chapter 14](#14-several-clusters-in-one-console)). If the cluster stops answering it says **Reconnecting**.
- **Overview**, the summary of the cluster.
- **Compute**: Virtual machines and Nodes, each with its count beside it, Networks, Firewall and Storage.
- **Operations**: DRS, Alerts (with the number of those waiting for someone), Backups, Activity, Logs, Topology and Import.
- **Access**: Users and roles, and Audit.
- **Your account**, at the foot: your name and your role. Pressing it opens a menu with **Users and roles**, the change of theme, **Sign out** and the console version.

**Top bar.** On the left, the cluster and group you are in and, below, the page title. On the right, the search box (**Search machines, nodes, networks**; the `/` key takes you to it from any page, and choosing a machine opens its panel), the time of the last reading (**Live**, or **Reconnecting** in red if the cluster does not answer) and the theme button.

**Notices.** The result of each action appears for a few seconds in a box at the bottom right.

**Narrow screens.** Below 900 pixels wide the sidebar hides and opens with the three-line button in the top bar.

### The same with caimanos

Almost everything Havana does can also be done with `caimanos`, the command line. Each chapter ends with a section like this one. How to log in and the common options are in [chapter 17](#17-the-command-line-caimanos).

```bash
caimanos ping            # whether the API answers, and its version
caimanos auth whoami     # which account you are using
```

---

## 3. Overview

This is the first screen after signing in. It refreshes by itself; the time of the last reading is at the top (**Live**).

![Overview](../img/03-overview.jpg)

- **Four cards**: CPU use with the threads and nodes of the cluster, memory used out of the total, virtual machines (running, and memory assigned) and nodes reporting. The CPU and memory cards draw how the figure has gone over the last hour.
- **Health**: a ring with the machines running out of the total, and four lines: whether the node's API answers, how many nodes report, how many machines are running and your level of access.
- **Resource usage**: a chart of CPU and memory of all the nodes together, from what each node keeps. At the top right you choose how far back to look: **1 h**, **1 d**, **7 d** or **30 d**. The line is the average of each stretch and the band above it reaches the peak; both are a percentage of the whole, and hovering shows the time, the average and the peak, with memory in GiB. A gap is a stretch with no reading: no line is drawn across it. Points for which not every node had a reading are left out and counted underneath, so that no fall is drawn that did not happen. If a node does not answer, a notice names it: what it used is on its own disk and is missing from the chart until it is back.
- **Node card**: CPU, memory and disk of the node the console is connected to, how long it has been up, the machines it runs and network traffic.

The usage figures are what each node measures: the CPU its processes spend and the memory it has handed out. A machine's memory is what the node has given it so far, not what its own system says it uses inside.
- **Virtual machines**: the list of machines with their state, vCPUs, memory, address and node. **New VM** goes to create one.
- **Recent activity**: the latest events. **See all** opens [Activity](#10-activity-what-has-happened).

Further down, two informative lists: what a cluster gives you (high availability, live moves, DRS) and what is not built yet.

### Overview with caimanos

No single command gathers the summary; these give the same figures separately.

```bash
caimanos vm list
caimanos node list
caimanos cluster status
caimanos volume space
```

---

## 4. Virtual machines

![List of machines](../img/04-maquinas-lista.jpg)

At the top, four cards: number of machines (running and stopped), CPU in use with the vCPUs assigned and the threads there are, memory in use out of the cluster's and the memory assigned, and how many machines each node runs.

Below, a filter by name or address, three state filters (**All**, **Running**, **Stopped**), a list to see only the machines of one node, the **Columns** button and the **New VM** button.

The table gives, for each machine: name, state, node, vCPUs, the CPU it is spending now, the memory it has been handed out of what is assigned, and address. **Columns** shows or hides columns; how it boots and how long it has been up are hidden to begin with. Pressing a header sorts by that column, and again, the other way round. The browser remembers the columns and the order.

On the right of each row there are two buttons: the power one (it shuts the machine down in an orderly way if it is running, or starts it if it is stopped) and the console one, which opens the panel on the Console tab.

The boxes on the left pick several machines at once; with any ticked, a bar appears with **Start**, **Shut down** and **Restart** for all those picked.

**States a machine can show:** Running, Starting, Stopped, Paused, Suspended (saved to disk), Recovering (the cluster is recovering it), Error and Unknown (the cluster knows nothing of it right now).

### Creating a machine

Press **New VM**.

![The New virtual machine form](../img/04-maquina-nueva.jpg)

| Field | What it is |
|---|---|
| **Name** | The machine's name. Letters, digits, hyphens, underscores and dots. |
| **Node** | The node it is created on. By default, the node you signed in to. |
| **Network** | The machines' own network (`default`), behind NAT, an internal network with a name, or one of the site's networks (see [Networks](#6-networks)). On an internal network with a name the address can be left empty: it takes the first of its range that is free. |
| **Size** | Small, Medium or Large fill in vCPUs and memory; you can also type them in **vCPU** and **Memory, MiB**. |
| **Boot from** | **Its own disk (UEFI)**: it boots from its disk, cloned from an image. **Caimanos kernel**: it boots with the kernel Caimanos provides. |
| **Image** | A file from the image store. It is cloned for this machine and booted unmodified. |
| **Disk kept on** | Where the disk lives. On a store, any node can run the machine: it can be moved, and it is started on another node if its own is lost. On a node's disk, the machine is tied to that node. |
| **Disk** | virtio (the fastest) or NVMe. |
| **Network card** | virtio (the fastest) or e1000. |

| **Network mode** | **NAT**, **Bridge** or **None**. |
| **SSH public key for root** | Optional. A public key to log in as `root` over SSH. |
| **Root password** | Optional. The password of `root` inside the machine. |

The form is in two columns: on the left who the machine is and how much it has, on the right what it boots from and how to get into it. NVMe and e1000 are for guests without virtio drivers, such as machines imported from another hypervisor.

The public key and the `root` password are handed to the guest by cloud-init, together with its name and its address.

Press **Create virtual machine**. The button says **Creating** while the image is cloned; in the lab it took a few seconds. When it finishes, the machine appears first in the list, already running, with its panel open and the notice "created" at the bottom right. If you chose no node, the cluster puts it on the one with most room.

![A machine just created](../img/04-maquina-creada.jpg)

If the machine cannot boot with what was chosen (for example, the image is missing on that node), the console refuses it and says why.

### The detail of a machine

Pressing a row opens a panel on the right. The left edge of the panel can be dragged to make it wider or narrower, and the browser remembers it.

![Detail of a machine](../img/04-maquina-detalle.jpg)

At the top, the name, the identifier, the node and the state. Below, three buttons, **Console**, the one for the most usual action (**Shut down** if it is running, **Start** if it is stopped) and **Move**, and the **⋯** button, which opens the menu with every action. Then, seven tabs:

- **Summary**: CPU and memory right now, with their drawing; **What it used**, the chart of what the machine used over the last hour, day, 7 days or 30 days (the line is the average, the band reaches the peak and a gap is a while stopped or with no reading; if it ran on several nodes, because it was moved, it is shown as one series and the line underneath says which; memory is what the node has given it, not what is in use inside it, and is drawn up to 100 % while the box at the cursor gives the exact figure); and the facts of the machine in four sections: **Info** (state, vCPUs, memory, how long it has been up), **Network** (address, MAC, network and card; the button beside copies the address or the MAC), **Placement** (node and where the disk lives) and **System** (boot, kind of disk, dates of creation and of start, identifier).
- **Console**: the machine's console: its serial port and, if it has a screen, its screen.
- **Disks**: the boot disk and the attached volumes, with **Add a disk**.
- **Network**: its network cards, with **Add a card** (see [The network cards of a machine](#the-network-cards-of-a-machine)).
- **Snapshots**: its snapshots (see [The snapshots of a machine](#the-snapshots-of-a-machine)).
- **Firewall**: its groups and what the rules allow it (see [chapter 7](#7-firewall-the-rules-between-machines)).
- **History**: what has happened to it.

![Serial console](../img/04-maquina-consola.jpg)

**Console** shows what the machine writes to its serial port. To send it a line, type it below and press **Send** or Enter. Someone with the read-only role does not see consoles.

**The machine's screen.** A machine made with a screen (`caimanos vm create --display`, or `caimanos vm set NAME --display on` while it is stopped) shows two buttons in **Console**, **Screen** and **Serial port**. **Screen** is what its system draws, as it draws it: it is how a Windows is used, which says next to nothing on its serial port.

![The screen of a machine with Windows](../img/04-maquina-pantalla.jpg)

- At the top it says **Live** and the size of the screen. **Screen off** means the system has not started drawing yet, or has stopped.
- To use the keyboard and the mouse, click the screen: from then on they are the machine's, and the foot says so. **Escape** gives them back. It is so because the machine's mouse only knows how far it moved, not where the pointer is.
- The keys your browser or your desktop keep for themselves have a button each: **Ctrl+Alt+Del**, **Win**, **Esc** and **Alt+Tab**.
- **Large** takes the screen to the whole window; **Back to the panel** brings it back.
- The machine reads keys, not letters: it types with the keyboard layout its own system is set to, not with yours.
- If it says the monitor is from before this, stop the machine and start it once.
- What is typed is not kept. **Audit** has who opened the screen of which machine, as with the serial console.

### The actions menu

It opens with the **⋯** button of the panel.

![The actions menu](../img/04-maquina-acciones.jpg)

An action that cannot be done now stays in the list, greyed out, and says why (for example, "It is already on" or "Stop it first").

**Power**

| Action | What it does |
|---|---|
| **Start** | Starts it. If it was suspended, it is called **Start from where it was** and goes on from that moment. |
| **Shut down** | Asks its system to shut down. |
| **Restart** | Shuts it down and starts it again. |
| **Force stop** | Stops it at once, like pulling the plug. Asks for confirmation. |
| **Reset** | Stops it at once and starts it again. Asks for confirmation. |

**Hold**

| Action | What it does |
|---|---|
| **Pause** / **Continue** | Holds it in memory where it is, and lets it go on. |
| **Suspend to disk** | Saves its state and frees its memory. |

**Move and copy**

| Action | What it does |
|---|---|
| **Move to another node** | Running, it keeps working while it is moved. Stopped, it arrives stopped and is started there. |
| **Clone** | A new machine with a copy of its disks. The machine must be stopped, unless it is cloned from one of its snapshots. |
| **Take a snapshot** | Keeps the machine as it is now, to go back to that moment. See [Snapshots of a machine](#snapshots-of-a-machine). |

**Changes**

| Action | What it does |
|---|---|
| **Edit** | Name, processors, memory, network card and kind of disk. The machine must be stopped. |
| **Change where it may be** | Which nodes it may be on and which machines it must be kept apart from. Only in a cluster. |
| **Delete** | Deletes the machine and the disks created with it. Asks for confirmation. |

With the machine stopped the menu changes: what needs it running is greyed out ("Only while it is running") and **Clone** and **Edit** become available.

![The actions menu of a stopped machine](../img/04-maquina-acciones-apagada.jpg)

### Moving a machine to another node

The **Move** button of the panel, or **⋯**, **Move to another node**. Choose the destination node and press **Move**; **Leave it here** closes without moving.

![Moving a machine](../img/04-maquina-mover.jpg)

A running machine keeps working while its memory is copied to the other node and stops only for a moment at the end. Its address and its open connections go with it, and its disk stays on the shared store. If the other node cannot take it, it stays on its own. **How it is moved** unfolds the options of the move.

In the lab, moving a freshly started 1 GiB machine took 2.4 seconds and kept it stopped for 18 milliseconds. This was measured in a nested lab, taken from the machine's own history; it is not a figure to expect elsewhere.

### The disks and history of a machine

The disks are on the **Disks** tab, and what has happened to the machine on **History**.

![The Disks tab of a machine](../img/04-maquina-discos-historia.jpg)

- **Disks**: the boot disk (deleted with the machine) and the attached volumes. **Add a disk** attaches another and **Detach** detaches it; both need the machine stopped. A volume created on its own is kept when the machine is deleted.
- **History**: the events of that machine, the same as in [Activity](#10-activity-what-has-happened): when it was created and on which node, moves, shutdowns, volumes attached.

#### Adding a disk

With the machine stopped, press **Add a disk**.

![Adding a disk to a machine](../img/04-maquina-disco-nuevo.jpg)

- **A new disk**: an empty disk of the size you give in **Size, GiB**. It is kept beside the machine's own disk and deleted with it.
- **A volume there is**: attaches a volume that already exists in Storage.

Press **Add**. The disk appears in the list with two buttons: **Detach and keep** detaches it and leaves it as a volume in Storage; **Delete** deletes it with whatever it holds, after asking for confirmation.

![A disk just added](../img/04-maquina-disco-creado.jpg)

### The network cards of a machine

A machine can be on several networks at once: it has up to eight cards. They are in the **Network** tab.

![The Network tab of a machine with three cards](../img/04-maquina-tarjetas.jpg)

- **First card** is the card it always had, on the machines' own network, on an internal network with a name or on a network of the site. The gateway and the name servers come through it. Its network or address is changed with **Edit**, not here, and it cannot be taken away.
- **Card 1**, **Card 2**… are the cards beside it. Each goes on a [network of the site or an internal network with a name](#6-networks), and a machine has one card on each network. They bring their address and nothing else: the way out stays the first card's, so that the machine does not end with two gateways.

Each card shows its network, with its VLAN if it has one, its address (or **From that network's DHCP** when none was fixed) and its MAC. If a card's network does not reach the node the machine is on, the card says so in red (see [When a network does not reach a node](#when-a-network-does-not-reach-a-node)).

#### Adding a card

With the machine stopped, press **Add a card**.

![Adding a network card to a machine](../img/04-maquina-tarjeta-nueva.jpg)

- **Network**: a network of the site or an internal network with a name on which the machine has no card yet. The list says the kind of each.
- **Address**: an address of that network's range. On a network of the site, empty makes the machine ask that network's DHCP; Caimanos gives out no addresses on the networks of the site, so if that network has no DHCP, fix the address. On an internal network with a name, empty gives it the first address of the range that is free.

![Adding a card on an internal network with no way out](../img/04-maquina-tarjeta-interna.jpg)

Press **Add**. If the address is not of that network or belongs to another machine, the node says so and nothing is added. The machine's system takes the card at its next start, from its seed (cloud-init); a system that reads no seed sees the card and has to be set up from inside.

**Take away** removes a card beside the first, after asking; its address is free again. The others keep their number and their place in the machine, so inside they do not change name.

The **Add a card** button is off, and says why on hover, when the machine is running or suspended, when it starts from the Caimanos kernel (those machines have one card), when it has eight already or when no network is left.

A machine with several cards is only created, moved or recovered on a node that **all** of its networks reach; a move refused names the card and the network. The rules of the [Firewall](#7-firewall-rules-between-machines) hold for each of its cards. Not yet possible: a card beside the first on the `default` network, sending a machine with several cards to another cluster (take them away first), and a clone is made with the first card only.

With `caimanos`: `caimanos vm nic list|add|remove`, and `caimanos vm create` with `--network` repeated to create it with several.

#### What a card carries

With the machine running, each card says what it carries now: **In** what goes into the machine, **Out** what comes out of it, in Mbit/s, and **Dropped** the frames dropped (in red if there are any). The node counts every five seconds and the tab refreshes by itself.

![A card with its traffic, its limit and its mirror](../img/04-tarjeta-trafico.jpg)

Under each card an administrator has three buttons: **Limit**, **Capture** and **Mirror**.

#### Holding a card to a speed

**Limit** holds the card to a speed, the first one included, separately into the machine and out of it.

![Setting a limit on a card](../img/04-tarjeta-limite.jpg)

Write the speed in bits per second: `500K`, `200M`, `1G`. An empty field is no limit, and with both empty the card goes as fast as it can again. It takes effect at once, with the machine running or stopped, and goes with the machine to whatever node runs it. What goes over the limit waits a moment and then is dropped: it shows in **Dropped**. The card says **Held to…** while it has one.

#### Capturing what a card carries

**Capture** keeps in a file for Wireshark everything the card carries, both ways. Only with the machine running.

- **For how long, in seconds**: up to 300.
- **At most, in megabytes**: 100 unless you say otherwise. It ends at whichever comes first.
- **Only to or from this address** and **Only this TCP or UDP port**: to keep only a part.

Press **Start capturing**. While it lasts the count of frames is shown, and **Stop now** ends it.

![A capture running](../img/04-tarjeta-capturando.jpg)

When it ends, **Download the file** brings the file (`machine-nicN.pcap`). The node keeps it for an hour; opening **Capture** again within the hour finds it there.

![A capture that ended, with its file](../img/04-tarjeta-captura-acabada.jpg)

A capture shows what the machine says to others: only an administrator makes one, and who asked is noted in the cluster's events. A card has one capture at a time. If the machine is moved meanwhile, the capture ends on the node it left and its file does not come along.

#### Copying a card to another machine (mirror)

**Mirror** copies everything a card carries, both ways, to a card of another machine: an analyzer or an intrusion detector.

![Copying a card to another machine](../img/04-tarjeta-espejo.jpg)

- **Copy it to the machine**: the list has only the machines running on the same node, because the node makes the copy.
- **To its card number**: 0 is its first card. Better a card that machine uses for nothing else.

Press **Start copying**. The card says **Copied to…** while it lasts. If the receiving machine is shut down it says **To be copied to…** with the reason, and comes back by itself when that machine starts. While a mirror is set, neither machine is moved to another node. To take it away, press **Mirror** again and **Stop copying**. Administrators only; noted in the events.

#### A trunk: several networks through one card

A router, a firewall or a machine that hosts others may need more networks than cards. In **Add a card**, choose **A trunk: several networks**: one card that carries several networks of the site at once, each with its VLAN tag.

![Giving a machine a trunk](../img/04-tarjeta-tronco-nuevo.jpg)

- **Networks it carries with their VLAN tags**: tick the networks. Only networks of the site that have a VLAN are listed.
- **One network more, without a tag**: at most one network more whose frames go untagged. With **None**, what the machine sends without a tag goes nowhere.

Press **Add the trunk**. What differs from an ordinary card:

- The machine is set up from inside, with an interface for each VLAN. Caimanos gives a trunk no address.
- **The machines' firewall does not look into a trunk.** Filtering there is the machine's own work.
- The machine only starts on, and moves to, nodes that carry every one of those networks.
- A trunk is not changed: take it away with **Take away** and give another with the new list.

![A machine with a trunk](../img/04-tarjeta-tronco.jpg)

With `caimanos`: `caimanos vm nic set` (limit), `caimanos vm nic capture`, `caimanos vm nic mirror` and `caimanos vm nic add --trunk`.

### Snapshots of a machine

A snapshot keeps the machine as it is at a moment: every disk of it, its processors and its memory size. It is for going back to that moment, before an upgrade for example. They are on the **Snapshots** tab of the panel. A machine can have up to 32.

![The Snapshots tab with no snapshot](../img/04-instantaneas-vacia.jpg)

#### Taking a snapshot

Press **Take a snapshot** on the tab, or **⋯**, **Take a snapshot**: both open the same form.

![Take a snapshot in the actions menu](../img/04-instantaneas-menu.jpg)

- **Name**: the name you will know it by. It cannot be repeated on the same machine.
- **Description, if any**: a free line.
- **With its memory**: only shown while the machine is running. It keeps what the machine has in memory too.

![The form to take a snapshot of a running machine](../img/04-instantanea-tomar.jpg)

What happens depends on the state of the machine and on where its disk is:

| The machine is | What is kept | What you notice |
|---|---|---|
| Stopped | Its disks as they are. | Where the store can share blocks it is immediate. Where it cannot, each disk is copied whole and you have to wait; the console waits with you. |
| Running, without **With its memory** | Its disks as a power cut at that instant would leave them. | It stops for a fraction of a second and goes on. |
| Running, with **With its memory** | Its disks and its memory. | It stops while its memory is written (seconds, more with more memory) and goes on. |

A running machine can be taken only where its store can share blocks (XFS with reflink or btrfs, also over NFS 4.2). Where it cannot, the node refuses before touching the machine and the form shows its explanation: shut it down and take it then. A running machine with an NVMe disk or an e1000 card is not taken either, nor any machine whose disk is in a store on a LUN or on a device.

When it ends, the snapshot is in the list and a notice says how long the machine was stopped.

![A snapshot just taken with the machine running](../img/04-instantanea-tomada.jpg)

In the lab, with a machine of 1 GiB and a 3 GiB disk in an XFS store served over NFS, the snapshot without memory kept it stopped for 48 milliseconds and the one that keeps memory for 3.9 seconds. These were measured in a nested lab with the machine just started: with its memory full, the second took about 10 seconds.

![The form with With its memory ticked](../img/04-instantanea-tomar-memoria.jpg)

#### The list

![The list of snapshots of a machine](../img/04-instantaneas-lista.jpg)

Each snapshot says when it was taken and who asked for it, what it holds (**Disks** or **Disks and memory**, and **taken while running** if the machine was on), how large its disks are and whether it shares blocks with them (**sharing blocks with the disks**: it takes only what changes since) or is a whole copy (**a whole copy**).

A store on a LUN has no files and no blocks to share: a snapshot there is a whole copy of each disk, kept on the same store, and it is taken only with the machine stopped. Taking it and going back to it take as long as copying the disks does, and going back needs room on the store for one more copy while it lasts. A machine that has disks on a LUN and disks that are files at once is not taken, and a clone is not made from these snapshots.

#### Going back to a snapshot

**Revert** needs the machine stopped; while it runs the button is grey ("Stop it first"). It asks first, because what the disks hold now is lost. The snapshot stays and can be gone back to again.

If the snapshot holds memory, you choose how to go back:

- **Go on from that moment**: the machine is left suspended as it was then, and starting it goes on from there, with its programs open.
- **Its disks only**: the memory is left out. The machine starts afresh from those disks, as after a power cut.

![Going back to a snapshot that holds memory](../img/04-instantanea-volver.jpg)

After going back with memory the machine shows **Suspended** and the power button is called **Start from where it was**.

![A machine suspended at the moment of the snapshot](../img/04-instantanea-suspendida.jpg)

Going back also restores the processors and memory size the machine had then. A suspended machine can go back to a snapshot: it loses what it had in memory when it was suspended, and the confirmation says so.

#### Cloning from a snapshot

**Clone**, in the snapshot's row, or **⋯**, **Clone** and choosing it in **From**. The new machine is made of the disks the snapshot holds, with the processors and memory size of then. The original machine is not touched and may go on running: that is how to get a copy of a machine without stopping it.

![Cloning from a snapshot with the machine running](../img/04-instantanea-clonar.jpg)

While the machine is running or suspended, cloning it "as it is now" is grey and only a snapshot can be chosen. The memory a snapshot holds is not used: the clone is another machine on the network, with another address, and starts afresh.

![A clone made from a snapshot](../img/04-instantanea-clon-hecho.jpg)

In the lab, cloning from a snapshot a machine with three disks (6, 1 and 1 GiB) took 2.6 seconds in an XFS store over NFS, sharing blocks, and 17.8 seconds for one with two disks in an ext4 store, as whole copies. These were measured in a nested lab.

#### Deleting a snapshot

**Delete**, in its row. The machine is not touched; what is lost is the way back to that moment.

![Confirmation of deleting a snapshot](../img/04-instantanea-borrar.jpg)

### Editing a machine

With the machine stopped, **⋯**, **Edit**.

![Editing a machine](../img/04-maquina-editar.jpg)

You can change the name, the vCPUs, the memory, the network card, the kind of disk, the network and the address. **Save** saves; the changes apply from the next start.

### Where a machine may be

**⋯**, **Change where it may be**.

![Placement rules](../img/04-maquina-colocacion.jpg)

- Nodes it may be on: tick the nodes it may be on. With none ticked, it may be on any.
- **Group kept on different nodes**: machines with the same group name are kept on different nodes, for example two replicas of one service.

Saving moves nothing: the rules count the next time the machine is placed or moved.

### Cloning a machine

With the machine stopped, **⋯**, **Clone**. Give the copy a name and press **Clone**. If the machine has snapshots, the form also shows **From**, to clone from one of them: see [Cloning from a snapshot](#cloning-from-a-snapshot).

![Cloning a machine](../img/04-maquina-clonar.jpg)

Every disk of it is copied, on the same node and the same store. The copy starts when it is ready, with an address of its own. Where the store cannot share blocks, large disks take a while.

![A clone finished and running](../img/04-maquina-clon-hecho.jpg)

In the lab, the clone of a machine with a 3 GiB disk was running about 20 seconds later.

The clone's other disks are its own and are deleted with it, even where the original's was a volume created on its own; that volume is not touched. A machine that has a device of the node as a disk is not cloned, nor one that starts from a store on a LUN and has more than one disk.

### Deleting a machine

**⋯**, **Delete**.

![Confirmation of deleting a machine](../img/04-maquina-borrar.jpg)

It cannot be undone. The machine's disks are deleted with it, except volumes created on their own: those are detached and stay in Storage. The confirmation names them. Its snapshots are deleted with it, and the confirmation says how many there are. **Keep it** closes without deleting.

![Confirmation of deleting a machine that has a snapshot](../img/04-maquina-borrar-instantaneas.jpg)

### Machines with caimanos

A machine is named by its id or by its name. If two machines have the same name, use the id.

```bash
caimanos vm list
caimanos vm show manual-vm-1
caimanos image list                      # the images a machine can be made from

# Create: 1 processor, 1 GiB, UEFI boot from the image, disk on the store called shared
caimanos vm create manual-vm-1 --cpus 1 --memory 1G \
    --image debian-12.img --firmware --storage shared --ssh-key ~/.ssh/id_ed25519.pub

# Power
caimanos vm start manual-vm-1
caimanos vm stop manual-vm-1             # asks the system to shut down
caimanos vm reboot manual-vm-1
caimanos vm reset manual-vm-1            # like the reset button
caimanos vm pause manual-vm-1
caimanos vm continue manual-vm-1
caimanos vm suspend manual-vm-1          # saves to disk; start goes on from there
caimanos vm kill manual-vm-1             # like pulling the plug

# Move to another node without stopping it
caimanos vm move manual-vm-1 --to nodo-2

# Disks, history and what it writes to its console
caimanos vm disk list manual-vm-1
caimanos vm disk add manual-vm-1 --size 10G
caimanos vm history manual-vm-1
caimanos vm log manual-vm-1 -n 50

# Edit (stopped): processors, memory, name
caimanos vm set manual-vm-1 --cpus 2 --memory 2G
caimanos vm set manual-vm-1 --name manual-vm-2

# Where it may be (also works while it runs)
caimanos vm set manual-vm-1 --nodes nodo-1,nodo-2
caimanos vm set manual-vm-1 --apart web

# Snapshots: take (with --memory, its memory too), list, go back and delete
caimanos vm snapshot take manual-vm-1 --name before-the-upgrade
caimanos vm snapshot take manual-vm-1 --name as-it-runs --memory
caimanos vm snapshot list manual-vm-1
caimanos vm snapshot revert manual-vm-1 before-the-upgrade
caimanos vm snapshot revert manual-vm-1 as-it-runs --disks-only
caimanos vm snapshot delete manual-vm-1 before-the-upgrade

# Clone (stopped, or from a snapshot even while it runs) and delete
caimanos vm clone manual-vm-1 --name manual-vm-copia
caimanos vm clone manual-vm-1 --name manual-vm-copia-2 --snapshot before-the-upgrade
caimanos vm delete manual-vm-1
```

The machine's interactive console exists only in Havana. `vm log` shows what the machine has written to its console, without being able to type into it.

---

## 5. Nodes

![Nodes](../img/05-nodos.jpg)

The top says how many members the cluster has and which one leads it (**led by**). Four cards give the nodes reporting, the CPU and the memory in use across the cluster and the machines there are. Below, the cluster address and which node holds it now, and how the members talk to each other.

The table gives, for each node: name and address, state, its relation to the shared store (**Writing** when it is using it normally), role (**Leader** or **Member**), CPU and memory in use with their bar, the machines it runs, how long it has been up and the **Empty** button. Pressing a header with arrows sorts the table by that column; the same holds in the tables of Networks, Firewall, Storage, DRS and Users.

### The detail of a node

Press the name of a node.

![Detail of a node](../img/05-nodo-detalle.jpg)

It shows its state, role, address, member identifier, processor and memory use, how much memory and how many processors have been given to its machines and how much may be given (those limits are set in [DRS](#9-drs-spreading-machines-across-nodes)), whether it accepts new machines, and the list of its machines with where each one's disk lives.

Under the facts, **What it used** draws that node's CPU and memory with the same **1 h**, **1 d**, **7 d** and **30 d** picker as the Overview page. Each node keeps thirty days of its own; if the node was off, that stretch stays empty.

Machines whose disk is on the node itself stay on it when it is emptied, and are not started on another node if this one is lost.

### A node's network

In the node's detail, **Its network** shows what the node itself says of its network: each card, the bond and the bridge, with their state (**Up** with the speed, **No cable**, **Down**), the size of the frames, what each is inside and which address it holds. The sentence on top sums it up: which bridge the machines go out through, over which card or bond, and what the node's way out is. A node with a single card under the bridge says so plainly: if that card or its cable fails, the node is cut off.

![A node's network, with a bond under the bridge](../img/05-nodo-red.jpg)

The administrator has up to three buttons below, depending on what the node has:

- **Make the bridge**, on a node that was installed without one.
- **Add a second card**, when the bridge goes out by a single card and another one is free (in no bridge and with no address). The two end up in a bond under the bridge. **One works, the other waits** asks nothing of the switch; **LACP** needs the switch to have the two ports set as one LACP group.
- **Change the size of the frames**, from 1500 to 9216 bytes, on the bridge and on what it goes out by.

On pressing one, the node works out the plan and the console shows it whole before anything is touched: what it will do, which address and way out it keeps, the orders one by one and the file as it will be left.

![The plan for the bridge, with its orders](../img/05-nodo-red-plan.jpg)

![Adding a second card](../img/05-nodo-red-segunda.jpg)

**Make it** does it. The node's network stops for a moment. Then the node has 60 seconds to hear the majority of the cluster over the network as it now is: if it does, the change is kept by itself and written for the next start; if it does not, the node undoes it by itself and is left as it was. Nobody has to be watching. A node that is not part of a cluster has nobody to hear: the console shows the countdown with **Keep it** and **Undo it now**, and if nothing is pressed the change is undone.

![A node alone waits to be told to keep it](../img/05-nodo-red-espera.jpg)

The last change stays in sight with what became of it: kept, undone (with the reason) or could not be made.

Three things worth knowing:

- One node is changed at a time, and only with every member answering. Otherwise the node refuses and says why.
- Caimanos only changes the network of nodes that have it as its installer leaves it. On a node set up another way (with netplan, for instance) the plan says why not and nothing is touched.
- That the node still hears the cluster after raising the size of the frames does not prove the switches carry big frames. That is asked afterwards, network by network, with **Ask now** in [Networks](#6-networks).

The same is done from the command line with `caimanos node network`, `caimanos node bridge`, `caimanos node bond` and `caimanos node mtu`.

### Emptying a node for maintenance

Press **Empty** in the node's row.

![Confirmation of emptying a node](../img/05-nodo-vaciar.jpg)

On confirming with **Empty it**, the node's machines that live on a shared store move to the other nodes, one after another and without stopping. Those with their disk on that node stay where they are. Nothing new is put on the node until you put it back in service. **Leave it** closes without doing anything.

With the node empty, the actions appear to put it back in service, restart it (**Restart**) or switch it off (**Switch off**). A node that is off cannot be switched on from Havana: it has to be switched on at the machine itself. A member that does not answer and is lost for good is taken out of the cluster with **Remove**; to come back it would have to join again as a new node.

While it is being emptied, the node's state says how many machines have moved so far, and **Stop emptying** moves nothing more after the one under way.

![A node being emptied](../img/05-nodo-vaciando.jpg)

When it finishes, the state becomes **Emptied** and the row offers **Put back in service**, **Restart** and **Switch off**. Below the table, the machines that stayed on the node are named, with the reason.

![An emptied node, with its actions](../img/05-nodo-vaciado.jpg)

In the lab, emptying a node with two machines on the shared store took about 25 seconds; the third, with its disk on the node, stayed.

**Restart** and **Switch off** ask for confirmation and say which machines will be shut down first. Each is asked to shut down and given two minutes; one that has not by then is ended.

![Confirmation of restarting a node](../img/05-nodo-reiniciar.jpg)

**Put back in service** puts the node back in service. The machines that left do not come back by themselves: bring them back by moving them one by one, or DRS spreads them if it is in automatic.

### When a node goes silent

![Lower part of Nodes](../img/05-nodos-abajo.jpg)

**When a node goes silent** sets how long the cluster waits before giving a silent node's machines to another. It applies to every node. There are three profiles:

| Profile | A node without the store kills its machines after | A hung node is restarted after | A silent node's machines are taken after |
|---|---|---|---|
| **Patient** | 40 s | 60 s | 90 s |
| **Normal** | 20 s | 30 s | 45 s |
| **Fast** | 15 s | 20 s | 30 s |

**Patient** rides out a long stall of the shared store, at the price of machines coming back more slowly. **Fast** brings them back sooner, but needs a store that answers without stalls and an NFS server that gives up a dead node's locks in 20 seconds or less.

### Adding a node

A node with Caimanos installed joins with a token from this cluster. **Get a token** shows the token and the command to run on the new node, putting in place of `THAT-NODE` the address the other nodes reach it at.

### Cluster address

It is an address that one of the nodes always holds. Opening the console there avoids depending on one particular node. **Change** opens the form: **Set** saves the address typed, **Take it away** removes it and **Cancel** leaves it as it was. It must be an address of the nodes' network that no machine uses. The leader takes it within seconds.

![Changing the cluster address](../img/05-nodos-direccion.jpg)

### Administrator password

**Administrator password** changes the password of `admin`. There is one for the whole cluster. Changing it ends the administrator's other open sessions; yours goes on. Users have their own passwords in [Users and roles](#13-users-and-roles-who-signs-in-and-what-they-may-do).

**Change it** opens the form: the new password, 12 characters or more, is typed twice and saved with **Change the password**.

![Changing the administrator password](../img/05-nodos-clave-admin.jpg)

*No screenshot on purpose: the token for adding a node is a secret of the cluster and is not shown in the manual.*

### Nodes with caimanos

Commands that change nodes or the cluster need an administrator session.

```bash
caimanos node list
caimanos node show nodo-2
caimanos cluster status                  # who leads, who answers, whether there is a majority

# Empty for maintenance and put back in service
caimanos node drain nodo-2
caimanos node drain nodo-2 --status      # how it stands, changing nothing
caimanos node drain nodo-2 --stop
caimanos node resume nodo-2

# Only once the node is emptied
caimanos node restart nodo-2
caimanos node shutdown nodo-2

# Take a lost member out of the cluster, for good
caimanos node remove nodo-2

# Waiting times: patient, normal or fast
caimanos cluster timing show
caimanos cluster timing set normal

# Add a node: a token good once, for an hour
caimanos cluster token

# Cluster address
caimanos cluster address show
caimanos cluster address set 10.100.0.250
caimanos cluster address clear

# Administrator password (with the admin session)
caimanos auth passwd
```

---

## 6. Networks

![Networks](../img/06-redes-internas.jpg)

The cards at the top give how many site networks there are and how many are on a VLAN, how many internal networks with a name there are and how many have no way out, how many machines are on either, on how many nodes the `default` network is, and whether the site bridge is ready on the node the console is connected to.

There are two kinds of network, each in its own table:

- **Internal networks.** Caimanos carries them between the nodes, with nothing to set up on the site. The first is `default`, the machines' own: a machine is on it when no network is said, and it cannot be removed. The others are the ones you make, each with its name and its range. On all of them a machine keeps its address whichever node runs it, and the gateway is the same on every node. Between nodes they travel through a VXLAN tunnel, which is why their frames are of 1450 bytes; that tunnel goes in the clear unless it is encrypted (below, "Encrypting what goes between nodes"). The table gives the range, the gateway, the **Way out**, how many machines there are and which nodes can carry it; a node sets an internal network with a name up only while it has a machine of it.
- **The site's networks.** A machine on one of them is on your own network, with an address that is the same whichever node runs it. The table gives the name, the VLAN, the range, the gateway, how many machines are on it and which nodes carry it.

### Adding a network

In **Add a network** choose the kind first: **Of the site** or **Internal**.

For a network of the site, fill it in and press **Add the network**:

| Field | What it is |
|---|---|
| **Name** | The network's name. |
| **VLAN** | Optional. VLAN number. |
| **Range** | Range for fixed addresses, for example `10.0.20.0/24`. |
| **Gateway** | Optional. The gateway. |

The new network appears in the table and every node carries it:

![A network just added](../img/06-red-creada.jpg)

#### An internal network with a name

Choose **Internal**:

![Making an internal network](../img/06-red-interna-nueva.jpg)

| Field | What it is |
|---|---|
| **Name** | The network's name. |
| **Range** | Optional. A private range, from /16 to /28, for example `10.130.0.0/20`. Empty, Caimanos picks a free one. |
| **No way out** | Ticked, the network's machines reach each other and nothing else: not the outside, not the node, not other networks. |

Press **Make the internal network**. If the range runs into that of another network, the `default` network or the nodes' network, the node says so and nothing is made.

Nothing passes between two internal networks, nor between one of them and `default`: each network is apart from the others, and that cannot be changed yet. A network without **No way out** reaches the outside through the node each machine is on, behind NAT, as `default` does. The rules of the [Firewall](#7-firewall-rules-between-machines) hold just the same for the machines of these networks.

To put a machine on one, choose it in **Network** when creating it, or with **Edit** while it is stopped; it can also have a card beside the first on it (see [The network cards of a machine](#the-network-cards-of-a-machine)). A machine on an internal network with a name cannot be sent to another cluster.

#### Removing a network

**Remove** removes a network, of the site or internal. It is disabled while the network has machines. Careful: it removes the network at once, without asking for confirmation.

### Encrypting what goes between nodes

What the machines of an internal network say to each other from one node to another crosses the cluster's network as they sent it: anyone who can listen on that network can read it. The **Between the nodes** panel, under the internal networks, says how it stands and lets you change it.

![Between the nodes: the question before encrypting](../img/06-cifrado-pregunta.jpg)

**Encrypt it…** (administrators only) first shows what it means and, with **Encrypt**, turns it on for the whole cluster and for every internal network at once, `default` included. The nodes change one by one, in seconds, and the machines keep talking meanwhile: they change neither address nor frame size, and nothing has to be touched inside them. **Leave it** closes the question and changes nothing.

![Between the nodes: encrypted](../img/06-cifrado-puesto.jpg)

The label goes from **Not encrypted** to **Changing** and to **Encrypted** once every node encrypts to every other. The table gives it node by node: what it sends (**In the clear**, **Changing**, **Encrypted**, **Cannot encrypt**) and to how many of the others it encrypts. **Stop encrypting…** turns it off the same way, also with no cut.

What is worth knowing first:

- **It costs speed and processor.** The encryption is WireGuard, between the nodes, on UDP port 51820, which has to be open between them. Where it was measured, an encrypted tunnel carried a little under half of what it carries in the clear.
- **Every node has to be able to.** If one lacks the `wg` tool (package `wireguard-tools`) or the kernel module, the button is disabled and the panel says which node and why.
- **A node added later that cannot** is kept out of the internal networks while encryption is on: the others close the tunnels with it rather than talk to it in the clear.
- **It encrypts what goes between nodes, no more.** What a machine sends to the site or the internet leaves as always, and the site's networks do not pass through here.

With `caimanos`: `caimanos cluster encryption` shows it, and `caimanos cluster encryption on` and `off` change it.

### When a network does not reach a node

That a node has the bridge does not say that the switch it hangs from carries a VLAN to it. So the nodes ask each other: every minute each one sends a frame of its own on the network and the others answer. The column **Nodes it reaches** says which nodes each network truly reaches.

![A network that does not reach a node](../img/06-red-no-llega.jpg)

- **Does not reach** *node*: that node hears none of the other nodes of the network, and they hear each other. A red notice shows at the top, and Caimanos creates, moves and recovers no machine of that network on that node until it hears them again. Most often the switch port does not carry the VLAN.
- **Only small frames come back to** *node*: it is reached, but whole frames do not come back. Something on the way takes smaller frames than the node's port. Machines are still placed there.
- **Not set up for it**: the node has no bridge, or one that does not tell VLANs apart.

Where no node hears any other, nothing is said and nothing is held back: some sites keep the nodes from seeing each other on purpose.

The administrator has **Ask now** on each network of the site: the node the console is connected to asks at that moment, and the row says who answered, nodes of other clusters on the same network too.

![Ask now: who answered on each network](../img/06-red-preguntar.jpg)

What this checks is that frames pass between the nodes. It does not check that the gateway answers.

### Networks with caimanos

```bash
caimanos network list
caimanos network create manual-red --vlan 99 --cidr 10.99.0.0/24 --gateway 10.99.0.1
caimanos network create pruebas --internal               # internal network, range picked by Caimanos
caimanos network create caja --internal --cidr 10.120.0.0/28 --no-way-out
caimanos network delete manual-red       # refused while machines are on it
caimanos network check v20               # asks now who answers on that network
```

---

## 7. Firewall: rules between machines

![Firewall: every rule in one table](../img/07-firewall.jpg)

This is where you decide what may reach each machine and, if you want, what it may open. The cards at the top give how many rules there are (in and out), how many groups and how many limit what goes out, how many machines are filtered and how many nodes have the rules loaded. It is done with **groups** and **rules**:

- A group is a name for some machines.
- A rule says **where** something comes from, **where** it goes and **which service** it is. It only lets something through: there are no rules that refuse, so their order does not matter.
- A machine in no group **is not filtered**: everything reaches it, as before.
- A machine in a group takes only what the rules to its groups let in, and the answers to what it asked for itself.
- What a machine opens is not restricted, unless one of its groups **limits what goes out** (below).

The page has two tabs. **Rules** is the table of every rule, one line each: From, To and Service, with its note under the service if it has one. **Groups** is the list of groups with their machines.

Only an administrator changes groups, rules and machines. An operator and a read-only user see the page with no buttons.

With no group the page says so, and shows below what each node reports:

![Firewall with no groups](../img/07-firewall-vacio.jpg)

### Adding a group

**Add a group** (top right while there is none, and afterwards on the Groups tab) asks for a name (lowercase letters, digits and hyphens) and, if you want, a description.

![Adding a group](../img/07-firewall-grupo-nuevo.jpg)

A group just made has no rules and no machines, and changes nothing until you give it some.

### Adding a rule

**Add a rule**, top right on the Rules tab, is the one place where a rule is added, whether it lets something in or out. The same button is on each group of the Groups tab, and opens the dialog with that group already chosen.

![Adding a rule](../img/07-firewall-regla.jpg)

| Field | What it is |
|---|---|
| **From** | Where it comes from: **A group** (the machines of a group), **A range of addresses** (for example `10.20.0.0/24`, or of IPv6 such as `2001:db8::/64`) or **Anywhere** (anyone, also what is outside the cluster). |
| **To** | Where it goes: the same, a group, a range or anywhere. |
| **Service** | A service by its name: SSH (TCP 22), HTTP (TCP 80), HTTPS (TCP 443), Web (TCP 80 and 443), DNS (UDP 53 and TCP 53), PostgreSQL (TCP 5432), MySQL (TCP 3306), Remote Desktop (TCP 3389), Ping or Everything. **Other: a protocol and ports** asks for TCP or UDP and the ports: `5432`, `80,443` or `8000-8100`. |
| **Note** | Optional: a line of up to 200 characters to remember why the rule is there. It shows in the table, under the service. |

One of the two ends has to be a group, and the dialog says underneath, in words, what the rule will do:

- If **To is a group**, the rule lets that **in** to the machines of that group.
- If **To is a range or Anywhere**, From has to be a group, and the rule says what the machines of that group **may open** (a rule for what goes out, below).

A service with two protocols, such as DNS, adds two rules, one for each protocol.

A group takes up to 10,000 rules. The table shows the first 200 of each group and says so when there are more; a long list is put in one go with `caimanos firewall rule set`.

A rule **between two groups** knows the machines by their network card, so it holds between machines on the same network. Across two networks, use a range of addresses.

### Finding, changing and removing rules

The **Find a rule** box filters the table by group, address, service or what the note says, and says how many rules are left in view:

![Finding rules in the table](../img/07-firewall-buscar.jpg)

**Change**, to the right of each rule, opens the same dialog with the rule in it: you change where from, where to, the service or the note and press **Change the rule**. The nodes swap the old rule for the new one in one step: there is no moment with neither. Changing only the note does not touch what the nodes filter.

![Changing a rule](../img/07-firewall-cambiar-regla.jpg)

**Remove** removes it after saying what stops getting through. Connections already open go on until they close.

![Removing a rule](../img/07-firewall-quitar-regla.jpg)

### Limiting what machines open

A rule whose To is a range or Anywhere is a **rule for what goes out**: where the machines of the From group may open connections to. In the table it carries **what G may open** underneath.

![Adding a rule for what goes out](../img/07-firewall-salida.jpg)

A rule for what goes out does nothing by itself: it counts once the group limits what goes out. The dialog reminds you, and the table says it on each one (**not counted, it opens anything**). That way you can put all the rules first and close afterwards.

On the Groups tab, each group says **Its machines open anything** with the button **Limit what goes out**. When you press it the console warns of what changes:

![Limiting what a group's machines open](../img/07-firewall-limitar.jpg)

From then on the group's machines open only what a rule lets out. They still answer what they are let in, and what the network needs to work still passes (ARP, IPv6 neighbour discovery and asking for an address by DHCP). **Looking up names does not pass by itself**: it needs a rule for what goes out with the DNS service. Connections already open go on.

**Let anything out** lets everything out again; the rules for what goes out stay kept.

A machine in several groups has what it opens limited if any of them limits it, and opens what the rules of all of them let out.

**Between two groups, when the From group limits what goes out**, two rules are needed: the one that lets in to the To group and the one that lets out of the From group. The dialog sees it and comes with a box ticked to add both in one go:

![A rule between two groups when the first limits what goes out](../img/07-firewall-regla-dos-grupos.jpg)

In the table the two are one line, which says **G has leave to open it** underneath. **Change** and **Remove** act on both at once.

### The groups, and putting machines in and taking them out

The **Groups** tab shows for each group its machines, how many rules name it (**See them** takes you to the table already filtered by that group) and whether it limits what goes out:

![The Groups tab](../img/07-firewall-grupos.jpg)

**Put a machine in** puts a machine in the group. If the machine was in no group, the console warns that from then on it is closed to everything the rules do not let in:

![Putting a machine in a group](../img/07-firewall-meter-maquina.jpg)

If the group has no rule, the warning also says that nothing will reach it, not even you through its network. Add first the rule that lets you in to manage it.

The **×** next to a machine's name takes it out of the group. If that was its last group it is unfiltered again, and the console says so first:

![Taking a machine out of a group](../img/07-firewall-sacar-maquina.jpg)

A machine can be in several groups: it takes what the rules of all of them let in.

**Remove**, to the right of the group, deletes the group and its rules. It has to be empty and no rule of another group may name it; otherwise it is refused, saying why:

![Removing a group that has machines is refused](../img/07-firewall-borrar-rechazado.jpg)

### The groups in a machine's detail

Each machine's detail, in Virtual machines, has a **Firewall** section with its groups. **Change its groups** changes them right there, by ticking and unticking.

Under the groups, Havana puts the rules of all of them together and says them already worked out for that machine, in sentences:

- **What reaches it**: each line says from where (**From the machines of web**, **From 10.101.0.1/32**, **From anywhere**) and which service. When the source is a group, the machines that are in it today are listed below, with their addresses.
- **What it may open**: shown when one of its groups limits what goes out. When none does, it reads that the machine may open anything.
- **Where it is let in**: where other machines take something from it for being in its group. These are rules of other groups, not of its own. If what it opens is limited, it also needs a rule above that lets it open that.

![The Firewall section in a machine's detail: its groups and what reaches it](../img/07-firewall-detalle-maquina.jpg)

Each line carries the rule's note, the group that keeps it (**A rule of db**) and a **See the rule** button, which opens the Firewall page with the search already set to that rule, to change or remove it there.

![What the machine may open, where it is let in, and what was dropped](../img/07-firewall-detalle-maquina-abre.jpg)

![The Firewall page after See the rule, with the rule already searched](../img/07-firewall-ver-la-regla.jpg)

At the end is **what was dropped**: under **On its way in**, what tried to reach the machine and no rule let in; under **On its way out**, if what it opens is limited, what the machine tried to open and no rule let out. Each says how many frames were dropped and the last attempts, with address, protocol and port. In the capture the machine looks up names on its local network (UDP 5355) and no rule lets that out: this is how you see which rule is missing.

The list keeps up to 256 different TCP and UDP attempts each way for an hour. It stays when rules or other machines change. It starts again when the groups of this machine change, when one of its groups starts or stops limiting what goes out, and when the machine moves to another node.

A clone is born in the same groups as the machine it was made from.

### On each node

The rules are applied by each node. The **On each node** table says of each one:

- **Can filter**: whether it can load the rules. A node without the `nftables` package cannot, and says so. On a node that cannot, a machine that is in a group does not start, and is not moved or recovered there.
- **Has these rules**: whether it has the last change already. A change reaches every node at once, and within five seconds at most; until then it reads **Not yet**.

### What it does not do yet

- The list of what was dropped does not record ping, and does not follow the machine to another node.
- On a live move, what the machine has open goes with it and carries on at the other node: TCP and UDP connections, over IPv4 and IPv6, up to 16,384 a machine of each. Ping does not.

### Firewall with caimanos

```bash
caimanos firewall list                                  # groups, machines and number of rules
caimanos firewall rules                                 # every rule
caimanos firewall status                                # what each node says
caimanos firewall group create databases
caimanos firewall rule add databases --from web --service postgresql   # a service by its name
caimanos firewall rule add web --from any --service web                # TCP 80 and 443
caimanos firewall rule add web --to databases --service postgresql     # a rule for what goes out
caimanos firewall rule add web --to any --service dns                  # UDP 53 and TCP 53: two rules
caimanos firewall rule add web --from 10.20.0.0/24 --proto tcp --ports 8000-8100   # a protocol and ports by hand
caimanos firewall group limit-out web on                # limit what they open; off to stop
caimanos firewall dropped manual-web                    # what was dropped for it
caimanos firewall rule set databases --file rules.txt   # all the rules of a group at once
caimanos firewall vm manual-db --group databases        # put the machine in the group
caimanos firewall vm manual-db --none                   # take it out of all of them
caimanos firewall rule add databases --from web --service mysql --note "the shop"   # with a note
caimanos firewall rule edit databases r-6527dd77 --ports 5432-5440     # change a rule: only what changes
caimanos firewall rule edit databases r-6527dd77 --note ""             # take its note away
caimanos firewall rule delete databases r-6527dd77
caimanos firewall group delete databases
```

---

## 8. Storage: volumes, stores and SAN

Storage has three tabs: **Volumes**, **Stores** and **SAN**.

### Volumes: data disks

![Storage, Volumes tab](../img/07-almacenamiento-volumenes.jpg)

The cards at the top give the space left in each place: each store and each node's disk. Space is counted by what is promised to machines and volumes, not by what they have written so far. What percentage of each place may be promised is set in [DRS](#9-drs-spreading-machines-across-nodes).

The table gives, for each volume: name and identifier, where it lives, size, node, which machine it is attached to and what happens to it when that machine is deleted. On the right, **Attach**, **Detach** or **Delete** as the case may be. A volume is attached or detached only with the machine stopped; when it cannot be done, the console says so beside the button.

#### Creating a volume

Press **New volume**.

![The New volume form](../img/07-volumen-nuevo.jpg)

| Field | What it is |
|---|---|
| **Name** | The volume's name. Names may repeat; what tells volumes apart is the identifier. |
| **Kept on** | **A store**: a file on a store every node mounts; the machine that has it can still move and start on another node. **A node's disk**: on the disk of one node. **Block device**: a whole block device. |
| **Store** | Which store, with the free space of each. |
| **Size, GiB** | Size. |

On a store that is on a LUN, a new volume is erased whole (filled with zeros) when it is created, unless you untick the box that offers it. It takes time in proportion to the size.

![A new volume on a store that is on a LUN](../img/07-volumen-nuevo-lun.jpg)

Press **Make the volume**. The volume appears in the table, unattached (**Attached to: none**) and with **Kept** in the last column: it is kept when the machine that has it is deleted.

![A volume just created](../img/07-volumen-creado.jpg)

#### Attaching a volume to a machine

Press **Attach** in its row, choose the machine and press **Attach**.

![Attaching a volume](../img/07-volumen-conectar.jpg)

It can only be done with a stopped machine. Its system sees the volume at the next start, at the path the dialog gives (`/dev/disk/by-id/virtio-` followed by the volume's identifier).

**Detach** detaches it, also with the machine stopped.

#### Deleting a volume

An unattached volume has the **Delete** button.

![Confirmation of deleting a volume](../img/07-volumen-borrar.jpg)

The volume is deleted with everything in it. It cannot be undone.

### Stores

A store is a place where disks live and that every node reaches. It is added once and each node mounts or activates it by itself.

![Storage, Stores tab](../img/07-almacenes.jpg)

The table gives the name, the kind (NFS or LUN), the source, on how many nodes it is ready, the size and the free space. A store mounted by the administrator outside Caimanos appears as **Mounted by the administrator** and is not removed from here.

#### Adding an NFS store

Press **Add a store** and leave **NFS**.

![The Add a store form, NFS](../img/07-almacen-nuevo-nfs.jpg)

| Field | What it is |
|---|---|
| **Name** | The store's name. |
| **Server** | Address or name of the NFS server. |
| **Export** | The directory the server exports. |
| **Mount options** | Only options that say how to talk to the server (`vers`, `proto`, `timeo`, `rsize`, `wsize`, `nconnect`). Never `soft`. `nosuid` and `nodev` are always added. |

The node you are on mounts it first, and the store is added only if that works.

#### Adding a store on a LUN

In **Add a store**, choose **A LUN, by iSCSI or Fibre Channel**. Caimanos makes a volume group on the LUN and each disk is a logical volume, active only where its machine runs. The LUN must be seen from every node: if no node sees a LUN, add the iSCSI target first in the **SAN** tab.

![The Add a store form, LUN](../img/07-almacen-nuevo-lun.jpg)

Give it a name and choose the LUN from the list; each one says its size, where it comes from, how many nodes see it and whether anything uses it. A LUN that already has a partition table, a file system or a volume group is refused, unless you tick **Erase what the LUN holds, if it holds something**. An empty one needs nothing.

Press **Add the store**. For a few seconds the nodes activate it one by one; pressing the number under **Ready on** shows it node by node. When it is done, the store looks like this:

![A store on a LUN ready on the three nodes](../img/07-almacen-lun-listo.jpg)

The "Reserved" line says the LUN is reserved: only nodes that have their key on it can write to it. In the lab the three nodes were ready about half a minute later.

#### Removing a store

**Remove** in its row. Only an empty store is removed, with no machines and no volumes.

![Confirmation of removing a store](../img/07-almacen-quitar.jpg)

For a store on a LUN, the volume group is taken off, the nodes' keys and the reservation are cleared, and the LUN is free again.

### SAN: what the nodes see by iSCSI and Fibre Channel

![Storage, SAN tab](../img/07-san-vacia.jpg)

- **iSCSI targets**: the targets entered. A target is entered once; each node logs in to it through all its portals and does so again after a restart. Fibre Channel needs nothing entered: the LUNs the array presents appear below.
- **Nodes on the SAN**: for each node, its iSCSI initiator (the name to authorize on the array), its Fibre Channel ports, the state of multipath and how many LUNs it sees.
- **LUNs**: the LUNs the nodes see. A node's own disks do not appear here.

Above, four cards sum up the same: targets and sessions open out of those expected, LUNs free and in use, paths alive out of the total, and nodes on the SAN.

**Rescan** asks every node to look at the SAN again now. What the other nodes see is what each last said, up to half a minute old. The nodes are always listed in the same order, by name, and next to each long name (the target's, each node's initiator and each LUN's WWID) there is a button that copies it.

#### Adding an iSCSI target

Press **Add an iSCSI target**.

![The Add an iSCSI target form](../img/07-san-destino-nuevo.jpg)

| Field | What it is |
|---|---|
| **Name** | The name you will see it under here. |
| **Portals** | IPv4 addresses, with the port if it is not 3260, separated by commas. With more than one, each is a path and multipath joins them. |
| **Target name** | Optional. If left empty, the first portal is asked, and it must offer one target only. |
| **CHAP user** and **CHAP secret** | Optional. The cluster keeps the secret so that its nodes can log in, and it is not shown again. |

The node you are on logs in first, and the target is added only if it reaches at least one portal.

With the target added, the tab looks like this:

![SAN with a target and its LUNs](../img/07-san-destino.jpg)

- Under **iSCSI targets**, the target with its name, its portals, whether it uses CHAP and each node's sessions ("2 of 2" means the node has logged in through both portals).
- Under **Nodes on the SAN**, how many LUNs each node sees.
- Under **LUNs**, each LUN with its vendor and model, its WWID below, size, source, how many nodes see it, by how many paths each sees it and whether it is free (**Free**) or used by a store.

#### Removing a target

**Remove** in its row.

![Confirmation of removing a target](../img/07-san-destino-quitar.jpg)

Every node logs out and its LUNs are seen no longer. It is refused while one of its LUNs is in use, by a store or by anything else.

Fibre Channel could not be tried in the lab: there is no array.

### Storage with caimanos

Attaching and detaching a volume needs the machine stopped, as in Havana.

```bash
# Volumes
caimanos volume list
caimanos volume space                    # how much there is, how much is promised and how much is left
caimanos volume create manual-datos-1 --backend shared --size 1G
caimanos volume create manual-datos-2 --backend shared --size 1G --store cabina
caimanos volume attach manual-datos-1 --to manual-vm-1
caimanos volume detach manual-datos-1
caimanos volume delete manual-datos-1

# Stores
caimanos store list
caimanos store show shared
caimanos store add nfs --name nfs-2 --server 10.100.0.1 --export /srv/store
caimanos store add lun --name cabina --wwid THE-WWID-SHOWN-BY-san-luns
caimanos store remove nfs-2              # only if it holds no machine and no volume

# SAN
caimanos san nodes                       # each node's iSCSI name and FC ports
caimanos san target list
caimanos san target add --name destino --portal 10.100.0.1:3260
caimanos san luns
caimanos san rescan
caimanos san target remove destino
```

A new volume on a store that is on a LUN is zeroed whole, which takes as long as writing its size; `--no-erase` avoids it. A target's CHAP secret never goes on the command line: it is given with `--chap-secret-file`.

---

## 9. DRS: spreading machines across nodes

DRS looks at how much has been given to the machines of each node and advises, or makes, the moves that even the nodes out.

![DRS](../img/08-drs.jpg)

The top gives the distance between the fullest node and the emptiest, and from what distance moves are advised at the chosen level. The table gives, for each node, what share has been given to its machines, how many it runs, the memory and the processors.

A node counts as full by what was given to its running machines, not by what they use this minute.

If moves are advised, they appear in a list with a button to apply one or all. If not, it says **No move is advised**.

### Who makes the moves

| Mode | What it does |
|---|---|
| **Off** | Advises nothing and moves nothing. New machines are still placed where there is most room. |
| **Advise** | Says which moves would even the nodes out. Nothing moves until you order it. |
| **Automatic** | The cluster makes the moves itself, one machine at a time and without stopping it. |

### How hard

| Level | When it acts |
|---|---|
| **Low** | Only what is far out of balance: nodes more than 40 % apart. In automatic, after 15 minutes like that and at most 2 moves an hour. |
| **Medium** | Nodes more than 20 % apart. In automatic, after 5 minutes and at most 6 moves an hour. |
| **High** | Keeps the nodes close: more than 10 %. In automatic, after one minute and up to 20 moves an hour. |

### How much of a node is promised

![DRS limits](../img/08-drs-limites.jpg)

| Field | What it is |
|---|---|
| **Memory that may be given, % of a node's** | At 100, never more memory than there is. Above that, memory the node does not have is promised. Between 50 and 400. |
| **Processors of machines for each of a node** | How many processors of machines share one of the node. Between 1 and 32. |
| **Disk that may be promised, % of what there is** | Of a node's disk and of the stores, for machines and volumes. At 100, never more than there is. Between 50 and 1000. |

**Save** saves the limits. They count for machines created, started or moved from then on. Nothing already running is stopped or moved.

### DRS with caimanos

```bash
caimanos drs status                      # how full each node is and which moves would help
caimanos drs set --mode recommend        # off, recommend or auto
caimanos drs set --level medium          # low, medium or high
caimanos drs set --memory-pct 100 --vcpus-per-core 4 --disk-pct 100
caimanos drs apply                       # makes the first move advised
caimanos drs apply --all                 # goes on until the nodes are close enough
```

---

## 10. Activity: what has happened

![Activity](../img/09-actividad.jpg)

At the top, four cards count the events in view and how many are of each kind (**Done**, **Handled**, **Needs you**). Below are the last 500 events of the cluster, grouped by day. Each has the time, a label, the text, who asked for it (**Asked by**) and which node told it (**Said by**).

Labels:

- **Done**: something that was done.
- **Handled**: a problem the cluster solved by itself.
- **Needs you**: something that needs a person's attention.

The filters at the top right show everything (**Everything**), only problems (**Problems**) or only what needs you (**Needs you**). Under the cards, the search field keeps only the events whose machine name or text holds what you type, which helps when there are many machines, and **Day**, **Node** and **Machine** narrow the list to one day, to the node that said it or to one machine; they offer only what the kept events name. On the right it says how many are left in view, and **Clear** drops what was chosen.

![Activity filtered by Needs you](../img/09-actividad-necesita.jpg)

It also records who signs in, who adds or removes users, sources and tokens, and what each one did.

### Activity with caimanos

```bash
caimanos events                          # the last 50 events
caimanos events -n 200
caimanos events --vm mig-1               # only those of one machine
caimanos events -f                       # keeps showing new ones; Ctrl-C to stop
```

### Alerts: what needs attention now

**Alerts**, under **Operations**, shows what is out of the ordinary right now: a node whose processor or memory has been very high for a while, a machine with its processor high, a node that does not answer or a store that is filling up. Activity tells what happened; Alerts says what is still happening.

![Alerts](../img/10-alertas.jpg)

At the top, four cards: how many alerts wait for someone (**Waiting**), how many are grave (**Grave**), how many there are in all (**Holding now**) and how many rules are switched on (**Rules**). Below, **Holding now** lists the alerts, the gravest first. Each one shows its level (**Warning** or **Grave**), what it is about, which rule holds, the value now, since when, which node judges it and who has seen it. The name leads to the section of that node, machine or store.

An alert comes when its rule has held for its whole time, so a short burst raises nothing, and it goes by itself when the rule no longer holds. Each alert raised or over is also an event in Activity.

**Mark as seen** says someone has it in hand: the row then says who and when, it no longer counts as waiting, and it is written in Activity. The alert stays in the list until what raised it is over. **Unmark** takes the mark off. An alert that comes back later is a new one that nobody has seen.

The bell in the top bar shows how many are waiting, in amber, or in red if one is grave, from any section; the same number is beside **Alerts** in the sidebar. Clicking it opens the alerts and **Open Alerts**.

![The bell with the alerts that wait](../img/10-alertas-campana.jpg)

Outside this page, a node, a machine or a store with an alert carries a triangle beside its name in Nodes, Virtual machines and Stores; hovering says which, and clicking opens Alerts. On the **What it used** charts of a node and of a machine, a dashed line marks the threshold of the rules that apply to it.

#### The rules

![The alert rules](../img/10-alertas-reglas.jpg)

Eight rules come with Caimanos; they can be changed and switched off, not removed:

| Rule | Raised when | Level |
|---|---|---|
| `node-cpu` | a node's processor is above 90 % for 10 minutes | Warning |
| `node-memory` | a node's memory is above 90 % for 10 minutes | Warning |
| `node-memory-high` | a node's memory is above 97 % for 5 minutes | Grave |
| `node-silent` | a node has not answered for 2 minutes | Grave |
| `node-network` | a network of the site has not reached a node for 3 minutes (see [Networks](#when-a-network-does-not-reach-a-node)) | Grave |
| `node-clock` | a node's clock is more than 1 second from the leader's for 2 minutes | Warning |
| `node-clock-high` | a node's clock is more than 2 seconds from the leader's for 2 minutes: from there on no machine is moved to or from it while running | Grave |
| `node-clock-unsynced` | a node's system says its clock has not been kept by the network (NTP) for 10 minutes | Warning |
| `store-space` | a store is more than 85 % used | Warning |
| `store-space-high` | a store is more than 95 % used | Grave |
| `vm-backup` | a machine that a plan of backups covers has had no backup for more than 2 days | Warning |

Each node judges itself and its machines once a minute. What a node cannot say of itself, that it is silent or that a network does not reach it, and what belongs to no one node, the stores, is judged by the leader. A node whose API was stopped on purpose for maintenance raises nothing.

The administrator has **Add a rule**, and on each row **Change** (the mark, the time and the level), **Switch off** or **Switch on**, and **Remove** on rules of their own.

![Adding a rule](../img/10-alertas-regla-nueva.jpg)

A rule says what it measures (**Processor**, **Memory**, **Not answering** or **Space used**), on what (every node, every machine, every store, or one by its name), the mark in percent, for how long (1 to 59 minutes) and the level. There is no rule on the memory of a machine: what is measured is the memory the node has handed it, not what its system uses, and an idle machine already shows nearly all of it. **Not answering** has no mark and **Space used** has no time.

### Alerts with caimanos

```bash
caimanos alert list                          # what holds now, the gravest first
caimanos alert seen node-cpu/nodo-2          # someone has it in hand
caimanos alert unseen node-cpu/nodo-2
caimanos alert rule list
caimanos alert rule add --on nodes --measure memory --above 85 --for 15m
caimanos alert rule add --on vm:web-1 --measure cpu --above 95 --for 30m --level error
caimanos alert rule add --on store:shared --measure space --above 70
caimanos alert rule edit node-cpu --above 80 --for 5m
caimanos alert rule disable node-memory-high
caimanos alert rule delete a-57ae2a62
```

For alerts to tell someone outside the console (Slack, Teams, a pager or a script of your own), give an address and Caimanos posts JSON there each time an alert is raised and each time one is over. Today this is done with `caimanos`; Havana does not show it yet.

```bash
caimanos alert notice set https://hooks.example.com/services/T0/B0/abc   # where to tell
caimanos alert notice test                   # a test notice, now
caimanos alert notice show                   # where, and how the last one went
caimanos alert notice off                    # stop telling and keep the address
caimanos alert notice on
caimanos alert notice remove
```

If the address does not answer it is tried three times and an event is left in Activity; the alert stays on the page as it was. The address is never shown whole again, only the host: it can carry a secret. The rest is in `docs/operations/cli.md`.

### Backups: copies of the machines kept apart

**Backups**, under **Operations**, takes copies of the machines to a store apart from the one where they keep their disks, and brings them back. A snapshot lives beside the disk and goes with it; a backup is in another place and survives the loss of the store.

![Backups](../img/10-copias.jpg)

At the top, four cards: how many backups there are and of how many machines (**Backups**), how many plans are on and when the next one is due (**Plans**), what is being done at this moment (**Going on now**) and the room left in the stores (**Room in the stores**). While something is being done, **Going on now** lists it under the cards, from every node: what it is, on which machine, how far it has gone, in which store and node, since when and who asked. **Call off** stops it; what a backup had written until then is given back when its store is cleaned.

The page has three tabs.

**Backups** lists every backup, the newest first: the machine, when it was taken, how much of its disks was read, how much it added to the store and in how long, the store and who took it, a person or a plan. Each backup stands alone: any of them can be deleted without harm to the others, because what two backups have in common is kept once. The field above finds by machine, note or id. **Back up a machine** takes one now: choose the machine, the store and, if you like, a note. A stopped machine is taken as it is. A running one is held for a moment, where its store shares blocks between files, and what is kept is its disks at that moment, as after a power cut; elsewhere it is refused and says why.

The first backup of a machine to a store reads its disks whole. Those after it read only the pieces written since, which the machine's monitor notes as it runs, and take the rest from the backup before; each backup still stands alone. **Read** says how each one went:

- **written only**: it read what was written since the backup before, of disks of the size it gives.
- **whole**: it read every disk. That is so for the first backup, after the machine's monitor was killed or its node lost power, after a snapshot was put back, a backup was restored over the machine or a disk was grown, and for disks on a LUN.
- **whole · N checked**, in green: one backup in seven reads the disks whole and holds every piece noted as not written against the backup before. None had changed.
- **whole · N not noted**, in red: that check found pieces written without a note. The backup is right, because it read everything, and a notice at the top of the page says that the backups of that machine to that store read whole from then on.

In **Back up a machine**, the box **Read every disk whole** asks for that check now.

On each row:

- **Restore** brings it back. **As a new machine** asks for a name and a node, leaves the original alone and starts the new one. **Over the original**, only for an administrator, puts the disks of the backup, all or one, in place of those the machine has now: the machine must be stopped, what it wrote since the backup is lost, and its name has to be typed to go on.
- **Verify** reads the backup again piece by piece and says whether it is whole; the answer stays under its name while the page is open.

The three dots at the end of the row open the rest. What cannot be done is there too, greyed, with its reason.

![The rest of what a row does](../img/10-copias-mas.jpg)

- **Copy to another store** puts the same backup in a second store of backups, or in a vault. Only the pieces that the other store lacks travel, each is checked as it leaves, and the backup keeps its id. It is left going and shows in **Going on now**. From then on the backup has a row for each store it is in, and each row says where the other is (**Also in**). Restore, verify and delete act on the row they are asked from.
- **Lock**, only for an administrator, asks for a number of days: until that day nobody deletes the backup from Caimanos, whatever their role, neither by hand nor through a plan, and it cannot be unprotected. A locked backup says **Locked until** and the day beside its name. **Lock for longer** moves the day further; a lock is never shortened nor taken off.
- **Protect** keeps it from every plan and from **Delete**, until **Unprotect**. A protected backup says so beside its name.
- **Delete** takes it off the list. Its room comes back when the store is cleaned.

![Copying a backup to a vault](../img/10-copias-copiar.jpg)

A lock in a store over NFS holds against Caimanos: a mistake, a plan set wrong, an administrator's account in other hands. It does not hold against whoever is root on a node or on the server of the store, who can still remove the files. For that there is the vault, further down.

![Locking a backup](../img/10-copias-cerrojo.jpg)

![Restoring over the original](../img/10-copias-restaurar.jpg)

**Plans** are the backups that take themselves. A plan says which machines (every one, those of one node, or some by name), to which store, at what time in UTC and on which days, and how many it keeps of each machine: the newest so many, one a day for so many days, one a week for so many weeks and one a month for so many months. After each round the plan deletes those of its own that it no longer keeps, never a protected one nor one taken by hand, and cleans the store.

![Plans](../img/10-copias-planes.jpg)

Each plan shows its state and when it is next due, and how the last time went: how many were done, passed over and failed, with **See why** for those that were not done. A plan stops no machine: one that cannot be taken as it is is passed over, with an event in Activity. **Run now** carries it out without waiting for its time, **Change** opens it, **Switch off** leaves it there without taking anything, and **Remove** takes it away and leaves its backups, which nothing deletes by itself any more. A machine that a plan covers and that has had no backup for two days raises an alert.

A plan can keep **a second copy, somewhere else**: another store of backups, or a vault. Each backup the plan takes is then copied there as soon as it is taken. If the second place is a store over NFS, the plan says how many it keeps there, which may be more than here, and for how many days each copy there is locked, 14 when nothing is said and 0 for no lock. If it is a vault, only the days are asked: the vault keeps each copy until that day, or for its own least if that is longer, and then lets go of it by itself. A copy that does not get there, because the second place cannot be reached, goes with the next one, and the plan says how many are waiting (**not copied to**). A machine with no copy in the second place for two days raises an alert of its own.

![A new plan](../img/10-copias-plan-nuevo.jpg)

**Stores** are where backups go: a directory that an NFS server exports, apart from the stores of the machines, which every node mounts by itself. **Add a store** asks for a name, the server and the directory; a directory that was a store before comes back with the backups it holds. Each store shows whether it is ready on this node, how many backups it holds and how full it is. If a store is not ready, its backups are not listed and a notice at the top says so.

![Stores of backups](../img/10-copias-almacenes.jpg)

A store can also be **a vault**: a machine apart from the cluster that runs the program `caiman-vault` and mounts nothing of the cluster. Backups are copied to it and read back from it, and it has no request that deletes one, writes over one or keeps one for less. It keeps each backup for the days it was started with, 14 if nothing was said, marks the files immutable on its disk and lets go of them by itself when their day comes, by its own clock. A cluster in the wrong hands, with an administrator's account and root on every node, cannot take away what the vault holds. Whoever is root on the vault's own machine still can.

In **Add a store**, **A vault** asks for a name, the address of the vault (`https://` and its port), the fingerprint of its certificate, which `caiman-vault fingerprint` prints on that machine, and the token of this cluster, which `caiman-vault token add` printed there once. The cluster talks to the vault only if it shows that certificate. The token is kept in the cluster and is never shown again.

![Adding a vault](../img/10-copias-boveda.jpg)

A vault's row shows its address, the days it keeps each copy at the least and how full it is, and has no **Clean**: it cleans itself. Backups in a vault say **Vault** beside their name and are locked from the moment they arrive; they can be restored, verified and locked for longer, not deleted nor protected. A backup is not taken straight to a vault: it is taken to a store over NFS and copied, by hand or by a plan. **Remove** takes the vault off the list; what it holds stays there until its day.

**Clean** gives back the room of the backups deleted. It first counts, without touching anything: what it would take away, what some backup still uses, and what it leaves for being newer than a day, which may belong to a backup being taken. Then **Give back** does it. A store is not cleaned while a backup is being taken to it. **Remove** takes the store off the list; what it holds stays on its server.

![Cleaning a store](../img/10-copias-limpiar.jpg)

#### Encrypted stores and the key of backups

A store, over NFS or a vault, can be **encrypted**: every piece, and what is said of each machine (its name, its definition, the note, who took the backup), is sealed on the node before it leaves. Whoever reads the server's disk, the vault or the wire reads nothing. The list of pieces, the dates, the sizes, the lock and the machine's identifier stay in the clear. It is chosen when the store is added and not changed afterwards; the stores there were stay as they were.

Everything is sealed with the cluster's **key of backups**, at the top of **Stores**. The panel says which key is in use, when it was written out to a file and by whom, the keys kept from before and, if there is one, the one that waits. Only an administrator sees the buttons.

![The key of backups and the encrypted stores](../img/10-copias-clave.jpg)

- **Make the key** makes the key. It is kept in the cluster and never shown.
- **Write it out** writes it to a file sealed with a passphrase, asked for twice and of 12 characters or more. The browser saves the file. The passphrase is kept nowhere.
- **Take in a file** takes in a file written out before, by this cluster or by the one that was lost, with its passphrase. A cluster with no key takes the file's as its own; one with a key adds those it lacks and goes on with its own.

![Writing the key out to a file](../img/10-copias-clave-sacar.jpg)

**Keep the file and the passphrase away from the cluster, and not together.** The two open every encrypted backup, and are the only way back to them if the cluster is lost: without the key nobody opens the encrypted backups, we neither. That is why no store is added encrypted until the key has been written out once, and a warning at the top says so until it is done.

In **Add a store**, the **Encrypted** box makes the store encrypted. If the cluster has no key or it was never written out, the box is off and says what is missing. A vault is the machine kept furthest from you: it is the one that most should be encrypted. A directory or a vault that was an encrypted store before is added again with the box ticked and comes back with its backups.

![Adding an encrypted store](../img/10-copias-cifrado-alta.jpg)

Encrypted stores and backups carry the **Encrypted** badge. What was sealed is not left in the clear: an encrypted backup can be copied only to another encrypted store, and a plan whose first store is encrypted takes no second one that is not. The other way works: a backup in the clear copied to an encrypted store is sealed on its way; every piece of it is read for that, and only those missing there are sent.

**Make a new key** changes the key. The new one waits until it is written out with **Write it out**, and then comes into use; the one before is kept to open what it sealed, and the new file holds both and takes the place of those written before. Nothing already stored is sealed again. The first backup of each machine after the change is read and stored whole, since it reuses no piece sealed with the old key: the store grows by that much until the plans let go of the older backups and it is cleaned.

A backup sealed with a key the cluster does not have is shown as **Sealed, its key is missing**, says which key it wants, and is not restored, verified or copied until that key is taken in with **Take in a file**.

![A backup whose key is missing](../img/10-copias-clave-falta.jpg)

What encryption does not do: the key lives in the cluster, so whoever is root on a node can read it; it does not encrypt in place what was already stored in the clear; it does not encrypt the machines' disks; and there is no way to remove a key from the cluster.

What is not there yet: a backup cannot be taken from the panel of a machine, only from this page; a running machine is not taken on a store that does not share blocks nor on a LUN; a backup is not taken straight to a vault, nor copied to S3; and what is already stored in the clear is not encrypted in place.

### Backups with caimanos

```bash
caimanos backup store add copias --nfs 10.0.0.9:/srv/copias
caimanos backup take web-1 --to copias --note "before the upgrade"
caimanos backup list
caimanos backup running                      # what is being done, and how far
caimanos backup verify bk-0456c002
caimanos backup restore bk-0456c002 --as web-1-back
caimanos backup restore bk-0456c002 --over --yes
caimanos backup protect bk-0456c002
caimanos backup plan add nightly --machines all --to copias --at 02:30
caimanos backup plan run nightly
caimanos backup store clean copias --dry-run
caimanos backup store add away --vault https://10.0.0.9:8770 --fingerprint 3f9a...c1 --token-file /root/vault.token
caimanos backup copy bk-0456c002 --to away   # the same backup, in a second place
caimanos backup lock bk-0456c002 --days 30   # nobody deletes it until then
caimanos backup plan edit nightly --also-to away --lock-days 30
caimanos backup key new                      # the cluster's key of backups
caimanos backup key export --to /root/backups-key.json   # asks for a passphrase; keep it elsewhere
caimanos backup store add sealed --nfs 10.0.0.9:/srv/sealed --encrypted
caimanos backup key show
```

The rest is in `docs/operations/cli.md`.

---

## 11. Topology: the cluster as a drawing

![Topology](../img/10-topologia.jpg)

A tree with the cluster at the top, its nodes in a row and, under each node, the running machines it has. Each node shows its CPU use, cores, memory and number of machines. Each machine, its CPU use and its memory. It is a screen to look at: it has no actions.

### Topology with caimanos

There is no drawing on the command line. `caimanos node list` and `caimanos vm list` give which nodes there are and which one each machine is on.

---

## 12. Import: bringing a machine in

Import makes a machine from a disk image. An operator or an administrator uses it; someone with read-only access does not see this section.

![Import, step 1: source](../img/11-importar-origen.jpg)

### Importing a disk image

1. Copy the image (qcow2 or raw) to the directory `/var/lib/caiman/imports` of the node the console is connected to.
2. In **Source**, choose **Disk image on the node** and press **Continue**.
3. In **Image**, choose the file. **Refresh** reads the directory again. Once chosen, the name of the new machine, its vCPUs, its memory and the firmware appear; change them if needed.

   ![Import, step 2: image](../img/11-importar-imagen.jpg)

   ![Import, details of the new machine](../img/11-importar-datos.jpg)

4. Press **Import**. The console shows the real progress: first **Converting the disk**, with how much of the image has been read, then **Creating the machine**.

   ![Import under way](../img/11-importar-en-marcha.jpg)

5. When it finishes it says **Imported** and names the machine created, already running. **View virtual machines** goes to the list and **Import another** starts another.

   ![Import finished](../img/11-importar-hecho.jpg)

The image is converted into the machine's disk; the original file is left where it was. The disk of an imported machine lives on the node, not on a shared store: the machine is not moved live and is not started on another node if its own is lost.

In the lab, a 3 GiB raw image (1 GiB of real data) was imported in about 15 seconds.

VMDK images are not read: convert them to qcow2 or raw first.

### The other sources

Proxmox VE, VMware vSphere, AWS EC2, KVM / libvirt, OpenStack, Oracle VM, oVirt / OLVM and Nutanix AHV appear in the list. Today they only list the machines of the source; they do not bring them in. To bring one in, export its disk, copy it to the node and import it as an image.

### Import with caimanos

`caimanos` has no command to import: importing a disk image is done from Havana.

---

## 13. Users and roles: who signs in and what they may do

![Users and roles](../img/12-usuarios.jpg)

At the top is your account: name, role, what that role allows and until when your session lasts. **Change my password** changes your password.

Below, three tabs: **Users**, **Sign-in sources** and **Tokens**.

### The three roles

| Role | What it may do |
|---|---|
| **Read-only** | Looks at machines, nodes, stores, networks and events. Changes nothing and does not see consoles. |
| **Operator** | Runs the machines: makes, starts, stops, moves, changes and deletes them, with their disks and volumes; uses their consoles and imports. |
| **Administrator** | Everything: besides running machines, the nodes, the stores and the SAN, the networks, DRS, the cluster and its users. |

Users belong to the cluster: one added on any node signs in on every node.

### Users

The table gives, for each user, the name, the role, what they sign in through (**Kept here** if their password is kept in the cluster, or the name of the source), the state, the last sign-in and when they were added. From each row you change their role or password, disable them, enable them again or remove them.

`admin`, the administrator the cluster was set up with, cannot be removed, disabled or given another role.

#### Adding a user

Press **Add a user**.

![The Add a user form](../img/12-usuario-nuevo.jpg)

Type the name, choose the role and set a password of 12 characters or more, twice. Tell that person the password yourself; they can change it once signed in, on this same page.

With users created, the list looks like this:

![List of users](../img/12-usuarios-lista.jpg)

Each row has four buttons:

- **Role** changes their role. Changing it ends everything that person has open, on every node; they sign in again with the same password.
- **New password** gives them a new password.
- **Disable** keeps them from signing in without removing them; **Enable** undoes it.
- **Remove** removes them.

![Changing a user's role](../img/12-usuario-papel.jpg)

**New password** is for someone who has forgotten theirs. Setting it ends whatever that person has open, and the old password stops working.

![Giving a user a new password](../img/12-usuario-clave.jpg)

**Disable** asks for confirmation. The person cannot sign in until enabled again, and whatever they have open ends on every node. Their password and role are kept.

![Disabling a user](../img/12-usuario-desactivar.jpg)

**Remove** also asks for confirmation. The person can no longer sign in and whatever they have open ends. What they made stays as it is.

![Removing a user](../img/12-usuario-quitar.jpg)

### Sign-in sources: other places where the password is checked

A source says who someone is and which groups they are in. Here, each group is given a role. The users kept in the cluster, and `admin`, never depend on a source.

![Sign-in sources](../img/12-origenes-vacio.jpg)

Someone who signs in through a source gets a user here the first time, with the role of their groups.

A directory or a domain is asked again every five minutes about whoever signed in through it: someone who is no longer there, or was left without a role, has what they had open ended. A source that does not answer ends nobody's session, but nobody new signs in through it meanwhile. To change the servers or the certificate of a source, remove it and add it again, or use the command line.

Press **Add a source** and choose the kind.

#### LDAP directory

![Adding an LDAP directory](../img/12-origen-nuevo-ldap.jpg)

| Field | What it is |
|---|---|
| **Name here** | The source's name in Caimanos. |
| **Servers** | One per line, tried in order. For example `ldaps://directory.example.org`. |
| **Where people are** | The branch of the directory where people are. |
| **Account that looks people up** and **Its password** | Optional. The account people are looked up with. |
| **Attribute with the name** | The attribute holding the sign-in name, `uid` by default. |
| **Groups are found** | **On the person** (an attribute of the person, `memberOf` by default) or **By searching**. |
| **Certificate of the authority that signs the servers', in PEM** | If left empty, the authorities the node trusts are used. |

#### Active Directory domain

![Adding an Active Directory domain](../img/12-origen-nuevo-ad.jpg)

People sign in with their logon name, alone or as `name@example.org` or `EXAMPLE\name`. A group counts for whoever is in it directly or through another group.

It asks for the domain, the domain controllers (one per line), the account that looks people up and its password and, optionally, which branch to look under, the domain's short name and the authority's certificate. The servers' certificate is always checked. The cluster keeps the account's password and it is not shown again.

Tested in the lab against a Samba domain. Not tested against a Microsoft Active Directory.

#### Accounts of the nodes

![Adding the accounts of the nodes](../img/12-origen-nuevo-pam.jpg)

Each node checks its own accounts, through PAM. A person signs in on the nodes where they have an account; `root` never signs in this way. The role comes from the account's groups on that node, to begin with `caiman-admins`, `caiman-operators` and `caiman-viewers`.

#### A source once added

![The list with an LDAP directory just added](../img/12-origen-lista.jpg)

Once added, the source appears in the list with its kind, which servers are asked and how (in the screenshot, **Encrypted, its own authority**: encrypted, with the authority certificate that was pasted), how many users have come in through it and its state. Just added, it says **No group has a role**: nobody can sign in through it yet, because no group has a role.

Each row has **Roles**, **Test**, **Ask again** (ask now about whoever came in through it, without waiting the five minutes), **Account password** (change the password of the account that looks people up), **Disable** and **Remove**.

#### Testing an account

**Test** asks the directory from the node this page talks to. It needs no password and changes nothing. The name is optional: without it, only whether the directory answers is checked.

![Test of a person whose group has no role yet](../img/12-origen-probar-sin-papel.jpg)

With a name, the answer says who that person is in the directory, which groups they are in and whether they could sign in. In the screenshot the directory answers and finds the person, but they would not sign in: none of their groups has a role here.

#### Roles by group

![The roles table of a source](../img/12-origen-papeles.jpg)

In **Roles** you write a group of the directory, by its name or by its whole entry (`cn=...`), and give it a role. **Add a group** adds another line. Someone in several groups gets the highest role; someone in none of them does not sign in. **Save the roles** saves the table and asks the directory again at once: whoever is left with no role has what they had open ended, and whoever has another role signs in again with it.

![The list with the group and its role](../img/12-origen-con-papel.jpg)

With the table saved, the same test now says which role the person would sign in with:

![Test of the same person with their group's role](../img/12-origen-probar.jpg)

#### Removing a source

![Confirmation to remove a source](../img/12-origen-quitar.jpg)

**Remove** asks for confirmation. Once a source is removed nobody signs in through it any more, and the users who came in through it are removed too; the notice says how many there are.

Walked through in the lab with a test OpenLDAP directory over LDAPS: adding, testing, roles and removal. In this pass nobody signed in to Havana with an account of the directory.

### Tokens: how programs come in

A token lets a program in without anybody's password: a script, a backup, a monitor. It has a name, a role and an end, and it never manages who signs in.

![Tokens](../img/12-tokens-vacio.jpg)

#### Creating a token

Press **Add a token**.

![The Add a token form](../img/12-token-nuevo.jpg)

Give it a name (it is what the events in Activity will call it), choose the role and how long it lasts: 30 days, 90 days, a year, no end or another date. Press **Make the token**.

The token is shown once only, right afterwards. Copy it and keep it then: the cluster keeps only what it needs to recognize it.

Bear in mind that:

- a token disabled or removed is refused on every node within two seconds;
- an expired one stays in the list until it is removed, and cannot be extended: make another;
- "Last used" is noted every ten minutes at most;
- whatever its role, a token never reads or changes users, tokens, sources or passwords, and never reads what a node needs to join.

![A token just created](../img/12-token-creado.jpg)

(In the screenshot the token's value is masked.) The window also says until when it lasts and how it is used: a program sends it in the `Authorization: Bearer` header, and the command line reads it from the `CAIMANOS_TOKEN` variable. **Copy** copies it; **I have kept it** closes the window.

#### The list of tokens

![List of tokens](../img/12-tokens-lista.jpg)

For each token: name and the beginning of its value (to recognize it), role, state, until when it lasts, last use, and when and by whom it was made. **Disable** disables it without removing it and **Remove** removes it.

![Confirmation of removing a token](../img/12-token-quitar.jpg)

Once removed, the program that has it is refused on every node from that moment and the token cannot be brought back. What the program did stays as it is.

### Users, sources and tokens with caimanos

Passwords are not typed in the command: `caimanos` asks for them, or reads them from standard input with `--password-stdin`. The roles are called `admin`, `operator` and `viewer` (Read-only).

```bash
# Users
caimanos user list
caimanos user add manual-lector --role viewer
caimanos user role manual-lector operator
caimanos user passwd manual-lector
caimanos user disable manual-lector
caimanos user enable manual-lector
caimanos user remove manual-lector
caimanos auth passwd                     # your own password

# Sign-in sources
caimanos auth source list
caimanos auth source add-ldap directorio --server ldaps://ldap.example.org \
    --base ou=people,dc=example,dc=org
caimanos auth source map directorio operadores operator
caimanos auth source test directorio ana # the role they would have, asking for no password
caimanos auth source disable directorio
caimanos auth source remove directorio

# Tokens for programs
caimanos auth token list
caimanos auth token add copias --role viewer --expires 30d
caimanos auth token disable copias
caimanos auth token remove copias
```

`auth source add-ad` adds an Active Directory domain and `auth source add-pam` the accounts of the nodes themselves. The token is printed once only, when it is made, as in Havana. The program uses it in the `CAIMANOS_TOKEN` variable or in the `Authorization: Bearer` header.

---

## 14. Several clusters in one console

The same console can show more than one cluster. Each cluster keeps its own menu, so production and tests are not mixed; what follows is for moving between them without losing track.

Press the name of the cluster, at the top of the sidebar, and then **Connect a cluster**.

![The Connect a cluster form](../img/13-conectar-cluster.jpg)

Type the address of the other cluster (preferably its cluster address, if it has one: the console then follows whichever node leads it), a name to show it under, and the user name and password of an account of that cluster. The password is sent to that cluster and is kept nowhere; what is kept, in this browser, is the session it returns.

Press the name of a cluster to switch to it. The **×** in its row makes this browser forget it; the cluster does not change.

### A label and a colour for each cluster

When you connect a cluster you can give it a label (**Label**) and a colour (**Colour**). The label is a word of up to 16 letters: the console offers Production, Staging, Test and Lab, and takes any other. There are six colours, or none.

To set or change them later, press the pencil in the row of the cluster in the sidebar.

![Name, label and colour of a cluster](../img/14-etiqueta-color.jpg)

Once a cluster has a label or a colour, or more than one is connected, the top bar of every page says which one you are on: a strip in the colour of the cluster and, on the left, its name with the label. The colour never stands alone, the label is always written beside it. The questions asked before deleting a machine, and before emptying, restarting, switching off or removing a node, name the cluster too.

The name, the label and the colour are the cluster's. When an administrator changes them with the pencil they are kept in the cluster itself, and anyone who opens it sees the same, from any browser; the dialog says so, and shows the cluster's identifier, which never changes. A cluster's name is made of letters, digits, dot, hyphen and underscore, with no spaces. Someone who is not an administrator sees what the cluster has set and cannot change it; what the cluster does not have yet they can set for themselves, and it is kept in their browser only.

A cluster on an earlier version of Caimanos keeps none of this: there the name, the label and the colour stay in the browser, and in another one they have to be set again. The same goes for a node that is in no cluster.

### Searching every cluster

With more than one cluster connected, the search at the top (the **/** key) looks in all of them at once: machines, nodes and networks. Each result says which cluster it is in, with its colour and label, and those of the cluster you are on come first. When you choose one, the console switches to that cluster and opens the machine, or the nodes or networks section.

![The search with results from two clusters](../img/14-buscador-todos.jpg)

If a cluster does not answer or its session has ended, a line under the results says it was not searched. The list of machines and nodes of each cluster is refreshed every few seconds, so something just created in another cluster can take that long to show.

### All clusters at once

With more than one cluster connected you can choose to see them all at once (**All clusters**). In that mode, Overview, Virtual machines, Nodes and Activity show those of all of them together; what is configured cluster by cluster asks first which one.

![Overview of all clusters](../img/14-todos-overview.jpg)

**Virtual machines** lists the machines of every cluster with a **Cluster** column. The box above filters by name, cluster, label, node or address. Starting and shutting down are done from there; for anything else, press the name of the machine or **Open**: the console switches to its cluster and opens it.

![Machines of all clusters](../img/14-todas-maquinas.jpg)

**Nodes** is a single table with the nodes of every cluster, sorted by any column and filtered the same way. Above it, a line per cluster says how each one is. Emptying, restarting or removing a node is done inside its cluster.

![Nodes of all clusters](../img/14-todos-nodos.jpg)

*The screenshots in this chapter were taken against two single nodes started on the same machine, not against two clusters of several nodes.*

### Linking two clusters

Connecting several clusters in the console, as seen so far, belongs to your browser: each cluster still knows nothing of the others. **Linking** is something else: two clusters are introduced, each keeps the other's key and from then on they recognise each other. It is done in **Links**, in the Access group, and only an administrator sees it.

![The Links page with one linked cluster](../img/14-enlaces.jpg)

A link is made with an invitation, in two steps:

1. On one of the two clusters press **Invite a cluster**. Choose what the people of the other cluster will be able to do here (**Nothing**, **Read-only**, **Operator** or **Administrator**) and press the button. The console shows the invitation, a long text to copy whole. It works once and for an hour.

![Asking for an invitation](../img/14-enlaces-invitar.jpg)

![The invitation, ready to copy](../img/14-enlaces-invitacion.jpg)

2. On the other cluster press **Link with an invitation**, paste the text, choose what the people of the first will be able to do there and confirm.

![Presenting the invitation on the other cluster](../img/14-enlaces-enlazar.jpg)

From then on each cluster is in the other's list. Each row says how the other cluster is right now (the page asks it every few seconds while it is open), what each side lets the other's people do, through which nodes it is reached and since when they are linked. **Change** changes what this cluster grants; what the other grants is changed only there.

If none of the other cluster's nodes answers, the row says so, with the last time it answered. The link is kept: when it comes back, it answers again.

![A linked cluster that does not answer](../img/14-enlaces-no-contesta.jpg)

**Undo** undoes the link. If the other cluster is up it is told; if not, it finds out when it comes back. On the other side the row is left as undone and a notice above says so: nothing passes between the two until it is undone there as well or they link again with a new invitation.

![The other cluster undid the link](../img/14-enlaces-cortado.jpg)

Three things worth knowing:

- Both clusters must have their members talking over TLS (a new cluster does). Linked clusters talk the same way, at the same port and with a key on each side; a node of another cluster is never taken for a member of this one.
- **What is granted counts in the console and from the command line.** A person signed in to one cluster asks the other: their cluster vouches for them with a signed pass good for five minutes, and the other attends them with the lesser of two roles, the one held at home and the one the link grants. There they are `madrid/ana`, and Audit and Activity say so. Who comes in to the other cluster (users, tokens, sources, passwords, links) is never managed through a link. Moving machines from one cluster to another arrives with later versions.
- If a cluster changes all its nodes while the other is off, the other no longer knows where to find it (and the one that changed sees the link as undone on the other side, because the other does not know its new nodes). They need not be linked again: an administrator of either runs `caimanos link refresh lisboa --at 10.0.0.5:8766`, with the address of the secure port of a node the other cluster has now. That node proves to be of the same cluster with the key the link was made with, and this cluster proves itself to it the same way; the link keeps what each grants. If it does not prove it, the link stays as it was. In the console it is the **Find again** button, shown under the state of a link that is not answering or is listed as undone on the other side.

  ![A link that is not answering, with Find again](../img/14-enlaces-buscar.jpg)

  ![The Find again dialog](../img/14-enlaces-buscar-dialogo.jpg)

With caimanos:

```bash
caimanos link invite --grant viewer             # on one cluster: prints the invitation
caimanos link add INVITATION --grant operator   # on the other
caimanos link list
caimanos link grant lisboa admin
caimanos link refresh lisboa --at 10.0.0.5:8766
caimanos link remove lisboa
```

### Linked clusters, without connecting to them

When you sign in to a cluster, the ones linked with it that grant you something appear by themselves in the list of clusters, with the link icon. There is no need to connect to them or sign in again: the session of the cluster you signed in to is enough, and the browser only has to reach that one.

![A linked cluster in the list of clusters](../img/14-conjuntas-lista.jpg)

**All clusters** counts them like the rest. Under the name it says which cluster it is linked with.

![All clusters with a linked cluster](../img/14-conjuntas-todos.jpg)

Once opened, every section works as in any cluster, with the role you have there (shown at the foot, by your name). Two things are not done from here: **Users and roles** and **Links** of the linked cluster say they are managed by signing in to it, and a machine's console is read but not typed in.

![Inside the linked cluster, the Links page](../img/14-conjuntas-dentro.jpg)

If the linked cluster stops answering, the lists do not wait for it: they show what it last said, dimmed, with the time, and without buttons.

![A linked cluster that does not answer, with what it last said](../img/14-conjuntas-callado.jpg)

When the other cluster undoes the link or stops granting you anything, it leaves the list.

With caimanos, the same lists:

```bash
caimanos everywhere clusters
caimanos everywhere vms
caimanos everywhere nodes
```

*The screenshots in this section were taken against a cluster of three nodes and another of one started on the same machine.*

### Sending a machine to a linked cluster

A machine can be moved to a linked cluster, or a copy of it left there. What follows is for a switched-off machine; a running one is covered further down. You need to be an operator here, and the other cluster must grant at least operator. It is asked of the cluster that has the machine, with a session of that cluster: in the machine's panel, the three-dot menu, **Send to another cluster**.

![Send to another cluster in the machine's menu](../img/14-enviar-menu.jpg)

The dialog asks which cluster it goes to, under what name, in which store and on which network there. The stores and networks it offers are the other cluster's, asked at that moment.

![The dialog for sending a machine](../img/14-enviar.jpg)

- **Give it a new address there**: unticked, the machine keeps its address, and the other cluster refuses if that address belongs to another machine or does not fit the network chosen. Ticked, it is given an address of that cluster.
- **Keep it here too**: ticked, what arrives is a copy, with a new identifier and network card address (MAC), and the one here stays as it was. Unticked it is a move: the machine keeps its identifier and its MAC, and is deleted here.

![Sending a copy](../img/14-enviar-copia.jpg)

What happens on **Send**:

1. The other cluster says whether it can have it: a free name, processors and memory, room in the store, the network, the address, and that the machine's firewall groups exist there under the same names. If anything is missing it says so and nothing is sent.
2. The disks travel over the link in pieces, each with its sum. Empty pieces do not travel. The job shows in **Backups**, under *Going on now*, and can be cancelled there. While it lasts the machine cannot be started or changed.
3. The other cluster reads each disk again, whole, and compares. Only if they match does it make the machine, switched off.
4. In a move, and only then, the machine is deleted here. If anything fails before, it stays here as it was and nothing is left there.

What does not travel: snapshots (delete them first), placement rules, and backups, which stay in their store. A suspended or paused machine cannot be sent, nor one from or to a LUN store.

#### Moving a running machine

With the machine running, the same dialog offers two ways:

- **Move it as it runs**: the machine is moved without being shut down. It goes on running there with its name, its identifier, its network card (MAC) and its address, and is deleted here.
- **Send a copy**: this one goes on running here, and a copy of its disks as they are now arrives in the other cluster, switched off.

![Moving a running machine](../img/14-mover-encendida.jpg)

A machine moved as it runs does not change network or address, because whatever talks to it would lose it. So it is moved only on a network of the site that both clusters have under the same name and with the same VLAN, and the dialog offers no choice of network and no new address. Before anything is sent, the other cluster checks that on that network it hears the node that has the machine.

If the other cluster lacks the network, the dialog says so before anything is sent and gives the command with which an administrator there adds it, with the same settings it has here. If the machine is on an internal network of this cluster, or the network has another VLAN there, it says that too: what is left is to send a copy, or to shut it down and send it.

![The other cluster does not have the machine's network](../img/14-mover-falta-red.jpg)

Whoever is an administrator in the other cluster too (by what that cluster grants in the link) also sees a button that adds the network there as it is here: same name, same VLAN and same range. The button only names the network; that the switches between the two clusters carry it is the site's business, and the other cluster checks it before anything is sent.

![Adding from here the network the other cluster lacks](../img/14-mover-anadir-red.jpg)

What happens on **Move it running**:

1. The other cluster says whether it can have it and checks the network, as above.
2. The disks travel while the machine runs. What it writes meanwhile is sent after them, in rounds. The job shows in **Backups**, under *Going on now*, and can be called off there.
3. The other cluster reads each disk again, whole, and prepares the machine.
4. The machine stops for an instant, the last it wrote and its memory cross, and it goes on running there. Only then is it deleted here. The closing notice says how many milliseconds it was stopped.

![The machine now runs in the other cluster](../img/14-mover-hecho.jpg)

The move is given up, and the machine goes on running here as it was, if it writes to its disks faster than they cross, if the other cluster stops answering (it is not kept stopped for more than 8 seconds waiting for it), or if it is called off. If the word to run there was given and nobody answered, the machine waits stopped until the other cluster says where it is: it never runs in both.

The speed limit of a card goes with the machine and holds it the same in the other cluster. A machine with more than one network card is moved with all of them, switched off or as it runs: each goes to the network of the same name, which must exist there and be heard from this cluster; where one is missing, the notice says which and the command that adds it. A mirror does not go, because it is to a machine of this cluster: the notice asks to take it away first. In a nested lab, with a machine of 1 GiB of memory and 6 GiB of disk that wrote little, the move took 26 seconds and the machine was stopped for 173 milliseconds; these are measures of that lab, not a promise for other hardware.

### Several clusters with caimanos

On the command line each cluster is a saved profile, with its API and its session.

```bash
caimanos config set http://10.100.0.250:8765 --name produccion
caimanos config list
caimanos config use produccion
caimanos --profile produccion vm list    # a single command against another profile
```

---

## 15. Audit and Logs: who did what, and what the nodes said

Both screens are for an administrator only. Everyone else is told it is not theirs to read, and nothing is asked of the node.

### Audit

It is in the **Access** group. **Activity** tells what happened to the cluster; **Audit** is the other account: who asked for each thing, from where, and how it ended. It is written at the door of each node's API:

- every request that changes something, however it ended;
- every sign-in, and every wrong password;
- everything refused for the role, a read too;
- every console of a machine that is opened.

A read that is let is not noted. What a request carried is never kept: no password, no secret, no passphrase.

Each row says:

| Column | What it is |
|---|---|
| **When** | The day and the time. |
| **Who** | The name and its role. A token shows as `token:NAME`. **Nobody known** is someone who never got in. |
| **Came in by** | The door they used: the administrator's password, their own password, a directory (**Directory NAME**), a program token, or root on the node itself. |
| **From** | The address the request came from. |
| **Asked of** | The node that was asked, which is the one that keeps the entry. |
| **What was asked** | The request as it was (method and path), with the machine's name when there is one. Sign-ins and consoles are put in words. Under it, the reason when it was refused or failed. |
| **Ended** | **Done**, **Refused** or **Failed**, with the code of the answer. |

![Audit: who asked for what, from where and how it ended](../img/15-audit.jpg)

At the top, four cards count the entries in the list, those done, those refused and those that failed. The row of filters searches by words and narrows by time (**When**), by person (**Who**), by how it ended (**Ended**) and by node. The list shows at most the newest 500 of what was asked for, and refreshes by itself.

Each node keeps its own for 365 days. If a node does not answer, a notice names it: what was asked of that node is not in the list until it is back.

**Verify** walks the record of each node. Every line carries the fingerprint of the line before it, so a changed line, or lines taken out of the middle, show, and the screen says on which node, file and line it breaks. Lines missing from the end, and whole files removed, do not show: whoever needs that guarantee must keep copies of the record off the node.

![Verify says, node by node, whether the record holds](../img/15-audit-verificar.jpg)

**Write out CSV** and **Write out JSON** save to a file what the filters leave, oldest first, up to 100,000 entries. If a node is missing, the notice at the end says the file is not whole.

### Logs

It is in the **Operations** group. It reads what the services of a node said without going to the node:

- **API**: the node's Caimanos service.
- **Kernel**: the node's kernel.
- **A machine's monitor**: the program that runs a machine. You choose the machine, and the node that has it reads it. What the machine itself prints is its console, in Virtual machines.

![Logs: what the API of a node said](../img/15-logs.jpg)

For API and Kernel you choose the node; with none chosen, the node the console is connected to answers. **Level** leaves only that level and worse, **When** narrows by time, **Lines** says how many lines to bring (200 to 5000) and the search box leaves only the lines with those words.

**Follow** brings what is new every two seconds and adds it at the end; the view stays on the newest line unless you scroll up to read. **Read again** asks anew. **Download** saves what is on screen to a text file.

![A machine's monitor, read on the node that has it](../img/15-logs-maquina.jpg)

How far back it goes is up to the node's own journal. A machine's monitor starts a new file each time the machine starts. A node that is off cannot be read, and the screen says so.

The same is done from the command line with `caimanos audit` and `caimanos logs`.

---

## 16. What each role sees

The console shows each person only what their role lets them do.

Your role is always shown at the foot of the sidebar, under your name, and in **Your access** inside Overview.

### Administrator

Sees and does everything described in this manual. **Audit** and **Logs** are theirs alone: an operator and a read-only user see both entries in the sidebar, and inside read that it is not theirs.

### Operator

Runs the machines, their disks and volumes, their consoles and Import. Sees the nodes, the stores, the SAN, the networks and DRS, but does not change them: in Nodes there is no **Empty** and none of the address, token and password forms, and under the timing profiles it says "Only an administrator can change this". In Storage an operator can create volumes; in **Stores** and **SAN** there are no buttons. In **Firewall** an operator reads the groups and rules, with no buttons. In **Alerts** an operator can mark an alert as seen and take the mark off; the rules are read, with no buttons. In **Backups** an operator takes, restores as a new machine, verifies and calls off; plans, stores, protecting, deleting and restoring over the original are for an administrator.

![Nodes as seen by an operator](../img/15-operador-nodos.jpg)

### Read-only

Looks. The sidebar does not show **Import** and Overview does not offer **New VM**. In **Alerts** the alerts and the rules are shown, with no button at all, and so are the backups, plans and stores in **Backups**.

![Overview as seen by a read-only user](../img/15-lector-overview.jpg)

In the detail of a machine there is no power button and no **⋯** menu, nor the **Console** tab; in their place it says that access is read-only. The list of snapshots is shown, without **Take a snapshot**, **Revert** or **Delete**.

![Detail of a machine as seen with read-only access](../img/15-lector-maquina.jpg)

In Storage a read-only user sees the volumes, the stores and the SAN with no button that creates, removes or changes anything.

![Storage as seen with read-only access](../img/15-lector-storage.jpg)

In **Users and roles** they see only their own account, with **Change my password**, and the explanation of the roles. They do not see the other users, the sources or the tokens.

![Users and roles as seen with read-only access](../img/15-lector-cuenta.jpg)

---

## 17. The command line: caimanos

`caimanos` does from a terminal what Havana does, and also serves for scripts. It is a client of the API: it works the same on a node as on your own computer. This manual puts at the end of each chapter the commands that match that screen; here is what is common to all of them. The full reference is in [docs/operations/cli.md](../../operations/cli.md).

### Logging in

```bash
caimanos auth login -u ana      # asks for the password and keeps the session, which lasts a day
caimanos auth whoami
caimanos auth logout
```

Without `-u` it logs in as `admin`. On a node itself, the system's `root` account does not need to log in: `caimanos` uses the node's local door and acts as administrator.

### Which cluster

With nothing said, `caimanos` talks to the node it runs on. From another computer, give it the address with `--api`, or save it in a profile (see [chapter 14](#14-several-clusters-in-one-console)).

```bash
caimanos --api http://10.100.0.250:8765 vm list
```

### Options that work with any command

| Option | What for |
| --- | --- |
| `--api URL` | The API to talk to. Also in `CAIMANOS_API`. |
| `--token TOKEN` | A token instead of the saved session. Better in `CAIMANOS_TOKEN`, which is not left in view. |
| `--profile NAME` | The saved profile to use. |
| `--cluster NAME` | A linked cluster to ask, through the one you talk to. |
| `-o table`, `json`, `yaml`, `value` | How the answer is shown. `table` is for reading; the others, for programs. |
| `-c COLUMN` | Only those columns. |
| `-y` | Does not ask before deleting or changing. Needed in a script. |
| `-q` | Says nothing that is not the answer. |

Each command explains its options with `--help`, for example `caimanos vm create --help`.

### What is in one place and not in the other

| Only in Havana | Only in caimanos |
| --- | --- |
| A machine's interactive console | `vm log`: what the machine has written to its console |
| Importing a disk image | `cluster init` and `cluster join`: founding a cluster and joining a node |
| Topology | `image share`: copying a node's image to the shared store |
| | `vm create --nested`: a machine that can run machines of its own |

> The commands in this manual were checked against the help (`--help`) of `caimanos` 1.5.0 built from this same code. They have not been run one by one in the lab for this manual.
