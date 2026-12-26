import { useEffect, useRef, useState } from 'react'
import { useApp } from '../store.jsx'
import { getActiveCluster, isAdministrator } from '../components/clusters/ClusterStore.js'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { EDS_CSS } from '../components/eds.jsx'

// What the services of a node said, read without going to the node: its
// API, its kernel, and the monitor of each machine. Each node reads its
// own, and the one that is asked passes the question on.

const SOURCES = [['api', 'API'], ['kernel', 'Kernel'], ['vm', 'A machine’s monitor']]
const LEVELS = [['', 'Every level'], ['info', 'Info and above'], ['warn', 'Warnings and errors'], ['error', 'Errors only']]
const PERIODS = [['', 'The newest lines'], ['10m', 'The last 10 minutes'], ['1h', 'The last hour'], ['24h', 'The last 24 hours'], ['7d', 'The last 7 days']]
const KEPT_ON_SCREEN = 5000

const two = (n) => String(n).padStart(2, '0')
function stamp(at) {
  if (!at) return ''
  const d = new Date(at)
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`
}
export const asText = (lines) => lines.map(l => `${stamp(l.at).padEnd(19)} ${(l.level || '').toUpperCase().padEnd(5)} ${l.text}`).join('\n') + '\n'

export default function Logs() {
  const { isLive, nodes, vms, showToast } = useApp()
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)
  const [source, setSource] = useState('api')
  const [node, setNode] = useState('')
  const [vm, setVm] = useState('')
  const [level, setLevel] = useState('')
  const [period, setPeriod] = useState('')
  const [count, setCount] = useState(200)
  const [typed, setTyped] = useState('')
  const [find, setFind] = useState('')
  const [following, setFollowing] = useState(false)
  const [said, setSaid] = useState(null)
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(false)
  const [again, setAgain] = useState(0)
  const box = useRef(null)
  const atEnd = useRef(true)

  useEffect(() => { const t = setTimeout(() => setFind(typed.trim()), 350); return () => clearTimeout(t) }, [typed])

  const names = nodes.map(n => n.name).sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
  const machines = [...vms].sort((a, b) => String(a.name).localeCompare(String(b.name), undefined, { numeric: true }))
  const onVm = machines.find(m => m.id === vm) || null
  const ready = source !== 'vm' || !!onVm
  const query = (after) => [
    `service=${source}`, `lines=${count}`,
    source !== 'vm' && node && `node=${encodeURIComponent(node)}`,
    source === 'vm' && onVm && `vm=${encodeURIComponent(onVm.id)}`,
    level && `level=${level}`, find && `find=${encodeURIComponent(find)}`, !after && period && `since=${period}`,
    after && `after=${encodeURIComponent(after)}`,
  ].filter(Boolean).join('&')

  // Asked anew whenever what is wanted changes.
  useEffect(() => {
    if (!admin || !isLive || !ready) { setSaid(null); return }
    let stopped = false
    setAsking(true)
    call('GET', `/api/logs?${query()}`)
      .then(answer => { if (!stopped) { setSaid(answer); setFailed(null); atEnd.current = true } })
      .catch(err => { if (!stopped) { setFailed(err); setSaid(null) } })
      .finally(() => { if (!stopped) setAsking(false) })
    return () => { stopped = true }
  }, [admin, isLive, ready, source, node, vm, level, period, count, find, again, cluster?.token])

  // Following: every two seconds, only what came after.
  useEffect(() => {
    if (!following || !said?.cursor) return
    let stopped = false
    const timer = setInterval(async () => {
      try {
        const more = await call('GET', `/api/logs?${query(said.cursor)}`)
        if (stopped || !more) return
        if ((more.lines || []).length || more.cursor !== said.cursor) {
          setSaid(now => now && ({ ...now, cursor: more.cursor || now.cursor, lines: [...now.lines, ...(more.lines || [])].slice(-KEPT_ON_SCREEN) }))
        }
      } catch (err) { if (!stopped) { setFollowing(false); showToast(`Stopped following: ${err.message}`) } }
    }, 2000)
    return () => { stopped = true; clearInterval(timer) }
  }, [following, said?.cursor, source, node, vm, level, find])

  // The newest line stays in sight, unless the reader went up to read.
  useEffect(() => { const el = box.current; if (el && atEnd.current) el.scrollTop = el.scrollHeight }, [said])
  const scrolled = () => { const el = box.current; if (el) atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40 }

  if (!admin) {
    return (
      <div className="st lg">
        <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>
        <header className="st-head"><div><h1>Logs</h1><p>What the services of the nodes said.</p></div></header>
        <p className="st-empty">Only an administrator reads the logs of the nodes: paths, addresses and the node’s own trouble are in them.</p>
      </div>
    )
  }

  const lines = said?.lines || []
  const what = source === 'vm' ? (onVm ? `the monitor of ${onVm.name}` : 'a machine’s monitor') : source === 'kernel' ? 'the kernel' : 'the API'
  let summary
  if (!isLive) summary = 'No node connected.'
  else if (!ready) summary = 'Choose a machine.'
  else if (failed) summary = 'It could not be read.'
  else if (!said) summary = 'Asking the node.'
  else if (asking) summary = `Asking ${said.node} again. A narrow question over a long journal takes a few seconds.`
  else summary = `What ${what} said on ${said.node}. ${lines.length} ${lines.length === 1 ? 'line' : 'lines'}${following ? ', and following' : ''}.`

  const download = () => {
    const url = URL.createObjectURL(new Blob([asText(lines)], { type: 'text/plain' }))
    const a = document.createElement('a')
    a.href = url; a.download = `caimanos-${said?.node || 'node'}-${source === 'vm' ? onVm?.name || 'vm' : source}.log`
    document.body.appendChild(a); a.click(); a.remove()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }

  return (
    <div className="st lg">
      <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>
      <header className="st-head">
        <div>
          <h1>Logs</h1>
          <p>{summary}</p>
        </div>
        <button className="st-btn" disabled={asking || !ready} onClick={() => setAgain(n => n + 1)}>Read again</button>
        <button className={'st-btn' + (following ? ' primary' : '')} aria-pressed={following} disabled={!said?.cursor} onClick={() => setFollowing(f => !f)}>{following ? 'Following' : 'Follow'}</button>
        <button className="st-btn" disabled={!lines.length} onClick={download}>Download</button>
      </header>

      <div className="lg-narrow" role="group" aria-label="Which log">
        <div className="lg-seg" role="group" aria-label="What to read">
          {SOURCES.map(([id, name]) => <button key={id} type="button" aria-pressed={source === id} onClick={() => { setSource(id); setFollowing(false) }}>{name}</button>)}
        </div>
        {source === 'vm'
          ? (
            <label>Machine
              <select value={onVm ? vm : ''} onChange={e => { setVm(e.target.value); setFollowing(false) }}>
                <option value="">Choose one</option>
                {machines.map(m => <option key={m.id} value={m.id}>{m.name}</option>)}
              </select>
            </label>
          )
          : (
            <label>Node
              <select value={names.includes(node) ? node : ''} onChange={e => { setNode(e.target.value); setFollowing(false) }}>
                <option value="">The node that answers</option>
                {names.map(n => <option key={n} value={n}>{n}</option>)}
              </select>
            </label>
          )}
        <label>Level
          <select value={level} onChange={e => setLevel(e.target.value)}>{LEVELS.map(([v, name]) => <option key={v} value={v}>{name}</option>)}</select>
        </label>
        <label>When
          <select value={period} onChange={e => setPeriod(e.target.value)}>{PERIODS.map(([v, name]) => <option key={v} value={v}>{name}</option>)}</select>
        </label>
        <label>Lines
          <select value={count} onChange={e => setCount(+e.target.value)}>{[200, 500, 1000, 5000].map(n => <option key={n} value={n}>{n}</option>)}</select>
        </label>
        <input type="search" value={typed} onChange={e => setTyped(e.target.value)} placeholder="Only lines with these words" aria-label="Only lines with these words" spellCheck={false} />
      </div>

      {failed && (failed.status === 404 && source !== 'vm'
        ? <p className="st-warn" role="status">This node cannot be asked for logs: its software is older than this, or it runs in demonstration mode.</p>
        : <p className="st-warn" role="alert">{failed.message}</p>)}

      {source === 'vm' && !onVm && <p className="st-empty">The monitor is the program that runs a machine. What it said is read on the node that runs the machine, or ran it last. What the machine itself prints is its console, in Virtual machines.</p>}

      {said && lines.length > 0 && (
        <div className={'lg-box' + (asking ? ' old' : '')} aria-busy={asking} ref={box} onScroll={scrolled} tabIndex={0} role="log" aria-label={`What ${what} said on ${said.node}`}>
          {lines.map((l, i) => (
            <div key={i} className={'lg-line ' + (l.level || 'none')}>
              <time>{stamp(l.at)}</time>
              <span className="lg-level">{l.level ? l.level.toUpperCase() : ''}</span>
              <span className="lg-text">{l.text}</span>
            </div>
          ))}
        </div>
      )}
      {said && lines.length === 0 && <p className="st-empty">{level || find || period ? `Nothing ${what} said on ${said.node} matches what you chose.` : `${said.node} has nothing from ${what}.`}</p>}

      <p className="st-foot lg-foot">
        {source === 'vm'
          ? 'A monitor starts a new file each time its machine starts: what it said before the last start is not here.'
          : 'How far back this goes is what the node’s own journal keeps. A node that is off cannot be read.'}
        {' '}The times are the node’s, shown in this browser’s time zone.
      </p>
    </div>
  )
}

const CSS = `
.lg { display: flex; flex-direction: column; }
.lg .st-head .st-btn { flex: none; }
.lg-narrow { display: flex; align-items: center; gap: 14px; flex-wrap: wrap; margin: 0 0 12px; }
.lg-narrow label { display: inline-flex; align-items: center; gap: 7px; font-size: 12px; font-weight: 600; color: var(--dim); }
.lg-narrow select { font: inherit; font-size: 13px; font-weight: 400; height: 30px; max-width: 220px; padding: 0 9px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; }
.lg-narrow input { font: inherit; font-size: 13px; height: 30px; flex: 1 1 200px; min-width: 160px; max-width: 320px; padding: 0 9px; color: var(--text); background: var(--bg); border: 1px solid var(--line2); border-radius: 6px; }
.lg-narrow input::placeholder { color: var(--faint); }
.lg-narrow input:focus-visible, .lg-narrow select:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.lg-seg { display: flex; gap: 2px; padding: 3px; background: var(--panel); border: 1px solid var(--line); border-radius: 8px; }
.lg-seg button { font: inherit; font-size: 13px; height: 26px; padding: 0 12px; border-radius: 6px; background: none; border: 0; color: var(--dim); cursor: pointer; white-space: nowrap; }
.lg-seg button[aria-pressed="true"] { background: var(--nav-on); color: var(--nav-on-text); font-weight: 600; box-shadow: inset 0 0 0 1px var(--nav-on-line); }
.lg-seg button:focus-visible { outline: 2px solid var(--green); outline-offset: -2px; }
.lg-box { flex: 1 1 auto; min-height: 260px; max-height: calc(100vh - 235px); overflow: auto; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 8px 0;
  font-family: 'IBM Plex Mono', monospace; font-size: 12px; line-height: 1.55; }
.lg-box.old { opacity: .45; }
.lg-box:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.lg-line { display: grid; grid-template-columns: 152px 48px 1fr; column-gap: 10px; padding: 1px 14px; }
.lg-line:hover { background: color-mix(in srgb, var(--panel2) 60%, transparent); }
.lg-line time { color: var(--faint); white-space: nowrap; }
.lg-level { font-weight: 600; color: var(--dim); }
.lg-text { color: var(--text); overflow-wrap: anywhere; white-space: pre-wrap; }
.lg-line.warn .lg-level { color: var(--amber); }
.lg-line.error .lg-level, .lg-line.error .lg-text { color: var(--red); }
.lg-line.debug .lg-text, .lg-line.trace .lg-text { color: var(--dim); }
.lg-foot { margin-top: 12px !important; font-size: 12.5px; }
@media (max-width: 760px) { .lg .st-head { flex-wrap: wrap; } .lg-line { grid-template-columns: 1fr; padding: 3px 12px; } .lg-line time { font-size: 11px; } }
`
