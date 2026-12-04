import { useApp } from '../store.jsx'

// What the platform does not do yet. Each entry says what is planned, what
// exists today in its place, and where it sits on the roadmap. No figures:
// there is nothing to measure until it is built.

export const PLANNED = {
  snapshots: {
    name: 'Snapshots',
    what: 'Keep a point-in-time copy of a virtual machine disk and go back to it.',
    today: 'Not available. A virtual machine has one disk, a plain file on the node.',
    when: 'Phase 1, with thin-provisioned local storage.',
  },
  storage: {
    name: 'Storage',
    what: 'Thin-provisioned volumes on the node first; later, disks replicated across nodes without a SAN.',
    today: 'Each virtual machine disk is a file under /var/lib/caiman on the node.',
    when: 'Local volumes in phase 1. Replicated storage in phase 4, with the cluster.',
  },
  network: {
    name: 'Networking',
    what: 'More than one network per node, VLANs, and a policy for what each virtual machine may reach.',
    today: 'One bridge per node with NAT to the uplink. Each virtual machine gets a fixed address.',
    when: 'Not scheduled yet. Per-VM policy depends on work that has only been outlined.',
  },
  gpu: {
    name: 'GPU passthrough',
    what: 'Hand a physical GPU, or a share of one, to a virtual machine.',
    today: 'Not available. Part of the passthrough code exists and has never run on a GPU.',
    when: 'Not scheduled yet.',
  },
  drs: {
    name: 'DRS',
    what: 'Spread virtual machines across nodes and move them when one node is busier than the rest.',
    today: 'Not available. It needs more than one node and live migration, and neither exists yet.',
    when: 'Phase 4, after high availability and live migration.',
  },
  alerts: {
    name: 'Alerts',
    what: 'Rules that warn you when a node or a virtual machine needs attention.',
    today: 'Not available. The overview shows what the node reports right now, with no history.',
    when: 'Not scheduled yet.',
  },
  backup: {
    name: 'Backup',
    what: 'Scheduled copies of virtual machines, with changed-block tracking, and restore.',
    today: 'Not available. The backup service is an outline with its interfaces defined.',
    when: 'Not scheduled yet.',
  },
  tenants: {
    name: 'Users and roles',
    what: 'Named users, groups and projects, with sign-in through SPID, CIE or eIDAS.',
    today: 'Two roles: the administrator, who signs in with the node password, and read-only for everyone else.',
    when: 'Phase 5.',
  },
  apikeys: {
    name: 'API keys',
    what: 'Long-lived keys for scripts and other systems, each limited to what it needs.',
    today: 'Scripts sign in like a person and receive a token that expires.',
    when: 'Not scheduled yet.',
  },
  logs: {
    name: 'Logs and audit',
    what: 'One place to read what happened on the platform and who did it.',
    today: 'The serial console of each virtual machine is in Virtual Machines. Service logs are on the node.',
    when: 'Audit logging is in phase 5.',
    link: ['vms', 'Open Virtual Machines'],
  },
}

export default function Planned({ id }) {
  const { setView } = useApp()
  const item = PLANNED[id]
  if (!item) return null
  return (
    <div className="pl">
      <style>{CSS}</style>
      <article>
        <p className="pl-tag">Planned, not built yet</p>
        <h1>{item.name}</h1>
        <p className="pl-what">{item.what}</p>
        <dl>
          <div><dt>Today</dt><dd>{item.today}</dd></div>
          <div><dt>On the roadmap</dt><dd>{item.when}</dd></div>
        </dl>
        <div className="pl-links">
          {item.link && <button onClick={() => setView(item.link[0])}>{item.link[1]}</button>}
          <a href="https://github.com/Capablanca-Digital/caiman-os/blob/main/ROADMAP.md" target="_blank" rel="noreferrer">Read the roadmap</a>
        </div>
      </article>
    </div>
  )
}

const CSS = `
.pl { height: 100%; overflow-y: auto; padding: 48px 24px; background: var(--bg); color: var(--text);
  font-family: Roboto, system-ui, sans-serif; font-size: 16px; line-height: 1.5; }
.pl article { max-width: 640px; }
.pl h1, .pl p, .pl dl, .pl dd { margin: 0; }
.pl-tag { display: inline-block; font-size: 14px; font-weight: 700; color: var(--amber); border: 1px dashed color-mix(in srgb, var(--amber) 60%, transparent);
  border-radius: 999px; padding: 2px 12px; margin-bottom: 16px; }
.pl h1 { font-size: 34px; font-weight: 700; letter-spacing: -0.01em; margin-bottom: 10px; }
.pl-what { font-size: 19px; color: var(--text); margin-bottom: 28px; }
.pl dl > div { padding: 16px 0; border-top: 1px solid var(--line); display: grid; grid-template-columns: 9.5em 1fr; gap: 16px; }
.pl dt { font-weight: 700; }
.pl dd { color: var(--dim); }
.pl-links { display: flex; flex-wrap: wrap; align-items: center; gap: 16px; padding-top: 20px; border-top: 1px solid var(--line); }
.pl-links button { font: inherit; font-size: 15px; font-weight: 700; color: var(--on-green); background: var(--green); border: 0; border-radius: 8px; padding: 8px 16px; cursor: pointer; }
.pl-links a { color: var(--green); font-weight: 500; text-underline-offset: 3px; }
.pl-links button:focus-visible, .pl-links a:focus-visible { outline: 2px solid var(--green); outline-offset: 3px; }
@media (max-width: 600px) { .pl { padding: 28px 16px; } .pl dl > div { grid-template-columns: 1fr; gap: 4px; } .pl h1 { font-size: 28px; } }
`
