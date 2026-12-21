import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { isAdministrator } from '../components/clusters/ClusterStore.js'
import { storageCall } from './Storage.jsx'
import { groupsOf, setGroups, countOf, serviceOf, SHOWN, FIND } from './Firewall.jsx'

// A machine's groups in its detail: what filters what reaches it. Anyone
// reads them; only an administrator changes them, here or in Firewall.
// The look is the one of the list of disks, whose styles this uses.

export default function VmGroups({ vm }) {
  const { showToast, setView } = useApp()
  const admin = isAdministrator()
  const [data, setData] = useState(null)
  const [picking, setPicking] = useState(null)   // the names ticked, while changing
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [dropped, setDropped] = useState(null)

  const load = async (mine = () => true) => {
    // A node older than these rules, or in no cluster, has none to tell of.
    const d = await storageCall('GET', `/api/firewall?most=${SHOWN}`).catch(() => null)
    if (mine()) setData(d)
    // What its node dropped for it; a node older than that says nothing.
    const seen = d?.clustered && groupsOf(d, vm.id).length > 0
      ? await storageCall('GET', `/api/firewall/machines/${encodeURIComponent(vm.id)}/dropped`).catch(() => null)
      : null
    if (mine()) setDropped(seen)
  }
  useEffect(() => {
    let mine = true
    setData(null); setPicking(null); setError(''); setDropped(null)
    load(() => mine)
    return () => { mine = false }
  }, [vm.id])

  if (!data?.clustered) return null
  const all = data.groups || []
  const mine = groupsOf(data, vm.id)
  const total = all.filter(g => mine.includes(g.name)).reduce((n, g) => n + countOf(g), 0)
  const rules = all.filter(g => mine.includes(g.name)).flatMap(g => (g.rules || []).map(r => ({ ...r, group: g.name })))
  // The rules worked out for this machine, each as a sentence: what
  // reaches it, what it may open, and where its groups get it in.
  const others = (name) => (all.find(g => g.name === name)?.machines || []).filter(m => m.id !== vm.id)
  const end = (r) => {
    if (!r.fromText.startsWith('group ')) return { who: r.fromText === 'anywhere' ? 'anywhere' : r.fromText, small: r.fromText === 'anywhere' ? 'Any machine, and anything outside the cluster that reaches its network.' : '' }
    const name = r.fromText.slice(6), there = others(name)
    return { who: `the machines of ${name}`, small: there.length === 0 ? `${name} has no other machine yet.` : `Today: ${there.slice(0, 6).map(m => m.ip ? `${m.name} (${m.ip})` : m.name).join(', ')}${there.length > 6 ? ` and ${there.length - 6} more` : ''}.` }
  }
  const reaches = rules.filter(r => r.direction !== 'out')
  const opens = rules.filter(r => r.direction === 'out')
  const letIn = all.filter(g => !(mine.includes(g.name) && others(g.name).length === 0)).flatMap(g => (g.rules || []).filter(r => r.direction !== 'out' && r.fromText.startsWith('group ') && mine.includes(r.fromText.slice(6))).map(r => ({ ...r, group: g.name })))
  const see = (r) => { sessionStorage.setItem(FIND, `${r.group} ${r.fromText.startsWith('group ') ? r.fromText.slice(6) : r.fromText === 'anywhere' ? 'anywhere' : r.fromText} ${serviceOf(r)}`); setView('firewall') }
  const Line = ({ r, children, small }) => (
    <li><div className="vd-row"><div>
      <b>{children}</b><span>{serviceOf(r)}</span>
      <small>{small}{small ? ' ' : ''}{r.note ? `${r.note}. ` : ''}A rule of {r.group}.</small>
    </div><button className="vd-btn" onClick={() => see(r)} aria-label={`See the rule of ${r.group} in Firewall`}>See the rule</button></div></li>
  )
  const limited = all.some(g => mine.includes(g.name) && g.limitOut)
  const ago = (s) => s < 90 ? `${s} s ago` : `${Math.round(s / 60)} min ago`
  const sides = dropped?.filtered ? [['in', 'On its way in', 'from'], ['out', 'On its way out', 'to']].filter(([key]) => dropped[key]) : []
  const save = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      await setGroups(vm.id, picking)
      showToast(picking.length ? `${vm.name} is in ${picking.join(', ')}` : `${vm.name} is in no group`)
      setPicking(null); await load()
    } catch (err) { setError(err.message) }
    setBusy(false)
  }
  const tick = (name) => setPicking(p => p.includes(name) ? p.filter(n => n !== name) : [...p, name])
  const closes = picking && mine.length === 0 && picking.length > 0
  const leaves = picking && mine.length > 0 && picking.length === 0

  return (
    <section className="vd vg">
      <div className="vd-head">
        <h3>Firewall</h3>
        {admin && !picking && (all.length > 0
          ? <button className="vd-btn" onClick={() => { setPicking(mine); setError('') }}>Change its groups</button>
          : <button className="vd-btn" onClick={() => setView('firewall')}>Open Firewall</button>)}
      </div>
      {mine.length === 0 ? (
        <p className="vd-note">In no group: nothing filters what reaches it.</p>
      ) : (
        <ul>
          <li><div className="vd-row"><div><b>{mine.join(', ')}</b><span>{mine.length === 1 ? 'its group' : 'its groups'}</span>
            <small>It takes only what {mine.length === 1 ? 'this group lets' : 'these groups let'} in, and the answers to what it asks for. {limited ? `It opens only what ${mine.length === 1 ? 'its rules' : 'their rules'} let out.` : 'It opens anything.'}</small></div></div></li>
          <li className="vg-part"><div className="vd-row"><div><b>What reaches it</b>{reaches.length === 0 && <small>Nothing but the answers to what it asks for: no rule lets anything in.</small>}</div></div></li>
          {reaches.map(r => { const e = end(r); return <Line key={r.group + r.id} r={r} small={e.small}>From {e.who}</Line> })}
          <li className="vg-part"><div className="vd-row"><div><b>What it may open</b>
            {!limited && <small>Anything: none of its groups limits what goes out.{opens.length > 0 ? ` Its ${opens.length} rule${opens.length === 1 ? '' : 's'} for what goes out ${opens.length === 1 ? 'counts' : 'count'} for nothing until one does.` : ''}</small>}
            {limited && opens.length === 0 && <small>Nothing: its group limits what goes out and no rule lets anything out. It still answers what reaches it.</small>}
          </div></div></li>
          {limited && opens.map(r => { const e = end(r); return <Line key={r.group + r.id} r={r} small={e.small}>Towards {e.who}</Line> })}
          {letIn.length > 0 && <li className="vg-part"><div className="vd-row"><div><b>Where it is let in</b><small>Other machines that take something from it, for being in {mine.join(', ')}.{limited ? ' It also needs a rule to open it, above.' : ''}</small></div></div></li>}
          {letIn.map(r => { const there = others(r.group); return <Line key={'to' + r.group + r.id} r={r} small={there.length === 0 ? `${r.group} has no machine yet.` : `Today: ${there.slice(0, 6).map(m => m.ip ? `${m.name} (${m.ip})` : m.name).join(', ')}${there.length > 6 ? ` and ${there.length - 6} more` : ''}.`}>To the machines of {r.group}</Line> })}
          {sides.map(([key, title, word]) => (
            <li key={key}><div className="vd-row"><div>
              <b>{title}</b><span>{dropped[key].dropped == null ? 'Dropped frames not counted' : `${dropped[key].dropped.toLocaleString()} frame${dropped[key].dropped === 1 ? '' : 's'} dropped`}</span>
              {(dropped[key].last || []).length === 0
                ? <small>No attempt dropped in the last hour, or since the rules were last loaded on {dropped.node || 'its node'}.</small>
                : <small>The last ones: {dropped[key].last.slice(0, 8).map(a => `${word} ${a.address} ${String(a.protocol).toUpperCase()} ${a.port} (${a.packets} frame${a.packets === 1 ? '' : 's'}, ${ago(a.secondsAgo)})`).join('; ')}{dropped[key].last.length > 8 ? `; and ${dropped[key].last.length - 8} more, with caimanos firewall dropped ${vm.name}` : ''}.</small>}
            </div></div></li>
          ))}
          {total > rules.length && <li><div className="vd-row"><div><span>And {(total - rules.length).toLocaleString()} more rules. All of them are in Firewall.</span></div></div></li>}
        </ul>
      )}

      {picking && (
        <form className="vd-ask" onSubmit={save}>
          <fieldset className="vg-set" disabled={busy}>
            <legend>The groups of {vm.name}</legend>
            {all.map(g => (
              <label key={g.name} className="vg-tick">
                <input type="checkbox" checked={picking.includes(g.name)} onChange={() => tick(g.name)} />
                <span>{g.name}<small>{countOf(g) === 0 ? 'No rule' : `${countOf(g)} rule${countOf(g) === 1 ? '' : 's'}`}{g.description ? `. ${g.description}` : ''}</small></span>
              </label>
            ))}
          </fieldset>
          {closes && <p className="vg-warn">Nothing is filtered for it today. From now on it takes only what the rules of {picking.join(', ')} let in. Connections open now go on.</p>}
          {leaves && <p className="vg-warn">It will be in no group: nothing filters what reaches it from then on.</p>}
          {error && <p className="vd-error" role="alert">{error}</p>}
          <div>
            <button type="submit" className="vd-btn primary" disabled={busy || (picking.length === mine.length && picking.every(n => mine.includes(n)))}>{busy ? 'Saving' : 'Save'}</button>
            <button type="button" className="vd-btn" onClick={() => setPicking(null)} disabled={busy}>Cancel</button>
            <button type="button" className="vd-btn" onClick={() => setView('firewall')} disabled={busy}>Open Firewall</button>
          </div>
        </form>
      )}
      <style>{CSS}</style>
    </section>
  )
}

const CSS = `
.vg .vd-note { margin: 0; }
.vg li.vg-part b { font-size: 12px; letter-spacing: 0.06em; text-transform: uppercase; color: var(--dim); }
.vg .vd-row { align-items: center; }
.vg-set { border: 0; margin: 0; padding: 0; display: grid; gap: 8px; min-width: 0; }
.vg-set legend { padding: 0; margin-bottom: 8px; font-size: 13px; font-weight: 600; }
.vd-ask label.vg-tick { display: flex; align-items: flex-start; gap: 10px; cursor: pointer; }
.vd-ask label.vg-tick input { width: 16px; height: 16px; margin: 2px 0 0; flex: none; accent-color: var(--green); }
.vg-tick small { display: block; }
.vg-warn { color: var(--amber); font-weight: 500; }
form.vg .vd-ask, .vg form.vd-ask { margin-top: 8px; }
`
