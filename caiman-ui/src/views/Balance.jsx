import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { getActiveCluster, decodeTokenInfo } from '../components/clusters/ClusterStore.js'
import { draw, ICON, Card, EDS_CSS, useSort } from '../components/eds.jsx'

// Evening the nodes out: how full each node is by what its machines were
// given, and the moves that would bring the fullest and the emptiest
// closer. Nothing moves until somebody here says so.

// How much of a node may be promised to machines. What is typed is kept
// here until it is saved; what the cluster has is shown beside it.
function Limits({ got, busy, save }) {
  const [typed, setTyped] = useState(null)
  const FIELDS = [
    ['memoryPct', 50, 400, 'Memory that may be given, % of a node\u2019s', 'At 100, never more than there is. Above it, machines are promised memory the node does not have.'],
    ['vcpusPerCore', 1, 32, 'Processors of machines for each of a node', 'How many machines\u2019 processors share one of the node\u2019s.'],
    ['diskPct', 50, 1000, 'Disk that may be promised, % of what there is', 'Of a node\u2019s disk and of the shared store, for machines and volumes. At 100, never more than there is.'],
  ]
  const now = typed || Object.fromEntries(FIELDS.map(([k]) => [k, String(got[k] ?? '')]))
  const changed = Object.fromEntries(FIELDS.filter(([k]) => now[k] !== '' && Number(now[k]) !== got[k]).map(([k]) => [k, Math.round(Number(now[k]))]))
  const any = Object.keys(changed).length > 0
  return (
    <section className="bl-set">
      <h2>How much of a node is promised</h2>
      <form className="bl-limits" onSubmit={async e => { e.preventDefault(); if (await save(changed)) setTyped(null) }}>
        {FIELDS.map(([k, min, max, label, what]) => (
          <label key={k}>
            <strong>{label}</strong>
            <input type="number" min={min} max={max} step="1" required value={now[k]} onChange={e => setTyped({ ...now, [k]: e.target.value })} />
            <span>{what} Between {min} and {max}.</span>
          </label>
        ))}
        <p>
          <button type="submit" className="bl-go" disabled={!!busy || !any}>{busy === 'limits' ? 'Saving' : 'Save'}</button>
          {typed && <button type="button" className="bl-btn" disabled={!!busy} onClick={() => setTyped(null)}>Leave them as they are</button>}
          <span>They count for machines made, started or moved from now on. Nothing that runs is stopped or moved because of them.</span>
        </p>
      </form>
    </section>
  )
}

export default function Balance() {
  const order = useSort('drs', { name: n => n.name, full: n => n.fullPct, machines: n => n.machines, mem: n => n.memGivenMib, cpus: n => n.vcpusGiven }, 'name')
  const { isLive, showToast } = useApp()
  const [got, setGot] = useState(null)
  const [busy, setBusy] = useState('')
  const cluster = getActiveCluster()
  const admin = decodeTokenInfo(cluster?.token || '')?.role === 'admin'

  const ask = async () => { const d = await clusterFetch('/api/drs'); if (d) setGot(d) }
  useEffect(() => {
    if (!isLive) return
    ask()
    const timer = setInterval(ask, 5000)
    return () => clearInterval(timer)
  }, [isLive])

  const call = async (what, method, path, body, done) => {
    setBusy(what)
    try {
      const res = await fetch(`${cluster.url}${path}`, {
        method, headers: { Authorization: `Bearer ${cluster.token}`, 'content-type': 'application/json' },
        body: body ? JSON.stringify(body) : undefined,
      })
      const said = await res.json().catch(() => ({}))
      showToast(res.ok ? done(said) : (said.error || 'It could not be done'))
      setBusy('')
      ask()
      return res.ok
    } catch { showToast('The node did not answer') }
    setBusy('')
    ask()
    return false
  }
  const moved = (said) => {
    const n = said.moved?.length || 0
    if (said.stopped) return `${n} moved. Stopped there: ${said.stopped}`
    return n === 0 ? 'No move was advised, so nothing was moved' : n === 1 ? `Moved ${said.moved[0].name} to ${said.moved[0].to}` : `Moved ${n} machines`
  }

  if (!isLive) return <div className="bl"><style>{CSS}</style><header className="bl-head"><h1>DRS</h1><p>No node connected.</p></header></div>
  if (got && !got.clustered) return <div className="bl"><style>{CSS}</style><header className="bl-head"><h1>DRS</h1><p>This node is not part of a cluster, so there is nothing to even out.</p></header></div>
  if (!got) return <div className="bl"><style>{CSS}</style><header className="bl-head"><h1>DRS</h1><p>Asking the cluster.</p></header></div>

  const on = got.mode !== 'off'
  const auto = got.mode === 'auto'
  const advice = got.advice || []
  const set = (what, change, said) => call(what, 'PUT', '/api/drs', change, () => said)
  const MODES = [
    ['off', 'Off', 'Advise nothing and move nothing. Machines are still placed where there is most room when they are made.'],
    ['recommend', 'Advise', 'Say which moves would even the nodes out. Nothing moves until you say so.'],
    ['auto', 'Automatic', 'The cluster makes the moves itself, one machine at a time, each without stopping it.'],
  ]
  const LEVELS = [
    ['low', 'Low', 'Only what is far out of balance: nodes more than 40 % apart. By itself, after 15 minutes like that, 2 moves an hour at most.'],
    ['medium', 'Medium', 'Nodes more than 20 % apart. By itself, after 5 minutes like that, 6 moves an hour at most.'],
    ['high', 'High', 'Keeps the nodes close: more than 10 % apart. By itself, after a minute like that, up to 20 moves an hour.'],
  ]
  return (
    <div className="bl">
      <style>{CSS}</style>
      <div className="eds-metrics">
        <Card name="Imbalance" icon={ICON.scale} color={got.apartPct == null ? 'var(--dim)' : got.apartPct > got.withinPct ? 'var(--amber)' : 'var(--green)'}
          value={got.apartPct ?? '—'} unit={got.apartPct == null ? undefined : ' %'} pct={got.apartPct ?? 0}
          note={got.apartPct == null ? 'the nodes have not said yet' : `moves ${auto ? 'made' : 'advised'} above ${got.withinPct} %`} />
        <Card name="Who moves" icon={ICON.swap} color={auto ? 'var(--green)' : on ? 'var(--blue)' : 'var(--dim)'} value={auto ? 'Automatic' : on ? 'Advise' : 'Off'}
          note={on ? `at the ${got.level} level` : 'nothing is worked out'} />
        <Card name="Moves advised" icon={ICON.move} color="var(--purple)" value={on ? advice.length : '—'}
          note={!on ? 'evening out is off' : advice.length === 0 ? 'the nodes are close enough' : `first: ${advice[0].name} to ${advice[0].to}`} />
        <Card name="Nodes" icon={ICON.nodes} color="var(--teal)" value={got.nodes.filter(n => n.takesMachines).length} unit={` of ${got.nodes.length}`}
          pct={got.nodes.length ? (got.nodes.filter(n => n.takesMachines).length / got.nodes.length) * 100 : 0} note="take machines now" />
      </div>

      <div className="bl-panel">
        <div className="eds-band"><h2>How full each node is</h2><span>by what its machines were given</span></div>
        <table>
          <thead><tr>{order.th('name', 'Node')}{order.th('full', 'Given to its machines')}{order.th('machines', 'Machines', 'num')}{order.th('mem', 'Memory', 'num')}{order.th('cpus', 'Processors', 'num')}</tr></thead>
          <tbody>
            {order.rows(got.nodes).map(n => (
              <tr key={n.id}>
                <td><span className="eds-name">{draw(ICON.nodes)}<span><strong>{n.name}</strong>{!n.takesMachines && <span>takes no machines now</span>}</span></span></td>
                <td>{n.fullPct == null ? <i>has not said what it has</i> : (
                  <div className="bl-meter"><div className="bl-track"><div style={{ width: `${Math.min(100, n.fullPct)}%` }} className={n.fullPct > 85 ? 'hot' : n.fullPct > 65 ? 'warm' : ''} /></div><b>{n.fullPct} %</b></div>
                )}</td>
                <td className="num">{n.machines}</td>
                <td className="num">{(n.memGivenMib / 1024).toFixed(1)}{n.memMib ? ` of ${(n.memMib / 1024).toFixed(1)}` : ''} GiB</td>
                <td className="num">{n.vcpusGiven}{n.cores ? ` on ${n.cores}` : ''}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="bl-note">A node counts as full by what its running machines were given, not by what they use this minute. Up to {got.memoryPct} % of a node's memory is promised, {got.vcpusPerCore} processors of machines for each of the node{got.diskPct != null && <>, and up to {got.diskPct} % of the disk there is</>}.</p>

      <section className="bl-advice">
        <h2>{!on ? 'Evening out is off' : advice.length === 0 ? 'No move is advised' : advice.length === 1 ? 'One move is advised' : `${advice.length} moves are advised`}</h2>
        {!on && <p>Nothing is worked out while it is off.</p>}
        {auto && advice.length > 0 && <p>The cluster makes them itself once the nodes have been this far apart for {Math.ceil(got.lastingSecs / 60)} {got.lastingSecs > 60 ? 'minutes' : 'minute'}, {got.perHour} an hour at most. You can make them now.</p>}
        {(got.leftAlone || []).map(l => <p key={l.name} className="bl-left"><strong>{l.name}</strong> is left alone for an hour: {l.why}</p>)}
        {on && advice.length === 0 && <p>The nodes are close enough, or no machine that can be moved without stopping would bring them closer.</p>}
        {on && advice.length > 0 && (
          <>
            <ol>
              {advice.map((a, i) => (
                <li key={a.id}>
                  <span><strong>{a.name}</strong><i>{a.from}</i>{draw(ICON.move, 14)}<i>{a.to}</i></span>
                  <em>imbalance {a.apartBeforePct} %, then {a.apartAfterPct} %</em>
                  {admin && i === 0 && <button type="button" className="bl-go" disabled={!!busy} onClick={() => call('one', 'POST', '/api/drs/apply', { all: false }, moved)}>{busy === 'one' ? 'Moving' : 'Move it'}</button>}
                </li>
              ))}
            </ol>
            <p>Each machine keeps running while it moves. They are done in this order, one at a time, and worked out again before each.</p>
            {admin && advice.length > 1 && <button type="button" className="bl-btn" disabled={!!busy} onClick={() => call('all', 'POST', '/api/drs/apply', { all: true }, moved)}>{busy === 'all' ? 'Moving' : `Move all ${advice.length}`}</button>}
          </>
        )}
      </section>

      {admin && (
        <>
          <section className="bl-set">
            <h2>Who makes the moves</h2>
            <div role="radiogroup" aria-label="Who makes the moves">
              {MODES.map(([id, name, what]) => (
                <button key={id} type="button" role="radio" aria-checked={got.mode === id} className={got.mode === id ? 'on' : ''} disabled={!!busy}
                  onClick={() => got.mode !== id && set('mode', { mode: id }, id === 'off' ? 'Evening out is off' : id === 'auto' ? 'The cluster evens the nodes out by itself from now on' : 'Moves are advised, and made when you say')}>
                  <strong>{name}</strong><span>{what}</span>
                </button>
              ))}
            </div>
          </section>
          <section className="bl-set">
            <h2>How hard</h2>
            <div role="radiogroup" aria-label="How hard">
              {LEVELS.map(([id, name, what]) => (
                <button key={id} type="button" role="radio" aria-checked={got.level === id} className={got.level === id ? 'on' : ''} disabled={!!busy}
                  onClick={() => got.level !== id && set('level', { level: id }, `Evening out is at the ${id} level`)}>
                  <strong>{name}</strong><span>{what}</span>
                </button>
              ))}
            </div>
          </section>
          <Limits got={got} busy={busy} save={(limits) => call('limits', 'PUT', '/api/drs', limits, (now) =>
            `Memory up to ${now.limits?.memoryPct ?? now.memoryPct} %, ${now.limits?.vcpusPerCore ?? now.vcpusPerCore} processors for each of a node, disk up to ${now.limits?.diskPct ?? now.diskPct} %`)} />
        </>
      )}
    </div>
  )
}

const CSS = `${EDS_CSS}
.bl { height: 100%; overflow-y: auto; padding: 22px 28px 32px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.bl h1, .bl h2, .bl p, .bl ol { margin: 0; }
.bl-head { margin-bottom: 16px; }
.bl-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.bl-head p { color: var(--dim); font-size: 13px; }
.bl-head strong { color: var(--text); font-variant-numeric: tabular-nums; }
.bl-panel { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; overflow-x: auto; }
.bl .eds-metrics { grid-template-columns: repeat(4, minmax(0, 1fr)); }
@media (max-width: 900px) { .bl .eds-metrics { grid-template-columns: 1fr 1fr; } }
.bl .eds-name { align-items: center; }
.bl td .eds-name, .bl td .eds-name > span { color: var(--text); font-size: 13px; }
.bl td .eds-name > span > span { display: block; color: var(--dim); font-size: 12px; }
.bl tbody tr:hover > td { background: color-mix(in srgb, var(--panel2) 55%, transparent); }
.bl table { width: 100%; border-collapse: collapse; }
.bl th { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--dim); background: var(--panel2); text-align: left;    padding: 9px 16px; border-bottom: 1px solid var(--line); white-space: nowrap; }
.bl td { padding: 10px 16px; border-top: 1px solid var(--line); white-space: nowrap; vertical-align: middle; }
.bl .num { text-align: right; font-variant-numeric: tabular-nums; }
.bl td strong { display: block; font-weight: 700; }
.bl td span { color: var(--dim); font-size: 12.5px; }
.bl td i { color: var(--faint); font-style: normal; }
.bl-meter { display: grid; grid-template-columns: minmax(120px, 280px) auto; column-gap: 12px; align-items: center; }
.bl-track { height: 6px; border-radius: 3px; background: var(--line); overflow: hidden; }
.bl-track div { height: 100%; background: var(--green); border-radius: 3px; }
.bl-track div.warm { background: var(--amber); }
.bl-track div.hot { background: var(--red); }
.bl-meter b { font-weight: 600; font-variant-numeric: tabular-nums; }
.bl-note { color: var(--dim); font-size: 13px; max-width: 86ch; margin-top: 10px !important; }
.bl-advice { margin-top: 28px; max-width: 86ch; }
.bl-set { margin-top: 28px; max-width: 110ch; }
.bl h2 { font-size: 11px; font-weight: 600; letter-spacing: 0.09em; text-transform: uppercase; color: var(--dim); margin-bottom: 8px; }
.bl-advice > p { color: var(--dim); }
.bl-advice ol { list-style: none; padding: 0; margin: 10px 0; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; counter-reset: move; }
.bl-advice li { display: flex; align-items: center; gap: 14px; padding: 12px 16px; border-top: 1px solid var(--line); counter-increment: move; }
.bl-advice li:first-child { border-top: 0; }
.bl-advice li::before { content: counter(move); color: var(--dim); font-variant-numeric: tabular-nums; min-width: 1.2em; }
.bl-advice li > span { flex: 1; display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.bl-advice li > span i { font-style: normal; font-family: 'IBM Plex Mono', monospace; font-size: 12px; padding: 2px 7px; border-radius: 5px; background: var(--panel2); border: 1px solid var(--line); }
.bl-advice li > span svg { color: var(--purple); }
.bl-advice li em { font-style: normal; color: var(--dim); font-size: 13px; font-variant-numeric: tabular-nums; white-space: nowrap; }
.bl-go { font: inherit; font-size: 13px; font-weight: 600; color: var(--on-green); background: var(--green); border: 1px solid var(--green); border-radius: 6px; height: 32px; padding: 0 14px; cursor: pointer; }
.bl-btn { font: inherit; font-size: 13px; font-weight: 600; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; height: 32px; padding: 0 12px; margin-top: 10px; cursor: pointer; }
.bl-btn:hover:not(:disabled) { background: var(--panel2); }
.bl-go:focus-visible, .bl-btn:focus-visible, .bl-set button:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.bl-go:disabled, .bl-btn:disabled { opacity: 0.6; cursor: default; }
.bl-set div { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; margin-top: 8px; }
.bl-left { margin-top: 6px !important; }
.bl-set .bl-limits { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; margin-top: 8px; }
.bl-limits label { display: flex; flex-direction: column; gap: 6px; background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 14px 16px; }
.bl-limits label span { color: var(--dim); font-size: 13px; }
.bl-limits input { font: inherit; font-size: 14px; color: var(--text); background: var(--bg); border: 1px solid var(--line2); border-radius: 6px; padding: 6px 10px; width: 8em; font-variant-numeric: tabular-nums; }
.bl-limits input:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.bl-limits p { grid-column: 1 / -1; display: flex; flex-wrap: wrap; align-items: center; gap: 10px; color: var(--dim); font-size: 13px; }
.bl-limits .bl-btn { margin-top: 0; }
@media (max-width: 720px) { .bl-set .bl-limits { grid-template-columns: 1fr; } }
.bl-left strong { color: var(--text); }
.bl-set button { font: inherit; text-align: left; color: var(--text); background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 14px 16px; cursor: pointer; display: flex; flex-direction: column; gap: 6px; }
.bl-set button.on { border-color: var(--green); box-shadow: inset 0 0 0 1px var(--green); background: var(--nav-on); }
.bl-set button.on strong { color: var(--nav-on-text); }
.bl-set button strong::before { content: ''; display: inline-block; width: 10px; height: 10px; border-radius: 50%; border: 2px solid var(--line2); margin-right: 8px; vertical-align: -1px; }
.bl-set button.on strong::before { border-color: var(--green); background: radial-gradient(var(--green) 45%, transparent 50%); }
.bl-set button strong { font-size: 14px; }
.bl-set button span { color: var(--dim); font-size: 13px; }
@media (max-width: 720px) { .bl { padding: 16px; } .bl-set div { grid-template-columns: 1fr; } .bl-advice li { flex-wrap: wrap; } }
`
