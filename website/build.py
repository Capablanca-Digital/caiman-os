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
 ('<title>Caimán OS: virtual machines on KVM, without QEMU</title>',
  '<title>Caimán OS: macchine virtuali su KVM, senza QEMU</title>',
  '<title>Caimán OS: máquinas virtuales sobre KVM, sin QEMU</title>'),
 ('content="Caimán OS is an open-source virtualization platform written in Rust. It runs virtual machines directly on KVM, without QEMU. Alpha software, Apache 2.0."',
  'content="Caimán OS è una piattaforma di virtualizzazione open source scritta in Rust. Esegue le macchine virtuali direttamente su KVM, senza QEMU. Software in fase alfa, licenza Apache 2.0."',
  'content="Caimán OS es una plataforma de virtualización de código abierto escrita en Rust. Ejecuta máquinas virtuales directamente sobre KVM, sin QEMU. Software en fase alfa, licencia Apache 2.0."'),
 ('<meta property="og:title" content="Caimán OS: virtual machines on KVM, without QEMU">',
  '<meta property="og:title" content="Caimán OS: macchine virtuali su KVM, senza QEMU">',
  '<meta property="og:title" content="Caimán OS: máquinas virtuales sobre KVM, sin QEMU">'),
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
 ('Caimán OS is an open-source virtualization platform written in Rust. Its own virtual machine monitor talks to the Linux kernel directly, and an API and a web console run on top. This page says what works today and what does not.',
  'Caimán OS è una piattaforma di virtualizzazione open source scritta in Rust. Il suo monitor di macchine virtuali parla direttamente con il kernel Linux, e sopra girano un’API e una console web. Questa pagina dice cosa funziona oggi e cosa no.',
  'Caimán OS es una plataforma de virtualización de código abierto escrita en Rust. Su propio monitor de máquinas virtuales habla directamente con el kernel de Linux, y encima funcionan una API y una consola web. Esta página dice qué funciona hoy y qué no.'),
 ('Download the ISO <small>v1.4.1, 210 MB</small>', 'Scarica la ISO <small>v1.4.1, 210 MB</small>', 'Descargar la ISO <small>v1.4.1, 210 MB</small>'),
 ('>Open the live console</a>', '>Apri la console dal vivo</a>', '>Abrir la consola en vivo</a>'),
 ('>Source on GitHub</a>', '>Codice su GitHub</a>', '>Código en GitHub</a>'),
 ('alt="Havana, the Caimán OS console: CPU and memory of the node, nine virtual machines of which eight are running, and a list of what is not built yet."',
  'alt="Havana, la console di Caimán OS: CPU e memoria del nodo, nove macchine virtuali di cui otto in esecuzione, e un elenco di ciò che non è ancora stato costruito."',
  'alt="Havana, la consola de Caimán OS: CPU y memoria del nodo, nueve máquinas virtuales de las que ocho están en marcha, y una lista de lo que aún no está construido."'),
 ('Havana, the web console. The live one is open to everyone in read-only mode: you can look at a real node, not change it.',
  'Havana, la console web. Quella dal vivo è aperta a tutti in sola lettura: si può guardare un nodo vero, non modificarlo.',
  'Havana, la consola web. La que está en vivo queda abierta a cualquiera en modo de solo lectura: se puede mirar un nodo real, no cambiarlo.'),

 ('<h2>Where it stands</h2>', '<h2>A che punto è</h2>', '<h2>En qué punto está</h2>'),
 ('One node runs virtual machines well. Everything that needs more than one node is still ahead.',
  'Un nodo esegue bene le macchine virtuali. Tutto ciò che richiede più di un nodo deve ancora arrivare.',
  'Un nodo ejecuta bien máquinas virtuales. Todo lo que necesita más de un nodo está todavía por hacer.'),
 ('<h3><i></i>Works today</h3>', '<h3><i></i>Funziona oggi</h3>', '<h3><i></i>Funciona hoy</h3>'),
 ('<b>Virtual machines without QEMU</b><span>A monitor of about 8,500 lines of Rust, with ACPI, PCI, virtio disks and network, and a serial console.</span>',
  '<b>Macchine virtuali senza QEMU</b><span>Un monitor di circa 8.500 righe di Rust, con ACPI, PCI, dischi e rete virtio, e una console seriale.</span>',
  '<b>Máquinas virtuales sin QEMU</b><span>Un monitor de unas 8.500 líneas de Rust, con ACPI, PCI, discos y red virtio, y una consola serie.</span>'),
 ('<b>Guests boot from their own disk</b><span>An unmodified cloud image starts through UEFI firmware. No special kernel, no changes to the image.</span>',
  '<b>I sistemi ospiti partono dal proprio disco</b><span>Un’immagine cloud non modificata si avvia tramite firmware UEFI. Nessun kernel speciale, nessuna modifica all’immagine.</span>',
  '<b>Los sistemas invitados arrancan desde su propio disco</b><span>Una imagen de nube sin modificar arranca mediante firmware UEFI. Sin kernel especial y sin tocar la imagen.</span>'),
 ('<b>Hardware for guests without virtio</b><span>An emulated NVMe disk and an Intel e1000 network card. Tested with Linux guests.</span>',
  '<b>Hardware per i sistemi senza virtio</b><span>Un disco NVMe e una scheda di rete Intel e1000 emulati. Provati con sistemi Linux.</span>',
  '<b>Hardware para sistemas sin virtio</b><span>Un disco NVMe y una tarjeta de red Intel e1000 emulados. Probados con sistemas Linux.</span>'),
 ('<b>Name, network and keys at first boot</b><span>Handed to the guest with cloud-init.</span>',
  '<b>Nome, rete e chiavi al primo avvio</b><span>Consegnati al sistema ospite con cloud-init.</span>',
  '<b>Nombre, red y claves en el primer arranque</b><span>Entregados al sistema invitado con cloud-init.</span>'),
 ('<b>An API and a console</b><span>Create, start, stop and delete virtual machines, and read their console. An administrator password to change anything, read-only for everyone else.</span>',
  '<b>Un’API e una console</b><span>Creare, avviare, fermare ed eliminare macchine virtuali, e leggerne la console. Una password di amministratore per modificare qualsiasi cosa, sola lettura per tutti gli altri.</span>',
  '<b>Una API y una consola</b><span>Crear, arrancar, parar y borrar máquinas virtuales, y leer su consola. Contraseña de administrador para cambiar cualquier cosa, solo lectura para los demás.</span>'),
 ('<b>An installer</b><span>One ISO turns a blank machine into a node.</span>',
  '<b>Un programma di installazione</b><span>Una ISO trasforma una macchina vuota in un nodo.</span>',
  '<b>Un instalador</b><span>Una ISO convierte una máquina vacía en un nodo.</span>'),
 ('<h3><i></i>Not yet</h3>', '<h3><i></i>Non ancora</h3>', '<h3><i></i>Todavía no</h3>'),
 ('<b>Windows guests</b><span>Do not work. The emulated hardware they need is in place and a first boot test is next.</span>',
  '<b>Sistemi Windows</b><span>Non funzionano. L’hardware emulato di cui hanno bisogno c’è già e il prossimo passo è una prima prova di avvio.</span>',
  '<b>Sistemas Windows</b><span>No funcionan. El hardware emulado que necesitan ya está, y lo siguiente es una primera prueba de arranque.</span>'),
 ('<b>More than one node</b><span>No cluster, no high availability, no live migration, no balancing.</span>',
  '<b>Più di un nodo</b><span>Niente cluster, niente alta disponibilità, niente migrazione a caldo, niente bilanciamento.</span>',
  '<b>Más de un nodo</b><span>Sin clúster, sin alta disponibilidad, sin migración en vivo, sin equilibrado.</span>'),
 ('<b>Storage beyond a file</b><span>Each virtual machine has one disk, a file on the node. No snapshots, no replication.</span>',
  '<b>Storage oltre il singolo file</b><span>Ogni macchina virtuale ha un solo disco, un file sul nodo. Niente snapshot, niente replica.</span>',
  '<b>Almacenamiento más allá de un fichero</b><span>Cada máquina virtual tiene un solo disco, un fichero en el nodo. Sin instantáneas y sin réplica.</span>'),
 ('<b>A graphical console</b><span>Guests are reached over the serial console or the network.</span>',
  '<b>Una console grafica</b><span>Ai sistemi ospiti si accede dalla console seriale o dalla rete.</span>',
  '<b>Una consola gráfica</b><span>A los sistemas invitados se llega por la consola serie o por la red.</span>'),
 ('<b>Import from the console</b><span>The console finds virtual machines on other hypervisors, but does not bring them in yet. Their disks are converted from the command line for now.</span>',
  '<b>Importazione dalla console</b><span>La console trova le macchine virtuali su altri hypervisor, ma non le porta ancora dentro. Per ora i loro dischi si convertono dalla riga di comando.</span>',
  '<b>Importación desde la consola</b><span>La consola encuentra máquinas virtuales en otros hipervisores, pero todavía no las trae. Por ahora sus discos se convierten desde la línea de órdenes.</span>'),
 ('<b>Disks from Proxmox and libvirt</b><span>A qcow2 disk is converted to one Caimán runs: compressed images, snapshots and clones included. Checked byte for byte against qemu-img.</span>',
  '<b>Dischi da Proxmox e libvirt</b><span>Un disco qcow2 viene convertito in uno che Caimán esegue: immagini compresse, snapshot e cloni compresi. Verificato byte per byte con qemu-img.</span>',
  '<b>Discos de Proxmox y libvirt</b><span>Un disco qcow2 se convierte en uno que Caimán ejecuta: imágenes comprimidas, instantáneas y clones incluidos. Comprobado byte a byte con qemu-img.</span>'),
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
 ('Tested on one AMD host with two virtual CPUs and 2 GiB of memory. Rocky Linux 8 needs the compatibility variant of the firmware, because its boot loader predates a memory protection that current firmware enforces.',
  'Provati su un solo host AMD, con due CPU virtuali e 2 GiB di memoria. Rocky Linux 8 richiede la variante di compatibilità del firmware, perché il suo boot loader è precedente a una protezione di memoria che il firmware attuale impone.',
  'Probados en un único host AMD, con dos CPU virtuales y 2 GiB de memoria. Rocky Linux 8 necesita la variante de compatibilidad del firmware, porque su cargador de arranque es anterior a una protección de memoria que el firmware actual exige.'),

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
 ('The whole path inside a Caimán virtual machine with UEFI: boot, install, restart, the console and the API answering.',
  'L’intero percorso dentro una macchina virtuale Caimán con UEFI: avvio, installazione, riavvio, console e API che rispondono.',
  'El recorrido completo dentro de una máquina virtual Caimán con UEFI: arranque, instalación, reinicio, y la consola y la API respondiendo.'),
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
 ('In this order. Version numbers mark builds, not maturity, so the plan is written in phases.',
  'In quest’ordine. I numeri di versione indicano le build, non la maturità, quindi il piano è scritto per fasi.',
  'En este orden. Los números de versión marcan compilaciones, no madurez, así que el plan está escrito por fases.'),
 ('<b>Phase 1, now</b><span>Finish the single node: more than one disk per virtual machine, local volumes with snapshots, the installer on physical hardware, TLS for the console.</span>',
  '<b>Fase 1, adesso</b><span>Completare il nodo singolo: più di un disco per macchina virtuale, volumi locali con snapshot, il programma di installazione su hardware fisico, TLS per la console.</span>',
  '<b>Fase 1, ahora</b><span>Terminar el nodo único: más de un disco por máquina virtual, volúmenes locales con instantáneas, el instalador sobre hardware físico, TLS para la consola.</span>'),
 ('<b>Phase 2</b><span>Bring virtual machines in from Proxmox and libvirt, powered off.</span>',
  '<b>Fase 2</b><span>Portare dentro le macchine virtuali da Proxmox e libvirt, a macchina spenta.</span>',
  '<b>Fase 2</b><span>Traer máquinas virtuales desde Proxmox y libvirt, apagadas.</span>'),
 ('<b>Phase 3</b><span>The same from vSphere, then Nutanix, OpenStack and Harvester.</span>',
  '<b>Fase 3</b><span>Lo stesso da vSphere, poi da Nutanix, OpenStack e Harvester.</span>',
  '<b>Fase 3</b><span>Lo mismo desde vSphere, y después desde Nutanix, OpenStack y Harvester.</span>'),
 ('<b>Phase 4</b><span>A cluster. High availability first, so the virtual machines of a failed node restart on another. Then replicated storage, live migration and balancing.</span>',
  '<b>Fase 4</b><span>Un cluster. Prima l’alta disponibilità, così le macchine virtuali di un nodo guasto ripartono su un altro. Poi storage replicato, migrazione a caldo e bilanciamento.</span>',
  '<b>Fase 4</b><span>Un clúster. Primero la alta disponibilidad, para que las máquinas virtuales de un nodo caído vuelvan a arrancar en otro. Después almacenamiento replicado, migración en vivo y equilibrado.</span>'),
 ('<b>Phase 5</b><span>Named users with SPID, CIE and eIDAS sign-in, and audit logging.</span>',
  '<b>Fase 5</b><span>Utenti nominativi con accesso tramite SPID, CIE ed eIDAS, e registro di audit.</span>',
  '<b>Fase 5</b><span>Usuarios nominales con acceso mediante SPID, CIE y eIDAS, y registro de auditoría.</span>'),
 ('<b>Phase 6</b><span>Self-service deployment.</span>', '<b>Fase 6</b><span>Distribuzione in autonomia.</span>', '<b>Fase 6</b><span>Despliegue en autoservicio.</span>'),
 ('The full <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md">roadmap</a> is in the repository, with what is done ticked off.',
  'Il <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md">piano completo</a> (in inglese) è nel repository, con ciò che è stato fatto già spuntato.',
  'El <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md">plan completo</a> (en inglés) está en el repositorio, con lo ya hecho marcado.'),

 ('Caimán OS is free software under the Apache 2.0 license, with no paid edition. Made by Capablanca Digital OÜ. Named after the Cuban crocodile.',
  'Caimán OS è software libero con licenza Apache 2.0, senza edizione a pagamento. Realizzato da Capablanca Digital OÜ. Prende il nome dal coccodrillo cubano.',
  'Caimán OS es software libre con licencia Apache 2.0, sin edición de pago. Hecho por Capablanca Digital OÜ. Lleva el nombre del cocodrilo cubano.'),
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
