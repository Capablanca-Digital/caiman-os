import { useState } from 'react'
import { useApp } from '../store.jsx'
import { useEvents } from './Activity.jsx'
import { getActiveCluster, decodeTokenInfo, mayOperate, ROLE_WORD } from '../components/clusters/ClusterStore.js'
import { draw, ICON, Trend, Card, EDS_CSS } from '../components/eds.jsx'
import UsageChart, { RangePicker, useUsage, shaped, USAGE_CSS } from '../components/UsageChart.jsx'

// Havana: the overview of the Infrastructure Command Center.
// Everything on this page comes from the node. What the platform cannot do
// yet is listed as such and shows no figures.

const T = {
  bg: 'var(--bg)', panel: 'var(--panel)', panel2: 'var(--panel2)', line: 'var(--line)', line2: 'var(--line2)',
  text: 'var(--text)', dim: 'var(--dim)', faint: 'var(--faint)',
  green: 'var(--green)', blue: 'var(--blue)', purple: 'var(--purple)', teal: 'var(--teal)', amber: 'var(--amber)', red: 'var(--red)',
}

const STATUS = {
  RUNNING: { label: 'Running', color: T.green },
  BOOTING: { label: 'Starting', color: T.amber },
  MIGRATING: { label: 'Migrating', color: T.amber },
  STOPPED: { label: 'Stopped', color: T.dim },
  ERROR: { label: 'Error', color: T.red },
}

// What a cluster does that a node on its own cannot, and where to see it.
const IN_A_CLUSTER = [
  ['High availability', 'The VMs of a node that fails start again on another', 'nodes'],
  ['Live migration', 'A running VM moves to another node without stopping', 'vms'],
  ['DRS', 'VMs go where there is most room, and nodes are kept even', 'drs'],
  ['Micro-segmentation', 'Network rules for each VM, by the groups it is in', 'firewall'],
]
const NOT_BUILT = [
  ['Distributed storage', 'Replicated disks without a separate storage server'],
  ['Backup', 'Copies of a VM kept somewhere else, and brought back from there'],
]

function ago(date) {
  const s = Math.max(0, (Date.now() - new Date(date).getTime()) / 1000)
  if (s < 60) return 'just now'
  if (s < 3600) return `${Math.floor(s / 60)} min ago`
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`
  return `${Math.floor(s / 86400)} d ago`
}

function fmtMem(mib) {
  return mib >= 1024 ? `${(mib / 1024).toFixed(mib % 1024 ? 1 : 0)} GiB` : `${mib} MiB`
}

function Ring({ part, total, color }) {
  const r = 52, c = 2 * Math.PI * r
  const frac = total ? part / total : 0
  return (
    <svg viewBox="0 0 128 128" className="hv-ring" role="img" aria-label={`${part} of ${total} virtual machines running`}>
      <circle cx="64" cy="64" r={r} fill="none" stroke={T.line} strokeWidth="10" />
      <circle cx="64" cy="64" r={r} fill="none" stroke={color} strokeWidth="10" strokeLinecap="round"
        strokeDasharray={`${c * frac} ${c}`} transform="rotate(-90 64 64)" />
      <text x="64" y="62" textAnchor="middle" className="hv-ring-n">{part}/{total}</text>
      <text x="64" y="82" textAnchor="middle" className="hv-ring-l">running</text>
    </svg>
  )
}

function Meter({ name, pct, text, tone = T.blue }) {
  const color = pct > 85 ? T.red : pct > 65 ? T.amber : tone
  return (
    <div className="hv-meter">
      <div><span>{name}</span><b>{Math.round(pct)}%</b></div>
      <div className="hv-track"><i style={{ width: `${Math.min(100, pct)}%`, background: color }} /></div>
      <small>{text}</small>
    </div>
  )
}

// Whose readings the chart adds up: the nodes that answered, of all of them.
function together(answer, all) {
  const said = answer?.nodes?.length ?? all
  const silent = answer?.missing?.length || 0
  if (silent) return `${said} of ${said + silent} nodes together`
  return all > 1 ? `${all} nodes together` : 'this node'
}

export default function Dashboard() {
  const { nodes, vms, history, lastUpdated, unreachable, isLive, setView, membership } = useApp()
  const cluster = getActiveCluster()
  const role = decodeTokenInfo(cluster?.token || '')?.role
  // What this page offers is making a machine: an operator's work too.
  const admin = mayOperate(cluster)

  const [range, setRange] = useState('hour')
  const usage = useUsage(isLive ? '/api/usage/cluster' : null, range)
  // The cards draw the last hour whatever the chart is showing. A node
  // that keeps no readings yet leaves them what this page has seen.
  const hour = useUsage(isLive && range !== 'hour' ? '/api/usage/cluster' : null, 'hour')
  const kept = shaped((range === 'hour' ? usage : hour).answer).points.filter(p => p.cpu !== undefined)
  const trend = kept.length > 1 ? kept : history

  const node = nodes[0]
  // A node that does not answer has no figures: it is counted, not averaged.
  const answering = nodes.filter(n => n.status !== 'UNREACHABLE')
  const cores = answering.reduce((a, n) => a + (n.cores || 0), 0)
  const cpu = answering.length ? answering.reduce((a, n) => a + n.cpu, 0) / answering.length : 0
  const memTotal = nodes.reduce((a, n) => a + (n.ram || 0), 0)
  const memUsed = nodes.reduce((a, n) => a + (n.memUsedGib || 0), 0)
  const memPct = memTotal ? (memUsed / memTotal) * 100 : 0
  // A node that says nought of every processor is not measuring them.
  const measured = nodes.some(n => n.cpu > 0)
  const running = vms.filter(v => v.status === 'RUNNING').length
  const failed = vms.filter(v => v.status === 'ERROR').length
  const healthy = nodes.filter(n => n.status === 'HEALTHY').length
  const vcpus = vms.reduce((a, v) => a + (v.cpus || 0), 0)
  const vmMem = vms.reduce((a, v) => a + (v.mem || 0), 0)

  // What the cluster wrote down, when it has written anything. A node that
  // keeps no events yet falls back to what the machines' own dates say.
  const { events: written } = useEvents(null, 6)
  const fromRecord = !!written && written.length > 0
  const guessed = vms.flatMap(v => [
    v.startedAt && v.status === 'RUNNING' && { at: v.startedAt, text: `${v.name} started` },
    v.createdAt && { at: v.createdAt, text: `${v.name} created` },
    v.terminatedAt && { at: v.terminatedAt, text: `${v.name} stopped` },
  ]).filter(Boolean).sort((a, b) => new Date(b.at) - new Date(a.at)).slice(0, 6)
  const events = fromRecord
    ? written.map(e => ({ at: e.at, level: e.level, text: `${e.vmName ? `${e.vmName}: ` : ''}${e.text}` }))
    : guessed

  const checks = [
    ['Node API', !unreachable && isLive, unreachable ? 'not answering' : 'answering'],
    ['Nodes reporting', healthy === nodes.length && nodes.length > 0, `${healthy}/${nodes.length}`],
    ['Virtual machines', failed === 0, failed ? `${failed} in error` : `${running}/${vms.length} running`],
    ['Your access', true, (ROLE_WORD[role] || ROLE_WORD.viewer).toLowerCase()],
  ]
  return (
    <div className="hv">
      <style>{CSS}{USAGE_CSS}</style>

      <header className="hv-head">
        <h1>Overview</h1>
        {unreachable && <p className="hv-state bad"><i />The node is not answering</p>}
      </header>

      <div className="eds-metrics">
        {measured ? (
          <Card name="CPU in use" icon={ICON.cpu} color={T.blue} value={Math.round(cpu)} unit="%" pct={cpu}
            note={`${cores} threads on ${answering.length === nodes.length ? '' : `${answering.length} of `}${nodes.length} ${nodes.length === 1 ? 'node' : 'nodes'}`}>
            <Trend data={trend} dataKey="cpu" color={T.blue} />
          </Card>
        ) : (
          <Card name="Processors" icon={ICON.cpu} color={T.blue} value={cores} unit=" threads"
            note={`${vcpus} vCPU assigned on ${nodes.length} ${nodes.length === 1 ? 'node' : 'nodes'}`} />
        )}
        <Card name="Memory in use" icon={ICON.mem} color={T.purple} value={memUsed.toFixed(memUsed < 10 ? 1 : 0)} unit=" GiB" pct={memPct}
          note={`of ${memTotal} GiB · ${Math.round(memPct)}% used`}>
          <Trend data={trend} dataKey="mem" color={T.purple} />
        </Card>
        <Card name="Virtual machines" icon={ICON.vm} color={T.green} value={vms.length} pct={vms.length ? (running / vms.length) * 100 : 0}
          note={`${running} running · ${fmtMem(vmMem)} assigned`} />
        <Card name="Nodes" icon={ICON.nodes} color={T.teal} value={nodes.length} pct={nodes.length ? (healthy / nodes.length) * 100 : 0}
          note={nodes.length ? `${healthy} reporting healthy` : 'none reporting'} />
      </div>

      <div className="hv-row hv-row-a">
        <section className="hv-panel">
          <h2>Health</h2>
          <div className="hv-health">
            <Ring part={running} total={vms.length} color={failed ? T.amber : T.green} />
            <ul>
              {checks.map(([name, ok, text]) => (
                <li key={name}><i className={ok ? 'ok' : 'bad'} /><span>{name}</span><b>{text}</b></li>
              ))}
            </ul>
          </div>
        </section>

        <section className="hv-panel">
          <h2>Resource usage <small>{together(usage.answer, nodes.length)}</small><RangePicker value={range} onChange={setRange} /></h2>
          <UsageChart answer={usage.answer} failed={usage.failed} range={range} what="The node" />
        </section>

        <section className="hv-panel">
          <h2>{node ? node.name : 'Node'}</h2>
          {!node ? <p className="hv-empty">No node is reporting.</p> : (
            <>
              {measured && <Meter name="CPU" pct={node.cpu} text={`${node.cores} threads`} />}
              <Meter name="Memory" tone={T.purple} pct={node.mem} text={`${node.memUsedGib.toFixed(1)} of ${node.ram} GiB`} />
              {node.diskTotalGib > 0 && <Meter name="Disk" tone={T.teal} pct={(node.diskUsedGib / node.diskTotalGib) * 100} text={`${node.diskUsedGib} of ${node.diskTotalGib} GiB`} />}
              <dl className="hv-facts">
                <div><dt>Up</dt><dd>{node.uptime}</dd></div>
                <div><dt>VMs</dt><dd>{node.vms}</dd></div>
                <div><dt>Network in</dt><dd>{node.netRxMbps.toFixed(1)} Mb/s</dd></div>
                <div><dt>Network out</dt><dd>{node.netTxMbps.toFixed(1)} Mb/s</dd></div>
              </dl>
            </>
          )}
        </section>
      </div>

      <div className="hv-row hv-row-b">
        <section className="hv-panel">
          <h2>Virtual machines <small>{vms.length}</small>
            {admin && <button className="hv-btn" onClick={() => setView('vms')}>New VM</button>}
          </h2>
          {vms.length === 0 ? (
            <p className="hv-empty">{admin ? 'No virtual machines yet. Create the first one from Virtual Machines.' : 'No virtual machines on this node.'}</p>
          ) : (
            <div className="hv-scroll">
              <table className="hv-table">
                <thead><tr><th>Name</th><th>State</th><th className="n">vCPU</th><th className="n">Memory</th><th>Address</th><th>Node</th></tr></thead>
                <tbody>
                  {vms.map(v => {
                    const st = STATUS[v.status] || { label: v.status, color: T.dim }
                    return (
                      <tr key={v.id} onClick={() => setView('vms')}>
                        <td><span className="hv-name">{draw(ICON.vm, 15)}{v.name}</span></td>
                        <td><span className="hv-pill" style={{ color: st.color }}>{st.label}</span></td>
                        <td className="n">{v.cpus}</td>
                        <td className="n">{fmtMem(v.mem)}</td>
                        <td className="m">{v.ip}</td>
                        <td>{v.node}</td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <div className="hv-stack">
          <section className="hv-panel">
            <h2>Recent activity {fromRecord && <button type="button" className="hv-more" onClick={() => setView('activity')}>See all</button>}</h2>
            {events.length === 0 ? <p className="hv-empty">Nothing yet.</p> : (
              <ul className="hv-events">
                {events.map((e, i) => <li key={i} className={e.level && e.level !== 'info' ? `hv-${e.level}` : ''}><span>{e.text}</span><time>{ago(e.at)}</time></li>)}
              </ul>
            )}
          </section>

          <section className="hv-panel hv-cluster">
            <h2>{membership ? 'In this cluster' : 'With a cluster'}</h2>
            <ul>
              {IN_A_CLUSTER.map(([name, what, view]) => (
                <li key={name}>
                  <b>{membership ? <button type="button" onClick={() => setView(view)}>{name}</button> : name}</b>
                  <span>{what}</span>
                </li>
              ))}
            </ul>
            {!membership && <p>This node runs on its own. These need three nodes joined in a cluster and a store they share.</p>}
          </section>

          <section className="hv-panel hv-planned">
            <h2>Not built yet</h2>
            <ul>
              {NOT_BUILT.map(([name, what]) => <li key={name}><b>{name}</b><span>{what}</span></li>)}
            </ul>
          </section>
        </div>
      </div>
    </div>
  )
}

const CSS = `
${EDS_CSS}
.hv { height: 100%; overflow-y: auto; padding: 16px 20px 24px; background: ${T.bg}; color: ${T.text};
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.hv h1, .hv h2, .hv h3, .hv p, .hv ul, .hv dl, .hv dd { margin: 0; padding: 0; }
.hv ul { list-style: none; }
.hv-head:not(:has(.hv-state)) { display: none; }
.hv-head { margin-bottom: 12px; }
.hv-head h1 { font-family: Inter, system-ui, sans-serif; font-weight: 700; font-size: 20px; letter-spacing: -0.01em; }
.hv-state { color: ${T.dim}; font-size: 13px; display: flex; align-items: center; gap: 8px; font-variant-numeric: tabular-nums; }
.hv-state i { width: 8px; height: 8px; border-radius: 50%; background: ${T.green}; }
.hv-state.bad { color: ${T.red}; } .hv-state.bad i { background: ${T.red}; }

.hv-tiles { display: grid; grid-template-columns: repeat(4, 1fr); gap: 12px; margin-bottom: 12px; }
.hv-tile { position: relative; background: ${T.panel}; border: 1px solid ${T.line}; border-radius: 10px; padding: 14px 16px 16px; overflow: hidden; min-height: 116px; }
.hv-tile h3 { font-size: 13px; font-weight: 600; color: ${T.text}; }
.hv-figure { font-family: Inter, system-ui, sans-serif; font-size: 28px; font-weight: 700; line-height: 1.15; font-variant-numeric: tabular-nums; }
.hv-figure span { font-size: 14px; font-weight: 500; color: ${T.dim}; }
.hv-detail { font-size: 13px; color: ${T.dim}; position: relative; z-index: 1; }
.hv-spark { position: absolute; left: 0; right: 0; bottom: 0; height: 38px; opacity: .9; pointer-events: none; }

.hv-row { display: grid; gap: 12px; margin-bottom: 12px; }
.hv-row-a { grid-template-columns: minmax(280px, 1fr) minmax(0, 1.6fr) minmax(260px, 1fr); }
.hv-row-b { grid-template-columns: minmax(0, 1.7fr) minmax(280px, 1fr); align-items: start; }
.hv-stack { display: grid; gap: 12px; }
.hv-panel { background: ${T.panel}; border: 1px solid ${T.line}; border-radius: 10px; padding: 0 16px 16px; min-width: 0; }
.hv-panel h2 { font-size: 13px; font-weight: 600; margin: 0 -16px 14px; padding: 0 16px; min-height: 42px; border-bottom: 1px solid ${T.line}; display: flex; align-items: center; gap: 8px; }
.hv-panel h2 small { font-size: 12px; font-weight: 400; color: ${T.dim}; }
.hv-empty { color: ${T.dim}; font-size: 13px; max-width: 46ch; }

.hv-row-a > .hv-panel { display: flex; flex-direction: column; }
.hv-health { display: flex; align-items: center; justify-content: center; flex-wrap: wrap; gap: 14px 18px; flex: 1; }
.hv-ring { width: 124px; flex: none; }
.hv-ring-n { fill: ${T.text}; font-family: Inter, system-ui, sans-serif; font-weight: 700; font-size: 22px; }
.hv-ring-l { fill: ${T.dim}; font-size: 12px; }
.hv-health ul { flex: 1 1 190px; min-width: 190px; }
.hv-health li { display: flex; align-items: center; gap: 8px; padding: 7px 0; font-size: 13px; font-weight: 500; }
.hv-health li + li { border-top: 1px solid ${T.line}; }
.hv-health li span { flex: 1; }
.hv-health li b { font-weight: 400; color: ${T.dim}; font-variant-numeric: tabular-nums; white-space: nowrap; }
.hv-health i { width: 8px; height: 8px; border-radius: 50%; flex: none; }
.hv-health i.ok { background: ${T.green}; } .hv-health i.bad { background: ${T.red}; }

.hv-chart { flex: 1; min-height: 176px; }
.hv-legend { display: flex; align-items: center; gap: 6px; margin-top: 10px; color: ${T.text}; font-size: 13px; font-variant-numeric: tabular-nums; }
.hv-legend i { width: 10px; height: 3px; border-radius: 2px; margin-left: 12px; } .hv-legend i:first-child { margin-left: 0; }

.hv-meter { margin-bottom: 14px; }
.hv-meter > div:first-child { display: flex; justify-content: space-between; font-size: 13px; font-weight: 500; margin-bottom: 6px; }
.hv-meter b { font-weight: 700; font-variant-numeric: tabular-nums; }
.hv-track { height: 4px; background: ${T.line}; border-radius: 2px; overflow: hidden; }
.hv-track i { display: block; height: 100%; border-radius: 3px; }
.hv-meter small { display: block; margin-top: 5px; color: ${T.dim}; font-size: 12.5px; font-variant-numeric: tabular-nums; }
.hv-facts { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 16px; padding-top: 14px; border-top: 1px solid ${T.line}; }
.hv-facts dt { color: ${T.dim}; font-size: 12.5px; } .hv-facts dd { font-variant-numeric: tabular-nums; font-weight: 600; font-size: 14px; }

.hv-btn { margin-left: auto; font: inherit; font-family: Inter, system-ui, sans-serif; font-size: 13px; font-weight: 600; color: var(--on-green);
  background: ${T.green}; border: 1px solid ${T.green}; border-radius: 6px; height: 26px; padding: 0 11px; cursor: pointer; }
.hv-btn:hover { filter: brightness(1.1); }
.hv-btn:focus-visible, .hv-table tr:focus-visible { outline: 2px solid ${T.green}; outline-offset: 2px; }
.hv-scroll { overflow-x: auto; margin: 0 -16px -6px; padding: 0 16px; }
.hv-table { width: 100%; border-collapse: collapse; font-size: 13px; }
.hv-table th { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); background: var(--panel2); text-align: left;    padding: 0 12px 8px 0; white-space: nowrap; }
.hv-table td:first-child { font-weight: 600; }
.hv-name { display: inline-flex; align-items: center; gap: 8px; }
.hv-name svg { color: ${T.green}; flex: none; }
.hv .eds-metrics { grid-template-columns: repeat(4, minmax(0, 1fr)); }
.hv .eds-metric-note { padding-top: 9px; }
.hv-table td { padding: 7px 12px 7px 0; border-top: 1px solid ${T.line}; white-space: nowrap; }
.hv-table .n { text-align: right; font-variant-numeric: tabular-nums; }
.hv-table .m { font-family: 'IBM Plex Mono', monospace; font-size: 12.5px; color: ${T.dim}; }
.hv-table tbody tr { cursor: pointer; } .hv-table tbody tr:hover td { background: ${T.panel2}; }
.hv-table th { background: none !important; padding-left: 0; }
.hv-tile:nth-child(1) { background: var(--panel); }
.hv-tile:nth-child(2) { background: var(--panel); }
.hv-tile:nth-child(3) { background: var(--panel); }
.hv-tile:nth-child(4) { background: var(--panel); }
.hv-pill { display: inline-flex; align-items: center; gap: 6px; height: 20px; font-size: 12px; font-weight: 600; padding: 0 8px 0 7px; border-radius: 5px; border: 0; background: color-mix(in srgb, currentColor 15%, transparent); }
.hv-pill::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: currentColor; }

.hv-events li { display: flex; justify-content: space-between; gap: 12px; padding: 8px 0; font-size: 13px; }
.hv-events li span { overflow-wrap: anywhere; }
.hv-events li.hv-warn span { border-left: 3px solid var(--amber, #c58a00); padding-left: 8px; }
.hv-events li.hv-error span { border-left: 3px solid var(--red); padding-left: 8px; }
.hv-more { margin-left: auto; font: inherit; font-size: 12.5px; font-weight: 500; color: inherit; opacity: .75; background: none; border: 0; padding: 0; cursor: pointer; text-decoration: underline; text-underline-offset: 3px; }
.hv-more:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.hv-events li + li { border-top: 1px solid ${T.line}; }
.hv-events time { color: ${T.dim}; font-size: 12.5px; white-space: nowrap; }
.hv-planned { border-style: dashed; background: transparent; }
.hv-planned h2 { color: ${T.amber}; }
.hv-planned li, .hv-cluster li { display: grid; grid-template-columns: 11em 1fr; gap: 10px; padding: 6px 0; font-size: 13px; color: ${T.dim}; }
.hv-planned li b, .hv-cluster li b { font-weight: 600; color: ${T.text}; }
.hv-cluster p { margin-top: 12px; font-size: 12.5px; color: ${T.dim}; max-width: 52ch; }
.hv-cluster li button { font: inherit; font-weight: 600; color: ${T.green}; background: none; border: 0; padding: 0; cursor: pointer; text-align: left; }
.hv-cluster li button:hover { text-decoration: underline; }
.hv-cluster li button:focus-visible { outline: 2px solid ${T.green}; outline-offset: 2px; border-radius: 3px; }

@media (max-width: 1180px) { .hv-row-a { grid-template-columns: 1fr 1fr; } .hv-row-a > :nth-child(2) { grid-column: 1 / -1; order: 3; } }
@media (max-width: 900px) {
  .hv { padding: 16px; }
  .hv .eds-metrics { grid-template-columns: 1fr 1fr; }
  .hv-row-a, .hv-row-b { grid-template-columns: 1fr; }
  .hv-planned li, .hv-cluster li { grid-template-columns: 1fr; gap: 0; }
}
@media (max-width: 480px) { .hv .eds-metrics { grid-template-columns: 1fr; } .hv-health { flex-direction: column; align-items: stretch; } .hv-ring { align-self: center; } }
`
