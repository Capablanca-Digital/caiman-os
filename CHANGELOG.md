# Changelog

All notable changes to Caimanos are documented here.

---

## Unreleased, since 1.4.1

Versions 1.2.0 to 1.4.1 are described in their release notes on GitHub.
What follows is on `main` and in no ISO yet.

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


