#!/usr/bin/env bash
# Publish caimanos.com: copy the built site to the web server's folder.
#
# Run it on the web server, as a user who can write to the site's folder.
# From a checkout of the repository:
#
#     website/deploy.sh
#
# or with no checkout at all (it fetches the repository itself):
#
#     curl -fsSL https://raw.githubusercontent.com/Capablanca-Digital/caiman-os/main/website/deploy.sh | bash
#
# What it does: builds the three languages from website/src, shows what would
# change, copies it, and checks what the public address serves afterwards.
#
# What it does not do: install anything, touch the web server's
# configuration or its certificates, or delete a file. Whatever else lives
# in the site's folder (install.sh, backups) stays as it is.
#
#     --dry-run        show what would change and stop
#     --scripts        also publish scripts/ to the scripts site's folder
#     --no-check       do not ask the public address afterwards
#
#     WEB_DIR          site's folder        (default /var/www/caimanos.com)
#     SCRIPTS_DIR      scripts site folder  (default /var/www/scripts.caimanos.com)
#     SITE_URL         public address       (default https://caimanos.com)
#     BRANCH           branch to fetch when run without a checkout (default main)

set -euo pipefail

WEB_DIR=${WEB_DIR:-/var/www/caimanos.com}
SCRIPTS_DIR=${SCRIPTS_DIR:-/var/www/scripts.caimanos.com}
SITE_URL=${SITE_URL:-https://caimanos.com}
BRANCH=${BRANCH:-main}
REPO=https://github.com/Capablanca-Digital/caiman-os

dry=no; scripts=no; check=yes
for arg in "$@"; do
    case $arg in
        --dry-run)  dry=yes ;;
        --scripts)  scripts=yes ;;
        --no-check) check=no ;;
        -h|--help)  sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown option: $arg (see --help)" >&2; exit 2 ;;
    esac
done

say()  { printf '\n== %s\n' "$*"; }
fail() { printf 'deploy: %s\n' "$*" >&2; exit 1; }

command -v rsync >/dev/null || fail "rsync is needed and is not installed"

# Where the site comes from: this checkout, or a fresh copy of the repository.
here=$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)
if [[ -n $here && -f $here/build.py && -d $here/src ]]; then
    root=$(dirname "$here")
    say "from the checkout at $root"
else
    command -v git >/dev/null || fail "git is needed to fetch the repository"
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    say "fetching $REPO ($BRANCH)"
    git clone -q --depth 1 --branch "$BRANCH" "$REPO" "$tmp/caiman-os"
    root=$tmp/caiman-os
fi
git -C "$root" log -1 --format='   %h %s' 2>/dev/null || true

# Build, so that what is published is what website/src says now.
if command -v python3 >/dev/null; then
    say "building the three languages"
    (cd "$root/website" && python3 build.py | sed 's/^/   /')
else
    say "python3 is not here: publishing the pages as the repository has them built"
fi
[[ -f $root/website/index.html ]] || fail "there is no built index.html to publish"

[[ -d $WEB_DIR ]] || fail "$WEB_DIR does not exist. Set WEB_DIR to the site's folder."
[[ -w $WEB_DIR ]] || fail "cannot write to $WEB_DIR. Run as a user who can."

# Only what the site is made of leaves the repository: not its sources, not
# this script, not the sample web server configuration.
only_the_site=(--exclude=/src --exclude=/build.py --exclude=/deploy.sh --exclude=/nginx.conf --exclude='__pycache__')

copy() {    # copy <from>/ <to>/ [extra rsync options]: says what changes; never deletes
    local from=$1 to=$2; shift 2
    local changes
    changes=$(rsync -rlptn --checksum --itemize-changes "$@" "$from" "$to" | grep -v '^\.' || true)
    if [[ -z $changes ]]; then
        echo "   nothing to change: $to already has it"
        return
    fi
    echo "$changes" | sed 's/^[^ ]* /   /' | head -40
    local n; n=$(echo "$changes" | wc -l)
    (( n > 40 )) && echo "   … and $((n - 40)) more"
    if [[ $dry == yes ]]; then
        echo "   ($n files would change; nothing was copied)"
    else
        rsync -rlpt --checksum "$@" "$from" "$to"
        echo "   $n files copied to $to"
    fi
}

say "the site, to $WEB_DIR"
copy "$root/website/" "$WEB_DIR/" "${only_the_site[@]}"

if [[ $scripts == yes ]]; then
    [[ -d $SCRIPTS_DIR ]] || fail "$SCRIPTS_DIR does not exist. Set SCRIPTS_DIR to the scripts site's folder."
    say "the scripts page, to $SCRIPTS_DIR"
    copy "$root/scripts/" "$SCRIPTS_DIR/"
fi

[[ $dry == yes || $check == no ]] && exit 0

# What a visitor gets now.
say "what $SITE_URL serves"
command -v curl >/dev/null || { echo "   curl is not here: not checked"; exit 0; }
bad=0
for page in "" it/ es/; do
    served=$(curl -fsSL --max-time 15 "$SITE_URL/$page" 2>/dev/null || true)
    built=$root/website/${page}index.html
    if [[ -z $served ]]; then
        echo "   /$page  no answer"; bad=1
    elif [[ $served == "$(cat "$built")" ]]; then
        echo "   /$page  $(grep -o '<title>[^<]*' <<<"$served" | sed 's/<title>//')"
    else
        echo "   /$page  answers, but not with the page just published"
        echo "           (another folder is being served, or something in front keeps an old copy)"
        bad=1
    fi
done
exit $bad
