// What a node, a machine or the whole cluster used over the last hour,
// day, week or thirty days, as the nodes kept it. The line is the average
// of each stretch and the band above it reaches the peak. A stretch with
// no reading is left empty: nothing is drawn across it.
import { useEffect, useState } from 'react'
import { ComposedChart, Area, Line, XAxis, YAxis, Tooltip, CartesianGrid, ResponsiveContainer, ReferenceLine } from 'recharts'
import { clusterFetch } from '../store.jsx'

export const RANGES = [['hour', '1 h', 'the last hour'], ['day', '1 d', 'the last day'], ['week', '7 d', 'the last 7 days'], ['month', '30 d', 'the last 30 days']]

const two = n => String(n).padStart(2, '0')
const MONTH = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
const DAY = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat']
const clock = d => `${two(d.getHours())}:${two(d.getMinutes())}`
// What the axis says under a point, by how far back the chart goes.
function tick(range, secs) {
  const d = new Date(secs * 1000)
  if (range === 'hour' || range === 'day') return clock(d)
  if (range === 'week') return `${DAY[d.getDay()]} ${two(d.getHours())}h`
  return `${d.getDate()} ${MONTH[d.getMonth()]}`
}
const whole = secs => { const d = new Date(secs * 1000); return `${d.getDate()} ${MONTH[d.getMonth()]}, ${clock(d)}` }
const gib = mib => (mib / 1024).toFixed(mib < 10240 ? 1 : 0)
const span = secs => secs < 120 ? `${secs} seconds` : secs < 3600 ? `${secs / 60} minutes` : secs === 3600 ? 'hour' : `${secs / 3600} hours`

// The answer of the API as what the chart draws: both figures as a share
// of the whole, so that one axis serves them. For the cluster, a point
// that not every node had a reading for would draw a fall that did not
// happen, so it is left out and counted.
export function shaped(answer) {
  const total = answer?.memTotalMib || 0
  const all = answer?.kind === 'cluster' ? (answer.nodes?.length || 0) : 0
  let partial = 0
  const pct = mib => total ? Math.min(100, (mib / total) * 100) : null
  const points = (answer?.points || []).map(p => {
    const read = p[1] !== null && p[1] !== undefined
    if (read && all && p[5] < all) partial += 1
    if (!read || (all && p[5] < all)) return { t: p[0] }
    return { t: p[0], cpu: p[1], cpuTo: [p[1], Math.min(100, p[2])], mem: pct(p[3]), memTo: [pct(p[3]), pct(p[4])], memMib: p[3], memMibMax: p[4], cpuMax: p[2] }
  })
  return { points, partial, read: points.filter(p => p.cpu !== undefined).length }
}

function Said({ active, payload, step }) {
  const p = active && payload?.[0]?.payload
  if (!p) return null
  return (
    <div className="uc-tip">
      <b>{whole(p.t)}</b>
      {p.cpu === undefined ? <span>No reading</span> : (
        <>
          <span><i style={{ background: 'var(--blue)' }} />CPU <em>{p.cpu.toFixed(1)}%</em> <small>peak {p.cpuMax.toFixed(1)}%</small></span>
          <span><i style={{ background: 'var(--purple)' }} />Memory <em>{gib(p.memMib)} GiB</em> <small>peak {gib(p.memMibMax)} GiB</small></span>
        </>
      )}
      <small>over {step === 3600 ? 'an hour' : span(step)}</small>
    </div>
  )
}

export function RangePicker({ value, onChange, label }) {
  return (
    <div className="uc-range" role="group" aria-label={label || 'How far back'}>
      {RANGES.map(([key, short, long]) => (
        <button key={key} type="button" aria-pressed={value === key} title={long} onClick={() => onChange(key)}>{short}</button>
      ))}
    </div>
  )
}

// `path` is /api/usage/cluster, /api/usage/nodes/NAME or /api/usage/vms/ID.
export function useUsage(path, range) {
  const [got, setGot] = useState({ path: null, answer: null, failed: false })
  useEffect(() => {
    if (!path) return
    let stopped = false
    const ask = async () => {
      const answer = await clusterFetch(`${path}?range=${range}`)
      if (!stopped) setGot({ path: `${path}?${range}`, answer, failed: !answer })
    }
    ask()
    const timer = setInterval(ask, range === 'hour' ? 20000 : 60000)
    return () => { stopped = true; clearInterval(timer) }
  }, [path, range])
  // An answer for another range or another node is not this one's.
  return got.path === `${path}?${range}` ? got : { path: null, answer: null, failed: false }
}

export default function UsageChart({ answer, failed, range, what = 'It', none, marks = [] }) {
  if (!answer) return <p className="uc-none">{failed ? (none || `${what} did not answer, and what was used is kept on the node itself: the chart comes back when it does.`) : 'Reading.'}</p>
  const { points, partial, read } = shaped(answer)
  const missing = answer.missing || []
  const from = points[0]?.t, to = points[points.length - 1]?.t
  // Marks on round hours and days of the reader's own clock.
  const every = { hour: 600, day: 4 * 3600, week: 86400, month: 5 * 86400 }[range] || 600
  const shift = new Date(to * 1000).getTimezoneOffset() * 60
  const ticks = []
  for (let t = Math.ceil((from - shift) / every) * every + shift; t <= to; t += every) ticks.push(t)
  return (
    <div className="uc">
      {missing.length > 0 && (
        <p className="uc-warn" role="status"><b>{missing.join(', ')}</b> {missing.length === 1 ? 'is' : 'are'} not answering. What {missing.length === 1 ? 'it' : 'they'} used is kept on {missing.length === 1 ? 'its' : 'their'} own disk and is not in this chart.</p>
      )}
      {read === 0 ? <p className="uc-none">No reading in {RANGES.find(r => r[0] === range)?.[2]}.</p> : (
        <div className="uc-plot">
          <ResponsiveContainer width="100%" height="100%">
            <ComposedChart data={points} margin={{ top: 8, right: 10, bottom: 0, left: -10 }}>
              <CartesianGrid stroke="var(--line)" vertical={false} />
              <XAxis dataKey="t" type="number" scale="time" domain={[from, to]} ticks={ticks} tickFormatter={t => tick(range, t)}
                tick={{ fill: 'var(--dim)', fontSize: 12 }} tickLine={false} axisLine={{ stroke: 'var(--line)' }} />
              <YAxis domain={[0, 100]} ticks={[0, 25, 50, 75, 100]} tick={{ fill: 'var(--dim)', fontSize: 12 }} tickLine={false} axisLine={false} unit="%" />
              <Tooltip content={<Said step={answer.stepSecs} />} cursor={{ stroke: 'var(--line2)' }} isAnimationActive={false} />
              {marks.map((m, i) => (
                <ReferenceLine key={i} y={m.above} stroke={m.measure === 'memory' ? 'var(--purple)' : 'var(--blue)'} strokeDasharray={m.level === 'error' ? '2 3' : '6 4'} strokeOpacity={0.75} ifOverflow="extendDomain" />
              ))}
              <Area dataKey="memTo" stroke="none" fill="var(--purple)" fillOpacity={0.16} isAnimationActive={false} activeDot={false} connectNulls={false} />
              <Area dataKey="cpuTo" stroke="none" fill="var(--blue)" fillOpacity={0.18} isAnimationActive={false} activeDot={false} connectNulls={false} />
              <Line dataKey="mem" stroke="var(--purple)" strokeWidth={2} dot={false} isAnimationActive={false} connectNulls={false} activeDot={{ r: 4, stroke: 'var(--panel)', strokeWidth: 2 }} />
              <Line dataKey="cpu" stroke="var(--blue)" strokeWidth={2} dot={false} isAnimationActive={false} connectNulls={false} activeDot={{ r: 4, stroke: 'var(--panel)', strokeWidth: 2 }} />
            </ComposedChart>
          </ResponsiveContainer>
        </div>
      )}
      <p className="uc-key">
        <span><i style={{ background: 'var(--blue)' }} />CPU</span>
        <span><i style={{ background: 'var(--purple)' }} />Memory{answer.memTotalMib ? ` of ${(answer.memTotalMib / 1024).toFixed(1)} GiB` : ''}</span>
        {marks.length > 0 && <span className="uc-how" title={marks.map(m => `${m.measure === 'memory' ? 'Memory' : 'CPU'}: ${m.says}`).join('\n')}><i className="mark" />alert at {[...new Set(marks.map(m => `${m.above} %`))].join(', ')}</span>}
        <span className="uc-how"><i className="avg" />average<i className="peak" />up to the peak</span>
        <small>A point every {span(answer.stepSecs)}{read < points.length ? `. Gaps had no reading` : ''}{partial > 0 ? `; ${partial} left out because not every node had one` : ''}.{answer.kind === 'vm' && answer.nodes?.length > 1 ? ` It ran on ${answer.nodes.join(', ')}.` : ''}</small>
      </p>
    </div>
  )
}

export const USAGE_CSS = `
.uc { display: flex; flex-direction: column; flex: 1; min-width: 0; }
.uc-plot { flex: 1; min-height: 196px; }
.uc-none { color: var(--dim); font-size: 13px; max-width: 60ch; }
.uc p.uc-warn { font-size: 12.5px; color: var(--text); background: var(--tint-amber, transparent); border: 1px solid var(--amber); border-radius: 4px; padding: 6px 10px; margin: 0 0 10px; }
.uc-key { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 16px; font-size: 12px; color: var(--dim); margin: 10px 0 0; }
.uc-key span { display: inline-flex; align-items: center; gap: 6px; color: var(--text); }
.uc-key i { width: 10px; height: 10px; border-radius: 2px; display: inline-block; }
.uc-key .uc-how { color: var(--dim); gap: 6px; }
.uc-key i.avg { height: 2px; width: 14px; background: var(--dim); border-radius: 0; }
.uc-key i.mark { height: 0; width: 16px; background: none; border-top: 2px dashed var(--dim); border-radius: 0; }
.uc-key i.peak { width: 14px; height: 10px; background: var(--dim); opacity: .3; margin-left: 8px; }
.uc-key small { font-size: 12px; color: var(--faint); margin-left: auto; }
.uc-tip { background: var(--panel2); border: 1px solid var(--line2); border-radius: 6px; padding: 8px 10px; font-size: 12.5px; color: var(--text); display: grid; gap: 3px; box-shadow: 0 6px 18px rgb(0 0 0 / .25); }
.uc-tip b { font-weight: 600; }
.uc-tip span { display: flex; align-items: center; gap: 6px; }
.uc-tip i { width: 8px; height: 8px; border-radius: 2px; }
.uc-tip em { font-style: normal; font-weight: 600; font-variant-numeric: tabular-nums; }
.uc-tip small { color: var(--dim); font-size: 12px; }
.uc-range { display: inline-flex; margin-left: auto; border: 1px solid var(--line2); border-radius: 4px; overflow: hidden; }
.uc-range button { font: inherit; font-size: 12px; font-weight: 500; padding: 3px 9px; background: transparent; color: var(--dim); border: 0; border-left: 1px solid var(--line2); cursor: pointer; }
.uc-range button:first-child { border-left: 0; }
.uc-range button:hover { color: var(--text); background: var(--panel2); }
.uc-range button[aria-pressed="true"] { background: var(--green); color: var(--on-mark, #04130c); }
.uc-range button:focus-visible { outline: 2px solid var(--blue); outline-offset: -2px; }
`
