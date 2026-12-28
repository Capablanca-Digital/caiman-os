import { useState } from 'react'
import { useApp } from '../store.jsx'
import { fmtDate, fmtTime, useSort } from '../components/eds.jsx'
import { jumpTo } from '../components/jump.js'
import { setActiveCluster, setScope, fetchFrom, decodeTokenInfo, mayOperate, tintOf, labelOf, entryOf } from '../components/clusters/ClusterStore.js'

// Every cluster this browser is signed in to, at once. Each is asked for
// itself: one that does not answer takes nothing from what the others say.
// Whatever is done to a machine is asked of the cluster the machine is in.

const STATE = {
  ok: ['good', 'Answering'],
  'no-majority': ['bad', 'No majority'],
  silent: ['bad', 'Not answering'],
  expired: ['wait', 'Session ended'],
}
const VM_STATE = { RUNNING: ['good', 'Running'], STOPPED: ['off', 'Off'], BOOTING: ['wait', 'Starting'], UNKNOWN: ['wait', 'Unknown'], RECOVERING: ['wait', 'Recovering'], ERROR: ['bad', 'Error'] }

function open(cluster, setView, view) {
  setActiveCluster(cluster.id)
  setScope('one')
  setView(view)
}

// Straight to one machine, in the cluster it is in.
function openVm(cluster, setView, vm) {
  open(cluster, setView, 'vms')
  jumpTo('vm', vm.id)
}

// A cluster by its name, with the colour and the label it was given.
function Of({ cluster }) {
  const label = labelOf(cluster)
  return <div className={'ac-of' + (cluster.staleAt ? ' stale' : '')}><i style={{ background: tintOf(cluster) || 'var(--faint)' }} aria-hidden="true" />{cluster.name}{label && <em>{label}</em>}{cluster.staleAt && <time title="It does not answer: this is what it last said">as of {fmtTime(new Date(cluster.staleAt))}</time>}</div>
}

function ago(at) {
  const secs = Math.max(0, (Date.now() - new Date(at).getTime()) / 1000)
  if (secs < 90) return 'just now'
  if (secs < 5400) return `${Math.round(secs / 60)} min ago`
  if (secs < 129600) return `${Math.round(secs / 3600)} h ago`
  return `${Math.round(secs / 86400)} days ago`
}

function Shell({ title, lead, children }) {
  return (
    <div className="ac">
      <style>{CSS}</style>
      <header className="ac-head"><h1>{title}</h1>{lead && <p>{lead}</p>}</header>
      {children}
    </div>
  )
}

function Waiting({ title }) {
  return <Shell title={title} lead="Asking every cluster." />
}

export function AllOverview() {
  const { everywhere, setView } = useApp()
  if (!everywhere.length) return <Waiting title="All clusters" />
  const answering = everywhere.filter(e => e.state === 'ok' || e.state === 'no-majority')
  const nodes = answering.flatMap(e => e.nodes)
  const vms = answering.flatMap(e => e.vms)
  const running = vms.filter(v => v.status === 'RUNNING').length
  const memTotal = nodes.reduce((a, n) => a + n.ram, 0)
  const memUsed = nodes.reduce((a, n) => a + n.memUsedGib, 0)
  const trouble = everywhere.filter(e => e.state !== 'ok').length
  return (
    <Shell title="All clusters" lead={trouble === 0 ? `${everywhere.length} clusters, all answering.` : `${everywhere.length} clusters. ${trouble === 1 ? 'One needs' : `${trouble} need`} a look.`}>
      <div className="ac-tiles">
        <div><span>Clusters</span><strong>{everywhere.length}</strong><small>{answering.length} answering</small></div>
        <div><span>Nodes</span><strong>{nodes.length}</strong><small>{nodes.filter(n => n.status === 'HEALTHY').length} reporting healthy</small></div>
        <div><span>Virtual machines</span><strong>{vms.length}</strong><small>{running} running</small></div>
        <div><span>Memory in use</span><strong>{memUsed.toFixed(1)}<em> GiB</em></strong><small>of {memTotal} GiB on those nodes</small></div>
      </div>

      <div className="ac-panel">
        <table>
          <thead><tr><th>Cluster</th><th>State</th><th className="num">Nodes</th><th className="num">Virtual machines</th><th>Memory in use</th><th>Last thing that happened</th><th /></tr></thead>
          <tbody>
            {everywhere.map(e => {
              const [tone, word] = STATE[e.state]
              const used = e.nodes.reduce((a, n) => a + n.memUsedGib, 0), total = e.nodes.reduce((a, n) => a + n.ram, 0)
              const last = e.events[0]
              const leader = e.members?.members?.find(m => m.leader)
              return (
                <tr key={e.cluster.id}>
                  <td><Of cluster={e.cluster} /><span>{e.cluster.via ? `linked with ${entryOf(e.cluster)?.name || 'a cluster signed in to'}` : e.cluster.url.replace(/^https?:\/\//, '')}</span></td>
                  <td><b className={`ac-pill ${tone}`}>{word}</b>{e.members && leader && <span>{e.members.members.length} members</span>}{e.state !== 'expired' && e.state !== 'silent' && !e.members && <span>one node, no cluster</span>}</td>
                  <td className="num">{e.nodes.length || ''}</td>
                  <td className="num">{e.vms.length ? `${e.vms.filter(v => v.status === 'RUNNING').length} of ${e.vms.length} running` : e.state === 'ok' ? 'none' : ''}</td>
                  <td>{total ? <div className="ac-meter"><div><i style={{ width: `${Math.min(100, used / total * 100)}%` }} /></div><em>{used.toFixed(1)} of {total} GiB</em></div> : ''}</td>
                  <td className="ac-last">{last ? <><span className={last.level !== 'info' ? 'warn' : ''}>{last.text}</span><time>{ago(last.at)}</time></> : ''}</td>
                  <td>{e.state === 'expired'
                    ? <span>Sign in again from the list on the left</span>
                    : <button type="button" className="ac-btn" onClick={() => open(e.cluster, setView, 'dashboard')}>Open</button>}</td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </Shell>
  )
}

export function AllVms() {
  const { everywhere, setView, showToast, refreshEverywhere } = useApp()
  const [find, setFind] = useState('')
  const [busy, setBusy] = useState('')
  if (!everywhere.length) return <Waiting title="Virtual machines" />
  const rows = everywhere.flatMap(e => e.vms.map(vm => ({ vm, cluster: e.cluster })))
    .filter(({ vm, cluster }) => !find || `${vm.name} ${cluster.name} ${labelOf(cluster)} ${vm.node} ${vm.ip}`.toLowerCase().includes(find.toLowerCase()))
    .sort((a, b) => a.vm.name.localeCompare(b.vm.name) || a.cluster.name.localeCompare(b.cluster.name))
  const silent = everywhere.filter(e => (e.state === 'silent' && !e.cluster.staleAt) || e.state === 'expired')
  const stale = everywhere.filter(e => e.cluster.staleAt)

  const act = async (cluster, vm, action, done) => {
    setBusy(`${cluster.id}/${vm.id}`)
    const got = await fetchFrom(cluster, `/api/vms/${vm.id}/${action}`, { method: 'POST' })
    showToast(got.ok ? `${done} ${vm.name} on ${cluster.name}` : (got.data?.error || `${cluster.name} did not do it`))
    setBusy('')
    refreshEverywhere()
  }

  return (
    <Shell title="Virtual machines" lead={`${rows.length} in ${everywhere.length} clusters.`}>
      {stale.length > 0 && <p className="ac-warn">{stale.map(e => `${e.cluster.name} does not answer: its machines are shown as it last said, at ${fmtTime(new Date(e.cluster.staleAt))}.`).join(' ')}</p>}
      {silent.length > 0 && <p className="ac-warn">Not shown, because {silent.length === 1 ? 'it does' : 'they do'} not answer or the session ended: {silent.map(e => e.cluster.name).join(', ')}.</p>}
      <input className="ac-find" value={find} onChange={e => setFind(e.target.value)} placeholder="Find by name, cluster, label, node or address" aria-label="Find a virtual machine" />
      <div className="ac-panel">
        <table>
          <thead><tr><th>Name</th><th>Cluster</th><th>State</th><th>Node</th><th>Address</th><th className="num">vCPU</th><th className="num">Memory</th><th /></tr></thead>
          <tbody>
            {rows.map(({ vm, cluster }) => {
              const [tone, word] = VM_STATE[vm.status] || ['wait', vm.status]
              const admin = mayOperate(cluster) && !cluster.staleAt
              const mine = busy === `${cluster.id}/${vm.id}`
              return (
                <tr key={`${cluster.id}/${vm.id}`}>
                  <td><button type="button" className="ac-link" onClick={() => openVm(cluster, setView, vm)} title={`Open ${vm.name} in ${cluster.name}`}>{vm.name}</button></td>
                  <td><Of cluster={cluster} /></td>
                  <td><b className={`ac-pill ${tone}`}>{word}</b></td>
                  <td>{vm.node}</td>
                  <td className="mono">{vm.ip}</td>
                  <td className="num">{vm.cpus ?? ''}</td>
                  <td className="num">{vm.mem ? `${(vm.mem / 1024).toFixed(vm.mem % 1024 ? 1 : 0)} GiB` : ''}</td>
                  <td className="ac-acts">
                    {admin && vm.status === 'STOPPED' && <button type="button" className="ac-btn" disabled={!!busy} onClick={() => act(cluster, vm, 'start', 'Started')}>{mine ? 'Starting' : 'Start'}</button>}
                    {admin && vm.status === 'RUNNING' && <button type="button" className="ac-btn" disabled={!!busy} onClick={() => act(cluster, vm, 'stop', 'Asked to shut down')}>{mine ? 'Asking' : 'Shut down'}</button>}
                    <button type="button" className="ac-btn" onClick={() => openVm(cluster, setView, vm)}>Open</button>
                  </td>
                </tr>
              )
            })}
            {rows.length === 0 && <tr><td colSpan={8} className="ac-empty">{find ? 'None matches.' : 'No virtual machines in any cluster.'}</td></tr>}
          </tbody>
        </table>
      </div>
      <p className="ac-note">Starting and shutting down are asked of the cluster the machine is in. For anything else (console, moving, changing, deleting), open the machine: the console changes to its cluster and shows it.</p>
    </Shell>
  )
}

export function AllNodes() {
  const { everywhere, setView } = useApp()
  const [find, setFind] = useState('')
  const standing = (r) => r.gone ? 'Not answering' : r.drain ? (r.drain.state === 'draining' ? 'Emptying' : 'Emptied') : 'Active'
  const order = useSort('all_nodes', { name: r => r.n.name, cluster: r => r.cluster.name, state: standing, role: r => r.role, cpu: r => r.gone ? null : r.n.cpu, mem: r => r.gone ? null : r.n.mem, vms: r => r.gone ? null : r.n.vms }, 'cluster')
  if (!everywhere.length) return <Waiting title="Nodes" />
  // Every node of every cluster in one list, each with its cluster.
  const all = everywhere.flatMap(e => {
    const leader = e.members?.members?.find(m => m.leader)
    return e.nodes.map(n => {
      const member = e.members?.members?.find(m => String(m.id) === String(n.clusterId))
      return {
        n, cluster: e.cluster, gone: n.status === 'UNREACHABLE', drain: member?.drain,
        role: !e.members ? 'On its own' : leader && String(leader.id) === String(n.clusterId) ? 'Leader' : 'Member',
      }
    })
  })
  const rows = order.rows(all.filter(r => !find || `${r.n.name} ${r.cluster.name} ${labelOf(r.cluster)} ${r.role} ${standing(r)}`.toLowerCase().includes(find.toLowerCase())))
  return (
    <Shell title="Nodes" lead={`${all.length} in ${everywhere.length} clusters.`}>
      <div className="ac-each">
        {everywhere.map(e => {
          const [tone, word] = STATE[e.state]
          return (
            <div key={e.cluster.id}>
              <Of cluster={e.cluster} /><b className={`ac-pill ${tone}`}>{word}</b>
              {e.state === 'expired' ? <span>Sign in again from the list on the left</span>
                : <button type="button" className="ac-btn" onClick={() => open(e.cluster, setView, 'nodes')}>Open</button>}
            </div>
          )
        })}
      </div>
      <input className="ac-find" value={find} onChange={e => setFind(e.target.value)} placeholder="Find by name, cluster, label, role or state" aria-label="Find a node" />
      <div className="ac-panel">
        <table>
          <thead><tr>{order.th('name', 'Node')}{order.th('cluster', 'Cluster')}{order.th('state', 'State')}{order.th('role', 'Role')}{order.th('cpu', 'CPU')}{order.th('mem', 'Memory')}{order.th('vms', 'VMs', 'num')}<th>Up for</th></tr></thead>
          <tbody>
            {rows.map(({ n, cluster, gone, drain, role }) => (
              <tr key={`${cluster.id}/${n.id}`}>
                <td><strong>{n.name}</strong></td>
                <td><Of cluster={cluster} /></td>
                <td><b className={`ac-pill ${gone ? 'bad' : drain ? 'wait' : 'good'}`}>{standing({ gone, drain })}</b></td>
                <td>{role}</td>
                <td>{gone ? '' : <div className="ac-meter"><div><i style={{ width: `${Math.min(100, n.cpu)}%` }} /></div><em>{Math.round(n.cpu)} % of {n.cores}</em></div>}</td>
                <td>{gone ? '' : <div className="ac-meter"><div><i style={{ width: `${Math.min(100, n.mem)}%` }} /></div><em>{n.memUsedGib.toFixed(1)} of {n.ram} GiB</em></div>}</td>
                <td className="num">{gone ? '' : n.vms}</td>
                <td>{gone ? '' : n.uptime}</td>
              </tr>
            ))}
            {rows.length === 0 && <tr><td colSpan={8} className="ac-empty">{find ? 'None matches.' : 'No cluster says which nodes it has right now.'}</td></tr>}
          </tbody>
        </table>
      </div>
      <p className="ac-note">Emptying a node, restarting it or taking it out is done inside its cluster: open it from the line above.</p>
    </Shell>
  )
}

export function AllActivity() {
  const { everywhere, setView } = useApp()
  const [only, setOnly] = useState('all')
  if (!everywhere.length) return <Waiting title="Activity" />
  const events = everywhere.flatMap(e => e.events.map(ev => ({ ...ev, cluster: e.cluster })))
    .filter(ev => only === 'all' || ev.level !== 'info')
    .sort((a, b) => new Date(b.at) - new Date(a.at))
  return (
    <Shell title="Activity" lead="The last twenty things that happened in each cluster, newest first.">
      <div className="ac-tabs" role="tablist">
        {[['all', 'Everything'], ['attention', 'Needs attention']].map(([id, name]) => (
          <button key={id} type="button" role="tab" aria-selected={only === id} className={only === id ? 'on' : ''} onClick={() => setOnly(id)}>{name}</button>
        ))}
      </div>
      <div className="ac-panel">
        <table>
          <thead><tr><th>When</th><th>Cluster</th><th>Node</th><th>Machine</th><th>What</th></tr></thead>
          <tbody>
            {events.map((ev, i) => (
              <tr key={`${ev.cluster.id}-${ev.at}-${i}`}>
                <td className="nowrap"><time dateTime={ev.at}>{fmtDate(ev.at)}</time></td>
                <td><button type="button" className="ac-link ac-of" onClick={() => open(ev.cluster, setView, 'activity')} title={`Open the activity of ${ev.cluster.name}`}><i style={{ background: tintOf(ev.cluster) || 'var(--faint)' }} aria-hidden="true" />{ev.cluster.name}{labelOf(ev.cluster) && <em>{labelOf(ev.cluster)}</em>}</button></td>
                <td>{ev.node}</td>
                <td>{ev.vmName || ''}</td>
                <td className={'ac-what' + (ev.level !== 'info' ? ' warn' : '')}>{ev.text}</td>
              </tr>
            ))}
            {events.length === 0 && <tr><td colSpan={5} className="ac-empty">{only === 'all' ? 'Nothing yet.' : 'Nothing needs attention.'}</td></tr>}
          </tbody>
        </table>
      </div>
    </Shell>
  )
}

// A section that only makes sense inside one cluster.
export function PickOne({ title, view }) {
  const { everywhere, setView } = useApp()
  return (
    <Shell title={title} lead="This is set up cluster by cluster. Choose one.">
      <div className="ac-pick">
        {everywhere.filter(e => e.state !== 'expired').map(e => (
          <button key={e.cluster.id} type="button" onClick={() => open(e.cluster, setView, view)}>
            <Of cluster={e.cluster} />
            <span>{e.nodes.length} {e.nodes.length === 1 ? 'node' : 'nodes'}, {e.vms.length} virtual machines</span>
          </button>
        ))}
      </div>
    </Shell>
  )
}

const CSS = `
.ac { height: 100%; overflow-y: auto; padding: 22px 28px 32px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.ac h1, .ac h2, .ac p { margin: 0; }
.ac-head { margin-bottom: 16px; }
.ac-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.ac-head p { color: var(--dim); font-size: 13px; }
.ac-tiles { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; margin-bottom: 14px; }
.ac-tiles > div { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 14px 16px; display: flex; flex-direction: column; }
.ac-tiles span { font-weight: 700; font-size: 13px; }
.ac-tiles strong { font-size: 28px; font-weight: 700; line-height: 1.1; font-variant-numeric: tabular-nums; }
.ac-tiles strong em { font-style: normal; font-size: 14px; font-weight: 500; }
.ac-tiles small { color: var(--dim); font-size: 13px; }
.ac-panel { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; overflow-x: auto; }
.ac table { width: 100%; border-collapse: collapse; }
.ac th { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); background: var(--panel2); text-align: left;    padding: 12px 16px; white-space: nowrap; }
.ac td { padding: 12px 16px; border-top: 1px solid var(--line); vertical-align: middle; white-space: nowrap; }
.ac td > strong { display: block; font-weight: 700; }
.ac td > span { display: block; color: var(--dim); font-size: 12.5px; }
.ac .num { text-align: right; font-variant-numeric: tabular-nums; }
.ac .mono { font-family: 'IBM Plex Mono', monospace; font-size: 12.5px; }
.ac .nowrap { color: var(--dim); font-variant-numeric: tabular-nums; }
.ac-pill { display: inline-flex; align-items: center; gap: 6px; height: 22px; font-size: 12px; font-weight: 600; padding: 0 9px; border-radius: 11px; border: 0; background: color-mix(in srgb, currentColor 13%, transparent); }
.ac-pill::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: currentColor; }
.ac-pill.good { color: var(--green); } .ac-pill.bad { color: var(--red); } .ac-pill.wait { color: var(--amber, #c58a00); } .ac-pill.off { color: var(--dim); }
.ac-meter { display: grid; grid-template-columns: minmax(70px, 130px) auto; gap: 10px; align-items: center; }
.ac-meter > div { height: 7px; border-radius: 6px; background: var(--line); overflow: hidden; }
.ac-meter i { display: block; height: 100%; background: var(--green); border-radius: 6px; }
.ac-meter em { font-style: normal; font-size: 12.5px; color: var(--dim); font-variant-numeric: tabular-nums; }
.ac-last { white-space: normal !important; max-width: 46ch; }
.ac-last span { display: block; font-size: 13px; color: var(--text) !important; overflow: hidden; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; }
.ac-last span.warn, .ac-what.warn { color: var(--amber, #c58a00) !important; }
.ac-last time { color: var(--dim); font-size: 12px; }
.ac-what { white-space: normal !important; min-width: 36ch; }
.ac-btn { font: inherit; font-size: 13px; font-weight: 700; color: var(--text); background: var(--panel); border: 1px solid var(--line2, var(--line)); border-radius: 6px; padding: 3px 12px; cursor: pointer; }
.ac-btn:hover:not(:disabled) { border-color: var(--green); }
.ac-btn:disabled { opacity: 0.6; cursor: default; }
.ac-of { display: inline-flex; align-items: center; gap: 7px; font-weight: 700; min-width: 0; }
.ac-of i { width: 8px; height: 8px; border-radius: 50%; flex: none; }
.ac-of em { font-style: normal; font-weight: 600; font-size: 11.5px; color: var(--dim); border: 1px solid var(--line2, var(--line)); border-radius: 9px; padding: 0 7px; line-height: 17px; }
.ac td > .ac-of { display: flex; }
.ac-pick .ac-of { font-size: 15px; }
.ac-each { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 12px; }
.ac-each > div { display: flex; align-items: center; gap: 10px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 8px 12px; }
.ac-each span { color: var(--dim); }
.ac th.eds-sort > button { display: inline-flex; align-items: center; gap: 5px; font: inherit; letter-spacing: inherit; text-transform: inherit; color: inherit; background: none; border: 0; border-radius: 3px; padding: 0; margin: 0; cursor: pointer; white-space: nowrap; }
.ac th.eds-sort > button:hover, .ac th.eds-sort[aria-sort="ascending"] > button, .ac th.eds-sort[aria-sort="descending"] > button { color: var(--text); }
.ac th.eds-sort svg path { fill: var(--line2); }
.ac th.eds-sort svg.up .a, .ac th.eds-sort svg.down .b { fill: var(--text); }
.ac-link { font: inherit; font-weight: 700; color: var(--green); background: none; border: 0; padding: 0; cursor: pointer; }
.ac-link:hover { text-decoration: underline; }
.ac button:focus-visible, .ac input:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.ac-acts { text-align: right; } .ac-acts .ac-btn { margin-left: 6px; }
.ac-find { font: inherit; width: 100%; max-width: 420px; color: var(--text); background: var(--panel); border: 1px solid var(--line2, var(--line)); border-radius: 6px; padding: 8px 12px; margin-bottom: 12px; }
.ac-warn { border-radius: 8px; padding: 10px 14px; margin-bottom: 12px !important; max-width: 86ch; border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }
.ac-of.stale time { color: var(--amber, #c58a00); font-size: 12px; margin-left: 6px; }
.ac tr:has(.ac-of.stale) td { opacity: .6; }
.ac-note { color: var(--dim); font-size: 13px; margin-top: 10px !important; max-width: 86ch; }
.ac-empty, .ac-quiet { color: var(--dim); }
.ac-empty { text-align: center; padding: 26px !important; }
.ac-group { margin-bottom: 22px; }
.ac-group h2 { font-size: 15px; font-weight: 700; margin-bottom: 8px; display: flex; align-items: center; gap: 10px; }
.ac-tabs { display: flex; gap: 6px; margin-bottom: 12px; }
.ac-tabs button { font: inherit; font-size: 13px; font-weight: 700; color: var(--dim); background: none; border: 1px solid var(--line); border-radius: 999px; padding: 4px 14px; cursor: pointer; }
.ac-tabs button.on { color: var(--text); border-color: var(--green); background: var(--panel); }
.ac-pick { display: grid; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); gap: 12px; max-width: 900px; }
.ac-pick button { font: inherit; text-align: left; color: var(--text); background: var(--panel); border: 1px solid var(--line); border-radius: 6px; padding: 16px; cursor: pointer; display: flex; flex-direction: column; gap: 4px; }
.ac-pick button:hover { border-color: var(--green); }
.ac-pick strong { font-size: 15px; } .ac-pick span { color: var(--dim); font-size: 13px; }
@media (max-width: 900px) { .ac { padding: 16px; } .ac-tiles { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
`
