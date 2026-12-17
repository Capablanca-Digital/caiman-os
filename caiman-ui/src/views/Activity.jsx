import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'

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
  return date.toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long' })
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
              <time dateTime={e.at}>{at.toLocaleTimeString()}</time>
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
  const { events, unwritten } = useEvents(null, 500)

  const shown = (events || []).filter(e => only === 'all' || (only === 'attention' ? e.level !== 'info' : e.level === 'error'))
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

      {events && shown.length > 0 && (
        <div className="ev-panel">
          <EventList events={shown} withMachine onMachine={() => setView('vms')} />
        </div>
      )}
      {events && events.length > 0 && shown.length === 0 && <p className="ev-empty">No event of this kind.</p>}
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
.ev-list h2 { margin: 0; font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); padding: 14px 16px 6px; }
.ev-list li + li.first { border-top: 1px solid var(--line); }
.ev-row { display: grid; grid-template-columns: 84px 92px 1fr; column-gap: 12px; align-items: baseline; padding: 8px 16px; }
.ev-row time { font-variant-numeric: tabular-nums; color: var(--dim); font-size: 13px; }
.ev-row p { margin: 0; overflow-wrap: anywhere; max-width: 78ch; }
.ev-row p button { font: inherit; font-weight: 700; color: var(--text); background: none; border: 0; padding: 0; margin-right: 8px; cursor: pointer; text-decoration: underline; text-decoration-color: var(--line2); text-underline-offset: 3px; }
.ev-row p button:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; border-radius: 2px; }
.ev-row small { display: block; color: var(--faint); font-size: 12px; }
.ev-pill { display: inline-flex; align-items: center; gap: 6px; height: 22px; font-size: 12px; font-weight: 600; padding: 0 9px; border-radius: 11px; border: 0; background: color-mix(in srgb, currentColor 13%, transparent); justify-self: start; white-space: nowrap; }
.ev-pill::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: currentColor; }
.ev-pill.good { color: var(--green); }
.ev-pill.wait { color: var(--amber, #c58a00); }
.ev-pill.bad { color: var(--red); }
@media (max-width: 720px) {
  .ev-row { grid-template-columns: 84px 1fr; row-gap: 2px; }
  .ev-row p { grid-column: 1 / -1; }
}
`

const CSS = `
.ev { height: 100%; overflow-y: auto; padding: 22px 28px 32px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.ev h1, .ev-head p { margin: 0; }
.ev-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 16px; }
.ev-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.ev-head p { color: var(--dim); font-size: 13px; }
.ev-filter { display: flex; gap: 2px; padding: 3px; background: color-mix(in srgb, var(--line) 75%, var(--bg)); border-radius: 9px; }
.ev-filter button { font: inherit; font-size: 13px; height: 30px; padding: 0 12px; border-radius: 7px; background: none; border: 0; color: var(--dim); cursor: pointer; }
.ev-filter button[aria-pressed="true"] { background: var(--panel); color: var(--text); font-weight: 600; box-shadow: 0 1px 2px rgba(20,22,26,.08); }
.ev-filter button:focus-visible { outline: 2px solid var(--green); outline-offset: -2px; }
.ev-warn { border-radius: 12px; padding: 12px 16px; margin: 0 0 14px; max-width: 76ch;
  border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }
.ev-panel { background: var(--panel); border: 1px solid var(--line); border-radius: 12px; padding-bottom: 8px; }
.ev-empty { color: var(--dim); max-width: 60ch; margin: 0; }
@media (max-width: 720px) { .ev { padding: 16px; } .ev-head { flex-direction: column; gap: 8px; } }
${EVENT_CSS}
`
