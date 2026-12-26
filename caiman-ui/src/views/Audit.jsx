import { useEffect, useRef, useState } from 'react'
import { useApp } from '../store.jsx'
import { getActiveCluster, isAdministrator, ROLE_WORD } from '../components/clusters/ClusterStore.js'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { draw, ICON, Card, EDS_CSS, fmtDay, fmtTime } from '../components/eds.jsx'

// Who asked for what, and how it ended. The events tell what happened;
// this is the other account, written where every request comes in: each
// change, each sign-in, each refusal. Each node keeps what was asked of
// it, and any node puts them together.

const PERIODS = [['1h', 'The last hour'], ['24h', 'The last 24 hours'], ['7d', 'The last 7 days'], ['30d', 'The last 30 days'], ['', 'All that is kept']]
const TONE = { done: 'ok', refused: 'some', failed: 'none' }
const ENDED = { done: 'Done', refused: 'Refused', failed: 'Failed' }
// The door someone came in by, in words.
export function doorOf(via) {
  if (!via) return null
  if (via === 'local') return 'Administrator password'
  if (via === 'node') return 'Root on the node'
  if (via === 'user') return 'Own password'
  if (via === 'token') return 'Program token'
  if (via === 'link') return 'A linked cluster'
  if (via === 'anonymous') return 'Open to look'
  if (via.startsWith('source:')) return `Directory ${via.slice(7)}`
  return via
}
// What was asked, in words where there are words for it. Everything else
// is shown as it was asked: the method and the path.
export function askedOf(e) {
  const signedIn = e.path === '/auth/token'
  if (signedIn) return { words: e.outcome === 'done' ? 'Signed in' : 'Tried to sign in' }
  if (e.path === '/auth/bootstrap') return { words: e.outcome === 'done' ? 'Was given the administrator’s session at the node’s own door' : 'Asked for a session at the node’s own door' }
  if (e.path?.endsWith('/console/ws')) return { words: e.outcome === 'done' ? 'Opened the console of' : 'Asked for the console of', about: e.about || e.path.split('/')[3] }
  return { method: e.method, path: e.path, about: e.about }
}

const csvCell = (v) => {
  let t = v === null || v === undefined ? '' : String(v)
  // What begins like a formula is kept from being read as one.
  if (/^[=+\-@]/.test(t)) t = `'${t}`
  return /[",\n\r]/.test(t) ? `"${t.replace(/"/g, '""')}"` : t
}
const FIELDS = ['at', 'node', 'who', 'role', 'via', 'from', 'method', 'path', 'about', 'status', 'outcome', 'why']
export const asCsv = (rows) => [FIELDS.join(','), ...rows.map(r => FIELDS.map(f => csvCell(r[f])).join(','))].join('\n') + '\n'

function save(name, text, type) {
  const url = URL.createObjectURL(new Blob([text], { type }))
  const a = document.createElement('a')
  a.href = url; a.download = name; document.body.appendChild(a); a.click(); a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export default function Audit() {
  const { isLive, showToast } = useApp()
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)
  const [said, setSaid] = useState(null)
  const [failed, setFailed] = useState(null)
  const [period, setPeriod] = useState('24h')
  const [who, setWho] = useState('')
  const [ended, setEnded] = useState('')
  const [node, setNode] = useState('')
  const [find, setFind] = useState('')
  const [typed, setTyped] = useState('')
  const [checked, setChecked] = useState(null)
  const [checking, setChecking] = useState(false)
  const [writing, setWriting] = useState(false)
  // Everyone seen so far, so that choosing one does not empty the list of names.
  const names = useRef(new Set())

  // What is typed is asked for when the typing stops.
  useEffect(() => { const t = setTimeout(() => setFind(typed.trim()), 350); return () => clearTimeout(t) }, [typed])

  const query = (limit) => [`limit=${limit}`, period && `since=${period}`, who && `who=${encodeURIComponent(who)}`, ended && `outcome=${ended}`, find && `find=${encodeURIComponent(find)}`].filter(Boolean).join('&')

  useEffect(() => {
    if (!admin || !isLive) return
    let stopped = false
    const ask = async () => {
      try {
        const answer = await call('GET', `/api/audit?${query(500)}`)
        if (stopped) return
        for (const e of answer?.entries || []) if (e.who) names.current.add(e.who)
        setSaid(answer); setFailed(null)
      } catch (err) { if (!stopped) setFailed(err) }
    }
    ask()
    const timer = setInterval(ask, 10000)
    return () => { stopped = true; clearInterval(timer) }
  }, [admin, isLive, period, who, ended, find, cluster?.token])

  const verify = async () => {
    setChecking(true)
    try { setChecked(await call('GET', '/api/audit/verify')) }
    catch (err) { showToast(err.message) }
    setChecking(false)
  }
  const write = async (format) => {
    setWriting(true)
    try {
      const answer = await call('GET', `/api/audit?${query(100000)}`)
      const rows = [...(answer?.entries || [])].reverse().map(({ prev, ...rest }) => rest)
      const stamp = new Date().toISOString().slice(0, 10)
      if (format === 'csv') save(`caimanos-audit-${stamp}.csv`, asCsv(rows), 'text/csv')
      else save(`caimanos-audit-${stamp}.json`, JSON.stringify(rows, null, 2) + '\n', 'application/json')
      const missing = answer?.missing || []
      showToast(missing.length ? `Wrote ${rows.length} entries. NOT WHOLE: ${missing.join(', ')} did not answer` : `Wrote ${rows.length} entries`)
    } catch (err) { showToast(err.message) }
    setWriting(false)
  }

  if (!admin) {
    return (
      <div className="st au">
        <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>
        <header className="st-head"><div><h1>Audit</h1><p>Who asked for what, and how it ended.</p></div></header>
        <p className="st-empty">Only an administrator reads the audit: it says who did what, and from where. Your account is {ROLE_WORD[decodeRole(cluster)] || 'Read-only'}.</p>
      </div>
    )
  }

  const all = said?.entries || []
  const nodes = said?.nodes || []
  const missing = said?.missing || []
  const onNode = nodes.includes(node) ? node : ''
  const shown = onNode ? all.filter(e => e.node === onNode) : all
  const count = (o) => all.filter(e => e.outcome === o).length
  const people = new Set(all.map(e => e.who).filter(Boolean)).size
  const narrowed = !!(who || ended || find || onNode)
  const whos = [...names.current].sort((a, b) => a.localeCompare(b))

  let summary
  if (!isLive) summary = 'No node connected.'
  else if (failed) summary = 'The node did not answer about the audit.'
  else if (said === null) summary = 'Asking the nodes.'
  else summary = `What was asked of ${nodes.length} ${nodes.length === 1 ? 'node' : 'nodes'}. Each keeps its own for ${said.keptDays || 365} days.`

  let lastDay = null
  return (
    <div className="st au">
      <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>
      <header className="st-head">
        <div>
          <h1>Audit</h1>
          <p>{summary}</p>
        </div>
        <button className="st-btn" disabled={checking || !said} onClick={verify}>{checking ? 'Verifying…' : 'Verify'}</button>
        <button className="st-btn" disabled={writing || !said} onClick={() => write('csv')}>Write out CSV</button>
        <button className="st-btn" disabled={writing || !said} onClick={() => write('json')}>Write out JSON</button>
      </header>

      {failed && (failed.status === 404
        ? <p className="st-warn" role="status">This node keeps no audit: its software is older than it, or it runs in demonstration mode.</p>
        : <p className="st-warn" role="alert">The node did not answer about the audit: {failed.message}</p>)}
      {missing.length > 0 && (
        <p className="st-warn" role="status">
          <b>{missing.join(', ')} {missing.length === 1 ? 'is' : 'are'} not answering.</b> What was asked of {missing.length === 1 ? 'it' : 'them'} is not in this list until {missing.length === 1 ? 'it is' : 'they are'} back.
        </p>
      )}

      {checked && (
        <section className={'au-check ' + (checked.holds ? 'ok' : 'bad')} aria-label="What verifying found">
          <header>
            <h2>{checked.holds ? 'The audit holds on every node' : 'The audit does not hold on every node'}</h2>
            <button className="st-btn" onClick={() => setChecked(null)}>Close</button>
          </header>
          <ul>
            {(checked.nodes || []).map(n => (
              <li key={n.node}>
                <span className={'st-dot ' + (n.broken ? 'none' : 'ok')} aria-hidden="true" /><b>{n.node}</b>
                {n.broken
                  ? <span>Breaks in <code>{n.broken.file}</code>, line {n.broken.line}: {n.broken.why}.</span>
                  : <span>{n.lines} {n.lines === 1 ? 'line' : 'lines'} in {n.files} {n.files === 1 ? 'file' : 'files'}, each following the one before{n.first ? `, from ${fmtDay(n.first)}` : ''}.{n.lines > 0 && !n.fromTheStart ? ' Older months were removed, as they are when their time is up.' : ''}</span>}
              </li>
            ))}
            {(checked.missing || []).map(n => <li key={n}><span className="st-dot some" aria-hidden="true" /><b>{n}</b><span>Not answering: its audit was not walked.</span></li>)}
          </ul>
          <p>Every line carries the fingerprint of the line before it. This shows a line that was changed, or lines taken out of the middle. It does not show lines taken off the end, nor whole files removed.</p>
        </section>
      )}

      {said && (
        <div className="eds-metrics">
          <Card name="Entries" icon={ICON.pulse} color="var(--blue)" value={all.length} note={all.length >= 500 ? 'the newest 500 of what was asked for' : `${people} ${people === 1 ? 'name' : 'names'} in them`} />
          <Card name="Done" icon={ICON.done} color="var(--green)" value={count('done')} pct={all.length ? (count('done') / all.length) * 100 : 0} note="changes and sign-ins that went through" />
          <Card name="Refused" icon={ICON.lock} color={count('refused') ? 'var(--amber)' : 'var(--dim)'} value={count('refused')} pct={all.length ? (count('refused') / all.length) * 100 : 0} note="nobody known, or not theirs to ask" />
          <Card name="Failed" icon={ICON.alert} color={count('failed') ? 'var(--red)' : 'var(--dim)'} value={count('failed')} pct={all.length ? (count('failed') / all.length) * 100 : 0} note="let in, and did not end well" />
        </div>
      )}

      <div className="au-narrow" role="group" aria-label="Narrow the audit">
        <input type="search" value={typed} onChange={e => setTyped(e.target.value)} placeholder="Search name, path, address, reason" aria-label="Search the audit" spellCheck={false} />
        <label>When
          <select value={period} onChange={e => setPeriod(e.target.value)}>{PERIODS.map(([v, name]) => <option key={v} value={v}>{name}</option>)}</select>
        </label>
        <label>Who
          <select value={who} onChange={e => setWho(e.target.value)}>
            <option value="">Anyone</option>
            {whos.map(n => <option key={n} value={n}>{n}</option>)}
          </select>
        </label>
        <label>Ended
          <select value={ended} onChange={e => setEnded(e.target.value)}>
            <option value="">Any way</option>
            <option value="done">Done</option>
            <option value="refused">Refused</option>
            <option value="failed">Failed</option>
          </select>
        </label>
        <label>Node
          <select value={onNode} onChange={e => setNode(e.target.value)}>
            <option value="">Any node</option>
            {nodes.map(n => <option key={n} value={n}>{n}</option>)}
          </select>
        </label>
        <span className="au-count">{shown.length} shown</span>
        {narrowed && <button type="button" className="au-clear" onClick={() => { setWho(''); setEnded(''); setNode(''); setTyped(''); setFind('') }}>Clear</button>}
      </div>

      {said && shown.length > 0 && (
        <div className="st-panel">
          <table>
            <thead><tr><th>When</th><th>Who</th><th>Came in by</th><th>From</th><th>Asked of</th><th>What was asked</th><th>Ended</th></tr></thead>
            <tbody>
              {shown.map((e, i) => {
                const at = new Date(e.at)
                const day = fmtDay(at)
                const head = day !== lastDay
                lastDay = day
                const asked = askedOf(e)
                return (
                  <tr key={`${e.at}-${e.node}-${i}`} className={'au-' + e.outcome}>
                    <td className="au-when"><time dateTime={e.at}>{head && <b>{day}</b>}{fmtTime(at)}</time></td>
                    <th scope="row">{e.who
                      ? <span className="eds-name">{draw(e.who.startsWith('token:') ? ICON.link : ICON.user)}<span>{e.who}{e.role && <small>{ROLE_WORD[e.role] || e.role}</small>}</span></span>
                      : <span className="st-dim">Nobody known</span>}</th>
                    <td>{doorOf(e.via) || <span className="st-dim">—</span>}</td>
                    <td><code>{e.from || 'the node itself'}</code></td>
                    <td>{e.node}</td>
                    <td className="au-what">
                      {asked.words
                        ? <span>{asked.words}{asked.about && <> <b>{asked.about}</b></>}</span>
                        : <span><code className="au-method">{asked.method}</code> <code>{asked.path}</code>{asked.about && <> <b>{asked.about}</b></>}</span>}
                      {e.why && <small>{e.why}</small>}
                    </td>
                    <td className="au-ended"><span className={'st-dot ' + (TONE[e.outcome] || 'some')} aria-hidden="true" />{ENDED[e.outcome] || e.outcome}<small className="au-status">{e.status}</small></td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}
      {said && shown.length === 0 && <p className="st-empty">{narrowed ? 'Nothing in the audit matches what you chose.' : period ? 'Nothing was asked in that time: no change, no sign-in, no refusal.' : 'The audit is empty. It fills with every change, every sign-in and every refusal.'}</p>}

      <p className="st-foot au-foot">
        Noted: every request that changes something, however it ended; every sign-in and every wrong password; everything refused for the role, a read too; every console of a machine that was opened.
        What a request carried is never kept: no password, no secret, no passphrase. A request that only reads, and is let, is not noted.
      </p>
    </div>
  )
}

function decodeRole(cluster) {
  try { return JSON.parse(atob((cluster?.token || '').replace(/^caim_/, '').split('.')[1])).role } catch { return 'viewer' }
}

const CSS = `
.au .st-head .st-btn { flex: none; }
.au-narrow { display: flex; align-items: center; gap: 14px; flex-wrap: wrap; margin: 0 0 12px; }
.au-narrow label { display: inline-flex; align-items: center; gap: 7px; font-size: 12px; font-weight: 600; color: var(--dim); }
.au-narrow select { font: inherit; font-size: 13px; font-weight: 400; height: 30px; max-width: 200px; padding: 0 9px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; }
.au-narrow input { font: inherit; font-size: 13px; height: 30px; flex: 0 1 300px; min-width: 170px; padding: 0 9px; color: var(--text); background: var(--bg); border: 1px solid var(--line2); border-radius: 6px; }
.au-narrow input::placeholder { color: var(--faint); }
.au-narrow input:focus-visible, .au-narrow select:focus-visible, .au-clear:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.au-count { margin-left: auto; font-family: 'IBM Plex Mono', monospace; font-size: 12px; color: var(--dim); }
.au-clear { font: inherit; font-size: 12.5px; color: var(--green); background: none; border: 0; padding: 2px 4px; cursor: pointer; text-decoration: underline; text-underline-offset: 2px; }
.au .st-panel { overflow: auto; max-height: calc(100vh - 150px); }
.au .st-panel thead th { position: sticky; top: 0; z-index: 1; background: var(--panel2); }
.au tbody td, .au tbody th { vertical-align: top; }
.au-when time { display: grid; font-family: 'IBM Plex Mono', monospace; font-size: 12px; color: var(--dim); white-space: nowrap; }
.au-when b { font-family: Inter, system-ui, sans-serif; font-weight: 600; color: var(--text); }
.au tbody th[scope=row] small { display: block; font-weight: 400; color: var(--dim); }
.au-what { min-width: 260px; max-width: 520px; overflow-wrap: anywhere; }
.au-what small { display: block; color: var(--dim); margin-top: 2px; }
.au-method { font-weight: 600; color: var(--dim); }
.au tr.au-refused .au-what small { color: var(--amber); }
.au tr.au-failed .au-what small { color: var(--red); }
.au-ended { white-space: nowrap; }
.au-status { display: block; margin-left: 15px !important; margin-left: 6px; font-family: 'IBM Plex Mono', monospace; font-size: 11.5px; color: var(--faint); }
.au-check { border: 1px solid var(--line); border-left: 3px solid var(--green); border-radius: 10px; background: var(--panel); padding: 14px 18px; margin-bottom: 16px; }
.au-check.bad { border-left-color: var(--red); }
.au-check header { display: flex; align-items: center; gap: 12px; margin-bottom: 8px; }
.au-check h2 { font-size: 15px; font-weight: 700; margin-right: auto !important; }
.au-check ul { list-style: none; margin: 0 0 8px; padding: 0; display: grid; gap: 5px; }
.au-check li { display: grid; grid-template-columns: 14px 7em 1fr; gap: 6px; align-items: baseline; }
.au-check li .st-dot { margin: 0; align-self: center; }
.au-check > p { color: var(--dim); font-size: 12.5px; max-width: 100ch; }
.au-foot { margin-top: 14px !important; font-size: 12.5px; }
@media (max-width: 900px) { .au .st-head { flex-wrap: wrap; } .au-check li { grid-template-columns: 14px 1fr; } .au-check li > span:last-child { grid-column: 2; } }
`
