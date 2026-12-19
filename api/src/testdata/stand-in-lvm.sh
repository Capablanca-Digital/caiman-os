#!/bin/bash
# A stand-in for LVM, for tests where there is no device mapper: a volume
# group is the directory /dev/<vg>, a logical volume the file .lv/<name>
# in it, and an active one has the link /dev/<vg>/<name> to it, as the
# real one links to its device. Called by the name of the tool it stands for.
set -u
me=$(basename "$0")
last="${*: -1}"
missing() {
  echo "  Failed to find logical volume \"$1\"" >&2
  exit 5
}
used_in() {
  local used=0 f
  for f in "$1"/.lv/*; do
    [ -e "$f" ] && used=$((used + $(stat -c %s "$f")))
  done
  echo "$used"
}
case $me in
vgs)
  d="/dev/${last:?}"
  [ -d "$d/.lv" ] || { echo "  Volume group \"$last\" not found" >&2; exit 5; }
  if [[ "$*" == *vg_uuid* ]]; then
    cat "$d/.uuid"
  elif [[ "$*" == *vg_size* ]]; then
    size=$(cat "$d/.size")
    echo "  $size $((size - $(used_in "$d")))"
  fi
  ;;
lvs)
  if [[ $last == */* ]]; then
    vg=${last%/*}
    lv=${last#*/}
    f="/dev/${vg:?}/.lv/${lv:?}"
    [ -e "$f" ] || missing "$last"
    if [[ "$*" == *lv_size* ]]; then echo "  $(stat -c %s "$f")"; else echo "  $lv"; fi
  else
    for f in "/dev/${last:?}"/.lv/*; do
      [ -e "$f" ] || continue
      n=$(basename "$f")
      if [[ "$*" == *lv_active* ]] && [ -L "/dev/$last/$n" ]; then echo "  $n active"; else echo "  $n"; fi
    done
  fi
  ;;
lvcreate)
  size=
  name=
  while [ $# -gt 0 ]; do
    case $1 in
    -L) size=${2%m}; shift ;;
    -n) name=$2; shift ;;
    esac
    shift
  done
  d="/dev/${last:?}"
  [ -e "$d/.lv/${name:?}" ] && { echo "  Logical Volume \"$name\" already exists in volume group \"$last\"" >&2; exit 5; }
  [ $(($(used_in "$d") + ${size:?} * 1048576)) -gt "$(cat "$d/.size")" ] && { echo "  Volume group \"$last\" has insufficient free space" >&2; exit 5; }
  truncate -s "${size}M" "$d/.lv/$name" && ln -s ".lv/$name" "$d/$name"
  ;;
lvchange)
  vg=${last%/*}
  lv=${last#*/}
  d="/dev/${vg:?}"
  [ -e "$d/.lv/${lv:?}" ] || missing "$last"
  if [ "$1" = -ay ]; then
    ln -sfn ".lv/$lv" "$d/$lv"
  elif [ -L "$d/$lv" ]; then
    unlink "$d/$lv"
  fi
  ;;
lvrename)
  d="/dev/${1:?}"
  from=${2:?}
  to=${3:?}
  [ -e "$d/.lv/$from" ] || missing "$1/$from"
  [ -e "$d/.lv/$to" ] && { echo "  Logical Volume \"$to\" already exists in volume group \"$1\"" >&2; exit 5; }
  mv "$d/.lv/$from" "$d/.lv/$to"
  if [ -L "$d/$from" ]; then
    unlink "$d/$from"
    ln -s ".lv/$to" "$d/$to"
  fi
  ;;
lvremove)
  vg=${last%/*}
  lv=${last#*/}
  d="/dev/${vg:?}"
  [ -e "$d/.lv/${lv:?}" ] || missing "$last"
  [ -L "$d/$lv" ] && unlink "$d/$lv"
  unlink "$d/.lv/$lv"
  ;;
esac
