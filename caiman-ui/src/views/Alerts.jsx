import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { draw, ICON, Card, EDS_CSS, fmtDate } from '../components/eds.jsx'
import { isAdministrator, mayOperate } from '../components/clusters/ClusterStore.js'

// What holds right now for a node, a machine or a store, and the rules
// that say so. The cluster judges; this page shows it, lets whoever is on
// watch say "I have it", and lets the administrator change the rules.

export const LEVEL = { error: ['var(--red)', 'Grave'], warn: ['var(--amber)', 'Warning'] }
const KIND_ICON = { node: ICON.nodes, vm: ICON.vm, store: ICON.store }
const KIND_WORD = { node: 'Node', vm: 'Machine', store: 'Store' }
const MEASURES = [['cpu', 'Processor'], ['memory', 'Memory'], ['silent', 'Not answering'], ['network', 'Not reached'], ['clock', 'Clock apart'], ['unsynced', 'Clock not kept (NTP)'], ['space', 'Space used']]
// A node answers or it does not, a network reaches it or it does not, its clock is kept or it is not: these have no mark.
const noMark = (m) => m === 'silent' || m === 'network' || m === 'unsynced'
const WATCHES = { cpu: ['nodes', 'vms', 'node', 'vm'], memory: ['nodes', 'node'], silent: ['nodes', 'node'], network: ['nodes', 'node'], clock: ['nodes', 'node'], unsynced: ['nodes', 'node'], space: ['stores', 'store'] }
const WATCH_WORD = { nodes: 'Every node', vms: 'Every machine', stores: 'Every store', node: 'One node', vm: 'One machine', store: 'One store' }
const TIMES = [[60, '1 min'], [120, '2 min'], [300, '5 min'], [600, '10 min'], [900, '15 min'], [1800, '30 min'], [3540, '59 min']]

// "for 12 min", "for 3 h", from a time in seconds since 1970.
export function lasting(since) {
  const secs = Math.max(0, Math.floor(Date.now() / 1000) - since)
  if (secs < 90) return 'just now'
  if (secs < 3600) return `for ${Math.round(secs / 60)} min`
  if (secs < 86400) return `for ${Math.floor(secs / 3600)} h ${Math.round((secs % 3600) / 60)} min`
  return `for ${Math.floor(secs / 86400)} d`
}
export const nowWord = (a) => a.measure === 'silent' ? 'Silent' : a.measure === 'network' ? 'Not reached' : a.measure === 'unsynced' ? 'Not kept' : a.measure === 'clock' ? `${Number(a.value).toFixed(1)} s` : String(a.measure).startsWith('backup') ? `${Number(a.value).toFixed(1)} days` : `${Number(a.value).toFixed(0)} %`

// The rules, asked again now and then: they change seldom.
export function useAlertRules() {
  const { isLive } = useApp()
  const [got, setGot] = useState({ rules: null, failed: null })
  const load = async () => {
    const answer = await clusterFetch('/api/alerts/rules')
    setGot(answer ? { rules: answer.rules || [], failed: null } : g => ({ ...g, failed: true }))
  }
  useEffect(() => {
    if (!isLive) return
    load()
    const timer = setInterval(load, 30000)
    return () => clearInterval(timer)
  }, [isLive])
  return { ...got, load }
}

// The marks to draw on a chart of what a node or a machine used: the
// rules that are on and are about it, by measure.
export function marksFor(rules, kind, names) {
  const mine = (rules || []).filter(r => r.enabled && (r.measure === 'cpu' || r.measure === 'memory') && (
    r.on === `${kind}s` || names.some(n => n && r.on === `${kind}:${n}`)))
  return mine.map(r => ({ measure: r.measure, above: r.above, level: r.level, says: `${r.level === 'error' ? 'Grave' : 'Warning'} above ${r.above} % for ${Math.round(r.forSecs / 60)} min` }))
}

// Beside a name in a list: it has an alert. Nothing when it has none.
export function AlertMark({ kind, subject, name }) {
  const { alerts, setView } = useApp()
  const mine = (alerts || []).filter(a => a.kind === kind && (a.subject === subject || (name && a.name === name)))
  if (!mine.length) return null
  const grave = mine.some(a => a.level === 'error')
  const said = mine.map(a => `${a.says}${a.seenBy ? ` (seen by ${a.seenBy})` : ''}`).join('; ')
  return (
    <button type="button" className={'al-mark' + (grave ? ' grave' : '') + (mine.every(a => a.seenBy) ? ' seen' : '')} title={`Alert: ${said}`}
      aria-label={`${mine.length === 1 ? 'An alert' : `${mine.length} alerts`}: ${said}. Open Alerts`} onClick={e => { e.stopPropagation(); setView('alerts') }}>
      {draw(ICON.alert, 14)}
    </button>
  )
}
export const MARK_CSS = `
.al-mark { display: inline-grid; place-items: center; width: 22px; height: 22px; flex: none; margin-left: 6px; vertical-align: middle; padding: 0; border: 0; border-radius: 5px; cursor: pointer;
  color: var(--amber); background: color-mix(in srgb, var(--amber) 16%, transparent); }
.al-mark.grave { color: var(--red); background: color-mix(in srgb, var(--red) 16%, transparent); }
.al-mark.seen { background: transparent; box-shadow: inset 0 0 0 1px currentColor; opacity: .8; }
.al-mark:hover { filter: brightness(1.15); }
.al-mark:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
`

function Veil({ busy, onClose, children }) {
  return <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>{children}</div>
}

function RuleForm({ rule, onDone, onClose }) {
  const editing = !!rule
  const { nodes, vms } = useApp()
  const [measure, setMeasure] = useState(rule?.measure || 'cpu')
  const [watch, setWatch] = useState(rule ? (rule.on.includes(':') ? rule.on.split(':')[0] : rule.on) : 'nodes')
  const [one, setOne] = useState(rule?.on.includes(':') ? rule.on.split(':')[1] : '')
  const [above, setAbove] = useState(rule && !noMark(rule.measure) ? String(rule.above) : '90')
  const [forSecs, setForSecs] = useState(rule?.forSecs || 600)
  const [level, setLevel] = useState(rule?.level || 'warn')
  const [stores, setStores] = useState([])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  useEffect(() => { clusterFetch('/api/stores').then(d => setStores(d?.stores || [])) }, [])
  const pick = (m) => { setMeasure(m); if (!WATCHES[m].includes(watch)) { setWatch(WATCHES[m][0]); setOne('') } if (m === 'silent' || m === 'clock') setForSecs(120); if (m === 'network') setForSecs(180); if (m === 'clock') setAbove('1') }
  const names = watch === 'node' ? nodes.map(n => String(n.name).replace(/^https?:\/\//, '').replace(/:\d+$/, '')) : watch === 'vm' ? vms.map(v => v.name) : watch === 'store' ? stores.map(s => s.name) : []
  const mark = Number(above)
  const wrongMark = measure.startsWith('backup') ? (Number.isInteger(mark) && mark >= 1 && mark <= 365 ? '' : 'A whole number of days from 1 to 365.') : measure === 'clock' ? (mark >= 0.1 && mark <= 3600 ? '' : 'Seconds, from 0.1 to 3600.') : !noMark(measure) && !(mark >= 1 && mark <= 99) ? 'A percentage from 1 to 99.' : ''
  const single = ['node', 'vm', 'store'].includes(watch)
  const ready = !wrongMark && (!single || one)
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    const body = { level }
    if (!noMark(measure)) body.above = mark
    if (measure !== 'space' && !measure.startsWith('backup')) body.forSecs = Number(forSecs)
    try {
      if (editing) { await call('PUT', `/api/alerts/rules/${encodeURIComponent(rule.id)}`, body); onDone(`The rule ${rule.id} is changed`) }
      else { const made = await call('POST', '/api/alerts/rules', { ...body, measure, on: single ? `${watch}:${one}` : watch }); onDone(`Added the rule: ${made?.says || made?.id}`) }
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="al-form">
        <h2 id="al-form">{editing ? `Change the rule ${rule.id}` : 'Add a rule'}</h2>
        {editing ? <p>It watches <b>{rule.says}</b>. What a rule watches is not changed: add another for that.</p> : (<>
          <div className="st-field"><span>Measure</span>
            <div className="st-seg al-measures" role="radiogroup" aria-label="Measure">
              {MEASURES.map(([key, word]) => <button type="button" key={key} role="radio" aria-checked={measure === key} className={measure === key ? 'on' : ''} disabled={busy} onClick={() => pick(key)}>{word}</button>)}
            </div>
            {measure === 'memory' && <small>Of nodes only: for a machine, what is measured is the memory the node handed it, and an idle machine already shows nearly all of it.</small>}
          </div>
          <div className="st-field"><span>On</span>
            <div className="st-seg" role="radiogroup" aria-label="On">
              {WATCHES[measure].map(key => <button type="button" key={key} role="radio" aria-checked={watch === key} className={watch === key ? 'on' : ''} disabled={busy} onClick={() => { setWatch(key); setOne('') }}>{WATCH_WORD[key]}</button>)}
            </div>
          </div>
          {single && (
            <label>{WATCH_WORD[watch].replace('One ', 'Which ')}
              <select value={one} onChange={e => setOne(e.target.value)} required>
                <option value="">Choose</option>
                {names.map(n => <option key={n} value={n}>{n}</option>)}
              </select>
            </label>
          )}
        </>)}
        <div className="al-two">
          {!noMark(measure) && (
            <label>{measure.startsWith('backup') ? 'More than, days without a backup' : measure === 'space' ? 'More than, % used' : measure === 'clock' ? 'More than, seconds from the leader\'s clock' : 'Above, %'}
              <input value={above} onChange={e => setAbove(e.target.value)} inputMode="decimal" required autoComplete="off" />
              {wrongMark && <small role="status">{wrongMark}</small>}
            </label>
          )}
          {measure !== 'space' && !measure.startsWith('backup') && (
            <label>For
              <select value={forSecs} onChange={e => setForSecs(e.target.value)}>
                {TIMES.map(([secs, word]) => <option key={secs} value={secs}>{word}</option>)}
                {!TIMES.some(([secs]) => secs === Number(forSecs)) && <option value={forSecs}>{Math.round(forSecs / 60)} min</option>}
              </select>
            </label>
          )}
        </div>
        <div className="st-field"><span>Level</span>
          <div className="st-seg" role="radiogroup" aria-label="Level">
            {[['warn', 'Warning'], ['error', 'Grave']].map(([key, word]) => <button type="button" key={key} role="radio" aria-checked={level === key} className={level === key ? 'on' : ''} disabled={busy} onClick={() => setLevel(key)}>{word}</button>)}
          </div>
        </div>
        <p>{measure.startsWith('backup') ? 'Only machines that a plan of backups covers are looked at. It is over when the machine has a backup again.' : measure === 'space' ? 'A store is judged as it is read: how full it is does not come in bursts.' : measure === 'clock' ? 'The leader reads the clock of every node each minute and compares it with its own. A machine takes its time from the node it starts on, and past 2 s apart no machine is moved while running.' : measure === 'unsynced' ? 'Each node says whether its system keeps its clock by the network (NTP). This is what sees every node being wrong together.' : measure === 'silent' ? 'The leader judges it. A node whose API was stopped on purpose raises nothing.' : measure === 'network' ? 'A network of the site does not reach a node when it hears none of the other nodes in it and they hear each other. The leader judges it. The Networks page says which network.' : 'The measure has to stay above the mark for the whole of that time, so a burst raises nothing.'}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !ready}>{busy ? 'Writing it' : editing ? 'Change the rule' : 'Add the rule'}</button>
        </div>
      </form>
    </Veil>
  )
}

function Remove({ rule, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async () => {
    setBusy(true); setError('')
    try { await call('DELETE', `/api/alerts/rules/${encodeURIComponent(rule.id)}`); onDone(`Removed the rule ${rule.id}`) }
    catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="al-rm">
        <h2 id="al-rm">Remove the rule {rule.id}?</h2>
        <p>It watches <b>{rule.says}</b>. The alerts it raised go with it within a minute, and nothing is noted for them.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Removing' : 'Remove'}</button>
        </div>
      </div>
    </Veil>
  )
}

export default function Alerts() {
  const { alerts, alertsSaid, showToast, refreshAlerts, setView } = useApp()
  const { rules, failed, load } = useAlertRules()
  const [asking, setAsking] = useState(null) // 'add', { edit } or { remove }
  const [busy, setBusy] = useState('')
  const admin = isAdministrator()
  const operator = mayOperate()
  const done = (said) => { setAsking(null); showToast(said); load() }

  const see = async (alert, seen) => {
    setBusy(alert.id)
    try { await call('POST', '/api/alerts/seen', { id: alert.id, seen }); showToast(seen ? `Marked as seen: ${alert.name}, ${alert.says}` : `No longer marked as seen: ${alert.name}`) }
    catch (err) { showToast(err.message) }
    await refreshAlerts(); setBusy('')
  }
  const switchRule = async (rule) => {
    setBusy(rule.id)
    try { await call('PUT', `/api/alerts/rules/${encodeURIComponent(rule.id)}`, { enabled: !rule.enabled }); showToast(rule.enabled ? `The rule ${rule.id} is off` : `The rule ${rule.id} is on`) }
    catch (err) { showToast(err.message) }
    await load(); setBusy('')
  }

  const list = alerts || []
  const waiting = list.filter(a => !a.seenBy)
  const grave = list.filter(a => a.level === 'error')
  const on = (rules || []).filter(r => r.enabled).length
  const open = (a) => setView(a.kind === 'vm' ? 'vms' : a.kind === 'store' ? 'storage' : 'nodes')

  return (
    <div className="st al">
      <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>

      <div className="eds-metrics">
        <Card name="Waiting" icon={ICON.alert} color={waiting.length ? (waiting.some(a => a.level === 'error') ? 'var(--red)' : 'var(--amber)') : 'var(--green)'} value={alerts ? waiting.length : '—'}
          note={!alerts ? 'Reading' : waiting.length ? 'Nobody has marked them as seen' : list.length ? 'Someone has each in hand' : 'Nothing needs anyone'} />
        <Card name="Grave" icon={ICON.alert} color={grave.length ? 'var(--red)' : 'var(--dim)'} value={alerts ? grave.length : '—'} note={grave.length ? grave.map(a => a.name).join(', ') : 'None'} />
        <Card name="Holding now" icon={ICON.pulse} color="var(--blue)" value={alerts ? list.length : '—'} note={list.length ? `${list.length - waiting.length} seen, ${waiting.length} waiting` : 'No alert holds'} />
        <Card name="Rules" icon={ICON.scale} color="var(--teal)" value={rules ? on : '—'} unit={rules ? `of ${rules.length}` : ''} note={rules ? (on === rules.length ? 'All switched on' : `${rules.length - on} switched off`) : 'Reading'} />
      </div>

      {alertsSaid?.unwritten > 0 && <p className="st-warn" role="status">This node holds changes it has not been able to write to the cluster’s record yet: another node may show something else.</p>}

      <section className="st-panel al-now" aria-label="Alerts that hold now">
        <div className="eds-band"><h2>Holding now</h2><span>{list.length ? 'The gravest first' : ''}</span></div>
        {alerts && list.length === 0 && (
          <p className="al-none">{draw(ICON.done, 18)}<span><b>No alert holds now.</b> {rules ? `${on} of ${rules.length} rules are watching.` : ''} An alert comes when a rule has held for its whole time, and goes by itself.</span></p>
        )}
        {list.length > 0 && (
          <table>
            <thead><tr><th>Level</th><th>On</th><th>What</th><th>Now</th><th>Since</th><th>Judged by</th><th>Seen</th><th><span className="st-sr">Actions</span></th></tr></thead>
            <tbody>
              {list.map(a => (
                <tr key={a.id} className={a.seenBy ? 'al-seen' : ''}>
                  <td><span className="eds-state" style={{ '--s': LEVEL[a.level]?.[0] }}>{LEVEL[a.level]?.[1] || a.level}</span></td>
                  <th scope="row"><span className="eds-name">{draw(KIND_ICON[a.kind] || ICON.alert)}<span><button type="button" className="al-go" onClick={() => open(a)}>{a.name}</button><small>{KIND_WORD[a.kind] || a.kind}</small></span></span></th>
                  <td>{a.says}<small><code>{a.rule}</code></small></td>
                  <td className="al-num">{nowWord(a)}</td>
                  <td>{fmtDate(new Date(a.since * 1000))}<small>{lasting(a.since)}</small></td>
                  <td>{a.node}</td>
                  <td>{a.seenBy ? <>{a.seenBy}<small>{a.seenAt ? fmtDate(new Date(a.seenAt * 1000)) : ''}</small></> : <span className="al-wait">Nobody yet</span>}</td>
                  <td className="st-acts">
                    {operator && (a.seenBy
                      ? <button className="st-btn" disabled={busy === a.id} onClick={() => see(a, false)}>Unmark</button>
                      : <button className="st-btn primary" disabled={busy === a.id} onClick={() => see(a, true)}>Mark as seen</button>)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        {list.length > 0 && <p className="al-foot">Marking an alert as seen says someone has it in hand. It stays here until what raised it is over.{operator ? '' : ' An operator or an administrator marks them.'}</p>}
      </section>

      <div className="st-sub al-sub">
        <p>A rule holds when its measure stays above its mark for its whole time. Each node judges itself and its machines; the leader judges who is silent, which nodes a network does not reach and how full the stores are.</p>
        {admin && rules && <button className="st-btn primary" onClick={() => setAsking('add')}>Add a rule</button>}
      </div>
      {failed && !rules && <p className="st-warn" role="alert">The node did not answer about its alert rules.</p>}
      {rules && (
        <section className="st-panel" aria-label="Rules">
          <div className="eds-band"><h2>Rules</h2><span>{on} of {rules.length} on</span></div>
          <table>
            <thead><tr><th>Rule</th><th>Mark</th><th>For</th><th>Level</th><th>State</th><th>Holding</th><th><span className="st-sr">Actions</span></th></tr></thead>
            <tbody>
              {rules.map(r => {
                const held = list.filter(a => a.rule === r.id).length
                return (
                  <tr key={r.id} className={r.enabled ? '' : 'us-off'}>
                    <th scope="row">{r.says}<small><code>{r.id}</code>{r.builtin ? ' · comes with Caimanos' : ''}</small></th>
                    <td className="al-num">{noMark(r.measure) ? '—' : String(r.measure).startsWith('backup') ? `${r.above} days` : r.measure === 'clock' ? `${r.above} s` : `${r.above} %`}</td>
                    <td style={{ whiteSpace: "nowrap" }}>{r.forSecs ? `${Math.round(r.forSecs / 60)} min` : '—'}</td>
                    <td><span className="eds-state" style={{ '--s': LEVEL[r.level]?.[0] }}>{LEVEL[r.level]?.[1] || r.level}</span></td>
                    <td><span className={'st-dot ' + (r.enabled ? 'ok' : 'none')} aria-hidden="true" />{r.enabled ? 'On' : 'Off'}</td>
                    <td className="al-num">{held || '—'}</td>
                    <td className="st-acts">
                      {admin && <>
                        <button className="st-btn" onClick={() => setAsking({ edit: r })}>Change</button>
                        <button className="st-btn" disabled={busy === r.id} onClick={() => switchRule(r)}>{r.enabled ? 'Switch off' : 'Switch on'}</button>
                        {!r.builtin && <button className="st-btn danger" onClick={() => setAsking({ remove: r })}>Remove</button>}
                      </>}
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </section>
      )}
      {rules && !admin && <p className="st-foot al-footnote">Rules are the administrator’s to change.</p>}

      {asking === 'add' && <RuleForm onDone={done} onClose={() => setAsking(null)} />}
      {asking?.edit && <RuleForm rule={asking.edit} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.remove && <Remove rule={asking.remove} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.al-measures button { flex: 1 1 auto; white-space: nowrap; padding: 0 8px; font-size: 12.5px; }
.al td small, .al th small { display: block; color: var(--dim); font-weight: 400; }
.al .st-panel { margin-bottom: 18px; }
.al-num { font-variant-numeric: tabular-nums; font-weight: 600; }
.al-seen td, .al-seen th { color: var(--dim); }
.al-wait { color: var(--amber); font-weight: 600; }
.al-go { font: inherit; font-weight: 600; color: var(--text); background: none; border: 0; padding: 0; cursor: pointer; text-align: left; }
.al-go:hover { color: var(--green); text-decoration: underline; }
.al-go:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; border-radius: 3px; }
.al-none { display: flex; align-items: flex-start; gap: 10px; padding: 18px 16px; color: var(--dim); max-width: 86ch; }
.al-none svg { color: var(--green); flex: none; margin-top: 1px; }
.al-none b { color: var(--text); font-weight: 600; }
.al-foot { padding: 10px 14px; border-top: 1px solid var(--line); color: var(--dim); font-size: 12.5px; }
.al-sub { margin-top: 6px; }
.al .al-none, .al .al-foot { margin: 0; }
.al .al-none { padding: 18px 16px; } .al .al-foot { padding: 10px 14px; }
.al-now td:nth-child(3) { min-width: 150px; }
.al td.al-num { white-space: nowrap; }
@media (max-width: 1200px) { .al-now th:nth-child(6), .al-now td:nth-child(6) { display: none; } .al .st-acts .st-btn { margin: 0 0 4px 6px; } }
.al .eds-band + table thead th { border-radius: 0; }
.al-two { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.al-two > label:only-child { grid-column: 1 / -1; }
.al-footnote { margin-top: -8px; }
`
