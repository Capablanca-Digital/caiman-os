# Manual de Havana, la consola de Caimanos

Este manual enseña a usar Havana, la consola web de Caimanos, pantalla por pantalla. Está escrito para quien administra u opera un cluster y no ha visto la consola antes.

- Versión de la consola: 1.3.0 (se lee en el menú de tu cuenta, al pie de la barra lateral).
- Las capturas se tomaron en un cluster de laboratorio de tres nodos (`nodo-1`, `nodo-2`, `nodo-3`). Los nombres, direcciones y cifras que aparecen son de ese laboratorio.
- La consola está en inglés. El manual nombra cada botón y cada rótulo tal como se ve en pantalla, en **negrita**, y lo explica en español.
- Las fechas se muestran con el idioma y el formato del navegador de quien mira.

También en [inglés](../en/README.md).

> **Borrador.** Los apartados marcados con *Pendiente de captura* describen lo que hace la consola según su código, pero todavía no se han recorrido en el laboratorio para este manual.

## Índice

1. [Entrar en Havana](#1-entrar-en-havana)
2. [La pantalla de un vistazo](#2-la-pantalla-de-un-vistazo)
3. [Overview: el resumen](#3-overview-el-resumen)
4. [Virtual machines: las máquinas virtuales](#4-virtual-machines-las-máquinas-virtuales)
5. [Nodes: los nodos del cluster](#5-nodes-los-nodos-del-cluster)
6. [Networks: las redes](#6-networks-las-redes)
7. [Firewall: las reglas entre máquinas](#7-firewall-las-reglas-entre-máquinas)
8. [Storage: volúmenes, almacenes y SAN](#8-storage-volúmenes-almacenes-y-san)
9. [DRS: el reparto de máquinas entre nodos](#9-drs-el-reparto-de-máquinas-entre-nodos)
10. [Activity: lo que ha pasado](#10-activity-lo-que-ha-pasado), [Alerts: lo que pide atención ahora](#alerts-lo-que-pide-atención-ahora) y [Backups: copias de las máquinas guardadas aparte](#backups-copias-de-las-máquinas-guardadas-aparte)
11. [Topology: el cluster en un dibujo](#11-topology-el-cluster-en-un-dibujo)
12. [Import: traer una máquina](#12-import-traer-una-máquina)
13. [Users and roles: quién entra y qué puede hacer](#13-users-and-roles-quién-entra-y-qué-puede-hacer)
14. [Varios clusters en la misma consola](#14-varios-clusters-en-la-misma-consola)
15. [Audit y Logs: quién hizo qué, y qué dijeron los nodos](#15-audit-y-logs-quién-hizo-qué-y-qué-dijeron-los-nodos)
16. [Qué ve cada papel](#16-qué-ve-cada-papel)
17. [La línea de órdenes: caimanos](#17-la-línea-de-órdenes-caimanos)

---

## 1. Entrar en Havana

Havana se abre con un navegador en la dirección de cualquier nodo, puerto 8765. Si el cluster tiene una dirección propia (ver [Nodes](#5-nodes-los-nodos-del-cluster)), conviene abrir la consola en esa dirección: así sigue respondiendo aunque un nodo se pare.

![Pantalla de entrada](../img/01-entrada.jpg)

Nadie entra sin cuenta. La pantalla de entrada pide **Username** y **Password**; **Sign In** entra. La cuenta puede ser:

- `admin`, el administrador con el que se montó el cluster;
- un usuario creado en **Users and roles**;
- una cuenta de un directorio, de un dominio o de los propios nodos, si el administrador añadió ese origen (ver [Sign-in sources](#sign-in-sources-otros-sitios-donde-se-comprueba-la-clave)).

Cinco claves erróneas seguidas hacen que ese nombre tenga que esperar medio minuto.

La sesión dura un día. Cuando caduca, la consola vuelve a la pantalla de entrada con el aviso "Your session ended. Sign in again."

Para salir, pulsa tu nombre, al pie de la barra lateral, y **Sign out**.

### Tema claro y tema nocturno

El botón de la luna (o del sol, según el tema activo), a la derecha de la barra superior, cambia entre los dos temas, **Havana Light** y **Havana Dark**. Lo mismo hace la entrada del menú de tu cuenta. La elección se recuerda en ese navegador. Todas las capturas de este manual están en el tema claro; así se ve el nocturno:

![Overview en el tema nocturno](../img/01-tema-nocturno.jpg)

---

## 2. La pantalla de un vistazo

Todas las pantallas comparten el mismo armazón.

![Overview, con las partes de la pantalla](../img/03-overview.jpg)

**Barra lateral (izquierda).** De arriba abajo:

- **La marca**, Caimanos Havana, y a su lado el botón que pliega la barra y la deja en una tira de iconos. El navegador recuerda cómo la dejaste.
- **El cluster**: el nombre del cluster en el que estás, con un punto verde si contesta y su número de nodos. Al pulsarlo se abre la lista de clusters a los que este navegador está conectado y **Connect a cluster** para añadir otro (ver [capítulo 14](#14-varios-clusters-en-la-misma-consola)). Si el cluster deja de contestar dice **Reconnecting**.
- **Overview**, el resumen del cluster.
- **Compute**: Virtual machines y Nodes, cada una con su número al lado, Networks, Firewall y Storage.
- **Operations**: DRS, Alerts (con el número de las que esperan a alguien), Backups, Activity, Logs, Topology e Import.
- **Access**: Users and roles, y Audit.
- **Tu cuenta**, al pie: tu nombre y tu papel. Al pulsarla se abre un menú con **Users and roles**, el cambio de tema, **Sign out** y la versión de la consola.

**Barra superior.** A la izquierda, el cluster y el grupo en el que estás y, debajo, el título de la página. A la derecha, el buscador (**Search machines, nodes, networks**; la tecla `/` lleva a él desde cualquier página, y elegir una máquina abre su panel), la hora de la última lectura (**Live**, o **Reconnecting** en rojo si el cluster no contesta) y el botón del tema.

**Avisos.** El resultado de cada acción aparece unos segundos en un recuadro abajo a la derecha.

**Pantallas estrechas.** Por debajo de 900 píxeles de ancho la barra lateral se esconde y se abre con el botón de tres rayas de la barra superior.

### Lo mismo con caimanos

Casi todo lo que hace Havana se puede hacer también con `caimanos`, la línea de órdenes. Cada capítulo termina con un apartado como este. Cómo entrar y las opciones comunes están en el [capítulo 17](#17-la-línea-de-órdenes-caimanos).

```bash
caimanos ping            # si la API contesta, y su versión
caimanos auth whoami     # con qué cuenta estás
```

---

## 3. Overview: el resumen

Es la primera pantalla al entrar. Se actualiza sola; la hora de la última lectura está arriba (**Live**).

![Overview](../img/03-overview.jpg)

- **Cuatro tarjetas**: uso de CPU con los hilos y nodos del cluster, memoria usada sobre el total, máquinas virtuales (encendidas y memoria asignada) y nodos que informan. Las de CPU y memoria dibujan cómo ha ido la cifra en la última hora.
- **Health**: un anillo con las máquinas encendidas sobre el total, y cuatro líneas: si la API del nodo contesta, cuántos nodos informan, cuántas máquinas están encendidas y tu nivel de acceso.
- **Resource usage**: gráfico de CPU y memoria de todos los nodos juntos, con lo que cada nodo guarda. Arriba a la derecha eliges cuánto mirar atrás: **1 h**, **1 d**, **7 d** o **30 d**. La línea es la media de cada tramo y la banda sobre ella llega hasta el pico; los dos van en tanto por ciento del total, y al pasar el cursor sale la hora, la media y el pico, con la memoria en GiB. Un hueco es un tramo sin lectura: no se une con una línea. Los puntos en los que no todos los nodos tenían lectura se dejan fuera y se cuentan al pie, para no dibujar una caída que no ocurrió. Si un nodo no contesta, un aviso lo nombra: lo que usó está en su propio disco y falta en el gráfico hasta que vuelva.
- **Tarjeta del nodo**: CPU, memoria y disco del nodo al que está conectada la consola, tiempo encendido, máquinas que lleva y tráfico de red.

Las cifras de uso son lo que cada nodo mide: la CPU que gastan sus procesos y la memoria que tiene entregada. La de una máquina es la memoria que el nodo le ha dado hasta ahora, no la que su sistema dice usar por dentro.
- **Virtual machines**: la lista de máquinas con su estado, vCPU, memoria, dirección y nodo. **New VM** lleva a crear una.
- **Recent activity**: los últimos sucesos. **See all** abre [Activity](#10-activity-lo-que-ha-pasado).

Más abajo, dos listas informativas: lo que se gana con un cluster (alta disponibilidad, traslado en vivo, DRS) y lo que todavía no está construido.

### Overview con caimanos

No hay una orden que reúna el resumen; estas dan las mismas cifras por separado.

```bash
caimanos vm list
caimanos node list
caimanos cluster status
caimanos volume space
```

---

## 4. Virtual machines: las máquinas virtuales

![Lista de máquinas](../img/04-maquinas-lista.jpg)

Arriba, cuatro tarjetas: número de máquinas (encendidas y apagadas), CPU en uso con las vCPU asignadas y los hilos que hay, memoria en uso sobre la del cluster y la asignada, y cuántas máquinas lleva cada nodo.

Debajo, un filtro por nombre o dirección, tres filtros de estado (**All**, **Running**, **Stopped**), un desplegable para ver solo las de un nodo, el botón **Columns** y el botón **New VM**.

La tabla da, por máquina: nombre, estado, nodo, vCPU, CPU que gasta ahora, memoria que tiene entregada sobre la asignada, y dirección. **Columns** enseña u oculta columnas; la forma de arranque y el tiempo encendida están ocultas de entrada. Pulsar una cabecera ordena por esa columna, y otra vez, al revés. El navegador recuerda las columnas y el orden.

A la derecha de cada fila hay dos botones: el de encendido (apaga la máquina de forma ordenada si está encendida, o la enciende si está apagada) y el de consola, que abre el panel en la pestaña Console.

Las casillas de la izquierda eligen varias máquinas a la vez; con alguna marcada aparece una barra con **Start**, **Shut down** y **Restart** para todas las elegidas.

**Estados que puede mostrar una máquina:** Running (encendida), Starting (arrancando), Stopped (apagada), Paused (en pausa), Suspended (suspendida a disco), Recovering (el cluster la está recuperando), Error y Unknown (el cluster no sabe de ella en este momento).

### Crear una máquina

Pulsa **New VM**.

![Formulario New virtual machine](../img/04-maquina-nueva.jpg)

| Campo | Qué es |
|---|---|
| **Name** | Nombre de la máquina. Letras, cifras, guiones, guiones bajos y puntos. |
| **Node** | En qué nodo se crea. Por defecto, el nodo en el que has iniciado sesión. |
| **Network** | La red propia de las máquinas (`default`), detrás de NAT, una red interna con nombre o una de las redes del sitio (ver [Networks](#6-networks-las-redes)). En una red interna con nombre la dirección se puede dejar vacía: toma la primera libre de su rango. |
| **Size** | Small, Medium o Large rellenan vCPU y memoria; también puedes escribirlos a mano en **vCPU** y **Memory, MiB**. |
| **Boot from** | **Its own disk (UEFI)**: arranca de su disco, clonado de una imagen. **Caimanos kernel**: arranca con el núcleo que da Caimanos. |
| **Image** | Fichero del almacén de imágenes. Se clona para esta máquina y se arranca sin modificar. |
| **Disk kept on** | Dónde vive el disco. En un almacén, cualquier nodo puede llevar la máquina: se puede mover y se arranca en otro nodo si el suyo se pierde. En el disco de un nodo, la máquina queda atada a ese nodo. |
| **Disk** | virtio (lo más rápido) o NVMe. |
| **Network card** | virtio (lo más rápido) o e1000. |

| **Network mode** | **NAT**, **Bridge** o **None**. |
| **SSH public key for root** | Opcional. Clave pública con la que entrar como `root` por SSH. |
| **Root password** | Opcional. Clave de `root` dentro de la máquina. |

El formulario va en dos columnas: a la izquierda quién es la máquina y cuánto tiene, a la derecha de dónde arranca y cómo se entra en ella. NVMe y e1000 son para invitados sin controladores virtio, como las máquinas importadas de otro hipervisor.

La clave pública y la clave de `root` se entregan al invitado por cloud-init, junto con su nombre y su dirección.

Pulsa **Create virtual machine**. El botón dice **Creating** mientras se clona la imagen; en el laboratorio tardó unos segundos. Al terminar, la máquina aparece la primera de la lista, ya encendida, con su panel abierto y el aviso "created" abajo a la derecha. Si no elegiste nodo, el cluster la pone en el que tiene más sitio.

![Máquina recién creada](../img/04-maquina-creada.jpg)

Si la máquina no puede arrancar con lo elegido (por ejemplo, falta la imagen en ese nodo), la consola la rechaza y dice por qué.

### El detalle de una máquina

Al pulsar una fila se abre un panel a la derecha. El borde izquierdo del panel se arrastra para darle más o menos ancho, y el navegador lo recuerda.

![Detalle de una máquina](../img/04-maquina-detalle.jpg)

Arriba, el nombre, el identificador, el nodo y el estado. Debajo, tres botones, **Console**, el de la acción más habitual (**Shut down** si está encendida, **Start** si está apagada) y **Move**, y el botón **⋯**, que abre el menú con todas las acciones. Después, siete pestañas:

- **Summary**: CPU y memoria de ahora mismo, con su dibujo; **What it used**, el gráfico de lo que la máquina usó en la última hora, día, 7 días o 30 días (la línea es la media, la banda llega al pico y un hueco es un rato apagada o sin lectura; si corrió en varios nodos, porque se trasladó, sale como una sola serie y el pie dice en cuáles; la memoria es la que el nodo le ha dado, no la que se usa dentro, y se dibuja hasta el 100 % aunque el recuadro del cursor dé la cifra exacta); y los datos de la máquina en cuatro apartados: **Info** (estado, vCPU, memoria, tiempo encendida), **Network** (dirección, MAC, red y tarjeta; el botón de al lado copia la dirección o la MAC), **Placement** (nodo y dónde vive el disco) y **System** (arranque, tipo de disco, fechas de creación y de arranque, identificador).
- **Console**: la consola de la máquina: su puerto serie y, si tiene pantalla, su pantalla.
- **Disks**: el disco de arranque y los volúmenes conectados, con **Add a disk**.
- **Network**: sus tarjetas de red, con **Add a card** (ver [Las tarjetas de red de una máquina](#las-tarjetas-de-red-de-una-máquina)).
- **Snapshots**: sus instantáneas (ver [Las instantáneas de una máquina](#las-instantáneas-de-una-máquina)).
- **Firewall**: sus grupos y lo que las reglas le dejan (ver [capítulo 7](#7-firewall-las-reglas-entre-máquinas)).
- **History**: lo que le ha pasado.

![Consola serie](../img/04-maquina-consola.jpg)

En **Console** se lee lo que la máquina escribe por su puerto serie. Para enviarle una línea, escríbela abajo y pulsa **Send** o Intro. Quien tiene papel de solo lectura no ve consolas.

**La pantalla de la máquina.** Una máquina creada con pantalla (`caimanos vm create --display`, o `caimanos vm set NOMBRE --display on` con ella apagada) enseña en **Console** dos botones, **Screen** y **Serial port**. **Screen** es lo que su sistema dibuja, tal como lo dibuja: es la manera de usar un Windows, que por el puerto serie apenas dice nada.

![La pantalla de una máquina con Windows](../img/04-maquina-pantalla.jpg)

- Arriba dice **Live** y el tamaño de la pantalla. **Screen off** quiere decir que el sistema aún no ha empezado a dibujar, o ha dejado de hacerlo.
- Para usar el teclado y el ratón, pulsa sobre la pantalla: desde ese momento son de la máquina, y el pie lo dice. **Escape** te los devuelve. Es así porque el ratón de la máquina solo sabe cuánto se ha movido, no dónde está el puntero.
- Las teclas que tu navegador o tu escritorio se quedan tienen un botón cada una: **Ctrl+Alt+Del**, **Win**, **Esc** y **Alt+Tab**.
- **Large** lleva la pantalla a toda la ventana; **Back to the panel** la devuelve.
- La máquina lee teclas, no letras: escribe con la distribución de teclado que tenga puesta su sistema, no con la tuya.
- Si dice que el monitor es anterior a esta función, apaga la máquina y enciéndela una vez.
- Lo que se teclea no se guarda. En **Audit** queda quién abrió la pantalla de qué máquina, como con la consola serie.

### El menú de acciones

Se abre con el botón **⋯** del panel.

![El menú de acciones](../img/04-maquina-acciones.jpg)

Una acción que no se puede hacer ahora sigue en la lista, en gris, y dice por qué (por ejemplo, "It is already on" o "Stop it first").

**Power**

| Acción | Qué hace |
|---|---|
| **Start** | La enciende. Si estaba suspendida, se llama **Start from where it was** y sigue desde ese momento. |
| **Shut down** | Pide a su sistema que se apague. |
| **Restart** | La apaga y la vuelve a encender. |
| **Force stop** | La para de golpe, como tirar del cable. Pide confirmación. |
| **Reset** | La para de golpe y la arranca de nuevo. Pide confirmación. |

**Hold**

| Acción | Qué hace |
|---|---|
| **Pause** / **Continue** | La detiene en memoria donde está, y la reanuda. |
| **Suspend to disk** | Guarda su estado y libera su memoria. |

**Move and copy**

| Acción | Qué hace |
|---|---|
| **Move to another node** | Encendida, sigue funcionando mientras se traslada. Apagada, llega apagada y se enciende allí. |
| **Clone** | Una máquina nueva con una copia de sus discos. Pide que esté apagada, salvo que se clone desde una de sus instantáneas. |
| **Take a snapshot** | Guarda la máquina como está ahora para poder volver a ese momento. Ver [Las instantáneas de una máquina](#las-instantáneas-de-una-máquina). |

**Cambios**

| Acción | Qué hace |
|---|---|
| **Edit** | Nombre, procesadores, memoria, tarjeta de red y tipo de disco. Pide que esté apagada. |
| **Change where it may be** | En qué nodos puede estar y de qué máquinas debe mantenerse separada. Solo en un cluster. |
| **Delete** | Borra la máquina y los discos creados con ella. Pide confirmación. |

Con la máquina apagada el menú cambia: lo que pide que esté encendida queda en gris ("Only while it is running") y se activan **Clone** y **Edit**.

![El menú de acciones de una máquina apagada](../img/04-maquina-acciones-apagada.jpg)

### Mover una máquina a otro nodo

El botón **Move** del panel, o **⋯**, **Move to another node**. Elige el nodo de destino y pulsa **Move**; **Leave it here** cierra sin mover.

![Mover una máquina](../img/04-maquina-mover.jpg)

Una máquina encendida sigue funcionando mientras su memoria se copia al otro nodo y solo se para un momento al final. Su dirección y sus conexiones abiertas van con ella, y su disco se queda en el almacén compartido. Si el otro nodo no puede recibirla, sigue en el suyo. **How it is moved** despliega las opciones del traslado.

En el laboratorio, mover una máquina de 1 GiB recién arrancada tardó 2,4 segundos y la tuvo parada 18 milisegundos. Es una medida de un laboratorio anidado, tomada del historial de la propia máquina, no una cifra que esperar en otro sitio.

### Los discos y el historial de una máquina

Los discos están en la pestaña **Disks** y lo que le ha pasado a la máquina, en **History**.

![La pestaña Disks de una máquina](../img/04-maquina-discos-historia.jpg)

- **Disks**: el disco de arranque (se borra con la máquina) y los volúmenes conectados. **Add a disk** conecta otro y **Detach** lo desconecta; las dos cosas piden la máquina apagada. Un volumen creado aparte se conserva cuando se borra la máquina.
- **History**: los sucesos de esa máquina, los mismos que en [Activity](#10-activity-lo-que-ha-pasado): cuándo se creó y en qué nodo, traslados, apagados, volúmenes conectados.

#### Añadir un disco

Con la máquina apagada, pulsa **Add a disk**.

![Añadir un disco a una máquina](../img/04-maquina-disco-nuevo.jpg)

- **A new disk**: un disco vacío del tamaño que pongas en **Size, GiB**. Se guarda junto al disco de la máquina y se borra con ella.
- **A volume there is**: conecta un volumen que ya existe en Storage.

Pulsa **Add**. El disco aparece en la lista con dos botones: **Detach and keep** lo desconecta y lo deja como volumen en Storage; **Delete** lo borra con lo que tenga, tras pedir confirmación.

![Disco recién añadido](../img/04-maquina-disco-creado.jpg)

### Las tarjetas de red de una máquina

Una máquina puede estar en varias redes a la vez: tiene hasta ocho tarjetas. Están en la pestaña **Network**.

![La pestaña Network de una máquina con tres tarjetas](../img/04-maquina-tarjetas.jpg)

- **First card** es la tarjeta de siempre, en la red propia de las máquinas, en una red interna con nombre o en una red del sitio. Por ella salen la puerta de enlace y los servidores de nombres. Se cambia de red o de dirección con **Edit**, no aquí, y no se puede quitar.
- **Card 1**, **Card 2**… son las tarjetas de más. Cada una va en una [red del sitio o en una red interna con nombre](#6-networks-las-redes), y la máquina tiene una sola tarjeta en cada red. Traen su dirección y nada más: la salida sigue siendo la de la primera tarjeta, para que la máquina no acabe con dos puertas de enlace.

De cada tarjeta se ve la red, con su VLAN si la tiene, la dirección (o **From that network's DHCP** si no se le fijó ninguna) y la MAC. Si la red de una tarjeta no llega al nodo donde está la máquina, la tarjeta lo dice en rojo (ver [Cuando una red no llega a un nodo](#cuando-una-red-no-llega-a-un-nodo)).

#### Añadir una tarjeta

Con la máquina apagada, pulsa **Add a card**.

![Añadir una tarjeta de red a una máquina](../img/04-maquina-tarjeta-nueva.jpg)

- **Network**: una red del sitio o una red interna con nombre en la que la máquina aún no tenga tarjeta. La lista dice la clase de cada una.
- **Address**: una dirección del rango de esa red. En una red del sitio, vacío hace que la máquina se la pida al DHCP de esa red; Caimanos no reparte direcciones en las redes del sitio, así que si esa red no tiene DHCP, fija la dirección. En una red interna con nombre, vacío le da la primera dirección libre del rango.

![Añadir una tarjeta en una red interna sin salida](../img/04-maquina-tarjeta-interna.jpg)

Pulsa **Add**. Si la dirección no es de esa red o ya es de otra máquina, el nodo lo dice y no se añade nada. El sistema de la máquina toma la tarjeta en su siguiente arranque, por su semilla (cloud-init); un sistema que no lee semilla ve la tarjeta y hay que configurarla desde dentro.

**Take away** quita una tarjeta de más, tras pedir confirmación; su dirección queda libre. Las demás conservan su número y su sitio en la máquina, así que dentro no cambian de nombre.

El botón **Add a card** está apagado, y dice por qué al pasar el ratón, cuando la máquina está encendida o suspendida, cuando arranca del núcleo de Caimanos (esas máquinas tienen una sola tarjeta), cuando ya tiene ocho o cuando no queda ninguna red libre.

Una máquina con varias tarjetas solo se crea, se traslada o se recupera en un nodo al que lleguen **todas** sus redes; un traslado rechazado nombra la tarjeta y la red. Las reglas del [Firewall](#7-firewall-las-reglas-entre-máquinas) valen para cada una de sus tarjetas. Todavía no se puede: una tarjeta de más en la red `default`, enviar a otro cluster una máquina con varias tarjetas (hay que quitarlas antes), y un clon nace solo con la primera.

Con `caimanos`: `caimanos vm nic list|add|remove`, y `caimanos vm create` con `--network` repetido para crearla ya con varias.

#### Lo que lleva una tarjeta

Con la máquina encendida, cada tarjeta dice lo que lleva ahora: **In** lo que entra en la máquina, **Out** lo que sale de ella, en Mbit/s, y **Dropped** las tramas tiradas (en rojo si hay alguna). El nodo lo cuenta cada cinco segundos y la pestaña se refresca sola.

![Una tarjeta con su tráfico, su límite y su espejo](../img/04-tarjeta-trafico.jpg)

Debajo de cada tarjeta un administrador tiene tres botones: **Limit**, **Capture** y **Mirror**.

#### Limitar la velocidad de una tarjeta

**Limit** sujeta la tarjeta a una velocidad, la primera incluida, por separado hacia dentro de la máquina y hacia fuera.

![Poner un límite a una tarjeta](../img/04-tarjeta-limite.jpg)

Escribe la velocidad en bits por segundo: `500K`, `200M`, `1G`. Un campo vacío es sin límite, y con los dos vacíos la tarjeta vuelve a ir todo lo rápido que puede. Vale desde el momento, con la máquina encendida o apagada, y va con la máquina al nodo que la lleve. Lo que pasa del límite espera un instante y después se tira: se ve en **Dropped**. La tarjeta dice **Held to…** mientras lo tenga.

#### Capturar lo que lleva una tarjeta

**Capture** guarda en un fichero para Wireshark todo lo que la tarjeta lleva, en los dos sentidos. Solo con la máquina encendida.

- **For how long, in seconds**: hasta 300.
- **At most, in megabytes**: 100 si no dices otra cosa. Acaba con lo que llegue antes.
- **Only to or from this address** y **Only this TCP or UDP port**: para quedarse solo con una parte.

Pulsa **Start capturing**. Mientras dura se ve la cuenta de tramas, y **Stop now** la corta.

![Una captura en marcha](../img/04-tarjeta-capturando.jpg)

Al acabar, **Download the file** baja el fichero (`máquina-nicN.pcap`). El nodo lo guarda una hora; al volver a abrir **Capture** en esa hora sigue ahí.

![Una captura acabada, con su fichero](../img/04-tarjeta-captura-acabada.jpg)

Una captura enseña lo que la máquina dice a otros: solo la hace un administrador, y quién la pidió queda en los sucesos del cluster. Una tarjeta tiene una captura a la vez. Si la máquina se traslada a medias, la captura acaba en el nodo de origen y su fichero no viaja.

#### Copiar una tarjeta a otra máquina (espejo)

**Mirror** copia todo lo que una tarjeta lleva, en los dos sentidos, a una tarjeta de otra máquina: un analizador o un detector de intrusos.

![Copiar una tarjeta a otra máquina](../img/04-tarjeta-espejo.jpg)

- **Copy it to the machine**: la lista trae solo las máquinas encendidas en el mismo nodo, porque la copia la hace el nodo.
- **To its card number**: 0 es su primera tarjeta. Mejor una tarjeta que esa máquina no use para otra cosa.

Pulsa **Start copying**. La tarjeta dice **Copied to…** mientras dure. Si la máquina que recibe se apaga, dice **To be copied to…** con el motivo, y vuelve sola cuando se enciende. Mientras haya un espejo, ninguna de las dos máquinas se traslada a otro nodo. Para quitarlo, pulsa **Mirror** otra vez y **Stop copying**. Solo administradores; queda en los sucesos.

#### Un tronco: varias redes por una tarjeta

Un router, un cortafuegos o una máquina que aloja otras puede necesitar más redes que tarjetas. En **Add a card**, elige **A trunk: several networks**: una sola tarjeta que lleva varias redes del sitio a la vez, cada una con su etiqueta de VLAN.

![Dar un tronco a una máquina](../img/04-tarjeta-tronco-nuevo.jpg)

- **Networks it carries with their VLAN tags**: marca las redes. Solo salen las redes del sitio que tienen VLAN.
- **One network more, without a tag**: como mucho una red más cuyas tramas van sin etiqueta. Con **None**, lo que la máquina manda sin etiqueta no va a ninguna parte.

Pulsa **Add the trunk**. Lo que cambia respecto a una tarjeta corriente:

- La máquina se configura desde dentro, con una interfaz por VLAN. Caimanos no da dirección a un tronco.
- **El cortafuegos de las máquinas no mira dentro de un tronco.** Filtrar ahí es trabajo de la propia máquina.
- La máquina solo arranca y se traslada a nodos que lleven todas esas redes.
- Un tronco no se cambia: se quita con **Take away** y se da otro con la lista nueva.

![Una máquina con un tronco](../img/04-tarjeta-tronco.jpg)

Con `caimanos`: `caimanos vm nic set` (límite), `caimanos vm nic capture`, `caimanos vm nic mirror` y `caimanos vm nic add --trunk`.

### Las instantáneas de una máquina

Una instantánea guarda la máquina como está en un momento: todos sus discos, sus procesadores y su tamaño de memoria. Sirve para volver a ese momento, por ejemplo antes de una actualización. Están en la pestaña **Snapshots** del panel. Cada máquina puede tener hasta 32.

![La pestaña Snapshots sin ninguna instantánea](../img/04-instantaneas-vacia.jpg)

#### Tomar una instantánea

Pulsa **Take a snapshot** en la pestaña, o **⋯**, **Take a snapshot**: las dos cosas abren el mismo formulario.

![Take a snapshot en el menú de acciones](../img/04-instantaneas-menu.jpg)

- **Name**: el nombre con el que la reconocerás. No se puede repetir en la misma máquina.
- **Description, if any**: una línea libre.
- **With its memory**: solo sale con la máquina encendida. Guarda también lo que la máquina tiene en memoria.

![Formulario para tomar una instantánea de una máquina encendida](../img/04-instantanea-tomar.jpg)

Lo que pasa depende de cómo esté la máquina y de dónde tenga el disco:

| La máquina está | Qué se guarda | Qué notas |
|---|---|---|
| Apagada | Sus discos tal como están. | Donde el almacén puede compartir bloques es inmediato. Donde no, se copia cada disco entero y hay que esperar; la consola espera contigo. |
| Encendida, sin **With its memory** | Sus discos como quedarían tras un corte de luz en ese instante. | Se para una fracción de segundo y sigue. |
| Encendida, con **With its memory** | Sus discos y su memoria. | Se para mientras se escribe su memoria (segundos, más cuanta más memoria tenga) y sigue. |

Una máquina encendida solo se puede tomar si su almacén puede compartir bloques (XFS con reflink o btrfs, también por NFS 4.2). Si no puede, el nodo lo rechaza antes de tocar la máquina y el formulario enseña su explicación: apágala y tómala entonces. Tampoco se toma encendida una máquina con disco NVMe o tarjeta e1000, ni ninguna con el disco en un almacén sobre LUN o en un dispositivo.

Al terminar, la instantánea sale en la lista y un aviso dice cuánto estuvo parada la máquina.

![Instantánea recién tomada con la máquina encendida](../img/04-instantanea-tomada.jpg)

En el laboratorio, con una máquina de 1 GiB y disco de 3 GiB en un almacén XFS servido por NFS, la instantánea sin memoria la tuvo parada 48 milisegundos y la que guarda memoria, 3,9 segundos. Son medidas de un laboratorio anidado con la máquina recién arrancada: con la memoria llena, la segunda llegó a unos 10 segundos.

![Formulario con With its memory marcado](../img/04-instantanea-tomar-memoria.jpg)

#### La lista

![Lista de instantáneas de una máquina](../img/04-instantaneas-lista.jpg)

Cada instantánea dice cuándo se tomó y quién la pidió, qué guarda (**Disks** o **Disks and memory**, y **taken while running** si la máquina estaba encendida), cuánto ocupan sus discos y si comparte bloques con ellos (**sharing blocks with the disks**: solo ocupa lo que cambie desde entonces) o es una copia entera (**a whole copy**).

En un almacén sobre LUN no hay ficheros ni bloques que compartir: la instantánea es una copia entera de cada disco, guardada en el mismo almacén, y solo se toma con la máquina apagada. Tomarla y volver a ella tardan lo que tarde copiar los discos, y volver necesita sitio en el almacén para una copia más mientras dura. No se toma de una máquina que tiene discos en un LUN y discos en ficheros a la vez, y de estas instantáneas no se clona.

#### Volver a una instantánea

**Revert** pide la máquina apagada; encendida, el botón está en gris ("Stop it first"). Pide confirmación, porque lo que los discos tienen ahora se pierde. La instantánea se queda y se puede volver a ella más veces.

Si la instantánea guarda memoria, eliges cómo volver:

- **Go on from that moment**: la máquina queda suspendida como estaba entonces, y al encenderla sigue desde ahí, con sus programas abiertos.
- **Its disks only**: se deja fuera la memoria. La máquina arranca de nuevo desde esos discos, como tras un corte de luz.

![Volver a una instantánea que guarda memoria](../img/04-instantanea-volver.jpg)

Tras volver con memoria la máquina aparece **Suspended** y el botón de encendido se llama **Start from where it was**.

![Máquina suspendida en el momento de la instantánea](../img/04-instantanea-suspendida.jpg)

Volver también pone los procesadores y la memoria que la máquina tenía entonces. Una máquina suspendida puede volver a una instantánea: pierde lo que tenía en memoria al suspenderla, y la confirmación lo avisa.

#### Clonar desde una instantánea

**Clone**, en la fila de la instantánea, o **⋯**, **Clone** y elegirla en **From**. La máquina nueva sale de los discos que guarda la instantánea, con los procesadores y la memoria de entonces. La máquina original no se toca y puede seguir encendida: así se saca una copia de una máquina sin pararla.

![Clonar desde una instantánea con la máquina encendida](../img/04-instantanea-clonar.jpg)

Con la máquina encendida o suspendida, la opción de clonarla "as it is now" está en gris y solo se puede elegir una instantánea. La memoria que guarde la instantánea no se usa: el clon es otra máquina en la red, con otra dirección, y arranca de cero.

![Clon hecho desde una instantánea](../img/04-instantanea-clon-hecho.jpg)

En el laboratorio, clonar desde una instantánea una máquina con tres discos (6, 1 y 1 GiB) tardó 2,6 segundos en un almacén XFS por NFS, compartiendo bloques, y 17,8 segundos una de dos discos en un almacén ext4, con copia entera. Son medidas de un laboratorio anidado.

#### Borrar una instantánea

**Delete**, en su fila. La máquina no se toca; lo que se pierde es poder volver a ese momento.

![Confirmación de borrar una instantánea](../img/04-instantanea-borrar.jpg)

### Editar una máquina

Con la máquina apagada, **⋯**, **Edit**.

![Editar una máquina](../img/04-maquina-editar.jpg)

Se puede cambiar el nombre, las vCPU, la memoria, la tarjeta de red, el tipo de disco, la red y la dirección. **Save** guarda; los cambios valen desde el siguiente arranque.

### Dónde puede estar una máquina

**⋯**, **Change where it may be**.

![Reglas de colocación](../img/04-maquina-colocacion.jpg)

- Nodos en los que puede estar: marca los nodos en los que puede estar. Sin ninguno marcado, puede estar en cualquiera.
- **Group kept on different nodes**: las máquinas con el mismo nombre de grupo se mantienen en nodos distintos, por ejemplo dos réplicas de un mismo servicio.

Al guardar no se mueve nada: las reglas cuentan la próxima vez que la máquina se coloque o se traslade.

### Clonar una máquina

Con la máquina apagada, **⋯**, **Clone**. Pon el nombre de la copia y pulsa **Clone**. Si la máquina tiene instantáneas, el formulario enseña además **From**, para clonar desde una de ellas: ver [Clonar desde una instantánea](#clonar-desde-una-instantánea).

![Clonar una máquina](../img/04-maquina-clonar.jpg)

Se copian todos sus discos, en el mismo nodo y el mismo almacén. La copia arranca cuando está lista, con una dirección propia. Donde el almacén no puede compartir bloques, los discos grandes tardan.

![Clon terminado y encendido](../img/04-maquina-clon-hecho.jpg)

En el laboratorio, el clon de una máquina con un disco de 3 GiB estaba encendido unos 20 segundos después.

Los discos de más del clon son suyos y se borran con él, aunque en el original fueran un volumen creado aparte; ese volumen no se toca. No se clona una máquina que tenga como disco un dispositivo del nodo, ni una que arranque de un almacén sobre LUN y tenga más de un disco.

### Borrar una máquina

**⋯**, **Delete**.

![Confirmación de borrar una máquina](../img/04-maquina-borrar.jpg)

No se puede deshacer. Con la máquina se borran sus discos, salvo los volúmenes creados aparte: esos se desconectan y se quedan en Storage. La confirmación los nombra. Sus instantáneas se borran con ella, y la confirmación dice cuántas son. **Keep it** cierra sin borrar.

![Confirmación de borrar una máquina que tiene una instantánea](../img/04-maquina-borrar-instantaneas.jpg)

### Las máquinas con caimanos

Una máquina se nombra por su id o por su nombre. Si dos máquinas se llaman igual, hay que usar el id.

```bash
caimanos vm list
caimanos vm show manual-vm-1
caimanos image list                      # las imágenes de las que se puede crear

# Crear: 1 procesador, 1 GiB, arranque UEFI desde la imagen, disco en el almacén shared
caimanos vm create manual-vm-1 --cpus 1 --memory 1G \
    --image debian-12.img --firmware --storage shared --ssh-key ~/.ssh/id_ed25519.pub

# Encendido
caimanos vm start manual-vm-1
caimanos vm stop manual-vm-1             # pide al sistema que se apague
caimanos vm reboot manual-vm-1
caimanos vm reset manual-vm-1            # como el botón de reset
caimanos vm pause manual-vm-1
caimanos vm continue manual-vm-1
caimanos vm suspend manual-vm-1          # guarda a disco; start la reanuda
caimanos vm kill manual-vm-1             # como tirar del cable

# Mover a otro nodo sin pararla
caimanos vm move manual-vm-1 --to nodo-2

# Discos, historial y lo que escribe en su consola
caimanos vm disk list manual-vm-1
caimanos vm disk add manual-vm-1 --size 10G
caimanos vm history manual-vm-1
caimanos vm log manual-vm-1 -n 50

# Editar (apagada): procesadores, memoria, nombre
caimanos vm set manual-vm-1 --cpus 2 --memory 2G
caimanos vm set manual-vm-1 --name manual-vm-2

# Dónde puede estar (vale también encendida)
caimanos vm set manual-vm-1 --nodes nodo-1,nodo-2
caimanos vm set manual-vm-1 --apart web

# Instantáneas: tomar (con --memory, también su memoria), listar, volver y borrar
caimanos vm snapshot take manual-vm-1 --name antes-de-actualizar
caimanos vm snapshot take manual-vm-1 --name en-marcha --memory
caimanos vm snapshot list manual-vm-1
caimanos vm snapshot revert manual-vm-1 antes-de-actualizar
caimanos vm snapshot revert manual-vm-1 en-marcha --disks-only
caimanos vm snapshot delete manual-vm-1 antes-de-actualizar

# Clonar (apagada, o desde una instantánea aunque esté encendida) y borrar
caimanos vm clone manual-vm-1 --name manual-vm-copia
caimanos vm clone manual-vm-1 --name manual-vm-copia-2 --snapshot antes-de-actualizar
caimanos vm delete manual-vm-1
```

La consola gráfica de la máquina solo existe en Havana. `vm log` enseña lo que la máquina ha escrito en su consola, sin poder teclear en ella.

---

## 5. Nodes: los nodos del cluster

![Nodes](../img/05-nodos.jpg)

Arriba se lee cuántos miembros tiene el cluster y cuál lo dirige (**led by**). Cuatro tarjetas dan los nodos que informan, la CPU y la memoria en uso en todo el cluster y las máquinas que hay. Debajo, la dirección del cluster y en qué nodo está ahora, y cómo hablan los miembros entre sí.

La tabla da, por nodo: nombre y dirección, estado, relación con el almacén compartido (**Writing** cuando lo está usando con normalidad), papel (**Leader** o **Member**), CPU y memoria en uso con su barra, máquinas que lleva, tiempo encendido y el botón **Empty**. Pulsar una cabecera con flechas ordena la tabla por esa columna; lo mismo vale en las tablas de Networks, Firewall, Storage, DRS y Users.

### Detalle de un nodo

Pulsa el nombre de un nodo.

![Detalle de un nodo](../img/05-nodo-detalle.jpg)

Muestra su estado, papel, dirección, identificador de miembro, uso de procesador y de memoria, cuánta memoria y cuántos procesadores se han dado a sus máquinas y hasta cuánto se puede dar (esos límites se fijan en [DRS](#9-drs-el-reparto-de-máquinas-entre-nodos)), si acepta máquinas nuevas, y la lista de sus máquinas con dónde vive el disco de cada una.

Bajo los datos, **What it used** dibuja la CPU y la memoria de ese nodo con el mismo selector de **1 h**, **1 d**, **7 d** y **30 d** que la página Overview. Cada nodo guarda treinta días de lo suyo; si el nodo estuvo apagado, ese tramo queda vacío.

Las máquinas con el disco en el propio nodo se quedan en él cuando se vacía, y no se arrancan en otro nodo si este se pierde.

### La red de un nodo

En el detalle del nodo, **Its network** enseña lo que el propio nodo dice de su red: cada tarjeta, el bond y el puente, con su estado (**Up** con la velocidad, **No cable**, **Down**), el tamaño de las tramas, dentro de qué está cada cosa y qué dirección lleva. La frase de arriba lo resume: por qué puente salen las máquinas, sobre qué tarjeta o bond, y cuál es la salida del nodo. Un nodo con una sola tarjeta bajo el puente lo dice sin rodeos: si esa tarjeta o su cable falla, el nodo queda aislado.

![La red de un nodo, con un bond bajo el puente](../img/05-nodo-red.jpg)

El administrador tiene debajo hasta tres botones, según lo que el nodo tenga:

- **Make the bridge**, en un nodo que se instaló sin puente.
- **Add a second card**, cuando el puente sale por una sola tarjeta y hay otra libre (en ningún puente y sin dirección). Las dos quedan en un bond bajo el puente. **One works, the other waits** no pide nada al conmutador; **LACP** exige que el conmutador tenga los dos puertos como un grupo LACP.
- **Change the size of the frames**, de 1500 a 9216 bytes, en el puente y en aquello por lo que sale.

Al pulsar uno, el nodo calcula el plan y la consola lo enseña entero antes de tocar nada: qué va a hacer, qué dirección y qué salida conserva, las órdenes una a una y el fichero tal como quedará escrito.

![El plan del puente, con sus órdenes](../img/05-nodo-red-plan.jpg)

![Añadir una segunda tarjeta](../img/05-nodo-red-segunda.jpg)

**Make it** lo hace. La red del nodo se corta un instante. Después el nodo tiene 60 segundos para oír a la mayoría del cluster por la red tal como ha quedado: si la oye, el cambio se conserva solo y se escribe para el próximo arranque; si no, el nodo lo deshace solo y queda como estaba. Nadie tiene que estar mirando. Un nodo que no forma parte de un cluster no tiene a quién oír: la consola enseña la cuenta atrás con **Keep it** y **Undo it now**, y si no se pulsa nada el cambio se deshace.

![Un nodo solo espera a que se le diga que lo conserve](../img/05-nodo-red-espera.jpg)

El último cambio queda a la vista con su resultado: conservado, deshecho (con el motivo) o no se pudo hacer.

Tres cosas que conviene saber:

- Se cambia un nodo cada vez y solo con todos los miembros contestando. Si no, el nodo se niega y dice por qué.
- Caimanos solo cambia la red de los nodos que la tienen como la deja su instalador. En un nodo montado de otra manera (con netplan, por ejemplo) el plan dice por qué no y no se toca nada.
- Que el nodo siga oyendo al cluster tras subir el tamaño de las tramas no prueba que los conmutadores lleven tramas grandes. Eso se pregunta después, red a red, con **Ask now** en [Networks](#6-networks-las-redes).

Lo mismo se hace desde la línea de órdenes con `caimanos node network`, `caimanos node bridge`, `caimanos node bond` y `caimanos node mtu`.

### Vaciar un nodo para mantenimiento

Pulsa **Empty** en la fila del nodo.

![Confirmación de vaciar un nodo](../img/05-nodo-vaciar.jpg)

Al confirmar con **Empty it**, las máquinas del nodo que viven en un almacén compartido se trasladan a los demás nodos, una tras otra y sin pararse. Las que tienen el disco en ese nodo se quedan donde están. No se pone nada nuevo en el nodo hasta que lo devuelvas al servicio. **Leave it** cierra sin hacer nada.

Con el nodo vacío aparecen las acciones para devolverlo al servicio, reiniciarlo (**Restart**) o apagarlo (**Switch off**). Un nodo apagado no se puede encender desde Havana: hay que encenderlo en la propia máquina. Un miembro que no contesta y está perdido para siempre se saca del cluster con **Remove**; para volver tendría que unirse otra vez como nodo nuevo.

Mientras se vacía, el estado del nodo dice cuántas máquinas van trasladadas, y **Stop emptying** deja de mover después de la que está en curso.

![Nodo vaciándose](../img/05-nodo-vaciando.jpg)

Al terminar, el estado pasa a **Emptied** y la fila ofrece **Put back in service**, **Restart** y **Switch off**. Debajo de la tabla se nombran las máquinas que se quedaron en el nodo y por qué.

![Nodo vaciado, con sus acciones](../img/05-nodo-vaciado.jpg)

En el laboratorio, vaciar un nodo con dos máquinas en el almacén compartido tardó unos 25 segundos; la tercera, con el disco en el nodo, se quedó.

**Restart** y **Switch off** piden confirmación y dicen qué máquinas se apagarán antes. A cada una se le pide que se apague y se le dan dos minutos; la que no lo haya hecho se para.

![Confirmación de reiniciar un nodo](../img/05-nodo-reiniciar.jpg)

**Put back in service** devuelve el nodo al servicio. Las máquinas que se fueron no vuelven solas: se traen moviéndolas una a una, o las reparte DRS si está en automático.

### Cuando un nodo deja de contestar

![Parte baja de Nodes](../img/05-nodos-abajo.jpg)

**When a node goes silent** fija cuánto espera el cluster antes de dar a otro nodo las máquinas de uno que calla. Vale para todos los nodos. Hay tres perfiles:

| Perfil | Un nodo sin almacén mata sus máquinas a los | Un nodo colgado se reinicia a los | Las máquinas de un nodo callado se recogen a los |
|---|---|---|---|
| **Patient** | 40 s | 60 s | 90 s |
| **Normal** | 20 s | 30 s | 45 s |
| **Fast** | 15 s | 20 s | 30 s |

**Patient** aguanta una parada larga del almacén compartido, a cambio de que las máquinas tarden más en volver. **Fast** las devuelve antes, pero exige un almacén que conteste sin paradas y un servidor NFS que suelte los cerrojos de un nodo muerto en 20 segundos o menos.

### Añadir un nodo

Un nodo con Caimanos instalado se une con un token de este cluster. **Get a token** muestra el token y la orden que hay que ejecutar en el nodo nuevo, poniendo en lugar de `THAT-NODE` la dirección por la que los demás nodos lo alcanzan.

### Dirección del cluster

Es una dirección que siempre lleva uno de los nodos. Abrir la consola en ella evita depender de un nodo concreto. **Change** abre el formulario: **Set** guarda la dirección escrita, **Take it away** la quita y **Cancel** lo deja como estaba. Tiene que ser una dirección de la red de los nodos que no use ninguna máquina. El líder la toma en segundos.

![Cambiar la dirección del cluster](../img/05-nodos-direccion.jpg)

### Clave del administrador

**Administrator password** cambia la clave de `admin`. Es una para todo el cluster. Al cambiarla, se cierran las demás sesiones abiertas del administrador; la tuya sigue. Los usuarios tienen sus propias claves en [Users and roles](#13-users-and-roles-quién-entra-y-qué-puede-hacer).

**Change it** abre el formulario: la clave nueva, de 12 caracteres o más, se escribe dos veces y se guarda con **Change the password**.

![Cambiar la clave del administrador](../img/05-nodos-clave-admin.jpg)

*Sin captura a propósito: el token para añadir un nodo es un secreto del cluster y no se enseña en el manual.*

### Los nodos con caimanos

Las órdenes que cambian nodos o el cluster piden una sesión de administrador.

```bash
caimanos node list
caimanos node show nodo-2
caimanos cluster status                  # quién lidera, quién contesta, si hay mayoría

# Vaciar para mantenimiento y devolver al servicio
caimanos node drain nodo-2
caimanos node drain nodo-2 --status      # cómo va, sin cambiar nada
caimanos node drain nodo-2 --stop
caimanos node resume nodo-2

# Solo con el nodo ya vaciado
caimanos node restart nodo-2
caimanos node shutdown nodo-2

# Sacar del cluster a un miembro perdido, para siempre
caimanos node remove nodo-2

# Tiempos de espera: patient, normal o fast
caimanos cluster timing show
caimanos cluster timing set normal

# Añadir un nodo: token de un uso, vale una hora
caimanos cluster token

# Dirección del cluster
caimanos cluster address show
caimanos cluster address set 10.100.0.250
caimanos cluster address clear

# Clave del administrador (con la sesión de admin)
caimanos auth passwd
```

---

## 6. Networks: las redes

![Networks](../img/06-redes-internas.jpg)

Las tarjetas de arriba dan cuántas redes del sitio hay y cuántas van en una VLAN, cuántas redes internas con nombre hay y cuántas no tienen salida, cuántas máquinas están en unas y otras, en cuántos nodos está la red `default` y si el puente del sitio está listo en el nodo al que está conectada la consola.

Hay dos clases de red, cada una en su tabla:

- **Las redes internas** (**Internal networks**). Las lleva Caimanos entre los nodos, sin que haya que preparar nada en el sitio. La primera es `default`, la propia de las máquinas: en ella está una máquina cuando no se dice red, y no se puede quitar. Las demás son las que tú haces, cada una con su nombre y su rango. En todas, una máquina conserva su dirección la lleve el nodo que la lleve, y la puerta de enlace es la misma en todos los nodos. Entre nodos viajan por un túnel VXLAN, y por eso sus tramas son de 1450 bytes; ese túnel va en claro salvo que se cifre (más abajo, «Cifrar lo que va entre nodos»). La tabla da el rango, la puerta de enlace, la salida (**Way out**), cuántas máquinas hay y qué nodos pueden llevarla; un nodo monta una red interna con nombre solo mientras tiene alguna máquina de ella.
- **Las redes del sitio.** Una máquina en una de ellas está en tu propia red, con una dirección que es la misma la lleve el nodo que la lleve. La tabla da el nombre, la VLAN, el rango, la puerta de enlace, cuántas máquinas hay en ella y qué nodos la llevan.

### Añadir una red

En **Add a network** elige primero la clase: **Of the site** o **Internal**.

Para una red del sitio, rellena y pulsa **Add the network**:

| Campo | Qué es |
|---|---|
| **Name** | Nombre de la red. |
| **VLAN** | Opcional. Número de VLAN. |
| **Range** | Rango para direcciones fijas, por ejemplo `10.0.20.0/24`. |
| **Gateway** | Opcional. Puerta de enlace. |

La red nueva aparece en la tabla y la llevan todos los nodos:

![Red recién añadida](../img/06-red-creada.jpg)

#### Una red interna con nombre

Elige **Internal**:

![Hacer una red interna](../img/06-red-interna-nueva.jpg)

| Campo | Qué es |
|---|---|
| **Name** | Nombre de la red. |
| **Range** | Opcional. Un rango privado, de /16 a /28, por ejemplo `10.130.0.0/20`. Vacío, Caimanos elige uno libre. |
| **No way out** | Marcada, las máquinas de la red se alcanzan entre sí y nada más: ni el exterior, ni el nodo, ni otras redes. |

Pulsa **Make the internal network**. Si el rango pisa el de otra red, la red `default` o la red de los nodos, el nodo lo dice y no se hace nada.

Nada pasa entre dos redes internas, ni entre una de ellas y `default`: cada red está aparte de las demás, y eso no se puede cambiar todavía. Una red sin **No way out** sale al exterior a través del nodo en el que está cada máquina, detrás de NAT, como `default`. Las reglas del [Firewall](#7-firewall-las-reglas-entre-máquinas) valen igual para las máquinas de estas redes.

Para poner una máquina en una de ellas, elígela en **Network** al crearla, o con **Edit** estando apagada; también puede tener en ella una tarjeta de más (ver [Las tarjetas de red de una máquina](#las-tarjetas-de-red-de-una-máquina)). No se puede enviar a otro cluster una máquina que esté en una red interna con nombre.

#### Quitar una red

**Remove** quita una red, del sitio o interna. Está desactivado mientras la red tenga máquinas. Atención: quita la red en el momento, sin pedir confirmación.

### Cifrar lo que va entre nodos

Lo que las máquinas de una red interna se dicen de un nodo a otro cruza la red del cluster tal como lo mandaron: quien pueda escuchar en esa red puede leerlo. El panel **Between the nodes**, debajo de las redes internas, dice cómo está y deja cambiarlo.

![Between the nodes: la pregunta antes de cifrar](../img/06-cifrado-pregunta.jpg)

**Encrypt it…** (solo administradores) enseña primero lo que supone y, con **Encrypt**, lo enciende para todo el cluster y para todas las redes internas a la vez, `default` incluida. Los nodos cambian uno a uno, en segundos, y las máquinas siguen hablando mientras tanto: no cambian de dirección ni de tamaño de trama, y no hay que tocar nada dentro de ellas. **Leave it** cierra la pregunta sin cambiar nada.

![Between the nodes: cifrado](../img/06-cifrado-puesto.jpg)

La etiqueta pasa de **Not encrypted** a **Changing** y a **Encrypted** cuando todos los nodos cifran hacia todos los demás. La tabla lo da nodo a nodo: qué manda (**In the clear**, **Changing**, **Encrypted**, **Cannot encrypt**) y hacia cuántos de los otros cifra. **Stop encrypting…** lo apaga del mismo modo, también sin corte.

Lo que conviene saber antes:

- **Cuesta velocidad y procesador.** El cifrado es WireGuard, entre los nodos, por el puerto UDP 51820, que tiene que estar abierto entre ellos. Donde se midió, un túnel cifrado llevó algo menos de la mitad de lo que lleva en claro.
- **Todos los nodos tienen que poder.** Si a uno le falta la herramienta `wg` (paquete `wireguard-tools`) o el módulo del núcleo, el botón queda desactivado y el panel dice qué nodo y por qué.
- **Un nodo que se añade después y no puede** queda fuera de las redes internas mientras el cifrado esté puesto: los demás cierran los túneles con él en vez de hablarle en claro.
- **Cifra lo que va entre nodos, no más.** Lo que una máquina manda al sitio o a internet sale como siempre, y las redes del sitio no pasan por aquí.

Con `caimanos`: `caimanos cluster encryption` lo enseña, y `caimanos cluster encryption on` y `off` lo cambian.

### Cuando una red no llega a un nodo

Que un nodo tenga el puente no dice que el conmutador del que cuelga le lleve una VLAN. Por eso los nodos se preguntan entre sí: cada minuto, cada uno envía por la red una trama propia y los demás contestan. La columna **Nodes it reaches** dice a qué nodos llega cada red de verdad.

![Una red que no llega a un nodo](../img/06-red-no-llega.jpg)

- **Does not reach** *nodo*: ese nodo no oye a ninguno de los demás de la red, y ellos sí se oyen entre sí. Sale un aviso rojo arriba, y Caimanos no crea, mueve ni recupera en ese nodo máquinas de esa red hasta que vuelva a oírlos. Lo habitual es que el puerto del conmutador no lleve la VLAN.
- **Only small frames come back to** *nodo*: llega, pero las tramas enteras no vuelven. Algo en el camino admite tramas más pequeñas que el puerto del nodo. Las máquinas se siguen colocando allí.
- **Not set up for it**: el nodo no tiene el puente, o su puente no distingue VLAN.

Si ningún nodo oye a ningún otro no se dice nada ni se retiene nada: hay sitios donde los nodos no se ven entre sí a propósito.

El administrador tiene **Ask now** en cada red del sitio: el nodo al que está conectada la consola pregunta en ese momento y la fila dice quién contestó, también nodos de otros clusters que estén en la misma red.

![Ask now: quién contestó en cada red](../img/06-red-preguntar.jpg)

Lo que esto comprueba es que las tramas pasan entre los nodos. No comprueba que la puerta de enlace conteste.

### Las redes con caimanos


```bash
caimanos network list
caimanos network create manual-red --vlan 99 --cidr 10.99.0.0/24 --gateway 10.99.0.1
caimanos network create pruebas --internal               # red interna, rango elegido por Caimanos
caimanos network create caja --internal --cidr 10.120.0.0/28 --no-way-out
caimanos network delete manual-red       # se rechaza si tiene máquinas
caimanos network check v20               # pregunta ahora quién contesta en esa red
```

---

## 7. Firewall: las reglas entre máquinas

![Firewall: todas las reglas en una tabla](../img/07-firewall.jpg)

Aquí se decide qué puede llegar a cada máquina y, si quieres, qué puede abrir ella. Las tarjetas de arriba dan cuántas reglas hay (de entrada y de salida), cuántos grupos y cuántos limitan la salida, cuántas máquinas están filtradas y cuántos nodos tienen cargadas las reglas. Se hace con **grupos** y **reglas**:

- Un grupo es un nombre para unas cuantas máquinas.
- Una regla dice **de dónde** viene algo, **a dónde** va y **qué servicio** es. Solo deja pasar: no hay reglas de prohibir, así que su orden no importa.
- Una máquina que no está en ningún grupo **no se filtra**: le llega todo, como siempre.
- Una máquina que está en un grupo recibe solo lo que dejan entrar las reglas hacia sus grupos, y las respuestas a lo que ella misma pidió.
- Lo que una máquina abre no se restringe, salvo que uno de sus grupos **limite la salida** (más abajo).

La página tiene dos pestañas. **Rules** es la tabla de todas las reglas, cada una en una línea: From, To y Service, con su nota debajo del servicio si la tiene. **Groups** es la lista de grupos con sus máquinas.

Solo un administrador cambia grupos, reglas y máquinas. El operador y el usuario de solo lectura ven la página sin botones.

Sin ningún grupo la página lo dice, y enseña abajo lo que cuenta cada nodo:

![Firewall sin grupos](../img/07-firewall-vacio.jpg)

### Añadir un grupo

**Add a group** (arriba a la derecha mientras no hay ninguno, y después en la pestaña Groups) pide un nombre (letras minúsculas, cifras y guiones) y, si quieres, una descripción.

![Añadir un grupo](../img/07-firewall-grupo-nuevo.jpg)

Un grupo recién hecho no tiene reglas ni máquinas, y no cambia nada hasta que le pones alguna.

### Añadir una regla

**Add a rule**, arriba a la derecha en la pestaña Rules, es el único sitio donde se añade una regla, sea de entrada o de salida. El mismo botón está en cada grupo de la pestaña Groups, y abre el diálogo con ese grupo ya puesto.

![Añadir una regla](../img/07-firewall-regla.jpg)

| Campo | Qué es |
|---|---|
| **From** | De dónde viene: **A group** (las máquinas de un grupo), **A range of addresses** (por ejemplo `10.20.0.0/24`, o de IPv6 como `2001:db8::/64`) o **Anywhere** (cualquiera, también lo de fuera del cluster). |
| **To** | A dónde va: lo mismo, un grupo, un rango o cualquiera. |
| **Service** | Un servicio con nombre: SSH (TCP 22), HTTP (TCP 80), HTTPS (TCP 443), Web (TCP 80 y 443), DNS (UDP 53 y TCP 53), PostgreSQL (TCP 5432), MySQL (TCP 3306), Remote Desktop (TCP 3389), Ping o Everything. **Other: a protocol and ports** pide TCP o UDP y los puertos: `5432`, `80,443` o `8000-8100`. |
| **Note** | Opcional: una línea de hasta 200 caracteres para recordar por qué está la regla. Se ve en la tabla, bajo el servicio. |

Uno de los dos extremos tiene que ser un grupo, y el diálogo dice debajo, con palabras, lo que va a hacer la regla:

- Si **To es un grupo**, la regla deja **entrar** eso a las máquinas de ese grupo.
- Si **To es un rango o Anywhere**, From tiene que ser un grupo, y la regla dice lo que las máquinas de ese grupo **pueden abrir** (regla de salida, más abajo).

Un servicio con dos protocolos, como DNS, pone dos reglas, una por protocolo.

Un grupo admite hasta 10.000 reglas. La tabla enseña las primeras 200 de cada grupo y lo dice cuando hay más; una lista larga se pone de una vez con `caimanos firewall rule set`.

Una regla **entre dos grupos** reconoce a las máquinas por su tarjeta de red, así que vale entre máquinas de la misma red. Entre dos redes distintas, usa un rango de direcciones.

### Buscar, cambiar y quitar reglas

La casilla **Find a rule** filtra la tabla por grupo, dirección, servicio o por lo que diga la nota, y dice cuántas reglas quedan a la vista:

![Buscar en la tabla de reglas](../img/07-firewall-buscar.jpg)

**Change**, a la derecha de cada regla, abre el mismo diálogo con la regla puesta: cambias el origen, el destino, el servicio o la nota y pulsas **Change the rule**. Los nodos cambian la regla vieja por la nueva de una vez: no hay un momento en que no esté ninguna de las dos. Cambiar solo la nota no toca lo que filtran los nodos.

![Cambiar una regla](../img/07-firewall-cambiar-regla.jpg)

**Remove** la quita después de decir qué deja de pasar. Las conexiones que ya estaban abiertas siguen hasta que se cierran.

![Quitar una regla](../img/07-firewall-quitar-regla.jpg)

### Limitar lo que las máquinas abren

Una regla cuyo To es un rango o Anywhere es una **regla de salida**: a dónde pueden abrir conexiones las máquinas del grupo de From. En la tabla lleva debajo **what G may open**.

![Añadir una regla de salida](../img/07-firewall-salida.jpg)

Una regla de salida no hace nada por sí sola: cuenta cuando el grupo limita la salida. El diálogo lo recuerda, y la tabla lo dice en cada una (**not counted, it opens anything**). Así puedes poner primero todas las reglas y cerrar después.

En la pestaña Groups, cada grupo dice **Its machines open anything** con el botón **Limit what goes out**. Al pulsarlo la consola avisa de lo que cambia:

![Limitar lo que abren las máquinas de un grupo](../img/07-firewall-limitar.jpg)

Desde ese momento las máquinas del grupo abren solo lo que deja salir una regla. Siguen contestando a lo que se les deja entrar, y siguen pasando lo que la red necesita para funcionar (ARP, descubrimiento de vecinos de IPv6 y pedir dirección por DHCP). **Buscar nombres no pasa solo**: hace falta una regla de salida con el servicio DNS. Las conexiones ya abiertas siguen.

**Let anything out** vuelve a dejar salir todo; las reglas de salida se quedan guardadas.

Una máquina que está en varios grupos tiene la salida limitada si la limita cualquiera de ellos, y abre lo que dejan salir las reglas de todos.

**Entre dos grupos, cuando el de From limita la salida**, hacen falta dos reglas: la que deja entrar en el grupo de To y la que deja salir del grupo de From. El diálogo lo ve y trae marcada una casilla para poner las dos de una vez:

![Una regla entre dos grupos cuando el primero limita la salida](../img/07-firewall-regla-dos-grupos.jpg)

En la tabla las dos son una sola línea, que dice debajo **G has leave to open it**. **Change** y **Remove** actúan sobre las dos a la vez.

### Los grupos, y meter y sacar máquinas

La pestaña **Groups** enseña de cada grupo sus máquinas, cuántas reglas lo nombran (**See them** lleva a la tabla ya filtrada por ese grupo) y si limita la salida:

![La pestaña Groups](../img/07-firewall-grupos.jpg)

**Put a machine in** mete una máquina en el grupo. Si la máquina no estaba en ninguno, la consola avisa de que a partir de ese momento se cierra a todo lo que las reglas no dejen entrar:

![Meter una máquina en un grupo](../img/07-firewall-meter-maquina.jpg)

Si el grupo no tiene ninguna regla, el aviso dice además que no le llegará nada, tampoco tú por su red. Pon antes la regla que te deja entrar a administrarla.

La **×** junto al nombre de una máquina la saca del grupo. Si era su último grupo, vuelve a no estar filtrada, y la consola lo dice antes:

![Sacar una máquina de un grupo](../img/07-firewall-sacar-maquina.jpg)

Una máquina puede estar en varios grupos: recibe lo que dejan entrar las reglas de todos.

**Remove**, a la derecha del grupo, borra el grupo con sus reglas. Tiene que estar vacío y no puede nombrarlo ninguna regla de otro grupo; si no, se rechaza diciendo por qué:

![Borrar un grupo con máquinas se rechaza](../img/07-firewall-borrar-rechazado.jpg)

### Los grupos en el detalle de una máquina

El detalle de cada máquina, en Virtual machines, tiene un apartado **Firewall** con sus grupos. **Change its groups** los cambia ahí mismo, marcando y desmarcando.

Debajo de los grupos, Havana junta las reglas de todos ellos y las dice ya resueltas para esa máquina, en frases:

- **What reaches it**: lo que le llega. Cada línea dice de dónde (**From the machines of web**, **From 10.101.0.1/32**, **From anywhere**) y qué servicio. Si el origen es un grupo, debajo salen las máquinas que hoy están en él, con su dirección.
- **What it may open**: lo que puede abrir, si alguno de sus grupos limita la salida. Si ninguno la limita, se lee que puede abrir lo que quiera.
- **Where it is let in**: dónde la dejan entrar otras máquinas por estar ella en su grupo. Son reglas de otros grupos, no de los suyos. Si su salida está limitada, además necesita arriba una regla que la deje abrirlo.

![El apartado Firewall en el detalle de una máquina: sus grupos y lo que le llega](../img/07-firewall-detalle-maquina.jpg)

Cada línea lleva la nota de la regla, el grupo que la guarda (**A rule of db**) y el botón **See the rule**, que abre la página Firewall con la búsqueda ya puesta en esa regla, para cambiarla o quitarla allí.

![Lo que la máquina puede abrir, dónde la dejan entrar y lo que se ha tirado](../img/07-firewall-detalle-maquina-abre.jpg)

![La página Firewall tras pulsar See the rule, con la regla ya buscada](../img/07-firewall-ver-la-regla.jpg)

Al final está **lo que se ha tirado**: en **On its way in**, lo que quiso llegar a la máquina y ninguna regla dejó entrar; en **On its way out**, si su salida está limitada, lo que la máquina quiso abrir y ninguna regla dejó salir. De cada uno se lee cuántas tramas se han tirado y los últimos intentos, con dirección, protocolo y puerto. En la captura, la máquina busca nombres en su red local (UDP 5355) y no hay regla que lo deje salir: así se ve qué regla falta.

La lista guarda hasta 256 intentos distintos de TCP y UDP por sentido durante una hora. No se pierde cuando cambian las reglas o las demás máquinas. Empieza de cero cuando cambian los grupos de esta máquina, cuando uno de sus grupos empieza o deja de limitar la salida, y cuando la máquina se traslada a otro nodo.

Un clon nace en los mismos grupos que la máquina de la que sale.

### On each node: lo que dice cada nodo

Las reglas las aplica cada nodo. La tabla **On each node** dice de cada uno:

- **Can filter**: si puede cargar las reglas. Un nodo sin el paquete `nftables` no puede, y lo dice. En un nodo que no puede, una máquina que está en un grupo no arranca, ni se traslada ni se recupera allí.
- **Has these rules**: si ya tiene el último cambio. Un cambio llega a todos los nodos al momento, y en cinco segundos como mucho; mientras tanto se lee **Not yet**.

### Lo que no hace todavía

- La lista de lo que se ha tirado no recoge ping, y no acompaña a la máquina a otro nodo.
- En un traslado en vivo, lo que la máquina tiene abierto va con ella y sigue en el otro nodo: conexiones TCP y UDP, de IPv4 y de IPv6, hasta 16.384 por máquina de cada una. No va el ping.

### Firewall con caimanos

```bash
caimanos firewall list                                  # grupos, máquinas y número de reglas
caimanos firewall rules                                 # todas las reglas
caimanos firewall status                                # lo que dice cada nodo
caimanos firewall group create databases
caimanos firewall rule add databases --from web --service postgresql   # un servicio con nombre
caimanos firewall rule add web --from any --service web                # TCP 80 y 443
caimanos firewall rule add web --to databases --service postgresql     # regla de salida
caimanos firewall rule add web --to any --service dns                  # UDP 53 y TCP 53: dos reglas
caimanos firewall rule add web --from 10.20.0.0/24 --proto tcp --ports 8000-8100   # protocolo y puertos a mano
caimanos firewall group limit-out web on                # limitar lo que abren; off para dejarlo
caimanos firewall dropped manual-web                    # lo que se le ha tirado
caimanos firewall rule set databases --file reglas.txt  # todas las reglas de un grupo de una vez
caimanos firewall vm manual-db --group databases        # meter la máquina en el grupo
caimanos firewall vm manual-db --none                   # sacarla de todos
caimanos firewall rule add databases --from web --service mysql --note "la tienda"   # con nota
caimanos firewall rule edit databases r-6527dd77 --ports 5432-5440     # cambiar una regla: solo lo que cambia
caimanos firewall rule edit databases r-6527dd77 --note ""             # quitarle la nota
caimanos firewall rule delete databases r-6527dd77
caimanos firewall group delete databases
```

---

## 8. Storage: volúmenes, almacenes y SAN

Storage tiene tres pestañas: **Volumes**, **Stores** y **SAN**.

### Volumes: los discos de datos

![Storage, pestaña Volumes](../img/07-almacenamiento-volumenes.jpg)

Las tarjetas de arriba dan el espacio que queda en cada sitio: cada almacén y el disco de cada nodo. El espacio se cuenta por lo prometido a máquinas y volúmenes, no por lo que han escrito hasta ahora. Qué porcentaje de cada sitio se puede prometer se fija en [DRS](#9-drs-el-reparto-de-máquinas-entre-nodos).

La tabla da, por volumen: nombre e identificador, dónde vive, tamaño, nodo, a qué máquina está conectado y qué le pasa cuando se borra esa máquina. A la derecha, **Attach**, **Detach** o **Delete** según el caso. Un volumen solo se conecta o se desconecta con la máquina apagada; si no se puede, la consola lo dice al lado del botón.

#### Crear un volumen

Pulsa **New volume**.

![Formulario New volume](../img/07-volumen-nuevo.jpg)

| Campo | Qué es |
|---|---|
| **Name** | Nombre del volumen. Los nombres pueden repetirse; lo que lo distingue es su identificador. |
| **Kept on** | **A store**: un fichero en un almacén que montan todos los nodos; la máquina que lo lleve puede seguir moviéndose y arrancar en otro nodo. **A node's disk**: en el disco de un nodo. **Block device**: un dispositivo de bloques entero. |
| **Store** | En qué almacén, con el espacio libre de cada uno. |
| **Size, GiB** | Tamaño. |

En un almacén sobre LUN, un volumen nuevo se borra entero (se llena de ceros) al crearlo, salvo que desmarques la casilla que lo ofrece. Tarda en proporción al tamaño.

![Volumen nuevo en un almacén sobre LUN](../img/07-volumen-nuevo-lun.jpg)

Pulsa **Make the volume**. El volumen aparece en la tabla, sin conectar (**Attached to: none**) y con **Kept** en la última columna: se conserva cuando se borre la máquina que lo lleve.

![Volumen recién creado](../img/07-volumen-creado.jpg)

#### Conectar un volumen a una máquina

Pulsa **Attach** en su fila, elige la máquina y pulsa **Attach**.

![Conectar un volumen](../img/07-volumen-conectar.jpg)

Solo se puede con una máquina apagada. Su sistema ve el volumen en el siguiente arranque, con la ruta que indica el diálogo (`/dev/disk/by-id/virtio-` seguido del identificador del volumen).

**Detach** lo desconecta, también con la máquina apagada.

#### Borrar un volumen

Un volumen sin conectar tiene el botón **Delete**.

![Confirmación de borrar un volumen](../img/07-volumen-borrar.jpg)

Se borra el volumen con todo lo que tenga dentro. No se puede deshacer.

### Stores: los almacenes

Un almacén es un sitio donde viven discos y al que llegan todos los nodos. Se da de alta una vez y cada nodo lo monta o lo activa por sí mismo.

![Storage, pestaña Stores](../img/07-almacenes.jpg)

La tabla da el nombre, la clase (NFS o LUN), el origen, en cuántos nodos está listo, el tamaño y el espacio libre. Un almacén montado por el administrador fuera de Caimanos aparece como **Mounted by the administrator** y no se quita desde aquí.

#### Añadir un almacén NFS

Pulsa **Add a store** y deja **NFS**.

![Formulario Add a store, NFS](../img/07-almacen-nuevo-nfs.jpg)

| Campo | Qué es |
|---|---|
| **Name** | Nombre del almacén. |
| **Server** | Dirección o nombre del servidor NFS. |
| **Export** | Directorio que exporta el servidor. |
| **Mount options** | Solo opciones que dicen cómo hablar con el servidor (`vers`, `proto`, `timeo`, `rsize`, `wsize`, `nconnect`). Nunca `soft`. `nosuid` y `nodev` se añaden siempre. |

El nodo en el que estás lo monta primero, y el almacén solo se da de alta si eso funciona.

#### Añadir un almacén sobre un LUN

En **Add a store**, elige **A LUN, by iSCSI or Fibre Channel**. Caimanos crea un grupo de volúmenes en el LUN y cada disco es un volumen lógico, activo solo donde corre su máquina. El LUN tiene que verse desde todos los nodos: si ninguno ve un LUN, añade antes el destino iSCSI en la pestaña **SAN**.

![Formulario Add a store, LUN](../img/07-almacen-nuevo-lun.jpg)

Pon un nombre y elige el LUN de la lista; cada uno dice su tamaño, de dónde viene, cuántos nodos lo ven y si algo lo usa. Un LUN que ya tiene una tabla de particiones, un sistema de ficheros o un grupo de volúmenes se rechaza, salvo que marques **Erase what the LUN holds, if it holds something**. Uno vacío no necesita nada.

Pulsa **Add the store**. Durante unos segundos los nodos lo van activando; al pulsar el número de **Ready on** se ve nodo a nodo. Cuando termina, el almacén queda así:

![Almacén sobre LUN listo en los tres nodos](../img/07-almacen-lun-listo.jpg)

La línea "Reserved" dice que el LUN está reservado: solo escriben en él los nodos que tienen su llave puesta. En el laboratorio los tres nodos quedaron listos en torno a medio minuto después.

#### Quitar un almacén

**Remove** en su fila. Solo se quita un almacén vacío, sin máquinas ni volúmenes.

![Confirmación de quitar un almacén](../img/07-almacen-quitar.jpg)

En un almacén sobre LUN se retira el grupo de volúmenes, se borran las llaves de los nodos y la reserva, y el LUN queda libre otra vez.

### SAN: lo que los nodos ven por iSCSI y Fibre Channel

![Storage, pestaña SAN](../img/07-san-vacia.jpg)

- **iSCSI targets**: los destinos dados de alta. Un destino se introduce una vez; cada nodo inicia sesión en él por todos sus portales y vuelve a hacerlo tras un reinicio. Fibre Channel no pide dar nada de alta: los LUN que presenta la cabina aparecen abajo.
- **Nodes on the SAN**: por nodo, su iniciador iSCSI (el nombre que hay que autorizar en la cabina), sus puertos de Fibre Channel, el estado de multipath y cuántos LUN ve.
- **LUNs**: los LUN que ven los nodos. Los discos propios de un nodo no salen aquí.

Encima, cuatro tarjetas resumen lo mismo: destinos y sesiones abiertas sobre las esperadas, LUN libres y en uso, caminos vivos sobre el total y nodos en la SAN.

**Rescan** pide a todos los nodos que vuelvan a mirar la SAN ahora. Lo que ven los demás nodos es lo que cada uno dijo por última vez, con hasta medio minuto de retraso. Los nodos salen siempre en el mismo orden, por nombre, y junto a cada nombre largo (el del destino, el iniciador de cada nodo y el WWID de cada LUN) hay un botón que lo copia.

#### Añadir un destino iSCSI

Pulsa **Add an iSCSI target**.

![Formulario Add an iSCSI target](../img/07-san-destino-nuevo.jpg)

| Campo | Qué es |
|---|---|
| **Name** | Nombre con el que lo verás aquí. |
| **Portals** | Direcciones IPv4, con el puerto si no es el 3260, separadas por comas. Con más de una, cada una es un camino y multipath los une. |
| **Target name** | Opcional. Si se deja vacío, se pregunta al primer portal, que debe ofrecer un solo destino. |
| **CHAP user** y **CHAP secret** | Opcionales. El secreto lo guarda el cluster para que sus nodos inicien sesión y no se vuelve a mostrar. |

El nodo en el que estás inicia sesión primero, y el destino solo se da de alta si alcanza al menos un portal.

Con el destino dado de alta, la pestaña queda así:

![SAN con un destino y sus LUN](../img/07-san-destino.jpg)

- En **iSCSI targets**, el destino con su nombre, sus portales, si usa CHAP y las sesiones de cada nodo ("2 of 2" quiere decir que el nodo ha entrado por los dos portales).
- En **Nodes on the SAN**, cuántos LUN ve cada nodo.
- En **LUNs**, cada LUN con su fabricante y modelo, su WWID debajo, tamaño, origen, cuántos nodos lo ven, por cuántos caminos lo ve cada uno y si está libre (**Free**) o lo usa un almacén.

#### Quitar un destino

**Remove** en su fila.

![Confirmación de quitar un destino](../img/07-san-destino-quitar.jpg)

Todos los nodos cierran la sesión y sus LUN dejan de verse. Se rechaza mientras un LUN suyo esté en uso, por un almacén o por otra cosa.

Fibre Channel no se ha podido probar en el laboratorio: no hay cabina.

### El almacenamiento con caimanos

Conectar y desconectar un volumen pide la máquina apagada, igual que en Havana.

```bash
# Volúmenes
caimanos volume list
caimanos volume space                    # cuánto hay, cuánto está prometido y cuánto queda
caimanos volume create manual-datos-1 --backend shared --size 1G
caimanos volume create manual-datos-2 --backend shared --size 1G --store cabina
caimanos volume attach manual-datos-1 --to manual-vm-1
caimanos volume detach manual-datos-1
caimanos volume delete manual-datos-1

# Almacenes
caimanos store list
caimanos store show shared
caimanos store add nfs --name nfs-2 --server 10.100.0.1 --export /srv/store
caimanos store add lun --name cabina --wwid EL-WWID-QUE-ENSEÑA-san-luns
caimanos store remove nfs-2              # solo si no guarda máquinas ni volúmenes

# SAN
caimanos san nodes                       # nombre iSCSI y puertos FC de cada nodo
caimanos san target list
caimanos san target add --name destino --portal 10.100.0.1:3260
caimanos san luns
caimanos san rescan
caimanos san target remove destino
```

Un volumen nuevo en un almacén sobre LUN se pone a cero entero, y eso tarda lo que tarde escribir su tamaño; `--no-erase` lo evita. La clave CHAP de un destino nunca va en la orden: se da con `--chap-secret-file`.

---

## 9. DRS: el reparto de máquinas entre nodos

DRS mira cuánto se ha dado a las máquinas de cada nodo y aconseja, o hace, los traslados que igualan los nodos.

![DRS](../img/08-drs.jpg)

Arriba se lee la distancia entre el nodo más lleno y el más vacío, y a partir de qué distancia se aconsejan traslados con el nivel elegido. La tabla da, por nodo, qué parte se ha dado a sus máquinas, cuántas lleva, la memoria y los procesadores.

Un nodo cuenta como lleno por lo que se dio a sus máquinas encendidas, no por lo que usan en este minuto.

Si hay traslados aconsejados, aparecen en una lista con un botón para aplicar uno o todos. Si no, se lee **No move is advised**.

### Who makes the moves: quién hace los traslados

| Modo | Qué hace |
|---|---|
| **Off** | No aconseja ni mueve nada. Las máquinas nuevas se siguen colocando donde hay más sitio. |
| **Advise** | Dice qué traslados igualarían los nodos. Nada se mueve hasta que lo ordenes. |
| **Automatic** | El cluster hace los traslados él mismo, una máquina cada vez y sin pararla. |

### How hard: con cuánta fuerza

| Nivel | Cuándo actúa |
|---|---|
| **Low** | Solo lo muy desequilibrado: nodos a más de un 40 % de distancia. En automático, tras 15 minutos así y como mucho 2 traslados por hora. |
| **Medium** | Nodos a más de un 20 %. En automático, tras 5 minutos y como mucho 6 traslados por hora. |
| **High** | Mantiene los nodos cerca: más de un 10 %. En automático, tras un minuto y hasta 20 traslados por hora. |

### How much of a node is promised: cuánto se puede prometer

![Límites de DRS](../img/08-drs-limites.jpg)

| Campo | Qué es |
|---|---|
| **Memory that may be given, % of a node's** | A 100, nunca más memoria de la que hay. Por encima, se promete memoria que el nodo no tiene. Entre 50 y 400. |
| **Processors of machines for each of a node** | Cuántos procesadores de máquinas comparten uno del nodo. Entre 1 y 32. |
| **Disk that may be promised, % of what there is** | Del disco de un nodo y de los almacenes, para máquinas y volúmenes. A 100, nunca más de lo que hay. Entre 50 y 1000. |

**Save** guarda los límites. Cuentan para las máquinas que se creen, se enciendan o se muevan desde ese momento. No se para ni se mueve nada de lo que ya corre.

### DRS con caimanos


```bash
caimanos drs status                      # lo lleno que está cada nodo y qué traslados convienen
caimanos drs set --mode recommend        # off, recommend o auto
caimanos drs set --level medium          # low, medium o high
caimanos drs set --memory-pct 100 --vcpus-per-core 4 --disk-pct 100
caimanos drs apply                       # hace el primer traslado aconsejado
caimanos drs apply --all                 # sigue hasta que los nodos queden parejos
```

---

## 10. Activity: lo que ha pasado

![Activity](../img/09-actividad.jpg)

Arriba, cuatro tarjetas cuentan los sucesos a la vista y cuántos son de cada clase (**Done**, **Handled**, **Needs you**). Debajo se listan los últimos 500 sucesos del cluster, agrupados por día. Cada uno lleva la hora, una etiqueta, el texto, quién lo pidió (**Asked by**) y qué nodo lo contó (**Said by**).

Etiquetas:

- **Done**: algo que se hizo.
- **Handled**: un problema que el cluster resolvió solo.
- **Needs you**: algo que pide la atención de una persona.

Los filtros de arriba a la derecha dejan ver todo (**Everything**), solo los problemas (**Problems**) o solo lo que te necesita (**Needs you**). Debajo de las tarjetas, el campo de búsqueda deja solo los sucesos cuyo nombre de máquina o texto contiene lo que escribes, útil cuando hay muchas máquinas, y **Day**, **Node** y **Machine** acotan la lista a un día, al nodo que lo contó o a una máquina; solo ofrecen lo que los sucesos guardados nombran. A la derecha se lee cuántos quedan a la vista, y **Clear** quita lo elegido.

![Activity filtrada por Needs you](../img/09-actividad-necesita.jpg)

Aquí queda escrito también quién entra, quién crea o quita usuarios, orígenes y tokens, y qué hizo cada uno.

### Activity con caimanos


```bash
caimanos events                          # los 50 últimos sucesos
caimanos events -n 200
caimanos events --vm mig-1               # solo los de una máquina
caimanos events -f                       # sigue enseñando los nuevos; Ctrl-C para salir
```

### Alerts: lo que pide atención ahora

**Alerts**, en **Operations**, enseña lo que se sale de lo normal en este momento: un nodo con el procesador o la memoria muy altos durante un rato, una máquina con el procesador alto, un nodo que no contesta o un almacén que se llena. Activity cuenta lo que pasó; Alerts dice lo que sigue pasando.

![Alerts](../img/10-alertas.jpg)

Arriba, cuatro tarjetas: cuántas alertas esperan a alguien (**Waiting**), cuántas son graves (**Grave**), cuántas hay en total (**Holding now**) y cuántas reglas están encendidas (**Rules**). Debajo, **Holding now** lista las alertas, las graves primero. De cada una se lee su nivel (**Warning** o **Grave**), sobre qué es, qué regla se cumple, el valor de ahora, desde cuándo, qué nodo la evalúa y quién la ha visto. El nombre lleva a la sección de ese nodo, máquina o almacén.

Una alerta aparece cuando su regla se ha cumplido durante todo su tiempo, así que un pico corto no avisa, y se va sola cuando deja de cumplirse. Cada alerta que aparece o termina queda además como suceso en Activity.

**Mark as seen** dice que alguien la tiene en la mano: la fila pasa a decir quién y cuándo, deja de contar como pendiente y queda escrito en Activity. La alerta sigue en la lista hasta que termine lo que la provocó. **Unmark** quita la marca. Una alerta que vuelve a aparecer más tarde es nueva y nadie la ha visto.

La campana de la barra superior enseña cuántas esperan, en ámbar, o en rojo si alguna es grave, desde cualquier sección; el mismo número sale junto a **Alerts** en la barra lateral. Al pulsarla se despliegan las alertas y **Open Alerts**.

![La campana con las alertas pendientes](../img/10-alertas-campana.jpg)

Fuera de esta pantalla, un nodo, una máquina o un almacén con alerta lleva un triángulo junto a su nombre en Nodes, Virtual machines y Stores; al pasar el ratón dice cuál, y al pulsarlo se abre Alerts. En las gráficas **What it used** de un nodo y de una máquina, una línea discontinua marca el umbral de las reglas que le tocan.

#### Las reglas

![Las reglas de las alertas](../img/10-alertas-reglas.jpg)

Ocho reglas vienen con Caimanos; se pueden cambiar y apagar, no quitar:

| Regla | Avisa cuando | Nivel |
|---|---|---|
| `node-cpu` | el procesador de un nodo pasa del 90 % durante 10 minutos | Warning |
| `node-memory` | la memoria de un nodo pasa del 90 % durante 10 minutos | Warning |
| `node-memory-high` | la memoria de un nodo pasa del 97 % durante 5 minutos | Grave |
| `node-silent` | un nodo lleva 2 minutos sin contestar | Grave |
| `node-network` | a un nodo lleva 3 minutos sin llegarle una red del sitio (ver [Networks](#cuando-una-red-no-llega-a-un-nodo)) | Grave |
| `node-clock` | el reloj de un nodo lleva 2 minutos a más de 1 segundo del reloj del líder | Warning |
| `node-clock-high` | el reloj de un nodo lleva 2 minutos a más de 2 segundos del reloj del líder: desde ahí ninguna máquina se traslada encendida a ese nodo ni desde él | Grave |
| `node-clock-unsynced` | el sistema de un nodo dice que su reloj lleva 10 minutos sin sincronizarse por la red (NTP) | Warning |
| `store-space` | un almacén tiene más del 85 % usado | Warning |
| `store-space-high` | un almacén tiene más del 95 % usado | Grave |
| `vm-backup` | una máquina que entra en un plan de copias lleva más de 2 días sin copia | Warning |

Cada nodo evalúa lo suyo y lo de sus máquinas una vez por minuto. Lo que un nodo no puede decir de sí mismo, que está callado o que una red no le llega, y lo que no es de ningún nodo, los almacenes, lo evalúa el líder. Un nodo cuya API se paró a propósito para mantenimiento no avisa.

El administrador tiene **Add a rule**, y en cada fila **Change** (el umbral, el tiempo y el nivel), **Switch off** o **Switch on**, y **Remove** en las reglas propias.

![Añadir una regla](../img/10-alertas-regla-nueva.jpg)

Una regla dice qué mide (**Processor**, **Memory**, **Not answering** o **Space used**), sobre qué (todos los nodos, todas las máquinas, todos los almacenes, o uno por su nombre), el umbral en tanto por ciento, durante cuánto tiempo (de 1 a 59 minutos) y el nivel. No hay regla sobre la memoria de una máquina: lo que se mide es la memoria que el nodo le ha entregado, no la que usa su sistema, y una máquina en reposo ya enseña casi toda. **Not answering** no lleva umbral y **Space used** no lleva tiempo.

### Alerts con caimanos

```bash
caimanos alert list                          # lo que hay ahora, lo más grave primero
caimanos alert seen node-cpu/nodo-2          # alguien la tiene en la mano
caimanos alert unseen node-cpu/nodo-2
caimanos alert rule list
caimanos alert rule add --on nodes --measure memory --above 85 --for 15m
caimanos alert rule add --on vm:web-1 --measure cpu --above 95 --for 30m --level error
caimanos alert rule add --on store:shared --measure space --above 70
caimanos alert rule edit node-cpu --above 80 --for 5m
caimanos alert rule disable node-memory-high
caimanos alert rule delete a-57ae2a62
```

Para que las alertas avisen fuera de la consola (Slack, Teams, un buscapersonas o un guion propio), se da una dirección y Caimanos envía allí un JSON cada vez que una alerta se levanta y cada vez que termina. Hoy se hace con `caimanos`; Havana todavía no lo enseña.

```bash
caimanos alert notice set https://hooks.example.com/services/T0/B0/abc   # a dónde se avisa
caimanos alert notice test                   # un aviso de prueba, ahora
caimanos alert notice show                   # a dónde, y cómo fue el último
caimanos alert notice off                    # deja de avisar y guarda la dirección
caimanos alert notice on
caimanos alert notice remove
```

Si la dirección no contesta se intenta tres veces y queda un suceso en Activity; la alerta sigue en la pantalla como estaba. La dirección no se vuelve a enseñar entera, solo la máquina: puede llevar un secreto. Lo demás está en `docs/operations/cli.md`.

### Backups: copias de las máquinas guardadas aparte

**Backups**, en **Operations**, saca copias de las máquinas a un almacén distinto del que guarda sus discos, y las trae de vuelta. Una instantánea vive junto al disco y se va con él; una copia está en otro sitio y sobrevive a la pérdida del almacén.

![Backups](../img/10-copias.jpg)

Arriba, cuatro tarjetas: cuántas copias hay y de cuántas máquinas (**Backups**), cuántos planes están encendidos y cuándo toca el siguiente (**Plans**), lo que se está haciendo en este momento (**Going on now**) y el sitio que queda en los almacenes (**Room in the stores**). Mientras se hace algo, **Going on now** lo lista bajo las tarjetas, de todos los nodos: qué es, sobre qué máquina, cuánto lleva, en qué almacén y nodo, desde cuándo y quién lo pidió. **Call off** lo para; lo que una copia había escrito hasta entonces se devuelve al limpiar su almacén.

La pantalla tiene tres pestañas.

**Backups** lista todas las copias, la más nueva primero: la máquina, cuándo se sacó, cuánto se leyó de sus discos, cuánto añadió al almacén y en cuánto tiempo, el almacén y quién la sacó, una persona o un plan. Cada copia se vale sola: cualquiera se puede borrar sin daño para las demás, porque lo que dos copias tienen en común se guarda una vez. El campo de arriba busca por máquina, nota o id. **Back up a machine** saca una ahora: se elige la máquina, el almacén y, si se quiere, una nota. Una máquina apagada se copia tal cual. Una encendida se detiene un instante, donde su almacén comparte bloques entre ficheros, y lo que se guarda son sus discos en ese instante, como tras un corte de luz; en los demás se rechaza y dice por qué.

La primera copia de una máquina a un almacén lee sus discos enteros. Las siguientes leen solo los trozos escritos desde entonces, que el monitor de la máquina va apuntando mientras corre, y toman el resto de la copia anterior; cada copia se sigue valiendo sola. **Read** dice cómo fue cada una:

- **written only**: leyó lo escrito desde la copia anterior, de unos discos del tamaño que indica.
- **whole**: leyó todos los discos. Así es en la primera copia, después de que el monitor de la máquina muera o su nodo se quede sin corriente, después de volver a una instantánea, de restaurar una copia sobre la máquina o de agrandar un disco, y en los discos sobre LUN.
- **whole · N checked**, en verde: una copia de cada siete lee los discos enteros y compara con la copia anterior cada trozo apuntado como no escrito. Ninguno había cambiado.
- **whole · N not noted**, en rojo: esa comprobación halló trozos escritos sin apuntar. La copia es buena, porque lo leyó todo, y un aviso arriba de la pantalla dice que las copias de esa máquina a ese almacén leen entero desde entonces.

En **Back up a machine**, la casilla **Read every disk whole** pide esa comprobación ahora.

En cada fila:

- **Restore** la trae de vuelta. **As a new machine** pide un nombre y un nodo, no toca la original y arranca la nueva. **Over the original**, solo para un administrador, pone los discos de la copia, todos o uno, en el lugar de los que la máquina tiene ahora: la máquina tiene que estar apagada, lo que escribió desde la copia se pierde, y hay que escribir su nombre para seguir.
- **Verify** vuelve a leer la copia trozo a trozo y dice si está entera; la respuesta se queda bajo su nombre mientras la pantalla sigue abierta.

Los tres puntos al final de la fila abren lo demás. Lo que no se puede hacer también está, en gris, con su motivo.

![Lo demás que hace una fila](../img/10-copias-mas.jpg)

- **Copy to another store** pone la misma copia en un segundo almacén de copias, o en una bóveda. Solo viajan los trozos que al otro almacén le faltan, cada uno se comprueba al salir, y la copia conserva su id. Se deja en marcha y se ve en **Going on now**. Desde entonces la copia tiene una fila por cada almacén en el que está, y cada fila dice dónde está la otra (**Also in**). Restaurar, verificar y borrar actúan sobre la fila desde la que se piden.
- **Lock**, solo para un administrador, pide un número de días: hasta ese día nadie borra la copia desde Caimanos, tenga el papel que tenga, ni a mano ni por un plan, y no se puede desproteger. Una copia con cerrojo dice **Locked until** y el día junto a su nombre. **Lock for longer** lleva el día más lejos; un cerrojo nunca se acorta ni se quita.
- **Protect** la guarda de todos los planes y de **Delete**, hasta **Unprotect**. Una copia protegida lo dice junto a su nombre.
- **Delete** la quita de la lista. Su sitio vuelve cuando se limpia el almacén.

![Copiar una copia a una bóveda](../img/10-copias-copiar.jpg)

El cerrojo en un almacén por NFS vale frente a Caimanos: un error, un plan mal puesto, la cuenta de un administrador en otras manos. No vale frente a quien sea root en un nodo o en el servidor del almacén, que puede quitar los ficheros. Para eso está la bóveda, más abajo.

![Poner el cerrojo a una copia](../img/10-copias-cerrojo.jpg)

![Restaurar sobre la original](../img/10-copias-restaurar.jpg)

**Plans** son las copias que se sacan solas. Un plan dice qué máquinas (todas, las de un nodo o algunas por su nombre), a qué almacén, a qué hora en UTC y qué días, y cuántas conserva de cada máquina: las tantas más nuevas, una al día durante tantos días, una a la semana durante tantas semanas y una al mes durante tantos meses. Tras cada pasada el plan borra las suyas que ya no conserva, nunca una protegida ni una sacada a mano, y limpia el almacén.

![Plans](../img/10-copias-planes.jpg)

Cada plan enseña su estado y cuándo le toca, y cómo fue la última vez: cuántas se hicieron, cuántas se pasaron por alto y cuántas fallaron, con **See why** para las que no se hicieron. Un plan no apaga ninguna máquina: la que no se puede copiar tal como está se pasa por alto, con un suceso en Activity. **Run now** lo lleva a cabo sin esperar a su hora, **Change** lo abre, **Switch off** lo deja ahí sin sacar nada, y **Remove** lo quita y deja sus copias, que ya nada borra por sí solo. Una máquina que un plan cubre y que lleva dos días sin copia levanta una alerta.

Un plan puede guardar **una segunda copia en otro sitio** (**A second copy, somewhere else**): otro almacén de copias, o una bóveda. Cada copia que el plan saca se lleva allí en cuanto está sacada. Si el segundo sitio es un almacén por NFS, el plan dice cuántas conserva allí, que pueden ser más que aquí, y cuántos días lleva cerrojo cada copia de allí, 14 si no se dice nada y 0 para no ponerlo. Si es una bóveda, solo se piden los días: la bóveda guarda cada copia hasta ese día, o durante su propio mínimo si es más largo, y después la suelta ella sola. La copia que no llega, porque el segundo sitio no responde, va con la siguiente, y el plan dice cuántas esperan (**not copied to**). Una máquina que lleva dos días sin copia en el segundo sitio levanta una alerta propia.

![Un plan nuevo](../img/10-copias-plan-nuevo.jpg)

**Stores** son los sitios adonde van las copias: un directorio que exporta un servidor NFS, aparte de los almacenes de las máquinas, que cada nodo monta por sí solo. **Add a store** pide un nombre, el servidor y el directorio; un directorio que ya fue almacén vuelve con las copias que guarda. Cada almacén enseña si está listo en este nodo, cuántas copias guarda y cuánto está lleno. Si un almacén no está listo, sus copias no se listan y un aviso arriba lo dice.

![Almacenes de copias](../img/10-copias-almacenes.jpg)

Un almacén puede ser también **una bóveda** (**A vault**): una máquina aparte del cluster que lleva el programa `caiman-vault` y no monta nada del cluster. Las copias se llevan a ella y se leen de ella, y no tiene ninguna petición que borre una, escriba encima de una o la guarde menos tiempo. Guarda cada copia los días con los que se arrancó, 14 si no se dijo nada, marca los ficheros como inmutables en su disco y los suelta ella sola cuando les llega el día, según su propio reloj. Un cluster en malas manos, con la cuenta de un administrador y root en todos los nodos, no puede quitar lo que la bóveda guarda. Quien sea root en la máquina de la bóveda sí puede.

En **Add a store**, **A vault** pide un nombre, la dirección de la bóveda (`https://` y su puerto), la huella de su certificado, que `caiman-vault fingerprint` imprime en esa máquina, y la credencial de este cluster, que `caiman-vault token add` imprimió allí una sola vez. El cluster habla con la bóveda solo si enseña ese certificado. La credencial se guarda en el cluster y no se vuelve a enseñar.

![Dar de alta una bóveda](../img/10-copias-boveda.jpg)

La fila de una bóveda enseña su dirección, los días que guarda cada copia como mínimo y cuánto está llena, y no tiene **Clean**: se limpia sola. Las copias que están en una bóveda dicen **Vault** junto a su nombre y llevan cerrojo desde que llegan; se pueden restaurar, verificar y cerrar por más tiempo, no borrar ni proteger. Una copia no se saca directamente a una bóveda: se saca a un almacén por NFS y se lleva, a mano o por un plan. **Remove** quita la bóveda de la lista; lo que guarda se queda allí hasta su día.

**Clean** devuelve el sitio de las copias borradas. Primero cuenta, sin tocar nada: lo que quitaría, lo que alguna copia usa todavía, y lo que deja por tener menos de un día, que puede ser de una copia que se está sacando. Después **Give back** lo hace. Un almacén no se limpia mientras se saca una copia hacia él. **Remove** quita el almacén de la lista; lo que guarda se queda en su servidor.

![Limpiar un almacén](../img/10-copias-limpiar.jpg)

#### Almacenes cifrados y la clave de copias

Un almacén, por NFS o bóveda, puede ser **cifrado**: cada trozo, y lo que se dice de cada máquina (su nombre, su definición, la nota, quién sacó la copia), se sella en el nodo antes de salir. Quien lea el disco del servidor, la bóveda o el cable no lee nada. Quedan en claro la lista de trozos, las fechas, los tamaños, el cerrojo y el identificador de la máquina. Se elige al dar de alta el almacén y no se cambia después; los almacenes que ya había siguen como estaban.

Todo se sella con **la clave de copias** del cluster, que está arriba en **Stores**. El panel dice qué clave está en uso, cuándo se sacó a un fichero y quién lo hizo, las claves que se conservan de antes y, si la hay, la que espera. Solo un administrador ve los botones.

![La clave de copias y los almacenes cifrados](../img/10-copias-clave.jpg)

- **Make the key** crea la clave. Se guarda en el cluster y no se enseña nunca.
- **Write it out** la saca a un fichero sellado con una frase, que se pide dos veces y ha de tener 12 caracteres o más. El navegador guarda el fichero. La frase no se guarda en ningún sitio.
- **Take in a file** mete un fichero sacado antes, de este cluster o del que se perdió, con su frase. Un cluster sin clave toma la del fichero como suya; uno con clave añade las que le faltan y sigue con la suya.

![Sacar la clave a un fichero](../img/10-copias-clave-sacar.jpg)

**Guarde el fichero y la frase fuera del cluster, y no juntos.** Los dos abren todas las copias cifradas, y son la única vuelta a ellas si el cluster se pierde: sin clave, las copias cifradas no las abre nadie, nosotros tampoco. Por eso ningún almacén se da de alta cifrado hasta que la clave se ha sacado una vez, y un aviso arriba lo recuerda mientras no se haya hecho.

En **Add a store**, la casilla **Encrypted** hace cifrado el almacén. Si el cluster no tiene clave o nunca se sacó, la casilla está apagada y dice qué falta. Una bóveda es la máquina que queda más lejos de usted: es la que más conviene cifrar. Un directorio o una bóveda que ya fueron un almacén cifrado se dan de alta otra vez con la casilla puesta y vuelven con sus copias.

![Dar de alta un almacén cifrado](../img/10-copias-cifrado-alta.jpg)

Los almacenes y las copias cifrados llevan la insignia **Encrypted**. Lo sellado no se deja en claro: una copia cifrada solo se puede copiar a otro almacén cifrado, y un plan cuyo primer almacén es cifrado no admite un segundo que no lo sea. Al revés sí: una copia en claro que se lleva a un almacén cifrado se sella de camino; para eso se leen todos sus trozos, y se envían solo los que faltan allí.

**Make a new key** cambia la clave. La nueva espera hasta que se saca con **Write it out**, y entonces entra en uso; la anterior se conserva para abrir lo que selló, y el fichero nuevo lleva las dos y sustituye a los anteriores. Nada de lo ya guardado se vuelve a sellar. La primera copia de cada máquina después del cambio se lee y se guarda entera, porque no reutiliza trozos sellados con la clave vieja: el almacén crece en eso hasta que los planes sueltan las copias viejas y se limpia.

Una copia sellada con una clave que el cluster no tiene sale como **Sealed, its key is missing**, dice qué clave pide, y no se restaura, verifica ni copia hasta que esa clave se mete con **Take in a file**.

![Una copia cuya clave falta](../img/10-copias-clave-falta.jpg)

Lo que el cifrado no hace: la clave vive en el cluster, así que quien sea root en un nodo puede leerla; no cifra en su sitio lo que ya estaba guardado en claro; no cifra los discos de las máquinas; y no hay forma de quitar una clave del cluster.

Lo que todavía no hay: no se puede sacar una copia desde el panel de una máquina, solo desde esta pantalla; una máquina encendida no se copia en un almacén que no comparte bloques ni en un LUN; una copia no se saca directamente a una bóveda, ni se lleva a S3; y lo que ya está guardado en claro no se cifra en su sitio.

### Backups con caimanos

```bash
caimanos backup store add copias --nfs 10.0.0.9:/srv/copias
caimanos backup take web-1 --to copias --note "antes de la subida"
caimanos backup list
caimanos backup running                      # lo que se está haciendo, y cuánto lleva
caimanos backup verify bk-0456c002
caimanos backup restore bk-0456c002 --as web-1-vuelta
caimanos backup restore bk-0456c002 --over --yes
caimanos backup protect bk-0456c002
caimanos backup plan add nightly --machines all --to copias --at 02:30
caimanos backup plan run nightly
caimanos backup store clean copias --dry-run
caimanos backup store add fuera --vault https://10.0.0.9:8770 --fingerprint 3f9a...c1 --token-file /root/vault.token
caimanos backup copy bk-0456c002 --to fuera  # la misma copia, en un segundo sitio
caimanos backup lock bk-0456c002 --days 30   # nadie la borra hasta entonces
caimanos backup plan edit nightly --also-to fuera --lock-days 30
caimanos backup key new                      # la clave de copias del cluster
caimanos backup key export --to /root/clave-copias.json   # pide una frase; guárdelo fuera
caimanos backup store add sellado --nfs 10.0.0.9:/srv/sellado --encrypted
caimanos backup key show
```

El resto está en `docs/operations/cli.md`.

---

## 11. Topology: el cluster en un dibujo

![Topology](../img/10-topologia.jpg)

Un árbol con el cluster arriba, sus nodos en fila y, debajo de cada nodo, las máquinas encendidas que lleva. Cada nodo muestra su uso de CPU, núcleos, memoria y número de máquinas. Cada máquina, su uso de CPU y su memoria. Es una pantalla para mirar: no tiene acciones.

### Topology con caimanos

No hay dibujo en la línea de órdenes. `caimanos node list` y `caimanos vm list` dan qué nodos hay y en cuál está cada máquina.

---

## 12. Import: traer una máquina

Import crea una máquina a partir de una imagen de disco. Lo usa un operador o un administrador; quien solo tiene lectura no ve esta sección.

![Import, paso 1: origen](../img/11-importar-origen.jpg)

### Importar una imagen de disco

1. Copia la imagen (qcow2 o raw) al directorio `/var/lib/caiman/imports` del nodo al que está conectada la consola.
2. En **Source**, elige **Disk image on the node** y pulsa **Continue**.
3. En **Image**, elige el fichero. **Refresh** vuelve a leer el directorio. Al elegirlo aparecen el nombre de la máquina nueva, sus vCPU, su memoria y el firmware; cámbialos si hace falta.

   ![Import, paso 2: imagen](../img/11-importar-imagen.jpg)

   ![Import, datos de la máquina nueva](../img/11-importar-datos.jpg)

4. Pulsa **Import**. La consola muestra el avance real: primero **Converting the disk**, con lo leído de la imagen, y luego **Creating the machine**.

   ![Import en marcha](../img/11-importar-en-marcha.jpg)

5. Al terminar dice **Imported** y nombra la máquina creada, ya encendida. **View virtual machines** lleva a la lista e **Import another** empieza otra.

   ![Import terminado](../img/11-importar-hecho.jpg)

La imagen se convierte en el disco de la máquina; el fichero original se queda donde estaba. El disco de una máquina importada vive en el nodo, no en un almacén compartido: la máquina no se mueve en vivo ni se arranca en otro nodo si el suyo se pierde.

En el laboratorio, una imagen raw de 3 GiB (1 GiB de datos reales) se importó en unos 15 segundos.

Las imágenes VMDK no se leen: conviértelas antes a qcow2 o raw.

### Los demás orígenes

Proxmox VE, VMware vSphere, AWS EC2, KVM / libvirt, OpenStack, Oracle VM, oVirt / OLVM y Nutanix AHV aparecen en la lista. Hoy solo listan las máquinas del origen; no las traen. Para traer una, exporta su disco, cópialo al nodo e impórtalo como imagen.

### Import con caimanos

`caimanos` no tiene orden para importar: la importación de una imagen de disco se hace desde Havana.

---

## 13. Users and roles: quién entra y qué puede hacer

![Users and roles](../img/12-usuarios.jpg)

Arriba está tu cuenta: nombre, papel, lo que ese papel permite y hasta cuándo dura tu sesión. **Change my password** cambia tu clave.

Debajo, tres pestañas: **Users**, **Sign-in sources** y **Tokens**.

### Los tres papeles

| Papel | Qué puede hacer |
|---|---|
| **Read-only** | Mira máquinas, nodos, almacenes, redes y sucesos. No cambia nada y no ve consolas. |
| **Operator** | Lleva las máquinas: las crea, enciende, para, mueve, cambia y borra, con sus discos y volúmenes; usa sus consolas e importa. |
| **Administrator** | Todo: además de llevar máquinas, los nodos, los almacenes y la SAN, las redes, DRS, el cluster y sus usuarios. |

Los usuarios son del cluster: uno creado en cualquier nodo entra en todos.

### Users: los usuarios

La tabla da, por usuario, el nombre, el papel, por dónde entra (**Kept here** si su clave se guarda en el cluster, o el nombre del origen), el estado, la última entrada y cuándo se añadió. Desde cada fila se le cambia el papel o la clave, se desactiva, se vuelve a activar o se quita.

`admin`, el administrador con el que se montó el cluster, no se puede quitar, desactivar ni cambiar de papel.

#### Añadir un usuario

Pulsa **Add a user**.

![Formulario Add a user](../img/12-usuario-nuevo.jpg)

Escribe el nombre, elige el papel y pon una clave de 12 caracteres o más, dos veces. Dile tú la clave a esa persona; podrá cambiarla al entrar, en esta misma página.

Con usuarios creados, la lista queda así:

![Lista de usuarios](../img/12-usuarios-lista.jpg)

Cada fila tiene cuatro botones:

- **Role** cambia su papel. Al cambiarlo se cierra todo lo que esa persona tenga abierto, en todos los nodos; vuelve a entrar con la misma clave.
- **New password** le pone una clave nueva.
- **Disable** le impide entrar sin quitarlo; **Enable** lo deshace.
- **Remove** lo quita.

![Cambiar el papel de un usuario](../img/12-usuario-papel.jpg)

**New password** sirve para quien ha olvidado la suya. Al ponerla se cierra lo que esa persona tenga abierto y la clave anterior deja de valer.

![Poner una clave nueva a un usuario](../img/12-usuario-clave.jpg)

**Disable** pide confirmación. La persona no puede entrar hasta que se la vuelva a activar, y se cierra lo que tenga abierto en todos los nodos. Su clave y su papel se conservan.

![Desactivar un usuario](../img/12-usuario-desactivar.jpg)

**Remove** también pide confirmación. La persona ya no puede entrar y se cierra lo que tenga abierto. Lo que haya creado se queda como está.

![Quitar un usuario](../img/12-usuario-quitar.jpg)

### Sign-in sources: otros sitios donde se comprueba la clave

Un origen dice quién es alguien y en qué grupos está. Aquí, cada grupo recibe un papel. Los usuarios guardados en el cluster, y `admin`, nunca dependen de un origen.

![Sign-in sources](../img/12-origenes-vacio.jpg)

Quien entra por un origen recibe un usuario aquí la primera vez, con el papel de sus grupos.

A un directorio o a un dominio se le vuelve a preguntar cada cinco minutos por quienes entraron por él: a quien ya no está, o se quedó sin papel, se le cierra lo que tenía abierto. Un origen que no contesta no cierra la sesión de nadie, pero nadie nuevo entra por él mientras tanto. Para cambiar los servidores o el certificado de un origen hay que quitarlo y volver a añadirlo, o usar la línea de órdenes.

Pulsa **Add a source** y elige la clase.

#### LDAP directory

![Alta de un directorio LDAP](../img/12-origen-nuevo-ldap.jpg)

| Campo | Qué es |
|---|---|
| **Name here** | Nombre del origen en Caimanos. |
| **Servers** | Uno por línea, se prueban por orden. Por ejemplo `ldaps://directory.example.org`. |
| **Where people are** | Rama del directorio donde están las personas. |
| **Account that looks people up** y **Its password** | Opcional. Cuenta con la que se busca a las personas. |
| **Attribute with the name** | Atributo con el nombre de entrada, por defecto `uid`. |
| **Groups are found** | **On the person** (un atributo de la persona, por defecto `memberOf`) o **By searching**. |
| **Certificate of the authority that signs the servers', in PEM** | Si se deja vacío, valen las autoridades en las que confía el nodo. |

#### Active Directory domain

![Alta de un dominio de Active Directory](../img/12-origen-nuevo-ad.jpg)

Las personas entran con su nombre de inicio de sesión, solo o como `nombre@example.org` o `EXAMPLE\nombre`. Un grupo cuenta para quien está en él directamente o a través de otro grupo.

Se pide el dominio, los controladores de dominio (uno por línea), la cuenta que busca a las personas y su clave y, opcionales, bajo qué rama mirar, el nombre corto del dominio y el certificado de la autoridad. El certificado de los servidores se comprueba siempre. La clave de la cuenta la guarda el cluster y no se vuelve a mostrar.

Probado en laboratorio contra un dominio Samba. No se ha probado contra un Active Directory de Microsoft.

#### Accounts of the nodes

![Alta de las cuentas de los nodos](../img/12-origen-nuevo-pam.jpg)

Cada nodo comprueba sus propias cuentas, a través de PAM. Una persona entra en los nodos donde tiene cuenta; `root` nunca entra así. El papel sale de los grupos de la cuenta en ese nodo, para empezar `caiman-admins`, `caiman-operators` y `caiman-viewers`.

#### Un origen dado de alta

![La lista con un directorio LDAP recién añadido](../img/12-origen-lista.jpg)

Al añadirlo, el origen aparece en la lista con su clase, a qué servidores se pregunta y cómo (en la captura, **Encrypted, its own authority**: cifrado y con el certificado de autoridad que se pegó), cuántos usuarios han entrado por él y su estado. Recién añadido dice **No group has a role**: todavía nadie puede entrar por él, porque ningún grupo tiene papel.

Cada fila tiene **Roles**, **Test**, **Ask again** (volver a preguntar ahora por quienes entraron por él, sin esperar los cinco minutos), **Account password** (cambiar la clave de la cuenta que busca a las personas), **Disable** y **Remove**.

#### Probar una cuenta

**Test** pregunta al directorio desde el nodo con el que habla la página. No pide ninguna clave y no cambia nada. El nombre es opcional: sin él solo se comprueba que el directorio contesta.

![Test de una persona cuyo grupo aún no tiene papel](../img/12-origen-probar-sin-papel.jpg)

Con un nombre, la respuesta dice quién es esa persona en el directorio, en qué grupos está y si podría entrar. En la captura el directorio contesta y encuentra a la persona, pero no entraría: ninguno de sus grupos tiene papel aquí.

#### Papeles por grupo

![La tabla de papeles de un origen](../img/12-origen-papeles.jpg)

En **Roles** se escribe un grupo del directorio, por su nombre o por su entrada completa (`cn=...`), y se le da un papel. **Add a group** añade otra línea. Quien está en varios grupos recibe el papel más alto; quien no está en ninguno no entra. **Save the roles** guarda la tabla y vuelve a preguntar al directorio en ese momento: a quien se queda sin papel se le cierra lo que tenía abierto, y quien cambia de papel vuelve a entrar con el nuevo.

![La lista con el grupo y su papel](../img/12-origen-con-papel.jpg)

Con la tabla guardada, la misma prueba dice ya con qué papel entraría la persona:

![Test de la misma persona con el papel de su grupo](../img/12-origen-probar.jpg)

#### Quitar un origen

![Confirmación para quitar un origen](../img/12-origen-quitar.jpg)

**Remove** pide confirmación. Al quitar un origen ya nadie entra por él, y se quitan también los usuarios que hubieran entrado por él; el aviso dice cuántos son.

Recorrido en laboratorio con un directorio OpenLDAP de prueba por LDAPS: alta, prueba, papeles y baja. En esta pasada no se entró en Havana con una cuenta del directorio.

### Tokens: la entrada de los programas

Un token deja entrar a un programa sin la clave de nadie: un guion, una copia de seguridad, un monitor. Tiene un nombre, un papel y un final, y nunca administra quién entra.

![Tokens](../img/12-tokens-vacio.jpg)

#### Crear un token

Pulsa **Add a token**.

![Formulario Add a token](../img/12-token-nuevo.jpg)

Ponle un nombre (es como lo llamarán los sucesos de Activity), elige el papel y cuánto dura: 30 días, 90 días, un año, sin final u otra fecha. Pulsa **Make the token**.

El token se muestra una sola vez, justo después. Cópialo y guárdalo entonces: el cluster solo conserva lo necesario para reconocerlo.

Ten en cuenta que:

- un token desactivado o quitado se rechaza en todos los nodos en dos segundos;
- uno caducado sigue en la lista hasta que se quita, y no se puede alargar: hay que hacer otro;
- "Last used" se apunta cada diez minutos como mucho;
- sea cual sea su papel, un token nunca lee ni cambia usuarios, tokens, orígenes ni claves, ni lee lo que un nodo necesita para unirse.

![Token recién creado](../img/12-token-creado.jpg)

(En la captura el valor del token está tapado.) La ventana dice también hasta cuándo dura y cómo se usa: un programa lo envía en la cabecera `Authorization: Bearer`, y la línea de órdenes lo lee de la variable `CAIMANOS_TOKEN`. **Copy** lo copia; **I have kept it** cierra la ventana.

#### La lista de tokens

![Lista de tokens](../img/12-tokens-lista.jpg)

Por token: nombre y comienzo de su valor (para reconocerlo), papel, estado, hasta cuándo dura, último uso, y cuándo y quién lo hizo. **Disable** lo desactiva sin quitarlo y **Remove** lo quita.

![Confirmación de quitar un token](../img/12-token-quitar.jpg)

Al quitarlo, el programa que lo tiene es rechazado en todos los nodos desde ese momento y el token no se puede recuperar. Lo que el programa hizo se queda como está.

### Usuarios, orígenes y tokens con caimanos

Las claves no se escriben en la orden: `caimanos` las pregunta, o las lee de la entrada estándar con `--password-stdin`. Los papeles se llaman `admin`, `operator` y `viewer` (Read-only).

```bash
# Usuarios
caimanos user list
caimanos user add manual-lector --role viewer
caimanos user role manual-lector operator
caimanos user passwd manual-lector
caimanos user disable manual-lector
caimanos user enable manual-lector
caimanos user remove manual-lector
caimanos auth passwd                     # tu propia clave

# Orígenes de entrada
caimanos auth source list
caimanos auth source add-ldap directorio --server ldaps://ldap.example.org \
    --base ou=people,dc=example,dc=org
caimanos auth source map directorio operadores operator
caimanos auth source test directorio ana # qué papel tendría, sin pedir clave
caimanos auth source disable directorio
caimanos auth source remove directorio

# Tokens para programas
caimanos auth token list
caimanos auth token add copias --role viewer --expires 30d
caimanos auth token disable copias
caimanos auth token remove copias
```

`auth source add-ad` da de alta un dominio de Active Directory y `auth source add-pam` las cuentas de los propios nodos. El token se imprime una sola vez, al crearlo, igual que en Havana. El programa lo usa en la variable `CAIMANOS_TOKEN` o en la cabecera `Authorization: Bearer`.

---

## 14. Varios clusters en la misma consola

La misma consola puede mostrar más de un cluster. Cada cluster conserva su propio menú, de modo que producción y pruebas no se mezclan; lo que sigue sirve para moverse entre ellos sin perderse.

Pulsa el nombre del cluster, arriba en la barra lateral, y después **Connect a cluster**.

![Formulario Connect a cluster](../img/13-conectar-cluster.jpg)

Escribe la dirección del otro cluster (mejor su dirección de cluster, si la tiene: la consola sigue así al nodo que lo dirija), un nombre para mostrarlo, y el usuario y la clave de una cuenta de ese cluster. La clave se envía a ese cluster y no se guarda en ningún sitio; lo que se guarda, en este navegador, es la sesión que devuelve.

Pulsa el nombre de un cluster para pasar a él. La **×** de su fila hace que este navegador lo olvide; el cluster no cambia.

### Etiqueta y color de cada cluster

Al conectar un cluster puedes darle una etiqueta (**Label**) y un color (**Colour**). La etiqueta es una palabra de hasta 16 letras: la consola propone Production, Staging, Test y Lab, y admite cualquier otra. Hay seis colores, o ninguno.

Para ponerlos o cambiarlos después, pulsa el lápiz de la fila del cluster en la barra lateral.

![Nombre, etiqueta y color de un cluster](../img/14-etiqueta-color.jpg)

Desde que un cluster tiene etiqueta o color, o hay más de uno conectado, la barra de arriba de todas las páginas dice en cuál estás: una franja del color del cluster y, a la izquierda, su nombre con la etiqueta. El color nunca va solo, siempre con la etiqueta escrita. Las preguntas de borrar una máquina y de vaciar, reiniciar, apagar o sacar un nodo nombran también el cluster.

El nombre, la etiqueta y el color son del cluster. Cuando un administrador los cambia con el lápiz se guardan en el propio cluster, y los ve igual cualquier persona que lo abra, desde cualquier navegador; el diálogo lo dice, y enseña el identificador del cluster, que no cambia nunca. El nombre del cluster lleva letras, cifras, punto, guion y guion bajo, sin espacios. Quien no es administrador ve lo que el cluster tiene puesto y no puede cambiarlo; lo que el cluster aún no tiene puede ponerlo para sí, y se guarda solo en su navegador.

Un cluster con una versión anterior de Caimanos no guarda nada de esto: ahí el nombre, la etiqueta y el color siguen en el navegador, y en otro hay que ponerlos de nuevo. Lo mismo pasa con un nodo que no forma parte de ningún cluster.

### Buscar en todos los clusters

Con más de un cluster conectado, el buscador de arriba (tecla **/**) mira en todos a la vez: máquinas, nodos y redes. Cada resultado dice de qué cluster es, con su color y su etiqueta, y salen primero los del cluster en el que estás. Al elegir uno, la consola pasa a ese cluster y abre la máquina, o la sección de nodos o de redes.

![El buscador con resultados de dos clusters](../img/14-buscador-todos.jpg)

Si un cluster no contesta o su sesión ha terminado, una línea al pie de los resultados dice que en ese no se ha buscado. La lista de máquinas y nodos de cada cluster se refresca cada pocos segundos, así que algo recién creado en otro cluster puede tardar ese tiempo en aparecer.

### Todos los clusters a la vez

Con más de un cluster conectado se puede elegir verlos todos a la vez (**All clusters**). En ese modo, Overview, Virtual machines, Nodes y Activity muestran juntos los de todos; lo que se configura cluster a cluster pregunta antes cuál.

![Overview de todos los clusters](../img/14-todos-overview.jpg)

**Virtual machines** lista las máquinas de todos los clusters con una columna **Cluster**. La caja de encima filtra por nombre, cluster, etiqueta, nodo o dirección. Desde ahí se enciende y se apaga; para todo lo demás, pulsa el nombre de la máquina o **Open**: la consola pasa a su cluster y la abre.

![Máquinas de todos los clusters](../img/14-todas-maquinas.jpg)

**Nodes** es una sola tabla con los nodos de todos los clusters, que se ordena por cualquier columna y se filtra igual. Encima, una línea por cluster dice cómo está cada uno. Vaciar, reiniciar o sacar un nodo se hace dentro de su cluster.

![Nodos de todos los clusters](../img/14-todos-nodos.jpg)

*Las capturas de este capítulo están tomadas contra dos nodos sueltos arrancados en la misma máquina, no contra dos clusters de varios nodos.*

### Enlazar dos clusters

Conectar varios clusters en la consola, como se ha visto hasta aquí, es cosa de tu navegador: cada cluster sigue sin saber nada de los otros. **Enlazar** es otra cosa: dos clusters se presentan, se guardan la llave del otro y a partir de ahí se reconocen. Se hace en **Links**, en el grupo Access, y solo lo ve un administrador.

![La página Links con un cluster enlazado](../img/14-enlaces.jpg)

Se enlaza con una invitación, en dos pasos:

1. En uno de los dos clusters pulsa **Invite a cluster**. Elige qué podrá hacer aquí la gente del otro cluster (**Nothing**, **Read-only**, **Operator** o **Administrator**) y pulsa el botón. La consola enseña la invitación, un texto largo que se copia entero. Vale una sola vez y durante una hora.

![Pedir una invitación](../img/14-enlaces-invitar.jpg)

![La invitación, lista para copiar](../img/14-enlaces-invitacion.jpg)

2. En el otro cluster pulsa **Link with an invitation**, pega el texto, elige qué podrá hacer allí la gente del primero y confirma.

![Presentar la invitación en el otro cluster](../img/14-enlaces-enlazar.jpg)

Desde ese momento los dos clusters salen en la lista del otro. Cada fila dice cómo está el otro cluster ahora mismo (la página se lo pregunta cada pocos segundos mientras está abierta), qué deja cada lado a la gente del otro, por qué nodos se le alcanza y desde cuándo están enlazados. **Change** cambia lo que este cluster concede; lo que concede el otro solo se cambia allí.

Si ninguno de los nodos del otro cluster contesta, la fila lo dice, con la última vez que contestó. El enlace se conserva: cuando vuelva, vuelve a contestar.

![Un cluster enlazado que no contesta](../img/14-enlaces-no-contesta.jpg)

**Undo** deshace el enlace. Si el otro cluster está encendido se le avisa; si no, se entera al volver. En el otro lado la fila queda como deshecha y un aviso lo dice arriba: ya no pasa nada entre los dos hasta que se deshaga también allí o se enlacen de nuevo con otra invitación.

![El otro cluster deshizo el enlace](../img/14-enlaces-cortado.jpg)

Tres cosas que conviene saber:

- Los dos clusters tienen que hablar entre sus miembros por TLS (es lo que hace un cluster nuevo). Los clusters enlazados se hablan igual, por el mismo puerto y con una llave por lado; un nodo de otro cluster nunca pasa por miembro de este.
- **Lo que se concede vale en la consola y en la línea de órdenes.** Una persona que ha entrado en un cluster pide cosas al otro: su cluster responde por ella con un pase firmado de cinco minutos, y el otro la atiende con el menor de dos papeles, el que tiene en casa y el que el enlace concede. Allí figura como `madrid/ana`, y así queda en Audit y en Activity. Nunca se gestiona por un enlace quién entra en el otro cluster (usuarios, tokens, orígenes, contraseñas, enlaces). Mover máquinas de un cluster a otro llega con versiones posteriores.
- Si un cluster cambia todos sus nodos mientras el otro está apagado, el otro ya no sabe dónde encontrarlo (y el que cambió ve el enlace como deshecho en el otro lado, porque el otro no reconoce sus nodos nuevos). No hace falta enlazarlos de nuevo: un administrador de cualquiera de los dos lanza `caimanos link refresh lisboa --at 10.0.0.5:8766`, con la dirección del puerto seguro de un nodo que el otro cluster tenga ahora. Ese nodo demuestra ser del mismo cluster con la clave con la que se hizo el enlace, y este cluster se lo demuestra igual; el enlace conserva lo que cada uno concede. Si no lo demuestra, el enlace queda como estaba. En la consola es el botón **Find again**, que sale bajo el estado de un enlace que no contesta o que figura deshecho en el otro lado.

  ![Un enlace que no contesta, con Find again](../img/14-enlaces-buscar.jpg)

  ![El diálogo de Find again](../img/14-enlaces-buscar-dialogo.jpg)

Con caimanos:

```bash
caimanos link invite --grant viewer            # en un cluster: escribe la invitación
caimanos link add INVITACIÓN --grant operator  # en el otro
caimanos link list
caimanos link grant lisboa admin
caimanos link refresh lisboa --at 10.0.0.5:8766
caimanos link remove lisboa
```

### Los clusters enlazados, sin conectarse a ellos

Al entrar en un cluster, los que están enlazados con él y te conceden algo aparecen solos en la lista de clusters, con el icono del enlace. No hay que conectarse a ellos ni entrar otra vez: vale la sesión del cluster en el que entraste, y el navegador solo necesita alcanzar ese.

![Un cluster enlazado en la lista de clusters](../img/14-conjuntas-lista.jpg)

**All clusters** los cuenta como a los demás. Debajo del nombre dice con qué cluster está enlazado.

![All clusters con un cluster enlazado](../img/14-conjuntas-todos.jpg)

Al abrirlo, todas las secciones funcionan como en cualquier cluster, con el papel que te toca allí (lo dice al pie, junto a tu nombre). Dos cosas no se hacen desde aquí: **Users and roles** y **Links** del cluster enlazado dicen que se gestionan entrando en él, y la consola de una máquina se lee pero no se escribe en ella.

![Dentro del cluster enlazado, la página Links](../img/14-conjuntas-dentro.jpg)

Si el cluster enlazado deja de contestar, las listas no esperan por él: enseñan lo último que dijo, atenuado, con la hora, y sin botones.

![Un cluster enlazado que no contesta, con lo último que dijo](../img/14-conjuntas-callado.jpg)

Cuando el otro cluster deshace el enlace o deja de concederte nada, desaparece de la lista.

Con caimanos, las mismas listas:

```bash
caimanos everywhere clusters
caimanos everywhere vms
caimanos everywhere nodes
```

*Las capturas de este apartado están tomadas contra un cluster de tres nodos y otro de uno arrancados en la misma máquina.*

### Enviar una máquina a un cluster enlazado

Una máquina se puede trasladar a un cluster enlazado, o dejar allí una copia. Lo que sigue es para una máquina apagada; el caso de la encendida está más abajo. Hace falta ser operador aquí y que el otro cluster conceda al menos operador. Se pide desde el cluster que tiene la máquina, con la sesión de ese cluster: en la ficha de la máquina, menú de tres puntos, **Send to another cluster**.

![Send to another cluster en el menú de la máquina](../img/14-enviar-menu.jpg)

El diálogo pregunta a qué cluster va, con qué nombre, en qué almacén y en qué red de allí. Los almacenes y las redes que ofrece son los del otro cluster, preguntados en ese momento.

![El diálogo de enviar una máquina](../img/14-enviar.jpg)

- **Give it a new address there**: sin marcar, la máquina conserva su dirección, y el otro cluster rechaza el envío si esa dirección ya es de otra máquina o no cabe en la red elegida. Marcada, recibe una dirección de allí.
- **Keep it here too**: marcada, lo que llega es una copia, con identificador y tarjeta de red (MAC) nuevos, y la de aquí queda como estaba. Sin marcar es un traslado: la máquina conserva su identificador y su MAC, y aquí se borra.

![Enviar una copia](../img/14-enviar-copia.jpg)

Qué pasa al pulsar **Send**:

1. El otro cluster dice si la puede tener: nombre libre, procesadores y memoria, sitio en el almacén, red, dirección, y que existan allí con el mismo nombre los grupos de cortafuegos de la máquina. Si algo falta lo dice y no se envía nada.
2. Los discos viajan por el enlace en trozos, cada uno con su suma. Los trozos vacíos no viajan. El trabajo se ve en **Backups**, en *Going on now*, y desde ahí se puede cancelar. Mientras dura, la máquina no se puede encender ni cambiar.
3. El otro cluster vuelve a leer cada disco entero y compara. Solo si coincide crea la máquina, apagada.
4. En un traslado, y solo entonces, la máquina se borra aquí. Si algo falla antes, aquí queda como estaba y allí no queda nada.

Lo que no viaja: las instantáneas (hay que borrarlas antes), las reglas de colocación y las copias de seguridad, que siguen en su almacén. No se puede enviar una máquina suspendida o en pausa, ni desde o hacia un almacén LUN.

#### Mover una máquina encendida

Con la máquina encendida, el mismo diálogo ofrece dos caminos:

- **Move it as it runs**: la máquina se traslada sin apagarla. Sigue corriendo allí con su nombre, su identificador, su tarjeta de red (MAC) y su dirección, y aquí se borra.
- **Send a copy**: esta sigue corriendo aquí y al otro cluster llega una copia de sus discos como están ahora, apagada.

![Mover una máquina encendida](../img/14-mover-encendida.jpg)

Una máquina que se traslada encendida no cambia de red ni de dirección, porque quien habla con ella la perdería. Por eso solo se mueve por una red del sitio que los dos clusters tengan con el mismo nombre y la misma VLAN, y el diálogo no deja elegir red ni pedir dirección nueva. Antes de enviar nada, el otro cluster comprueba que por esa red oye al nodo que tiene la máquina.

Si al otro cluster le falta la red, el diálogo lo dice antes de enviar nada y da la orden con la que un administrador de allí la añade, con los mismos datos que tiene aquí. Si la máquina está en una red interna de este cluster, o la red tiene otra VLAN allí, también lo dice: queda enviar una copia, o apagarla y enviarla.

![El otro cluster no tiene la red de la máquina](../img/14-mover-falta-red.jpg)

Quien es administrador también en el otro cluster (por lo que ese cluster concede en el enlace) ve además un botón que añade allí la red, igual que está aquí: mismo nombre, misma VLAN y mismo rango. El botón solo da nombre a la red; que los switches entre los dos clusters la lleven es cosa del sitio, y el otro cluster lo comprueba antes de enviar nada.

![Añadir desde aquí la red que falta en el otro cluster](../img/14-mover-anadir-red.jpg)

Qué pasa al pulsar **Move it running**:

1. El otro cluster dice si la puede tener y comprueba la red, como arriba.
2. Los discos viajan mientras la máquina corre. Lo que escribe entretanto se envía detrás, en rondas. El trabajo se ve en **Backups**, en *Going on now*, y desde ahí se puede cancelar.
3. El otro cluster vuelve a leer cada disco entero y prepara la máquina.
4. La máquina se detiene un instante, cruza lo último que escribió y su memoria, y sigue corriendo allí. Solo entonces se borra aquí. El aviso final dice cuántos milisegundos estuvo detenida.

![La máquina ya corre en el otro cluster](../img/14-mover-hecho.jpg)

El traslado se abandona, y la máquina sigue corriendo aquí como estaba, si escribe en sus discos más deprisa de lo que cruzan, si el otro cluster deja de contestar (no se la tiene detenida más de 8 segundos esperándolo) o si se cancela. Si se dio la orden de correr allí y nadie contestó, la máquina espera detenida hasta que el otro cluster diga dónde está: nunca corre en los dos.

El límite de velocidad de una tarjeta viaja con la máquina y se le aplica igual en el otro cluster. Una máquina con más de una tarjeta de red se mueve con todas, apagada o encendida: cada una va a la red del mismo nombre, que tiene que existir allí y oírse desde este cluster; si falta alguna, el aviso dice cuál y la orden para añadirla. Un espejo no viaja, porque su destino es una máquina de este cluster: el aviso pide quitarlo antes. En un laboratorio anidado, con una máquina de 1 GiB de memoria y 6 GiB de disco que escribía poco, el traslado tardó 26 segundos y la máquina estuvo detenida 173 milisegundos; son medidas de ese laboratorio, no una promesa para otro equipo.

### Varios clusters con caimanos

En la línea de órdenes cada cluster es un perfil guardado, con su API y su sesión.

```bash
caimanos config set http://10.100.0.250:8765 --name produccion
caimanos config list
caimanos config use produccion
caimanos --profile produccion vm list    # una sola orden contra otro perfil
```

---

## 15. Audit y Logs: quién hizo qué, y qué dijeron los nodos

Las dos pantallas son solo del administrador. A los demás les dicen que no es suyo leerlas, y no piden nada al nodo.

### Audit

Está en el grupo **Access**. **Activity** cuenta lo que le pasó al cluster; **Audit** es la otra cuenta: quién pidió cada cosa, desde dónde, y cómo acabó. Se apunta en la puerta de la API de cada nodo:

- cada petición que cambia algo, haya salido bien o mal;
- cada entrada, y cada contraseña equivocada;
- todo lo que se rechaza por el papel, también una lectura;
- cada consola de máquina que se abre.

Una lectura permitida no se apunta. Lo que llevaba la petición no se guarda nunca: ni contraseñas, ni secretos, ni frases de paso.

Cada fila dice:

| Columna | Qué es |
|---|---|
| **When** | El día y la hora. |
| **Who** | El nombre y su papel. Un token sale como `token:NOMBRE`. **Nobody known** es alguien que no llegó a entrar. |
| **Came in by** | Por dónde entró: la contraseña del administrador, su propia contraseña, un directorio (**Directory NOMBRE**), un token de programa, o root en el propio nodo. |
| **From** | La dirección desde la que llegó la petición. |
| **Asked of** | El nodo al que se le pidió, que es el que guarda el apunte. |
| **What was asked** | La petición tal cual (método y ruta), con el nombre de la máquina si la hay. Las entradas y las consolas salen con palabras. Debajo, el motivo cuando se rechazó o falló. |
| **Ended** | **Done**, **Refused** o **Failed**, con el código de la respuesta. |

![Audit: quién pidió qué, desde dónde y cómo acabó](../img/15-audit.jpg)

Arriba, cuatro tarjetas cuentan las entradas de la lista, las hechas, las rechazadas y las fallidas. La fila de filtros busca por palabras y acota por tiempo (**When**), por persona (**Who**), por resultado (**Ended**) y por nodo. La lista enseña como mucho las 500 más recientes de lo pedido y se refresca sola.

Cada nodo guarda lo suyo durante 365 días. Si un nodo no contesta, un aviso lo nombra: lo que se le pidió a él no está en la lista hasta que vuelva.

**Verify** recorre el registro de cada nodo. Cada línea lleva la huella de la anterior, así que se nota una línea cambiada o líneas quitadas de en medio, y la pantalla dice en qué nodo, fichero y línea se rompe. No se nota que falten líneas del final ni ficheros enteros: quien necesite esa garantía debe sacar copias del registro fuera del nodo.

![Verify dice, nodo por nodo, si el registro se sostiene](../img/15-audit-verificar.jpg)

**Write out CSV** y **Write out JSON** bajan a un fichero lo que los filtros dejan, de la más antigua a la más reciente, hasta 100 000 entradas. Si falta un nodo, el aviso al acabar dice que el fichero no está entero.

### Logs

Está en el grupo **Operations**. Lee lo que dijeron los servicios de un nodo sin entrar en él:

- **API**: el servicio de Caimanos del nodo.
- **Kernel**: el núcleo del nodo.
- **A machine's monitor**: el programa que lleva una máquina. Se elige la máquina, y lo lee el nodo que la tiene. Lo que imprime la propia máquina es su consola, en Virtual machines.

![Logs: lo que dijo la API de un nodo](../img/15-logs.jpg)

Para API y Kernel se elige el nodo; sin elegir, contesta el nodo al que está conectada la consola. **Level** deja solo lo de ese nivel o más grave, **When** acota por tiempo, **Lines** dice cuántas líneas traer (de 200 a 5000) y el cuadro de búsqueda deja solo las líneas con esas palabras.

**Follow** trae cada dos segundos lo que haya nuevo y lo añade al final; la vista sigue la última línea salvo que subas a leer. **Read again** vuelve a preguntar. **Download** baja a un fichero de texto lo que hay en pantalla.

![El monitor de una máquina, leído en el nodo que la tiene](../img/15-logs-maquina.jpg)

Hasta dónde llega hacia atrás lo decide el diario del propio nodo. El monitor de una máquina empieza fichero nuevo cada vez que la máquina arranca. Un nodo apagado no se puede leer, y la pantalla lo dice.

Lo mismo se hace desde la línea de órdenes con `caimanos audit` y `caimanos logs`.

---

## 16. Qué ve cada papel

La consola enseña a cada persona solo lo que su papel le deja hacer.

Tu papel se lee siempre al pie de la barra lateral, bajo tu nombre, y en **Your access** dentro de Overview.

### Administrator

Ve y hace todo lo descrito en este manual. **Audit** y **Logs** son solo suyos: el operador y el de solo lectura ven las dos entradas en la barra lateral, y dentro leen que no les toca.

### Operator

Lleva las máquinas, sus discos y volúmenes, sus consolas e Import. Ve los nodos, los almacenes, la SAN, las redes y DRS, pero no los cambia: en Nodes no tiene **Empty** ni los formularios de dirección, token y clave, y bajo los perfiles de tiempos lee "Only an administrator can change this". En Storage puede crear volúmenes; en **Stores** y **SAN** no tiene botones. En **Firewall** lee los grupos y las reglas, sin botones. En **Alerts** puede marcar una alerta como vista y quitar la marca; las reglas las lee, sin botones. En **Backups** saca copias, restaura como máquina nueva, verifica y cancela; los planes, los almacenes, proteger, borrar y restaurar sobre la original son del administrador.

![Nodes visto por un operador](../img/15-operador-nodos.jpg)

### Read-only

Mira. La barra lateral no le enseña **Import** y Overview no le ofrece **New VM**. En **Alerts** ve las alertas y las reglas, sin ningún botón, y lo mismo las copias, los planes y los almacenes en **Backups**.

![Overview visto por un usuario de solo lectura](../img/15-lector-overview.jpg)

En el detalle de una máquina no tiene botón de encendido ni menú **⋯**, y tampoco la pestaña **Console**; en su lugar lee que su acceso es de solo lectura. Ve la lista de instantáneas, sin **Take a snapshot**, **Revert** ni **Delete**.

![Detalle de una máquina visto con solo lectura](../img/15-lector-maquina.jpg)

En Storage ve los volúmenes, los almacenes y la SAN sin ningún botón que cree, quite o cambie.

![Storage visto con solo lectura](../img/15-lector-storage.jpg)

En **Users and roles** ve solo su propia cuenta, con **Change my password**, y la explicación de los papeles. No ve a los demás usuarios, los orígenes ni los tokens.

![Users and roles visto con solo lectura](../img/15-lector-cuenta.jpg)

---

## 17. La línea de órdenes: caimanos

`caimanos` hace desde un terminal lo mismo que Havana, y sirve además para guiones. Es un cliente de la API: funciona igual en un nodo que en tu propio equipo. Este manual pone al final de cada capítulo las órdenes que corresponden a esa pantalla; aquí va lo común a todas. La referencia completa está en [docs/operations/cli.md](../../operations/cli.md).

### Entrar

```bash
caimanos auth login -u ana      # pregunta la clave y guarda la sesión, que dura un día
caimanos auth whoami
caimanos auth logout
```

Sin `-u` entra como `admin`. En el propio nodo, la cuenta `root` del sistema no necesita entrar: `caimanos` usa la puerta local del nodo y actúa como administrador.

### Contra qué cluster

Sin decir nada, `caimanos` habla con el nodo en el que se ejecuta. Desde otro equipo se le dice la dirección con `--api`, o se guarda en un perfil (ver [capítulo 14](#14-varios-clusters-en-la-misma-consola)).

```bash
caimanos --api http://10.100.0.250:8765 vm list
```

### Opciones que valen con cualquier orden

| Opción | Para qué |
| --- | --- |
| `--api URL` | La API con la que hablar. También en `CAIMANOS_API`. |
| `--token TOKEN` | Un token en lugar de la sesión guardada. Mejor en `CAIMANOS_TOKEN`, que no queda a la vista. |
| `--profile NOMBRE` | El perfil guardado que se usa. |
| `--cluster NOMBRE` | Un cluster enlazado al que preguntar, a través de aquel con el que hablas. |
| `-o table`, `json`, `yaml`, `value` | Cómo se enseña la respuesta. `table` es para leer; las demás, para programas. |
| `-c COLUMNA` | Solo esas columnas. |
| `-y` | No pregunta antes de borrar o cambiar. Hace falta en un guion. |
| `-q` | No dice nada que no sea la respuesta. |

Cada orden explica sus opciones con `--help`, por ejemplo `caimanos vm create --help`.

### Lo que hay en un sitio y no en el otro

| Solo en Havana | Solo en caimanos |
| --- | --- |
| La consola gráfica de una máquina | `vm log`: lo que la máquina ha escrito en su consola |
| Importar una imagen de disco | `cluster init` y `cluster join`: fundar un cluster y unir un nodo |
| Topology | `image share`: pasar una imagen de un nodo al almacén compartido |
| | `vm create --nested`: una máquina que puede tener máquinas dentro |

> Las órdenes de este manual están comprobadas contra la ayuda (`--help`) de `caimanos` 1.5.0 compilado de este mismo código. No se han ejecutado una por una en el laboratorio para este manual.
