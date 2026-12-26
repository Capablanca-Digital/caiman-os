// Havana, Enterprise Design System: the pieces every page shares.
import { useState } from 'react'
import { AreaChart, Area, YAxis, ResponsiveContainer } from 'recharts'

// The small drawings the pages use, one line weight for all.
export const draw = (d, size = 16) => <svg viewBox="0 0 20 20" width={size} height={size} fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{d}</svg>
export const ICON = {
  vm: <><rect x="2" y="3.5" width="16" height="10.5" rx="1.5"/><path d="M7 17h6M10 14v3"/></>,
  cpu: <><rect x="5" y="5" width="10" height="10" rx="1.5"/><path d="M8 2v3M12 2v3M8 15v3M12 15v3M2 8h3M2 12h3M15 8h3M15 12h3"/></>,
  mem: <><rect x="2" y="6" width="16" height="8" rx="1.5"/><path d="M6 9v2M10 9v2M14 9v2"/></>,
  nodes: <><rect x="3" y="3" width="14" height="6" rx="1.5"/><rect x="3" y="11" width="14" height="6" rx="1.5"/><path d="M6 6h.01M6 14h.01"/></>,
  power: <><path d="M10 3v7"/><path d="M5.8 6a6 6 0 1 0 8.4 0"/></>,
  restart: <><path d="M16 10a6 6 0 1 1-2-4.5"/><path d="M16.5 3v3.5H13"/></>,
  play: <path d="M7 4.5v11l9-5.500z"/>,
  move: <><path d="M3 10h13"/><path d="M12 6l4 4-4 4"/></>,
  term: <><rect x="2" y="4" width="16" height="12" rx="1.5"/><path d="M6 8.5 8.5 10.5 6 12.500M11 12.500h3"/></>,
  open: <><rect x="3" y="4" width="14" height="12" rx="1.5"/><path d="M12 4v12"/></>,
  copy: <><rect x="7" y="7" width="9" height="9" rx="1.5"/><path d="M4 13V5.500A1.5 1.5 0 0 1 5.5 4H13"/></>,
  done: <path d="M4.5 10.5 8.5 14.5 15.5 6"/>,
  disk: <><rect x="3" y="4" width="14" height="5" rx="1.5"/><rect x="3" y="11" width="14" height="5" rx="1.5"/><path d="M6 6.5h.01M6 13.5h.01"/></>,
  store: <><ellipse cx="10" cy="5.5" rx="6.5" ry="2.5"/><path d="M3.5 5.5v9c0 1.4 2.9 2.5 6.5 2.5s6.5-1.1 6.5-2.5v-9"/><path d="M3.5 10c0 1.4 2.9 2.5 6.5 2.5s6.5-1.1 6.5-2.5"/></>,
  net: <><circle cx="10" cy="4.5" r="2"/><circle cx="4.5" cy="15" r="2"/><circle cx="15.5" cy="15" r="2"/><path d="M10 6.5v4M10 10.5l-5 2.7M10 10.5l5 2.7"/></>,
  shield: <><path d="M10 2.5 16 5v4.5c0 3.7-2.4 6.6-6 8-3.6-1.4-6-4.3-6-8V5z"/><path d="M7.5 10 9.4 12 12.8 8"/></>,
  group: <><rect x="2.5" y="2.5" width="9" height="9" rx="1.5"/><rect x="8.5" y="8.5" width="9" height="9" rx="1.5"/></>,
  scale: <><path d="M10 3v14M5 17h10M3.5 6h13"/><path d="M5 6 2.8 11a2.4 2.4 0 0 0 4.4 0zM15 6l-2.2 5a2.4 2.4 0 0 0 4.4 0z"/></>,
  swap: <><path d="M3 7h13M12.5 3.5 16 7l-3.5 3.5"/><path d="M17 13H4M7.5 9.5 4 13l3.5 3.5"/></>,
  link: <><path d="M8.5 11.5a3.2 3.2 0 0 0 4.5 0l3-3a3.2 3.2 0 0 0-4.5-4.500l-1 1"/><path d="M11.5 8.500a3.2 3.2 0 0 0-4.5 0l-3 3a3.2 3.2 0 0 0 4.5 4.500l1-1"/></>,
  pulse: <path d="M2 10h3.500l2-5 3.5 10 2.5-5H18"/>,
  alert: <><path d="M10 3 2.5 16h15z"/><path d="M10 8v4M10 14h.01"/></>,
  user: <><circle cx="10" cy="7" r="3"/><path d="M4 17c.6-3 3-4.5 6-4.500s5.4 1.5 6 4.5"/></>,
  lock: <><rect x="4.5" y="9" width="11" height="8" rx="1.5"/><path d="M7 9V6.5a3 3 0 0 1 6 0V9M10 12.3v1.6"/></>,
  more: <><circle cx="5" cy="10" r=".9" fill="currentColor"/><circle cx="10" cy="10" r=".9" fill="currentColor"/><circle cx="15" cy="10" r=".9" fill="currentColor"/></>,
}

// One way of writing a date and an hour, whatever language the browser is in.
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
const MONTHS_LONG = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December']
const WEEKDAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']
const two = (n) => String(n).padStart(2, '0')
const dateOf = (d) => {
  const t = d instanceof Date ? d : d ? new Date(d) : null
  return !t || Number.isNaN(t.getTime()) ? null : t
}
// 21 Dec 2026, 21:26
export const fmtDate = (d, none = '—') => {
  const t = dateOf(d)
  return t ? `${t.getDate()} ${MONTHS[t.getMonth()]} ${t.getFullYear()}, ${two(t.getHours())}:${two(t.getMinutes())}` : none
}
// 21 Dec 2026
export const fmtDay = (d, none = '—') => {
  const t = dateOf(d)
  return t ? `${t.getDate()} ${MONTHS[t.getMonth()]} ${t.getFullYear()}` : none
}
// Monday 21 December
export const fmtDayLong = (d, none = '—') => {
  const t = dateOf(d)
  return t ? `${WEEKDAYS[t.getDay()]} ${t.getDate()} ${MONTHS_LONG[t.getMonth()]}` : none
}
// 21:26:05
export const fmtTime = (d, none = '—') => {
  const t = dateOf(d)
  return t ? `${two(t.getHours())}:${two(t.getMinutes())}:${two(t.getSeconds())}` : none
}

// A table that can be put in order by a column. `by` says, for each column
// that can, what of a row is compared. The choice is kept in this browser
// under `key`. `th` draws a heading; `rows` gives a list in the order chosen.
export function copyText(text) {
  if (navigator.clipboard?.writeText) return navigator.clipboard.writeText(text).catch(() => {})
  // Without https the browser offers no clipboard: the old way still works.
  const t = document.createElement('textarea'); t.value = text; t.style.position = 'fixed'; t.style.opacity = '0'
  document.body.appendChild(t); t.select(); try { document.execCommand('copy') } catch {} t.remove()
}

// A small button that copies a name too long to type: an ID, an IQN, a WWID.
export function Copy({ text, what }) {
  const [done, setDone] = useState(false)
  return (
    <button type="button" className="eds-copy" title={done ? 'Copied' : `Copy the ${what}`} aria-label={`Copy the ${what}`}
      onClick={(e) => { e.stopPropagation(); copyText(text); setDone(true); setTimeout(() => setDone(false), 1500) }}>{draw(done ? ICON.done : ICON.copy, 14)}</button>
  )
}

export function useSort(key, by, first) {
  const name = `caiman_sort_${key}`
  const [sort, setSort] = useState(() => {
    try { const s = JSON.parse(localStorage.getItem(name)); if (s && by[s.by]) return s } catch { /* nothing kept */ }
    return { by: first, down: false }
  })
  const pick = (id) => setSort(s => {
    const next = { by: id, down: s.by === id ? !s.down : false }
    try { localStorage.setItem(name, JSON.stringify(next)) } catch { /* not kept */ }
    return next
  })
  const of = by[sort.by] || by[first]
  const rows = (list) => [...list].sort((a, b) => {
    const x = of(a), y = of(b)
    const none = (v) => v === null || v === undefined || v === ''
    if (none(x) || none(y)) return none(x) === none(y) ? 0 : none(x) ? 1 : -1
    const d = typeof x === 'number' && typeof y === 'number' ? x - y : String(x).localeCompare(String(y), undefined, { numeric: true })
    return sort.down ? -d : d
  })
  const th = (id, label, cls) => (
    <th key={id} className={`eds-sort${cls ? ` ${cls}` : ''}`} aria-sort={sort.by === id ? (sort.down ? 'descending' : 'ascending') : 'none'}>
      <button type="button" onClick={() => pick(id)} title={`Sort by ${String(label).toLowerCase()}`}>
        {label}
        <svg viewBox="0 0 10 12" width="8" height="10" aria-hidden="true" className={sort.by === id ? (sort.down ? 'down' : 'up') : ''}><path d="M5 1 8.5 5h-7z" className="a"/><path d="M5 11 1.5 7h7z" className="b"/></svg>
      </button>
    </th>
  )
  return { rows, th, sort }
}

// A trend as a filled line: what was read since this page was opened.
// Nothing is drawn until there are two readings.
export function Trend({ data, dataKey, color }) {
  const points = (data || []).filter(p => p[dataKey] !== null && p[dataKey] !== undefined)
  if (points.length < 2) return <div className="eds-trend" />
  return (
    <div className="eds-trend" aria-hidden="true">
      <ResponsiveContainer width="100%" height="100%">
        <AreaChart data={points} margin={{ top: 2, right: 0, bottom: 0, left: 0 }}>
          <YAxis hide domain={[0, 100]} />
          <Area type="monotone" dataKey={dataKey} stroke={color} strokeWidth={1.5} fill={color} fillOpacity={0.14} dot={false} isAnimationActive={false} />
        </AreaChart>
      </ResponsiveContainer>
    </div>
  )
}

// A share of a whole as a thin bar and its figure.
export function Bar({ pct, color, text }) {
  const p = Math.max(0, Math.min(100, Number(pct) || 0))
  return <span className="eds-bar"><i><b style={{ width: `${Math.max(p, 2)}%`, background: p >= 85 ? 'var(--red)' : p >= 60 ? 'var(--amber)' : color }} /></i><span>{text ?? `${Math.round(p)}%`}</span></span>
}

// A figure that matters, in a card: its name and drawing, the figure,
// its trend or share beside it, a line for how full, and a note.
export function Card({ name, icon, color, value, unit, note, pct, children }) {
  return (
    <section className="eds-metric" style={{ '--c': color }}>
      <h2>{name}<i aria-hidden="true">{draw(icon, 18)}</i></h2>
      <div className="eds-metric-row">
        <p><b className={typeof value === 'string' && Number.isNaN(Number(value)) ? 'word' : undefined}>{value}</b>{unit && <small>{unit}</small>}</p>
        {children}
      </div>
      {pct !== undefined && <div className="eds-metric-bar"><i style={{ width: `${Math.max(0, Math.min(100, pct))}%` }} /></div>}
      <p className="eds-metric-note">{note}</p>
    </section>
  )
}

export const EDS_CSS = `
.eds-copy { width: 24px; height: 24px; display: inline-grid; place-items: center; vertical-align: middle; color: var(--faint); background: transparent; border: 0; border-radius: 5px; cursor: pointer; }
.eds-copy:hover { color: var(--text); background: var(--panel2); }
.eds-copy:focus-visible { outline: 2px solid var(--green); outline-offset: -2px; }
.eds-metrics { display: grid; grid-template-columns: repeat(auto-fit, minmax(168px, 1fr)); gap: 12px; margin-bottom: 12px; }
.eds-metric { min-width: 0; background: var(--panel); border: 1px solid color-mix(in srgb, var(--c) 30%, var(--line)); border-radius: 10px; padding: 13px 15px 12px; display: flex; flex-direction: column; }
.eds-metric h2 { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 11px; font-weight: 600; letter-spacing: 0.09em; text-transform: uppercase; color: var(--dim); white-space: nowrap; }
.eds-metric h2 i { color: var(--c); display: grid; flex: none; }
.eds-metric-row { display: flex; align-items: flex-end; gap: 12px; margin-top: 6px; min-height: 36px; }
.eds-metric-row p { white-space: nowrap; line-height: 1; }
.eds-metric-row b { font-size: 30px; font-weight: 700; letter-spacing: -0.02em; font-variant-numeric: tabular-nums; }
.eds-metric-row small { font-size: 14px; font-weight: 600; color: var(--c); }
.eds-trend { flex: 1; min-width: 40px; height: 32px; }
.eds-metric-bar { height: 3px; border-radius: 2px; background: var(--line); margin-top: 10px; overflow: hidden; }
.eds-metric-bar i { display: block; height: 100%; border-radius: 2px; background: var(--c); }
.eds-split-bar { flex: 1; display: flex; gap: 3px; height: 4px; margin-bottom: 6px; }
.eds-split-bar i { height: 4px; border-radius: 2px; min-width: 6px; }
.eds-metric-note { margin-top: auto; padding-top: 9px; font-family: 'IBM Plex Mono', monospace; font-size: 11.5px; line-height: 1.4; color: var(--dim); }
.eds-per { margin-top: 10px; display: grid; gap: 7px; }
.eds-per > div { display: grid; grid-template-columns: minmax(52px, auto) minmax(0, 1fr); align-items: center; gap: 10px; }
.eds-per dt { font-family: 'IBM Plex Mono', monospace; font-size: 12px; color: var(--dim); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; max-width: 110px; }
.eds-per dd { display: flex; align-items: center; gap: 9px; }
.eds-per dd i { flex: 1; height: 4px; border-radius: 2px; background: var(--line); overflow: hidden; }
.eds-per dd b { display: block; height: 100%; border-radius: 2px; background: var(--c); }
.eds-per dd span { min-width: 14px; text-align: right; font-weight: 600; font-variant-numeric: tabular-nums; }
.eds-bar { display: inline-flex; align-items: center; gap: 8px; font-variant-numeric: tabular-nums; }
.eds-bar > i { width: 40px; height: 4px; border-radius: 2px; background: var(--line); overflow: hidden; flex: none; }
.eds-bar > i b { display: block; height: 100%; border-radius: 2px; }
.eds-bar > span { min-width: 30px; color: var(--text); }
th.eds-sort > button { display: inline-flex; align-items: center; gap: 5px; font: inherit; letter-spacing: inherit; text-transform: inherit; color: inherit; background: none; border: 0; border-radius: 3px; padding: 0; margin: 0; height: auto; cursor: pointer; white-space: nowrap; }
th.eds-sort > button:hover, th.eds-sort[aria-sort="ascending"] > button, th.eds-sort[aria-sort="descending"] > button { color: var(--text); }
th.eds-sort > button:focus-visible { outline: 2px solid var(--green); outline-offset: 3px; }
th.eds-sort svg path { fill: var(--line2); }
th.eds-sort svg.up .a, th.eds-sort svg.down .b { fill: var(--text); }
.eds-name { display: flex; align-items: flex-start; gap: 9px; min-width: 0; }
.eds-name > svg { color: var(--teal); flex: none; margin-top: 1px; }
.eds-name > span { min-width: 0; }
.eds-band { display: flex; align-items: center; gap: 10px; min-height: 40px; padding: 0 14px; border-bottom: 1px solid var(--line); background: var(--panel2); border-radius: 10px 10px 0 0; }
.eds-band h2 { font-size: 11px !important; font-weight: 600 !important; letter-spacing: 0.09em; text-transform: uppercase; color: var(--dim); margin: 0 auto 0 0 !important; white-space: nowrap; }
.eds-band span { color: var(--dim); font-size: 12px; font-variant-numeric: tabular-nums; }
.eds-state { display: inline-flex; align-items: center; gap: 6px; height: 22px; padding: 0 8px; border-radius: 5px; font-size: 12px; font-weight: 600; white-space: nowrap; color: var(--s, var(--dim)); background: color-mix(in srgb, var(--s, var(--dim)) 14%, transparent); }
.eds-state::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: currentColor; }
.eds-metric-row b.word { font-size: 24px; letter-spacing: -0.01em; }
`
