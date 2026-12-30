#!/bin/bash
# lab-w0.sh prepara | mide [N] | limpia
# Workers, prueba W0: una imagen de contenedor (nginx) arrancada como maquina
# minima con kernel propio y caiman-init, por la API de hoy. Solo mide; no hay
# codigo nuevo en la API ni en el monitor, asi que NO hace falta desplegar nada.
#   prepara: baja nginx de Docker Hub y la convierte en disco (en este servidor),
#            y copia kernel, initrd y disco al nodo.
#   mide N:  crea N workers (10 si no se dice) de 1 vCPU y 128 MiB en el nodo y mide:
#            - alta por la API hasta que nginx contesta (incluye copiar el disco)
#            - rearranque de uno ya creado hasta que nginx contesta (sin copia)
#            - lo que dice caiman-init por la consola, con el reloj del invitado
#            - memoria del nodo por worker
#            y los quita al acabar.
#   limpia:  quita las maquinas w0-* y los ficheros de la prueba del nodo.
# Junto a este guion tienen que estar: w0-vmlinuz, w0-initrd.img, image-to-disk.py
# Crea las maquinas w0-1 ... w0-N en UN nodo, con disco local. No toca nada mas.
# Se ejecuta en caiman-bare-01 como root. prepara ~2 min, mide ~3 min con N=10.
set -u
NODO=${NODO:-10.100.0.43}; IMAGEN=${IMAGEN:-docker.io/library/nginx:1.27}; MEM=${MEM:-128}
AQUI=$(cd "$(dirname "$0")" && pwd); OBRA=/root/lab-disco/w0
SSH="ssh -o BatchMode=yes -o ConnectTimeout=10"
paso() { echo; echo "=== $* ($(date +%H:%M:%S))"; }

case "${1:-}" in
prepara)
  for f in w0-vmlinuz w0-initrd.img image-to-disk.py; do [ -f "$AQUI/$f" ] || { echo "falta $AQUI/$f"; exit 1; }; done
  mkdir -p $OBRA
  paso "imagen $IMAGEN a disco"
  python3 "$AQUI/image-to-disk.py" "$IMAGEN" $OBRA/w0-nginx.img --slack-mib 64 || { echo "NO se convirtio la imagen"; exit 1; }
  ls -l $OBRA/w0-nginx.img
  paso "copia al nodo $NODO"
  $SSH root@$NODO 'mkdir -p /var/lib/caiman/kernels /var/lib/caiman/base-images' &&
  scp -q "$AQUI/w0-vmlinuz" "$AQUI/w0-initrd.img" root@$NODO:/var/lib/caiman/kernels/ &&
  scp -q $OBRA/w0-nginx.img root@$NODO:/var/lib/caiman/base-images/ &&
  $SSH root@$NODO 'ls -l /var/lib/caiman/kernels/w0-* /var/lib/caiman/base-images/w0-nginx.img; md5sum /var/lib/caiman/kernels/w0-*; grep MemTotal /proc/meminfo; nproc' || { echo "NO se copio al nodo"; exit 1; }
  echo; echo "PREPARADO"
  ;;
mide)
  N=${2:-10}
  paso "mide con $N workers de $MEM MiB en $NODO"
  $SSH root@$NODO "N=$N MEM=$MEM NODO=$NODO bash -s" <<'REMOTO'
set -u
A=http://localhost:8765
T=$(curl -s --unix-socket /run/caiman/api.sock -X POST http://localhost/auth/bootstrap | grep -o '"token":"[^"]*"' | cut -d'"' -f4)
[ -n "$T" ] || { echo "MAL: sin sesion en el nodo"; exit 1; }
ahora() { date +%s%3N; }
libre() { awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo; }
campo() { grep -o "\"$1\":\"[^\"]*\"" /tmp/w0.r | head -1 | cut -d'"' -f4; }
# contesta IP SEGUNDOS: espera a que nginx conteste
contesta() { local fin=$(( $(date +%s) + $2 )); while [ "$(date +%s)" -lt "$fin" ]; do curl -s -m 1 -o /dev/null "http://$1/" && return 0; sleep 0.02; done; return 1; }
consola() { curl -s -m 10 -H "Authorization: Bearer $T" "$A/api/vms/$1/console"; }
# memoria_de ID: MiB (Pss) de los procesos caiman-vmm de esa maquina
memoria_de() { local s=0 p; for p in $(pgrep -x caiman-vmm); do tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | grep -q "$1" && s=$(( s + $(awk '/^Pss:/{print $2}' /proc/$p/smaps_rollup 2>/dev/null || echo 0) )); done; echo $(( s / 1024 )); }

# quita: fuera las maquinas w0-* de esta prueba, tambien las que dejo una pasada cortada
quita() { local m; for m in $(caimanos vm list 2>/dev/null | grep -o "w0-[0-9]*" | sort -u); do caimanos vm kill $m --yes >/dev/null 2>&1; caimanos vm delete $m --yes >/dev/null 2>&1; done; echo "maquinas w0 que quedan: $(caimanos vm list 2>/dev/null | grep -c ' w0-')"; }
echo "--- restos de una pasada anterior"; quita
ANTES=$(libre); echo "memoria disponible del nodo antes: $ANTES MiB"
IDS=""; IPS=""
for i in $(seq 1 $N); do
  t0=$(ahora)
  COD=$(curl -s -m 180 -o /tmp/w0.r -w '%{http_code}' -X POST "$A/api/vms" -H "Authorization: Bearer $T" -H 'Content-Type: application/json' \
    -d "{\"name\":\"w0-$i\",\"node\":\"$NODO\",\"cpus\":1,\"memMib\":$MEM,\"storage\":\"local\",\"kernel\":\"/var/lib/caiman/kernels/w0-vmlinuz\",\"initrd\":\"/var/lib/caiman/kernels/w0-initrd.img\",\"baseImage\":\"w0-nginx.img\"}")
  t1=$(ahora); ID=$(campo id); IP=$(campo ip)
  if [ "$COD" != 200 ] && [ "$COD" != 201 ] || [ -z "$ID" ]; then echo "MAL: alta de w0-$i dio $COD: $(cut -c1-300 /tmp/w0.r)"; break; fi
  if [ -z "$IP" ]; then sleep 1; curl -s -m 10 -H "Authorization: Bearer $T" "$A/api/vms/$ID" > /tmp/w0.r; IP=$(campo ip); fi
  if [ -z "$IP" ]; then echo "MAL: w0-$i ($ID) sin direccion: $(cut -c1-300 /tmp/w0.r)"; consola $ID | tail -20; break; fi
  if contesta $IP 30; then t2=$(ahora); echo "BIEN: w0-$i $ID $IP alta_api_ms=$((t1-t0)) hasta_contestar_ms=$((t2-t0))"
  else echo "MAL: w0-$i ($ID, $IP) no contesto en 30 s. Su consola:"; consola $ID | tail -40; break; fi
  IDS="$IDS $ID"; IPS="$IPS $IP"
done
set -- $IDS; HAY=$#
[ $HAY -gt 0 ] || { echo "ningun worker arranco: no hay nada que medir"; echo "--- limpieza"; quita; exit 1; }
sleep 5
DESPUES=$(libre)
echo; echo "--- memoria con $HAY workers"
echo "disponible del nodo despues: $DESPUES MiB; por worker: $(( (ANTES - DESPUES) / HAY )) MiB"
for ID in $IDS; do echo "  $ID procesos del monitor: $(memoria_de $ID) MiB (Pss)"; done
echo; echo "--- lo que dijo caiman-init en el primero (reloj del invitado, segundos)"
consola $1 | grep -a "caiman-init:" | head -10
echo; echo "--- pagina servida por el primero"
set -- $IPS; curl -s -m 5 "http://$1/" | grep -a -o "<title>[^<]*</title>"
echo; echo "--- rearranque del primero, tres veces (sin copiar disco)"
for v in 1 2 3; do
  caimanos vm kill w0-1 --yes >/dev/null 2>&1; sleep 2
  t0=$(ahora); caimanos vm start w0-1 > /tmp/w0.s 2>&1; t1=$(ahora)
  curl -s -m 10 -H "Authorization: Bearer $T" "$A/api/vms/$(echo $IDS | cut -d' ' -f1)" > /tmp/w0.r; IP=$(campo ip)
  if [ -n "$IP" ] && contesta $IP 30; then t2=$(ahora); echo "BIEN: rearranque $v orden_ms=$((t1-t0)) hasta_contestar_ms=$((t2-t0))"
  else echo "MAL: rearranque $v no contesto: $(cut -c1-200 /tmp/w0.s)"; consola $(echo $IDS | cut -d' ' -f1) | tail -20; fi
done
echo; echo "--- limpieza"
quita
echo "memoria disponible al final: $(libre) MiB"
REMOTO
  ;;
limpia)
  $SSH root@$NODO 'for m in $(caimanos vm list 2>/dev/null | grep -o "w0-[0-9]*" | sort -u); do caimanos vm kill $m --yes >/dev/null 2>&1; caimanos vm delete $m --yes >/dev/null 2>&1; done; rm -f /var/lib/caiman/kernels/w0-vmlinuz /var/lib/caiman/kernels/w0-initrd.img /var/lib/caiman/base-images/w0-nginx.img; rmdir /var/lib/caiman/kernels 2>/dev/null; caimanos vm list | grep -c " w0-" | sed "s/^/maquinas w0 que quedan: /"'
  rm -rf $OBRA
  ;;
*) sed -n 2,19p "$0"; exit 1 ;;
esac
