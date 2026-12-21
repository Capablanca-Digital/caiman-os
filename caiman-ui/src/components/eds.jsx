// Havana, Enterprise Design System: the pieces every page shares.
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
  more: <><circle cx="5" cy="10" r=".9" fill="currentColor"/><circle cx="10" cy="10" r=".9" fill="currentColor"/><circle cx="15" cy="10" r=".9" fill="currentColor"/></>,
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
        <p><b>{value}</b>{unit && <small>{unit}</small>}</p>
        {children}
      </div>
      {pct !== undefined && <div className="eds-metric-bar"><i style={{ width: `${Math.max(0, Math.min(100, pct))}%` }} /></div>}
      <p className="eds-metric-note">{note}</p>
    </section>
  )
}

export const EDS_CSS = `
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
`
