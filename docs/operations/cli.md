# The command line

`caimanos` does from a terminal what the Havana console does from a
browser. It is a client of the API and nothing else, so it works the same
on a node, on your own computer, or inside another program that manages
the cluster from outside. The same program is also installed under the
short name `caiman`.

    caimanos vm list
    caimanos vm create web-1 --cpus 2 --memory 4G --image debian-12.img --firmware
    caimanos cluster status
    caimanos events --follow

Every command has `--help`.

## Who it talks to

On a node, as root, there is nothing to set up: it talks to that node and
is let in as administrator.

From anywhere else, say which API and log in:

    caimanos config set http://10.0.0.250:8765 --name prod
    caimanos config use prod
    caimanos auth login

The cluster's own address is the one to use where there is one: it follows
the leader, so it answers whichever node is down. The token is kept in
`~/.config/caimanos/config.json`, readable by you only. Several clusters
are several profiles; `--profile NAME` picks one for a single command.

Without logging in, from another machine, commands that only look still
work; commands that change something are refused.

## For other programs

A program that drives Caimanos through this command line needs three
things, and they are meant to stay as they are:

**Settings from the environment.** `CAIMANOS_API`, `CAIMANOS_TOKEN` and
`CAIMANOS_PROFILE` do what `--api`, `--token` and `--profile` do. A token
for a program comes from `caimanos auth token` after logging in once.

**Answers a program can read.** `-o json` (or `yaml`) prints the API's
answer whole, with nothing before or after it. `-o value -c id,ip` prints
only those values, one line a row, for a shell script:

    for id in $(caimanos vm list -o value -c id); do …; done
    ip=$(caimanos vm show web-1 -o value -c ip)

**An exit code that says what happened.**

| Code | Meaning |
|---|---|
| 0 | Done. |
| 1 | Something else went wrong. |
| 2 | The command line is wrong, or the API said the request is. |
| 3 | The API did not answer. |
| 4 | Not allowed: no token, an expired one, or a read-only one. |
| 5 | There is no such machine, network, node or profile. |
| 6 | Not now: it conflicts with how things stand, or the cluster has no majority. |

What cannot be undone (deleting a machine, stopping it at once, forgetting
a network) asks for the name to be typed. A program has no terminal to
type at and must say `--yes`; without it the command is refused before the
API hears of it.

## What there is

| | |
|---|---|
| `vm` | `list`, `show`, `create`, `start`, `stop`, `kill`, `delete`, `move`, `log`, `history` |
| `node` | `list`, `show` |
| `cluster` | `status`, `init`, `join`, `token`, `address show/set/clear`, `secure show/now`, `timing show/set`, `storage`, `network` |
| `network` | `list`, `create`, `delete` |
| `events` | with `--vm`, `-n`, `--follow` |
| `auth` | `login`, `logout`, `whoami`, `token`, `passwd` |
| `config` | `list`, `set`, `use`, `delete`, `path` |
| `ping` | |

A machine is named by its id or by its name. If two machines have the same
name, the command says so and does nothing.

It covers what the API does today. Storage volumes, snapshots and
micro-segmentation will get their commands when the API can do them; there
are no commands here for things that do not exist yet.

Not here yet: the interactive console of a machine (`vm console`), imports,
and managing the node's own service.
