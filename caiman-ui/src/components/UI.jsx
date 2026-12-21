// Colours are theme variables (index.html defines the night and light sets),
// so every view follows the theme without knowing which one is active.
export const C = {
  bg: 'var(--bg)', bg2: 'var(--panel)', bg3: 'var(--panel2)',
  brd: 'var(--line)', brd2: 'var(--line2)',
  txt: 'var(--text)', dim: 'var(--dim)', muted: 'var(--faint)',
  g: 'var(--green)', g2: 'var(--green2)',
  red: 'var(--red)', amb: 'var(--amber)', blu: 'var(--blue)', pur: 'var(--purple)',
}

// A translucent version of any colour, variable or literal.
export const alpha = (color, pct) => `color-mix(in srgb, ${color} ${pct}%, transparent)`

export function Card({ children, style = {} }) {
  return <div style={{ background: C.bg2, border: `1px solid ${C.brd}`, borderRadius: 10, padding: '14px', ...style }}>{children}</div>
}

export function Badge({ children, color = C.g, style = {} }) {
  return (
    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, height: 22, fontSize: 12, fontWeight: 600, padding: '0 9px', borderRadius: 11,
      background: alpha(color, 13), color, whiteSpace: 'nowrap', ...style }}>
      <span style={{ width: 6, height: 6, borderRadius: '50%', background: 'currentColor' }} />
      {children}
    </span>
  )
}

export function StatusDot({ status }) {
  const colors = { RUNNING: C.g, BOOTING: C.amb, STOPPED: C.dim, HEALTHY: C.g, WARN: C.amb, CRIT: C.red }
  const color = colors[status] || C.dim
  return <span style={{ width: 6, height: 6, borderRadius: '50%', background: color, display: 'inline-block', marginRight: 5, animation: (status === 'RUNNING' || status === 'HEALTHY') ? 'pulse 2s infinite' : 'none' }} />
}

export function Bar({ pct, color }) {
  const c = pct > 85 ? C.red : pct > 65 ? C.amb : color || C.g
  return (
    <div style={{ height: 2, background: C.brd, borderRadius: 1 }}>
      <div style={{ height: '100%', width: `${Math.min(pct, 100)}%`, background: c, borderRadius: 1, transition: 'width 0.8s ease' }} />
    </div>
  )
}

export function Btn({ children, onClick, primary, danger, small, disabled, style = {} }) {
  const bg = primary ? C.g2 : 'var(--panel)'
  const color = primary ? 'var(--on-green)' : danger ? C.red : C.txt
  const border = primary ? C.g2 : danger ? alpha(C.red, 45) : C.brd2
  return (
    <button onClick={onClick} disabled={disabled} style={{
      background: bg, color, border: `1px solid ${border}`, borderRadius: 6,
      height: small ? 28 : 34, padding: small ? '0 10px' : '0 14px',
      fontFamily: 'Inter, system-ui, sans-serif', fontSize: small ? 12 : 13, fontWeight: 600,
      cursor: disabled ? 'not-allowed' : 'pointer', opacity: disabled ? 0.5 : 1, whiteSpace: 'nowrap',
      ...style
    }}>{children}</button>
  )
}

export function SectionHeader({ title, action }) {
  return (
    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 12 }}>
      <div style={{ fontSize: 10, color: C.dim, letterSpacing: '0.12em', textTransform: 'uppercase' }}>{title}</div>
      {action}
    </div>
  )
}

export function MetricCard({ label, value, sub, color = C.g }) {
  return (
    <Card>
      <div style={{ fontFamily: 'Inter, system-ui, sans-serif', fontWeight: 800, fontSize: 28, color, lineHeight: 1, marginBottom: 4 }}>{value}</div>
      <div style={{ fontSize: 10, color: C.dim, letterSpacing: '0.08em', textTransform: 'uppercase' }}>{label}</div>
      {sub && <div style={{ fontSize: 10, color: C.muted, marginTop: 2 }}>{sub}</div>}
    </Card>
  )
}

export function Scroller({ children, style = {} }) {
  return <div style={{ height: '100%', overflowY: 'auto', padding: '22px 28px 32px', boxSizing: 'border-box', fontSize: 13, lineHeight: 1.45, ...style }}>{children}</div>
}

export function Table({ headers, rows, style = {} }) {
  return (
    <table style={{ width: '100%', borderCollapse: 'collapse', fontSize: 11, tableLayout: 'fixed', ...style }}>
      <thead>
        <tr>{headers.map((h, i) => <th key={i} style={{ padding: '8px 12px', textAlign: 'left', fontSize: 9, letterSpacing: '0.12em', textTransform: 'uppercase', color: C.dim, borderBottom: `1px solid ${C.brd}`, background: C.bg3, fontWeight: 400, width: h.width }}>{h.label}</th>)}</tr>
      </thead>
      <tbody>
        {rows.map((row, i) => (
          <tr key={i} style={{ borderBottom: `1px solid ${C.brd}` }}>
            {row.map((cell, j) => <td key={j} style={{ padding: '9px 12px', color: C.txt }}>{cell}</td>)}
          </tr>
        ))}
      </tbody>
    </table>
  )
}
