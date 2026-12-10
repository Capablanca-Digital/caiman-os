#!/usr/bin/env python3
"""Builds the three language versions of the site from one page.

    python3 website/build.py

src/index.en.html is the page, in English. Each entry below is a piece of it
and its Italian and Spanish. The build stops if a piece is no longer in the
page, so a change to the English cannot leave a translation silently stale.
Output: index.html, it/index.html, es/index.html.
"""
import pathlib, sys

HERE = pathlib.Path(__file__).parent

T = [
 # (English as it appears in the page, Italian, Spanish)
 ('<title>Caimanos: virtual machines on KVM, without QEMU</title>',
  '<title>Caimanos: macchine virtuali su KVM, senza QEMU</title>',
  '<title>Caimanos: máquinas virtuales sobre KVM, sin QEMU</title>'),
 ('content="Caimanos is an open-source virtualization platform written in Rust. It runs virtual machines directly on KVM, without QEMU. Alpha software, Apache 2.0."',
  'content="Caimanos è una piattaforma di virtualizzazione open source scritta in Rust. Esegue le macchine virtuali direttamente su KVM, senza QEMU. Software in fase alfa, licenza Apache 2.0."',
  'content="Caimanos es una plataforma de virtualización de código abierto escrita en Rust. Ejecuta máquinas virtuales directamente sobre KVM, sin QEMU. Software en fase alfa, licencia Apache 2.0."'),
 ('<meta property="og:title" content="Caimanos: virtual machines on KVM, without QEMU">',
  '<meta property="og:title" content="Caimanos: macchine virtuali su KVM, senza QEMU">',
  '<meta property="og:title" content="Caimanos: máquinas virtuales sobre KVM, sin QEMU">'),
 ('content="An open-source virtualization platform written in Rust. Alpha. This page says what works today and what does not."',
  'content="Una piattaforma di virtualizzazione open source scritta in Rust. Alfa. Questa pagina dice cosa funziona oggi e cosa no."',
  'content="Una plataforma de virtualización de código abierto escrita en Rust. Alfa. Esta página dice qué funciona hoy y qué no."'),
 ('<nav aria-label="Sections">', '<nav aria-label="Sezioni">', '<nav aria-label="Secciones">'),
 ('aria-label="Language"', 'aria-label="Lingua"', 'aria-label="Idioma"'),
 ('<a href="#status">Status</a>', '<a href="#status">Stato</a>', '<a href="#status">Estado</a>'),
 ('<a href="#guests">Guests</a>', '<a href="#guests">Sistemi</a>', '<a href="#guests">Sistemas</a>'),
 ('<a href="#install">Install</a>', '<a href="#install">Installare</a>', '<a href="#install">Instalar</a>'),
 ('<a href="#roadmap">Roadmap</a>', '<a href="#roadmap">Piano</a>', '<a href="#roadmap">Plan</a>'),
 ('data-light="Light" data-night="Night"', 'data-light="Chiaro" data-night="Notte"', 'data-light="Claro" data-night="Noche"'),
 ('<span id="theme-label">Light</span>', '<span id="theme-label">Chiaro</span>', '<span id="theme-label">Claro</span>'),

 ('Alpha. For a lab, not for production.', 'Alfa. Per un laboratorio, non per la produzione.', 'Alfa. Para un laboratorio, no para producción.'),
 ('<h1>Virtual machines on KVM, without QEMU.</h1>', '<h1>Macchine virtuali su KVM, senza QEMU.</h1>', '<h1>Máquinas virtuales sobre KVM, sin QEMU.</h1>'),
 ('Caimanos is an open-source virtualization platform written in Rust. Its own virtual machine monitor talks to the Linux kernel directly, and an API and a web console run on top. This page says what works today and what does not.',
  'Caimanos è una piattaforma di virtualizzazione open source scritta in Rust. Il suo monitor di macchine virtuali parla direttamente con il kernel Linux, e sopra girano un’API e una console web. Questa pagina dice cosa funziona oggi e cosa no.',
  'Caimanos es una plataforma de virtualización de código abierto escrita en Rust. Su propio monitor de máquinas virtuales habla directamente con el kernel de Linux, y encima funcionan una API y una consola web. Esta página dice qué funciona hoy y qué no.'),
 ('Download the ISO <small>v1.4.1, 210 MB</small>', 'Scarica la ISO <small>v1.4.1, 210 MB</small>', 'Descargar la ISO <small>v1.4.1, 210 MB</small>'),
 ('>Open the live console</a>', '>Apri la console dal vivo</a>', '>Abrir la consola en vivo</a>'),
 ('>Source on GitHub</a>', '>Codice su GitHub</a>', '>Código en GitHub</a>'),
 ('alt="Havana, the Caimanos console: CPU and memory of the node, nine virtual machines of which eight are running, and a list of what is not built yet."',
  'alt="Havana, la console di Caimanos: CPU e memoria del nodo, nove macchine virtuali di cui otto in esecuzione, e un elenco di ciò che non è ancora stato costruito."',
  'alt="Havana, la consola de Caimanos: CPU y memoria del nodo, nueve máquinas virtuales de las que ocho están en marcha, y una lista de lo que aún no está construido."'),
 ('Havana, the web console. The live one is open to everyone in read-only mode: you can look at a real node, not change it.',
  'Havana, la console web. Quella dal vivo è aperta a tutti in sola lettura: si può guardare un nodo vero, non modificarlo.',
  'Havana, la consola web. La que está en vivo queda abierta a cualquiera en modo de solo lectura: se puede mirar un nodo real, no cambiarlo.'),

 ('<h2>Where it stands</h2>', '<h2>A che punto è</h2>', '<h2>En qué punto está</h2>'),
 ('One node runs virtual machines well, Windows Server included. Three nodes form a cluster, and when one of them dies its virtual machines come back on the others and the console stays reachable. That has been tested in a lab, not yet on physical servers.</p>',
  'Un nodo esegue bene le macchine virtuali, Windows Server compreso. Tre nodi formano un cluster e, quando uno muore, le sue macchine virtuali ripartono sugli altri e la console resta raggiungibile. È stato provato in laboratorio, non ancora su server fisici.</p>',
  'Un nodo ejecuta bien las máquinas virtuales, Windows Server incluido. Tres nodos forman un clúster y, cuando uno muere, sus máquinas virtuales vuelven en los otros y la consola sigue accesible. Está probado en laboratorio, todavía no en servidores físicos.</p>'),
 ('<h3><i></i>Works today</h3>', '<h3><i></i>Funziona oggi</h3>', '<h3><i></i>Funciona hoy</h3>'),
 ('<b>Virtual machines without QEMU</b><span>A monitor of about 8,500 lines of Rust, with ACPI, PCI, virtio disks and network, and a serial console.</span>',
  '<b>Macchine virtuali senza QEMU</b><span>Un monitor di circa 8.500 righe di Rust, con ACPI, PCI, dischi e rete virtio, e una console seriale.</span>',
  '<b>Máquinas virtuales sin QEMU</b><span>Un monitor de unas 8.500 líneas de Rust, con ACPI, PCI, discos y red virtio, y una consola serie.</span>'),
 ('<b>Guests boot from their own disk</b><span>An unmodified cloud image starts through UEFI firmware. No special kernel, no changes to the image.</span>',
  '<b>I sistemi ospiti partono dal proprio disco</b><span>Un’immagine cloud non modificata si avvia tramite firmware UEFI. Nessun kernel speciale, nessuna modifica all’immagine.</span>',
  '<b>Los sistemas invitados arrancan desde su propio disco</b><span>Una imagen de nube sin modificar arranca mediante firmware UEFI. Sin kernel especial y sin tocar la imagen.</span>'),
 ('<b>Hardware for guests without virtio</b><span>An emulated NVMe disk and an Intel e1000 network card. Linux and Windows Server run on them with the drivers they ship with.</span>',
  '<b>Hardware per i sistemi senza virtio</b><span>Un disco NVMe e una scheda di rete Intel e1000 emulati. Linux e Windows Server ci girano con i driver che hanno già.</span>',
  '<b>Hardware para sistemas sin virtio</b><span>Un disco NVMe y una tarjeta de red Intel e1000 emulados. Linux y Windows Server funcionan sobre ellos con los controladores que ya traen.</span>'),
 ('<b>Windows Server 2025</b><span>Boots from an imported disk with its disk, its network and its own management console on the serial port. Installing it from an ISO is not possible yet: bring it in already installed.</span>',
  '<b>Windows Server 2025</b><span>Parte da un disco importato, con disco, rete e la sua console di gestione sulla porta seriale. Installarlo da una ISO non è ancora possibile: va portato dentro già installato.</span>',
  '<b>Windows Server 2025</b><span>Arranca desde un disco importado, con su disco, su red y su propia consola de gestión por el puerto serie. Instalarlo desde una ISO todavía no es posible: hay que traerlo ya instalado.</span>'),
 ('<b>Name, network and keys at first boot</b><span>Handed to the guest with cloud-init. A guest that does not read it gets its address by DHCP, the same one the console shows.</span>',
  '<b>Nome, rete e chiavi al primo avvio</b><span>Consegnati al sistema ospite con cloud-init. Un sistema che non lo legge riceve il suo indirizzo via DHCP, lo stesso che mostra la console.</span>',
  '<b>Nombre, red y claves en el primer arranque</b><span>Entregados al sistema invitado con cloud-init. Un sistema que no lo lee recibe su dirección por DHCP, la misma que muestra la consola.</span>'),
 ('<b>An API and a console</b><span>Create, start, stop and delete virtual machines, and work in their serial console from the browser. An administrator password to change anything, read-only for everyone else.</span>',
  '<b>Un’API e una console</b><span>Creare, avviare, fermare ed eliminare macchine virtuali, e lavorare nella loro console seriale dal browser. Una password di amministratore per modificare qualsiasi cosa, sola lettura per tutti gli altri.</span>',
  '<b>Una API y una consola</b><span>Crear, arrancar, parar y borrar máquinas virtuales, y trabajar en su consola serie desde el navegador. Contraseña de administrador para cambiar cualquier cosa, solo lectura para los demás.</span>'),
 ('<b>An installer</b><span>One ISO turns a blank machine into a node.</span>',
  '<b>Un programma di installazione</b><span>Una ISO trasforma una macchina vuota in un nodo.</span>',
  '<b>Un instalador</b><span>Una ISO convierte una máquina vacía en un nodo.</span>'),
 ('<h3><i></i>Not yet</h3>', '<h3><i></i>Non ancora</h3>', '<h3><i></i>Todavía no</h3>'),
 ('<b>High availability on physical servers</b><span>All of the above was tested with nodes that are themselves virtual machines, on a single NFS server. Physical servers and storage without a single point of failure are still to come.</span>',
  '<b>Alta disponibilità su server fisici</b><span>Tutto questo è stato provato con nodi che sono a loro volta macchine virtuali, su un solo server NFS. Server fisici e uno storage senza un singolo punto di guasto devono ancora arrivare.</span>',
  '<b>Alta disponibilidad en servidores físicos</b><span>Todo lo anterior se probó con nodos que son a su vez máquinas virtuales, sobre un solo servidor NFS. Faltan servidores físicos y un almacenamiento sin punto único de fallo.</span>'),
 ('<b>Balancing nodes automatically</b><span>A virtual machine moves when you ask. Choosing by itself where each one should run, and emptying a node before maintenance, are not started.</span>',
  '<b>Bilanciamento automatico dei nodi</b><span>Una macchina virtuale si sposta quando lo chiedi. Scegliere da solo dove deve stare ciascuna, e svuotare un nodo prima della manutenzione, non sono ancora iniziati.</span>',
  '<b>Equilibrado automático de los nodos</b><span>Una máquina virtual se mueve cuando lo pides. Elegir por sí solo dónde debe estar cada una, y vaciar un nodo antes de un mantenimiento, no están empezados.</span>'),
 ('<b>Storage beyond a file</b><span>Each virtual machine has one disk, a file on its node or on an NFS export. No snapshots, and no replicated storage of its own.</span>',
  '<b>Storage oltre il singolo file</b><span>Ogni macchina virtuale ha un solo disco, un file sul suo nodo o su un export NFS. Niente snapshot e nessuno storage replicato proprio.</span>',
  '<b>Almacenamiento más allá de un fichero</b><span>Cada máquina virtual tiene un solo disco, un fichero en su nodo o en un export NFS. Sin snapshots y sin almacenamiento replicado propio.</span>'),
 ('<b>A graphical console</b><span>Guests are reached over the serial console or the network. Windows too, through the management console it offers on the serial port.</span>',
  '<b>Una console grafica</b><span>Ai sistemi ospiti si accede dalla console seriale o dalla rete. Anche a Windows, tramite la console di gestione che offre sulla porta seriale.</span>',
  '<b>Una consola gráfica</b><span>A los sistemas invitados se llega por la consola serie o por la red. También a Windows, mediante la consola de gestión que ofrece por el puerto serie.</span>'),
 ('<b>Import from the console</b><span>The import page of the console is not connected yet. Bringing a virtual machine in is one call to the API, and its disk has to be copied to the node by hand first.</span>',
  '<b>Importazione dalla console</b><span>La pagina di importazione della console non è ancora collegata. Portare dentro una macchina virtuale è una chiamata all’API, e prima il suo disco va copiato a mano sul nodo.</span>',
  '<b>Importación desde la consola</b><span>La página de importación de la consola todavía no está conectada. Traer una máquina virtual es una llamada a la API, y antes hay que copiar su disco al nodo a mano.</span>'),
 ('<b>Disks from Proxmox and libvirt</b><span>A qcow2 disk becomes a running virtual machine with one call to the API: compressed images, snapshots and clones included. The conversion is checked byte for byte against qemu-img.</span>',
  '<b>Dischi da Proxmox e libvirt</b><span>Un disco qcow2 diventa una macchina virtuale in funzione con una sola chiamata all’API: immagini compresse, snapshot e cloni compresi. La conversione è verificata byte per byte con qemu-img.</span>',
  '<b>Discos de Proxmox y libvirt</b><span>Un disco qcow2 se convierte en una máquina virtual en marcha con una sola llamada a la API: imágenes comprimidas, instantáneas y clones incluidos. La conversión está comprobada byte a byte contra qemu-img.</span>'),
 ('<b>A cluster of nodes</b><span>Three or more nodes keep one shared record and carry on when one of them stops. Every virtual machine can be seen and managed from any node, its console included. Tested with three nodes in a lab.</span>',
  '<b>Un cluster di nodi</b><span>Tre o più nodi tengono un registro condiviso e vanno avanti quando uno si ferma. Ogni macchina virtuale si vede e si gestisce da qualsiasi nodo, console compresa. Provato con tre nodi in laboratorio.</span>',
  '<b>Un clúster de nodos</b><span>Tres o más nodos mantienen un registro compartido y siguen adelante cuando uno se para. Cada máquina virtual se ve y se gestiona desde cualquier nodo, consola incluida. Probado con tres nodos en laboratorio.</span>'),
 ('<b>Shared storage, and moving a machine</b><span>With an NFS export mounted on every node, a virtual machine\'s disk lives where any node can reach it. A stopped virtual machine moves to another node from the console and starts there with the same disk and the same address.</span>',
  '<b>Storage condiviso e spostamento</b><span>Con un export NFS montato su ogni nodo, il disco di una macchina virtuale sta dove qualsiasi nodo può raggiungerlo. Una macchina virtuale spenta si sposta su un altro nodo dalla console e riparte lì con lo stesso disco e lo stesso indirizzo.</span>',
  '<b>Almacenamiento compartido y traslado</b><span>Con un export NFS montado en cada nodo, el disco de una máquina virtual está donde cualquier nodo puede alcanzarlo. Una máquina virtual apagada se mueve a otro nodo desde la consola y arranca allí con el mismo disco y la misma dirección.</span>'),
 ('<b>Moving a machine without stopping it</b><span>A running virtual machine moves to another node while it keeps working. Its memory is copied over as it runs, and it pauses only for the last of it. In our lab, where the nodes are themselves virtual machines, that pause was between 7 and 55 milliseconds, and open connections stayed open. We have not measured it on physical servers yet.</span>',
  '<b>Spostare una macchina senza fermarla</b><span>Una macchina virtuale accesa si sposta su un altro nodo mentre continua a lavorare. La memoria viene copiata mentre è in funzione e la macchina si ferma solo per l’ultima parte. Nel nostro laboratorio, dove i nodi sono a loro volta macchine virtuali, quella pausa è stata tra 7 e 55 millisecondi e le connessioni aperte sono rimaste aperte. Non l’abbiamo ancora misurata su server fisici.</span>',
  '<b>Mover una máquina sin pararla</b><span>Una máquina virtual encendida se mueve a otro nodo mientras sigue trabajando. Su memoria se copia con ella en marcha y solo se detiene para el último resto. En nuestro laboratorio, donde los nodos son a su vez máquinas virtuales, esa pausa fue de entre 7 y 55 milisegundos y las conexiones abiertas siguieron abiertas. Todavía no lo hemos medido en servidores físicos.</span>'),
 ('<b>High availability</b><span>When a node dies, its virtual machines on shared storage start again on the other nodes by themselves. In the lab they were running again 55 seconds after the power was cut, with the NFS server set to give up a dead node after 30 seconds, and about 35 seconds with the fastest of the three timings a cluster can be set to. A node that only loses the cluster\'s network keeps its virtual machines running: nobody takes them while it still writes to the storage. A virtual machine whose monitor crashes is started again on its own node.</span>',
  '<b>Alta disponibilità</b><span>Quando un nodo muore, le sue macchine virtuali su storage condiviso ripartono da sole sugli altri nodi. In laboratorio erano di nuovo in funzione 55 secondi dopo il taglio della corrente, con il server NFS impostato per rilasciare un nodo morto dopo 30 secondi, e circa 35 secondi con il più rapido dei tre profili di tempi che si possono scegliere per il cluster. Un nodo che perde solo la rete del cluster continua a far girare le sue macchine virtuali: nessuno gliele prende finché scrive ancora sullo storage. Una macchina virtuale il cui monitor si blocca viene riavviata sul suo stesso nodo.</span>',
  '<b>Alta disponibilidad</b><span>Cuando un nodo muere, sus máquinas virtuales en almacenamiento compartido arrancan solas en los otros nodos. En el laboratorio volvían a estar en marcha 55 segundos después del corte de corriente, con el servidor NFS ajustado para soltar a un nodo muerto a los 30 segundos, y unos 35 segundos con el más rápido de los tres perfiles de tiempos que se pueden elegir para el clúster. Un nodo que solo pierde la red del clúster mantiene sus máquinas virtuales en marcha: nadie se las quita mientras siga escribiendo en el almacenamiento. Una máquina virtual cuyo monitor se cae se vuelve a arrancar en su propio nodo.</span>'),
 ('<b>A console that does not go down with a node</b><span>There is no management server to protect. Every node carries the console, and the cluster has an address of its own that follows the node leading it. In the lab, cutting the power of that node brought the console back at the same address five seconds later, with the same session.</span>',
  '<b>Una console che non cade insieme a un nodo</b><span>Non c’è un server di gestione da proteggere. Ogni nodo porta con sé la console, e il cluster ha un indirizzo proprio che segue il nodo che lo guida. In laboratorio, tolta la corrente a quel nodo, la console è tornata allo stesso indirizzo cinque secondi dopo, con la stessa sessione.</span>',
  '<b>Una consola que no cae con un nodo</b><span>No hay servidor de gestión que proteger. Cada nodo lleva la consola, y el clúster tiene una dirección propia que sigue al nodo que lo lidera. En el laboratorio, al cortar la corriente de ese nodo, la consola volvió en la misma dirección cinco segundos después, con la misma sesión.</span>'),
 ('<b>A record of what happened</b><span>The cluster writes down what it does to virtual machines and why: a move, a node that went silent, a machine started again somewhere else. Every node tells the same story, including one that was dead while it happened.</span>',
  '<b>Un registro di ciò che è successo</b><span>Il cluster annota quello che fa alle macchine virtuali e perché: uno spostamento, un nodo che smette di rispondere, una macchina riavviata altrove. Ogni nodo racconta la stessa storia, anche quello che era spento mentre accadeva.</span>',
  '<b>Un registro de lo que pasó</b><span>El clúster apunta lo que hace con las máquinas virtuales y por qué: un traslado, un nodo que deja de responder, una máquina arrancada en otro sitio. Todos los nodos cuentan la misma historia, también el que estaba apagado mientras ocurría.</span>'),
 ('<b>Encrypted traffic between nodes</b><span>Nodes talk to each other over TLS, each with a key of its own that never leaves it. The cluster keeps their fingerprints, so there is no certificate authority to guard. A node joins with a token that works once, and a node that is removed is refused from that moment.</span>',
  '<b>Traffico cifrato tra i nodi</b><span>I nodi si parlano su TLS, ciascuno con una chiave propria che non lascia mai il nodo. Il cluster conserva le loro impronte, quindi non c’è un’autorità di certificazione da custodire. Un nodo entra con un token che vale una volta sola, e un nodo rimosso viene rifiutato da quel momento.</span>',
  '<b>Tráfico cifrado entre nodos</b><span>Los nodos se hablan por TLS, cada uno con una clave propia que nunca sale de él. El clúster guarda sus huellas, así que no hay autoridad de certificación que custodiar. Un nodo entra con un token que vale una sola vez, y un nodo expulsado queda rechazado desde ese momento.</span>'),
 ('<b>Networks of the site, with VLANs</b><span>A virtual machine can sit on a network of your own, tagged with a VLAN if you use them, with an address from your DHCP or a fixed one. Its address stays the same when it starts again on another node.</span>',
  '<b>Reti del sito, con VLAN</b><span>Una macchina virtuale può stare su una vostra rete, con l’etichetta VLAN se le usate, e con un indirizzo dal vostro DHCP oppure fisso. L’indirizzo resta lo stesso quando riparte su un altro nodo.</span>',
  '<b>Redes del sitio, con VLAN</b><span>Una máquina virtual puede estar en una red tuya, etiquetada con una VLAN si las usas, con dirección de tu DHCP o fija. La dirección sigue siendo la misma cuando arranca de nuevo en otro nodo.</span>'),
 ('<b>One internal network for the whole cluster</b><span>Virtual machines on different nodes see each other on the internal network, and each one reaches the outside through the node it is on. Between nodes that traffic is not encrypted.</span>',
  '<b>Una sola rete interna per tutto il cluster</b><span>Le macchine virtuali su nodi diversi si vedono sulla rete interna, e ognuna esce verso l’esterno dal nodo su cui si trova. Tra i nodi questo traffico non è cifrato.</span>',
  '<b>Una sola red interna para todo el clúster</b><span>Las máquinas virtuales de nodos distintos se ven en la red interna, y cada una sale al exterior por el nodo en el que está. Entre nodos ese tráfico no va cifrado.</span>'),
 ('<b>A command line</b><span>The <code>caimanos</code> command does what the console does: virtual machines, nodes, the cluster, networks and events. It answers in JSON and with exit codes a script can act on, so other tools can manage a cluster through it.</span>',
  '<b>Una riga di comando</b><span>Il comando <code>caimanos</code> fa quello che fa la console: macchine virtuali, nodi, cluster, reti ed eventi. Risponde in JSON e con codici di uscita su cui uno script può agire, così altri strumenti possono gestire un cluster attraverso di esso.</span>',
  '<b>Una línea de comandos</b><span>El comando <code>caimanos</code> hace lo que hace la consola: máquinas virtuales, nodos, el clúster, redes y sucesos. Responde en JSON y con códigos de salida sobre los que un script puede actuar, así que otras herramientas pueden gestionar un clúster a través de él.</span>'),
 ('<b>Network figures from real hardware</b><span>In our lab, where the nodes are themselves virtual machines, a virtual machine receives at several gigabits per second inside its node and at about 400 Mbit/s from another node. Nothing has been measured on physical servers yet.</span>',
  '<b>Misure di rete su hardware reale</b><span>Nel nostro laboratorio, dove i nodi sono a loro volta macchine virtuali, una macchina virtuale riceve a diversi gigabit al secondo dentro il suo nodo e a circa 400 Mbit/s da un altro nodo. Su server fisici non è ancora stato misurato nulla.</span>',
  '<b>Cifras de red en hardware real</b><span>En nuestro laboratorio, donde los nodos son a su vez máquinas virtuales, una máquina virtual recibe a varios gigabits por segundo dentro de su nodo y a unos 400 Mbit/s desde otro nodo. En servidores físicos todavía no se ha medido nada.</span>'),
 ('<b>HTTPS on the console</b><span>The console and the API answer over plain HTTP. Until a node can serve them with a certificate, put a proxy that has one in front, or keep them on a management network.</span>',
  '<b>HTTPS sulla console</b><span>La console e l’API rispondono in HTTP semplice. Finché un nodo non potrà servirle con un certificato, mettete davanti un proxy che ne abbia uno, oppure tenetele su una rete di gestione.</span>',
  '<b>HTTPS en la consola</b><span>La consola y la API responden por HTTP sin cifrar. Hasta que un nodo pueda servirlas con un certificado, pon delante un proxy que lo tenga, o mantenlas en una red de gestión.</span>'),
 ('<b>Benchmarks</b><span>None published. When there are, they will be measured on this code and reproducible.</span>',
  '<b>Misure di prestazioni</b><span>Nessuna pubblicata. Quando ci saranno, saranno misurate su questo codice e riproducibili.</span>',
  '<b>Mediciones de rendimiento</b><span>Ninguna publicada. Cuando las haya, estarán medidas sobre este código y se podrán reproducir.</span>'),

 ('<h2>Guests that reach a login prompt</h2>', '<h2>Sistemi che arrivano al login</h2>', '<h2>Sistemas que llegan al inicio de sesión</h2>'),
 ('Each one from the image its vendor publishes, unmodified, on its own disk.',
  'Ciascuno dall’immagine pubblicata dal suo produttore, senza modifiche, sul proprio disco.',
  'Cada uno desde la imagen que publica su fabricante, sin modificar, en su propio disco.'),
 ('<span>12 and 13</span>', '<span>12 e 13</span>', '<span>12 y 13</span>'),
 ('<span>22.04 and 24.04</span>', '<span>22.04 e 24.04</span>', '<span>22.04 y 24.04</span>'),
 ('<span>8 and 9</span>', '<span>8 e 9</span>', '<span>8 y 9</span>'),
 ('Tested on one AMD host with two virtual CPUs and 2 GiB of memory. Rocky Linux 8 needs the compatibility variant of the firmware, because its boot loader predates a memory protection that current firmware enforces. Windows Server 2025 was tested from Microsoft’s evaluation disk, with four virtual CPUs and 8 GiB, after turning on its serial management console.',
  'Provati su un solo host AMD, con due CPU virtuali e 2 GiB di memoria. Rocky Linux 8 richiede la variante di compatibilità del firmware, perché il suo boot loader è precedente a una protezione di memoria che il firmware attuale impone. Windows Server 2025 è stato provato dal disco di valutazione di Microsoft, con quattro CPU virtuali e 8 GiB, dopo aver attivato la sua console di gestione seriale.',
  'Probados en un único host AMD, con dos CPU virtuales y 2 GiB de memoria. Rocky Linux 8 necesita la variante de compatibilidad del firmware, porque su cargador de arranque es anterior a una protección de memoria que el firmware actual exige. Windows Server 2025 se probó desde el disco de evaluación de Microsoft, con cuatro CPU virtuales y 8 GiB, después de activar su consola de gestión por el puerto serie.'),

 ('<h2>How it is built</h2>', '<h2>Com’è fatto</h2>', '<h2>Cómo está hecho</h2>'),
 ('<h3>Straight to the kernel</h3>', '<h3>Dritto al kernel</h3>', '<h3>Directo al kernel</h3>'),
 ('The monitor opens <code>/dev/kvm</code> and drives the virtual machine itself. There is no QEMU underneath, and no libvirt between the API and the machine.',
  'Il monitor apre <code>/dev/kvm</code> e governa da solo la macchina virtuale. Sotto non c’è QEMU, e tra l’API e la macchina non c’è libvirt.',
  'El monitor abre <code>/dev/kvm</code> y gobierna él mismo la máquina virtual. Debajo no hay QEMU, y entre la API y la máquina no hay libvirt.'),
 ('<h3>A small set of devices</h3>', '<h3>Pochi dispositivi</h3>', '<h3>Pocos dispositivos</h3>'),
 ('Only what a server guest needs: a serial port, virtio and NVMe disks, virtio and e1000 network cards. Less code to audit and to keep correct.',
  'Solo ciò che serve a un sistema server: una porta seriale, dischi virtio e NVMe, schede di rete virtio ed e1000. Meno codice da verificare e da mantenere corretto.',
  'Solo lo que necesita un sistema de servidor: un puerto serie, discos virtio y NVMe, tarjetas de red virtio y e1000. Menos código que auditar y que mantener correcto.'),
 ('<h3>Standard firmware</h3>', '<h3>Firmware standard</h3>', '<h3>Firmware estándar</h3>'),
 ('Guests boot with edk2, the open UEFI firmware, built from source. The firmware is not ours and we do not pretend it is.',
  'I sistemi ospiti si avviano con edk2, il firmware UEFI aperto, compilato dai sorgenti. Il firmware non è nostro e non fingiamo che lo sia.',
  'Los sistemas invitados arrancan con edk2, el firmware UEFI abierto, compilado desde el código fuente. El firmware no es nuestro y no fingimos que lo sea.'),

 ('<h2>Install a node</h2>', '<h2>Installare un nodo</h2>', '<h2>Instalar un nodo</h2>'),
 ('You need an x86-64 machine with VT-x or AMD-V, 4 GiB of memory, and a disk that can be erased.',
  'Serve una macchina x86-64 con VT-x o AMD-V, 4 GiB di memoria e un disco che si possa cancellare.',
  'Hace falta una máquina x86-64 con VT-x o AMD-V, 4 GiB de memoria y un disco que se pueda borrar.'),
 ('<h3>Download and check the ISO</h3>', '<h3>Scaricare e verificare la ISO</h3>', '<h3>Descargar y comprobar la ISO</h3>'),
 ('</a>, 210 MB. Its SHA-256:</p>', '</a>, 210 MB. Il suo SHA-256:</p>', '</a>, 210 MB. Su SHA-256:</p>'),
 ('<h3>Write it to a USB drive</h3>', '<h3>Scriverla su una chiavetta USB</h3>', '<h3>Grabarla en una memoria USB</h3>'),
 ('<p>Everything on the drive is lost.</p>', '<p>Tutto il contenuto della chiavetta va perso.</p>', '<p>Se pierde todo lo que haya en la memoria.</p>'),
 ('<h3>Boot it and answer five questions</h3>', '<h3>Avviarla e rispondere a cinque domande</h3>', '<h3>Arrancarla y responder a cinco preguntas</h3>'),
 ('The disk, a host name, an administrator password, an optional SSH key, and the network. Nothing is written until you confirm by typing the name of the disk.',
  'Il disco, un nome per l’host, una password di amministratore, una chiave SSH facoltativa e la rete. Non viene scritto nulla finché non si conferma digitando il nome del disco.',
  'El disco, un nombre para el equipo, una contraseña de administrador, una clave SSH opcional y la red. No se escribe nada hasta que se confirma tecleando el nombre del disco.'),
 ('<h3>Open the console</h3>', '<h3>Aprire la console</h3>', '<h3>Abrir la consola</h3>'),
 ('After the restart, browse to the address of the node and sign in as <code>admin</code>.',
  'Dopo il riavvio, aprire nel browser l’indirizzo del nodo e accedere come <code>admin</code>.',
  'Tras el reinicio, abrir en el navegador la dirección del nodo y entrar como <code>admin</code>.'),
 ('<h3>Tested</h3>', '<h3>Provato</h3>', '<h3>Probado</h3>'),
 ('The whole path inside a Caimanos virtual machine with UEFI: boot, install, restart, the console and the API answering.',
  'L’intero percorso dentro una macchina virtuale Caimanos con UEFI: avvio, installazione, riavvio, console e API che rispondono.',
  'El recorrido completo dentro de una máquina virtual Caimanos con UEFI: arranque, instalación, reinicio, y la consola y la API respondiendo.'),
 ('An ISO built by the same workflow that builds the release, downloaded and installed before the version was tagged.',
  'Una ISO prodotta dallo stesso processo che produce la versione pubblicata, scaricata e installata prima di contrassegnare la versione.',
  'Una ISO generada por el mismo proceso que genera la versión publicada, descargada e instalada antes de etiquetar la versión.'),
 ('<h3>Not tested</h3>', '<h3>Non provato</h3>', '<h3>Sin probar</h3>'),
 ('<li>Physical hardware.</li>', '<li>Hardware fisico.</li>', '<li>Hardware físico.</li>'),
 ('<li>Starting the installed system in BIOS mode.</li>', '<li>L’avvio del sistema installato in modalità BIOS.</li>', '<li>El arranque del sistema instalado en modo BIOS.</li>'),
 ('<li>Network cards that need a firmware file. The ISO carries none.</li>',
  '<li>Le schede di rete che richiedono un file di firmware. La ISO non ne contiene.</li>',
  '<li>Las tarjetas de red que necesitan un fichero de firmware. La ISO no incluye ninguno.</li>'),
 ('The <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/docs/operations/iso.md">installation guide</a> has the details, including how to try the ISO without spare hardware.',
  'La <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/docs/operations/iso.md">guida all’installazione</a> (in inglese) contiene i dettagli, compreso come provare la ISO senza hardware a disposizione.',
  'La <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/docs/operations/iso.md">guía de instalación</a> (en inglés) tiene los detalles, incluido cómo probar la ISO sin hardware de sobra.'),

 ('<h2>What comes next</h2>', '<h2>Che cosa viene dopo</h2>', '<h2>Lo que viene después</h2>'),
 ('Version numbers mark builds, not maturity, so the plan is written in phases. They are not strictly in order: the cluster was brought forward.',
  'I numeri di versione indicano le build, non la maturità, quindi il piano è scritto per fasi. L’ordine non è rigido: il cluster è stato anticipato.',
  'Los números de versión marcan compilaciones, no madurez, así que el plan está escrito por fases. El orden no es estricto: el clúster se ha adelantado.'),
 ('<b>Phase 1</b><span>Finish the single node: more than one disk per virtual machine, local volumes with snapshots, the installer on physical hardware, TLS for the console.</span>',
  '<b>Fase 1</b><span>Completare il nodo singolo: più di un disco per macchina virtuale, volumi locali con snapshot, il programma di installazione su hardware fisico, TLS per la console.</span>',
  '<b>Fase 1</b><span>Terminar el nodo único: más de un disco por máquina virtual, volúmenes locales con instantáneas, el instalador sobre hardware físico, TLS para la consola.</span>'),
 ('<b>Phase 2</b><span>Bring virtual machines in from Proxmox and libvirt, powered off. Their disks already come in through the API. Fetching them from the other hypervisor is what is missing.</span>',
  '<b>Fase 2</b><span>Portare dentro le macchine virtuali da Proxmox e libvirt, a macchina spenta. I loro dischi entrano già tramite l’API. Manca andarli a prendere sull’altro hypervisor.</span>',
  '<b>Fase 2</b><span>Traer máquinas virtuales desde Proxmox y libvirt, apagadas. Sus discos ya entran por la API. Falta ir a buscarlos al otro hipervisor.</span>'),
 ('<b>Phase 3</b><span>The same from vSphere, then Nutanix, OpenStack and Harvester.</span>',
  '<b>Fase 3</b><span>Lo stesso da vSphere, poi da Nutanix, OpenStack e Harvester.</span>',
  '<b>Fase 3</b><span>Lo mismo desde vSphere, y después desde Nutanix, OpenStack y Harvester.</span>'),
 ('<b>Phase 4, now</b><span>A cluster with high availability. Nodes form one, virtual machines are managed from any of them, and those of a node that dies come back on the others, on shared NFS storage. Next: physical hardware and encrypted traffic between nodes, then replicated storage, live migration and balancing.</span>',
  '<b>Fase 4, adesso</b><span>Un cluster con alta disponibilità. I nodi ne formano uno, le macchine virtuali si gestiscono da qualsiasi nodo e quelle di un nodo che muore ripartono sugli altri, su storage NFS condiviso. Poi: hardware fisico e traffico cifrato tra i nodi, quindi storage replicato, migrazione a caldo e bilanciamento.</span>',
  '<b>Fase 4, ahora</b><span>Un clúster con alta disponibilidad. Los nodos forman uno, las máquinas virtuales se gestionan desde cualquiera y las de un nodo que muere vuelven en los otros, sobre almacenamiento NFS compartido. Después: hardware físico y tráfico cifrado entre nodos, y luego almacenamiento replicado, migración en vivo y equilibrado.</span>'),
 ('<b>Phase 5</b><span>Named users with SPID, CIE and eIDAS sign-in, and audit logging.</span>',
  '<b>Fase 5</b><span>Utenti nominativi con accesso tramite SPID, CIE ed eIDAS, e registro di audit.</span>',
  '<b>Fase 5</b><span>Usuarios nominales con acceso mediante SPID, CIE y eIDAS, y registro de auditoría.</span>'),
 ('<b>Phase 6</b><span>Self-service deployment.</span>', '<b>Fase 6</b><span>Distribuzione in autonomia.</span>', '<b>Fase 6</b><span>Despliegue en autoservicio.</span>'),
 ('The full <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md">roadmap</a> is in the repository, with what is done ticked off.',
  'Il <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md">piano completo</a> (in inglese) è nel repository, con ciò che è stato fatto già spuntato.',
  'El <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md">plan completo</a> (en inglés) está en el repositorio, con lo ya hecho marcado.'),

 ('Caimanos is free software under the Apache 2.0 license, with no paid edition. Made by Capablanca Digital OÜ. Named after the Cuban crocodile.',
  'Caimanos è software libero con licenza Apache 2.0, senza edizione a pagamento. Realizzato da Capablanca Digital OÜ. Prende il nome dal coccodrillo cubano.',
  'Caimanos es software libre con licencia Apache 2.0, sin edición de pago. Hecho por Capablanca Digital OÜ. Lleva el nombre del cocodrilo cubano.'),
 ('>Releases</a>', '>Versioni</a>', '>Versiones</a>'),
 ('>Issues</a>', '>Segnalazioni</a>', '>Incidencias</a>'),
 ('>Live console</a>', '>Console dal vivo</a>', '>Consola en vivo</a>'),
]

def build():
    src = (HERE / 'src' / 'index.en.html').read_text(encoding='utf-8')
    missing = [en[:70] for en, _, _ in T if en not in src]
    if missing:
        sys.exit('These pieces are no longer in src/index.en.html:\n  ' + '\n  '.join(missing))
    # Every address in the page starts at the root of the site. A page reached
    # through an unexpected address (a server that answers any path with the
    # home page, say) still finds its images, its fonts and the other languages.
    for i, (lang, out, base, path) in enumerate([('en', 'index.html', '/', ''), ('it', 'it/index.html', '/', 'it/'), ('es', 'es/index.html', '/', 'es/')]):
        page = src
        if i:
            for row in T:
                page = page.replace(row[0], row[i])
        page = page.replace('{{LANG}}', lang).replace('{{BASE}}', base).replace('{{PATH}}', path)
        for code in ('en', 'it', 'es'):
            page = page.replace('{{CUR_%s}}' % code, ' aria-current="page"' if code == lang else '')
        if '{{' in page:
            sys.exit('Unfilled placeholder in ' + out)
        target = HERE / out
        target.parent.mkdir(exist_ok=True)
        target.write_text(page, encoding='utf-8')
        print('wrote', out)

if __name__ == '__main__':
    build()
