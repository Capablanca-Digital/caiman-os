import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { draw, ICON, Card, EDS_CSS, fmtDay, fmtDayLong, fmtTime } from '../components/eds.jsx'

// What the cluster did, and why, as the nodes wrote it down. Every node
// answers with the same list, so it can be read from any of them.

const TONE = { info: 'good', warn: 'wait', error: 'bad' }
const WORD = { info: 'Done', warn: 'Handled', error: 'Needs you' }

const sameDay = (a, b) => a.toDateString() === b.toDateString()

function dayOf(date) {
  const today = new Date()
  const yesterday = new Date(today.getTime() - 86400000)
  if (sameDay(date, today)) return 'Today'
  if (sameDay(date, yesterday)) return 'Yesterday'
  return fmtDayLong(date)
}

// Events of one machine, or of the whole cluster. Asked again every few
// seconds while the page is open.
export function useEvents(vmId, limit) {
  const { isLive } = useApp()
  const [state, setState] = useState({ events: null, unwritten: 0 })
  useEffect(() => {
    if (!isLive) return
    let stopped = false
    const ask = async () => {
      const query = [vmId && `vm=${encodeURIComponent(vmId)}`, limit && `limit=${limit}`].filter(Boolean).join('&')
      const answer = await clusterFetch(`/api/events${query ? `?${query}` : ''}`)
      if (!stopped && answer) setState({ events: answer.events || [], unwritten: answer.unwritten || 0 })
    }
    ask()
    const timer = setInterval(ask, 5000)
    return () => { stopped = true; clearInterval(timer) }
  }, [vmId, limit, isLive])
  return state
}

export function EventList({ events, withMachine, onMachine }) {
  let lastDay = null
  return (
    <ol className="ev-list">
      {events.map((e, i) => {
        const at = new Date(e.at)
        const day = dayOf(at)
        const head = day !== lastDay
        lastDay = day
        return (
          <li key={`${e.at}-${e.node}-${i}`} className={head ? 'first' : ''}>
            {head && <h2>{day}</h2>}
            <div className="ev-row">
              <time dateTime={e.at}>{fmtTime(at)}</time>
              <span className={`ev-pill ${TONE[e.level] || 'wait'}`}>{WORD[e.level] || e.level}</span>
              <p>
                {withMachine && e.vm && (
                  <button type="button" onClick={() => onMachine?.(e.vm)}>{e.vmName || e.vm}</button>
                )}
                {e.text}
                <small>{e.by ? `Asked by ${e.by}. ` : ''}Said by {e.node}</small>
              </p>
            </div>
          </li>
        )
      })}
    </ol>
  )
}

export default function Activity() {
  const { isLive, setView } = useApp()
  const [only, setOnly] = useState('all')
  const [day, setDay] = useState('')
  const [node, setNode] = useState('')
  const [machine, setMachine] = useState('')
  const [find, setFind] = useState('')
  const { events, unwritten } = useEvents(null, 500)

  // What can be chosen is what the events themselves name: the days they
  // fall on, the nodes that said them and the machines they are about.
  const all = events || []
  const dayKey = (e) => new Date(e.at).toDateString()
  const days = [...new Map(all.map(e => [dayKey(e), dayOf(new Date(e.at))])).entries()]
  const nodes = [...new Set(all.map(e => e.node).filter(Boolean))].sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
  // By name, not by ID: a machine deleted and made again under the same
  // name is one line here, and its events are read together.
  const nameOf = (e) => e.vmName || e.vm
  const machines = [...new Set(all.filter(e => e.vm).map(nameOf))].sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
  // A choice that the list no longer holds counts as no choice.
  const onDay = days.some(([k]) => k === day) ? day : ''
  const onNode = nodes.includes(node) ? node : ''
  const onMachine = machines.includes(machine) ? machine : ''
  // Typed words: every one of them has to be in the machine's name or in
  // what the event says, in any order and whatever the case.
  const words = find.toLowerCase().split(/\s+/).filter(Boolean)
  const has = (e) => { const t = `${e.vmName || ''} ${e.vm || ''} ${e.text || ''}`.toLowerCase(); return words.every(w => t.includes(w)) }
  const narrowed = !!(onDay || onNode || onMachine || words.length)

  const shown = all.filter(e => (only === 'all' || (only === 'attention' ? e.level !== 'info' : e.level === 'error'))
    && (!onDay || dayKey(e) === onDay) && (!onNode || e.node === onNode) && (!onMachine || (e.vm && nameOf(e) === onMachine)) && (!words.length || has(e)))
  const errors = (events || []).filter(e => e.level === 'error').length

  let summary
  if (!isLive) summary = 'No node connected.'
  else if (events === null) summary = 'Asking the node.'
  else if (events.length === 0) summary = 'Nothing has happened yet.'
  else summary = `The last ${events.length} events${errors ? `, ${errors} of them needing a person` : ''}.`

  return (
    <div className="ev">
      <style>{CSS}</style>
      <header className="ev-head">
        <div>
          <h1>Activity</h1>
          <p>{summary}</p>
        </div>
        <div className="ev-filter" role="group" aria-label="Which events to show">
          {[['all', 'Everything'], ['attention', 'Problems'], ['error', 'Needs you']].map(([id, label]) => (
            <button key={id} type="button" aria-pressed={only === id} onClick={() => setOnly(id)}>{label}</button>
          ))}
        </div>
      </header>

      {unwritten > 0 && (
        <p className="ev-warn" role="status">
          This node has {unwritten} {unwritten === 1 ? 'event' : 'events'} it could not write to the cluster yet.
          {' '}They are shown here and the other nodes will have them once there is a majority.
        </p>
      )}

      {events && events.length > 0 && (() => {
        const count = (level) => events.filter(e => e.level === level).length
        const machines = new Set(events.filter(e => e.vm).map(e => e.vm)).size
        return (
          <div className="eds-metrics">
            <Card name="Events" icon={ICON.pulse} color="var(--blue)" value={events.length} note={`since ${fmtDay(events[events.length - 1].at)}`} />
            <Card name="Done" icon={ICON.done} color="var(--green)" value={count('info')} pct={(count('info') / events.length) * 100} note="went as asked" />
            <Card name="Handled" icon={ICON.restart} color="var(--amber)" value={count('warn')} pct={(count('warn') / events.length) * 100} note="the cluster dealt with it" />
            <Card name="Needs you" icon={ICON.alert} color={errors ? 'var(--red)' : 'var(--dim)'} value={errors} pct={(errors / events.length) * 100} note={errors ? 'a person has to look' : `${machines} ${machines === 1 ? 'machine' : 'machines'} named`} />
          </div>
        )
      })()}

      {events && events.length > 0 && (
        <div className="ev-narrow" role="group" aria-label="Narrow the events">
          <input type="search" value={find} onChange={e => setFind(e.target.value)} placeholder="Search by machine or text" aria-label="Search the events by machine or text" spellCheck={false} />
          <label>Day
            <select value={onDay} onChange={e => setDay(e.target.value)}>
              <option value="">Any day</option>
              {days.map(([k, name]) => <option key={k} value={k}>{name}</option>)}
            </select>
          </label>
          <label>Node
            <select value={onNode} onChange={e => setNode(e.target.value)}>
              <option value="">Any node</option>
              {nodes.map(n => <option key={n} value={n}>{n}</option>)}
            </select>
          </label>
          <label>Machine
            <select value={onMachine} onChange={e => setMachine(e.target.value)}>
              <option value="">Any machine</option>
              {machines.map(name => <option key={name} value={name}>{name}</option>)}
            </select>
          </label>
          <span className="ev-count">{shown.length === events.length ? `${events.length} shown` : `${shown.length} of ${events.length} shown`}</span>
          {narrowed && <button type="button" className="ev-clear" onClick={() => { setDay(''); setNode(''); setMachine(''); setFind('') }}>Clear</button>}
        </div>
      )}

      {events && shown.length > 0 && (
        <div className="ev-panel">
          <EventList events={shown} withMachine onMachine={() => setView('vms')} />
        </div>
      )}
      {events && events.length > 0 && shown.length === 0 && <p className="ev-empty">{narrowed ? 'No event matches what you chose.' : 'No event of this kind.'}</p>}
      {events && events.length === 0 && (
        <p className="ev-empty">
          This page fills when a machine is moved, a node stops responding, or the cluster
          starts a machine again somewhere else. It keeps the last 500 events.
        </p>
      )}
    </div>
  )
}

export const EVENT_CSS = `
.ev-list { list-style: none; margin: 0; padding: 0; }
.ev-list h2 { margin: 0 0 4px; font-size: 11px; font-weight: 600; letter-spacing: 0.09em; text-transform: uppercase; color: var(--dim); padding: 9px 16px; background: var(--panel2); border-bottom: 1px solid var(--line); }
.ev-list li:first-child h2 { border-radius: 9px 9px 0 0; }
.ev-row:hover { background: color-mix(in srgb, var(--panel2) 55%, transparent); }
.ev-list li + li.first { border-top: 1px solid var(--line); margin-top: 4px; }
.ev-row { display: grid; grid-template-columns: 84px 92px 1fr; column-gap: 12px; align-items: baseline; padding: 8px 16px; }
.ev-row time { font-family: 'IBM Plex Mono', monospace; color: var(--dim); font-size: 12px; }
.ev-row p { margin: 0; overflow-wrap: anywhere; max-width: 78ch; }
.ev-row p button { font: inherit; font-weight: 700; color: var(--text); background: none; border: 0; padding: 0; margin-right: 8px; cursor: pointer; text-decoration: underline; text-decoration-color: var(--line2); text-underline-offset: 3px; }
.ev-row p button:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; border-radius: 2px; }
.ev-row small { display: block; color: var(--faint); font-size: 12px; }
.ev-pill { display: inline-flex; align-items: center; gap: 6px; height: 22px; font-size: 12px; font-weight: 600; padding: 0 8px; border-radius: 5px; border: 0; background: color-mix(in srgb, currentColor 13%, transparent); justify-self: start; white-space: nowrap; }
.ev-pill::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: currentColor; }
.ev-pill.good { color: var(--green); }
.ev-pill.wait { color: var(--amber, #c58a00); }
.ev-pill.bad { color: var(--red); }
@media (max-width: 720px) {
  .ev-row { grid-template-columns: 84px 1fr; row-gap: 2px; }
  .ev-row p { grid-column: 1 / -1; }
}
`

const CSS = `${EDS_CSS}
.ev { height: 100%; overflow-y: auto; padding: 22px 28px 32px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.ev h1, .ev-head p { margin: 0; }
.ev-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 16px; }
.ev-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.ev-head p { color: var(--dim); font-size: 13px; }
.ev-filter { display: flex; gap: 2px; padding: 3px; background: var(--panel); border: 1px solid var(--line); border-radius: 8px; }
.ev-filter button { font: inherit; font-size: 13px; height: 30px; padding: 0 12px; border-radius: 6px; background: none; border: 0; color: var(--dim); cursor: pointer; }
.ev-filter button[aria-pressed="true"] { background: var(--nav-on); color: var(--nav-on-text); font-weight: 600; box-shadow: inset 0 0 0 1px var(--nav-on-line); }
.ev-filter button:focus-visible { outline: 2px solid var(--green); outline-offset: -2px; }
.ev-narrow { display: flex; align-items: center; gap: 14px; flex-wrap: wrap; margin: 0 0 12px; }
.ev-narrow label { display: inline-flex; align-items: center; gap: 7px; font-size: 12px; font-weight: 600; color: var(--dim); }
.ev-narrow select { font: inherit; font-size: 13px; font-weight: 400; height: 30px; max-width: 220px; padding: 0 9px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; }
.ev-narrow input { font: inherit; font-size: 13px; height: 30px; flex: 0 1 240px; min-width: 150px; padding: 0 9px; color: var(--text); background: var(--bg); border: 1px solid var(--line2); border-radius: 6px; }
.ev-narrow input::placeholder { color: var(--faint); }
.ev-narrow input:focus-visible, .ev-narrow select:focus-visible, .ev-clear:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.ev-count { margin-left: auto; font-family: 'IBM Plex Mono', monospace; font-size: 12px; color: var(--dim); }
.ev-clear { font: inherit; font-size: 12.5px; color: var(--green); background: none; border: 0; padding: 2px 4px; cursor: pointer; text-decoration: underline; text-underline-offset: 2px; }
.ev-warn { border-radius: 8px; padding: 12px 16px; margin: 0 0 14px; max-width: 76ch;
  border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }
.ev-panel { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding-bottom: 6px; }
.ev .eds-metrics { grid-template-columns: repeat(4, minmax(0, 1fr)); }
@media (max-width: 900px) { .ev .eds-metrics { grid-template-columns: 1fr 1fr; } }
.ev-empty { color: var(--dim); max-width: 60ch; margin: 0; }
@media (max-width: 720px) { .ev { padding: 16px; } .ev-head { flex-direction: column; gap: 8px; } }
${EVENT_CSS}
`
