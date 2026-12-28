import { useEffect, useRef, useState } from 'react'
import { storageCall } from './Storage.jsx'
import { fmtTime } from '../components/eds.jsx'

// A node's own network in its detail: its cards, the bond and the bridge
// its machines go out through, as the node says them. And the three things
// Caimanos changes there: making the bridge, a second card under it, and
// the size of the frames. Each is shown whole before it is made, and each
// is undone by the node itself if it stops hearing the cluster.

const KIND = { card: 'Card', bond: 'Bond', bridge: 'Bridge', vlan: 'VLAN', other: 'Other' }
const MODE = { 'active-backup': 'one works, the other waits', '802.3ad': 'LACP', lacp: 'LACP' }
const speed = (mbps) => mbps >= 1000 ? `${mbps / 1000} Gb/s` : `${mbps} Mb/s`
const first = (text) => text ? text.charAt(0).toUpperCase() + text.slice(1) : text
const underWay = (change) => change && (change.state === 'applying' || change.state === 'waiting')

function stateOf(link) {
  if (!link.up) return ['Down', 'off']
  if (!link.carrier) return [link.kind === 'card' ? 'No cable' : 'No link', 'bad']
  return [link.speedMbps ? `Up, ${speed(link.speedMbps)}` : 'Up', 'good']
}

// `addr` is what the node is asked by, as everywhere on this page; `name` is
// what it is called in what the nodes say of their links.
export default function NodeNetwork({ name, addr, clustered, admin, gone }) {
  const at = `/api/nodes/${encodeURIComponent(clustered ? addr : 'here')}`
  const [said, setSaid] = useState(null)        // what the node says of its links
  const [change, setChange] = useState(null)    // the change under way, or the last one
  const [silent, setSilent] = useState(false)   // the node did not answer the last time
  const [asking, setAsking] = useState(null)    // { kind, card, mode, mtu }
  const [answer, setAnswer] = useState(null)    // the plan, or why not
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [now, setNow] = useState(Date.now())
  const changing = useRef(false)

  const load = async (mine = () => true) => {
    const all = await storageCall('GET', '/api/nodes/network').catch(() => null)
    const here = await storageCall('GET', `${at}/bridge`).then(a => ({ a })).catch(() => null)
    if (!mine()) return
    if (all?.nodes) setSaid(all.nodes.find(n => n.node === name) || (!clustered && all.nodes[0]) || { none: true })
    setSilent(!here)
    if (here) { setChange(here.a.change || null); changing.current = underWay(here.a.change) }
  }
  useEffect(() => {
    let mine = true
    setSaid(null); setChange(null); setAsking(null); setAnswer(null); setError('')
    load(() => mine)
    // Every two seconds while a change is under way, and unhurried otherwise.
    let count = 0
    const timer = setInterval(() => { count += 1; setNow(Date.now()); if (changing.current || count % 5 === 0) load(() => mine) }, 1000)
    return () => { mine = false; clearInterval(timer) }
  }, [at, name])

  // The plan for what is being asked, worked out by the node itself.
  useEffect(() => {
    if (!asking) { setAnswer(null); return }
    if (asking.kind === 'mtu' && !(Number(asking.mtu) >= 1500 && Number(asking.mtu) <= 9216)) { setAnswer({ refused: 'frames are of 1500 to 9216 bytes' }); return }
    let mine = true
    setAnswer(null)
    const q = new URLSearchParams()
    if (asking.card) q.set('card', asking.card)
    if (asking.kind === 'bond') q.set('mode', asking.mode)
    if (asking.kind === 'mtu') q.set('mtu', asking.mtu)
    const wait = setTimeout(() => {
      storageCall('GET', `${at}/${asking.kind}${q.size ? `?${q}` : ''}`)
        .then(a => { if (mine) setAnswer(a) })
        .catch(e => { if (mine) setAnswer({ refused: e.message }) })
    }, asking.kind === 'mtu' ? 400 : 0)
    return () => { mine = false; clearTimeout(wait) }
  }, [asking?.kind, asking?.card, asking?.mode, asking?.mtu, at])

  const make = async () => {
    setBusy(true); setError('')
    try {
      const body = { ...(asking.card ? { card: asking.card } : {}), ...(asking.kind === 'bond' ? { mode: asking.mode } : {}), ...(asking.kind === 'mtu' ? { mtu: Number(asking.mtu) } : {}) }
      await storageCall('POST', `${at}/${asking.kind}`, body)
      changing.current = true
      setAsking(null)
      await load()
    } catch (e) { setError(first(e.message)) }
    setBusy(false)
  }
  const decide = async (what) => {
    setBusy(true); setError('')
    try { await storageCall('POST', `${at}/bridge/${what}`); await load() }
    catch (e) { setError(first(e.message)) }
    setBusy(false)
  }

  const wiring = said?.wiring
  const links = wiring?.links || []
  const bridge = links.find(l => l.name === wiring?.bridge)
  const port = bridge && links.find(l => l.inside === bridge.name && (l.kind === 'card' || l.kind === 'bond'))
  const inBond = port?.kind === 'bond' ? links.filter(l => l.inside === port.name) : []
  const free = links.filter(l => l.kind === 'card' && !l.inside && !l.addresses?.length)
  const withAddress = links.filter(l => l.kind === 'card' && l.addresses?.length)
  const busyNow = underWay(change)
  const left = change?.until ? Math.max(0, Math.round((new Date(change.until).getTime() - now) / 1000)) : null

  let summary = null
  if (wiring && !bridge) summary = 'This node has no bridge: machines on it cannot have a card on a network of the site.'
  else if (bridge && port?.kind === 'bond') summary = `Machines go out through ${bridge.name}, over the bond ${port.name} of ${inBond.map(l => l.name).join(' and ') || 'no card'}${MODE[port.mode] ? ` (${MODE[port.mode]})` : ''}.`
  else if (bridge && port) summary = `Machines go out through ${bridge.name}, over the card ${port.name}. If that card or its cable fails, the node is cut off.`
  else if (bridge) summary = `Machines go out through ${bridge.name}, which has no card under it.`

  const cannot = gone ? 'The node is not answering' : busyNow ? 'A change is under way' : ''
  const open = (what) => { setError(''); setAsking(what) }
  const plan = answer?.plan

  return (
    <div className="nn">
      <style>{CSS}</style>
      <h3>Its network</h3>
      {said === null ? <p className="nd-small">Asking the node</p>
        : !wiring ? <p className="nd-small">This node has not said what its network is. It runs a version from before Caimanos showed it.</p>
        : (
          <>
            <p className="nd-small">{summary}{wiring.gateway ? ` Its way out is ${wiring.gateway}${wiring.gatewayThrough ? `, through ${wiring.gatewayThrough}` : ''}.` : ''}{said.saidAt && said.notResponding ? ` As it said at ${fmtTime(said.saidAt)}.` : ''}</p>
            <table className="nd-table nd-inner nn-links">
              <thead><tr><th>Link</th><th>What</th><th>State</th><th className="num">Frames</th><th>Inside</th><th>Address</th></tr></thead>
              <tbody>
                {links.map(l => {
                  const [word, tone] = stateOf(l)
                  return (
                    <tr key={l.name}>
                      <td><strong>{l.name}</strong></td>
                      <td>{KIND[l.kind] || l.kind}{l.kind === 'bond' && MODE[l.mode] ? `, ${MODE[l.mode]}` : ''}{l.kind === 'bridge' ? (l.vlans ? ', tells VLANs apart' : ', does not tell VLANs apart') : ''}</td>
                      <td><b className={`nn-state ${tone}`}>{word}</b></td>
                      <td className="num">{l.mtu}</td>
                      <td>{l.inside || <i>{'\u2014'}</i>}</td>
                      <td>{l.addresses?.length ? <span>{l.addresses.join(', ')}</span> : <i>{'\u2014'}</i>}</td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </>
        )}

      {change && (
        <div className={`nn-change ${change.state}`} role={busyNow ? 'status' : undefined}>
          {change.state === 'applying' && <p><b>Being made now:</b> {change.what}.</p>}
          {change.state === 'waiting' && (
            <p><b>Made: {change.what}.</b> {clustered
              ? <>Waiting for the node to hear the majority of the cluster over its network as it now is. If it does not, the node undoes it by itself{left != null ? <> in <b className="nn-left">{left} s</b></> : ''}.</>
              : <>This node is alone, so nobody can tell for it that it still answers. It undoes the change by itself{left != null ? <> in <b className="nn-left">{left} s</b></> : ''} unless you keep it.</>}</p>
          )}
          {change.state === 'kept' && <p><b>Last change kept</b> at {fmtTime(change.at)}: {change.what}. It is written for the next start.</p>}
          {change.state === 'back' && <p><b>Last change undone</b> at {fmtTime(change.at)}: {change.what}.{change.why ? ` ${first(change.why)}.` : ''} The node is as it was.</p>}
          {change.state === 'failed' && <p><b>Last change could not be made</b> at {fmtTime(change.at)}: {change.what}.{change.why ? ` ${first(change.why)}.` : ''}</p>}
          {busyNow && silent && <p className="nn-warn">The node is not answering now. If it stays so, it undoes the change by itself.</p>}
          {error && !asking && <p className="nn-error" role="alert">{error}</p>}
          {admin && change.state === 'waiting' && (
            <div className="nn-acts">
              {!clustered && <button type="button" className="nd-move nn-go" onClick={() => decide('keep')} disabled={busy}>Keep it</button>}
              <button type="button" className="nd-move" onClick={() => decide('back')} disabled={busy}>Undo it now</button>
            </div>
          )}
        </div>
      )}

      {admin && wiring && !asking && (
        <div className="nn-acts">
          {!bridge && <button type="button" className="nd-move" disabled={!!cannot} title={cannot || undefined} onClick={() => open({ kind: 'bridge', card: '' })}>Make the bridge</button>}
          {bridge && port?.kind === 'card' && (
            <button type="button" className="nd-move" disabled={!!cannot || !free.length} title={cannot || (!free.length ? 'It has no other card that is free' : undefined)}
              onClick={() => open({ kind: 'bond', card: free[0].name, mode: 'active-backup' })}>Add a second card</button>
          )}
          {bridge && <button type="button" className="nd-move" disabled={!!cannot} title={cannot || undefined} onClick={() => open({ kind: 'mtu', mtu: String(bridge.mtu === 9000 ? 1500 : 9000) })}>Change the size of the frames</button>}
          {bridge && port?.kind === 'card' && !free.length && !cannot && <span className="nn-why">A second card needs a card that is free: in no bridge and with no address.</span>}
        </div>
      )}

      {asking && (
        <div className="nn-ask">
          <h4>{asking.kind === 'bridge' ? 'Make the bridge' : asking.kind === 'bond' ? 'Add a second card' : 'Change the size of the frames'}</h4>
          {asking.kind === 'bridge' && withAddress.length > 1 && (
            <label>Card
              <select value={asking.card} onChange={e => setAsking(a => ({ ...a, card: e.target.value }))}>
                <option value="">The one with the node’s way out</option>
                {withAddress.map(l => <option key={l.name} value={l.name}>{l.name}</option>)}
              </select></label>
          )}
          {asking.kind === 'bond' && (
            <div className="nn-fields">
              <label>Card to add
                <select value={asking.card} onChange={e => setAsking(a => ({ ...a, card: e.target.value }))}>
                  {free.map(l => <option key={l.name} value={l.name}>{l.name}{l.carrier ? (l.speedMbps ? `, ${speed(l.speedMbps)}` : '') : ', no cable'}</option>)}
                </select></label>
              <label>How the two work
                <select value={asking.mode} onChange={e => setAsking(a => ({ ...a, mode: e.target.value }))}>
                  <option value="active-backup">One works, the other waits</option>
                  <option value="lacp">LACP (802.3ad)</option>
                </select>
                <small>{asking.mode === 'lacp' ? 'Both work at once. The switch must have the two ports set as one LACP group, or the node is cut off and the change undone.' : 'Asks nothing of the switch. If the card that works fails, the other takes over.'}</small></label>
            </div>
          )}
          {asking.kind === 'mtu' && (
            <label>Bytes in a frame
              <input inputMode="numeric" value={asking.mtu} onChange={e => setAsking(a => ({ ...a, mtu: e.target.value.replace(/\D/g, '') }))} autoFocus />
              <small>1500 is the usual. 9000 for big frames, when every switch on the way carries them. That the node still hears the cluster does not prove it: ask each network afterwards, in Networks.</small></label>
          )}

          {answer === null && <p className="nd-small">Asking the node for its plan</p>}
          {answer?.refused && <p className="nn-error" role="alert">Not from here: {answer.refused}. Nothing is touched.</p>}
          {plan && (
            <div className="nn-plan">
              <p><b>What the node will do:</b> {plan.what}.{plan.kind !== 'mtu' && plan.addresses?.length ? <> It keeps its address <span className="nn-m">{plan.addresses.join(', ')}</span>{plan.gateway ? <> and its way out <span className="nn-m">{plan.gateway}</span></> : null}.</> : null}</p>
              <p>{clustered
                ? `Then the node has ${plan.waitSecs} seconds to hear the majority of the cluster over the network as it is then. If it does, the change is kept by itself and written for the next start. If it does not, the node undoes it by itself.`
                : `This node is alone. The change is undone by itself after ${plan.waitSecs} seconds unless you say to keep it, and only then is it written for the next start.`}</p>
              <p className="nn-dim">The node’s network stops for a moment while it is made{plan.kind === 'bond' ? ' (about a second in our laboratory)' : plan.kind === 'bridge' ? ' (a fraction of a second in our laboratory)' : ''}. One node at a time, and only with every member answering.</p>
              <details><summary>The {plan.steps.length} orders, in order</summary><pre>{plan.steps.map(s => s[0] === 'sh' ? `wait until ${plan.card} has link` : s.join(' ')).join('\n')}</pre></details>
              <details><summary>What is written in {plan.file} once it is kept</summary><pre>{plan.written}</pre></details>
            </div>
          )}
          {error && <p className="nn-error" role="alert">{error}</p>}
          <div className="nn-acts">
            <button type="button" className="nd-move nn-go" onClick={make} disabled={busy || !plan}>{busy ? 'Asking the node' : 'Make it'}</button>
            <button type="button" className="nd-move" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </div>
      )}
    </div>
  )
}

const CSS = `
.nn-links td:nth-child(2) { color: var(--dim); }
.nn-state { font-weight: 600; }
.nn-state.good { color: var(--green); }
.nn-state.bad { color: var(--red); }
.nn-state.off { color: var(--faint); }
.nn-acts { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-top: 12px; }
.nn-acts .nd-move { margin-left: 0; }
.nn-go { background: var(--green) !important; border-color: var(--green) !important; color: #fff !important; }
.nn-why { color: var(--dim); font-size: 12.5px; }
.nn-change { margin-top: 12px; border: 1px solid var(--line); border-left: 3px solid var(--line2); border-radius: 8px; padding: 10px 14px; max-width: 92ch; }
.nn-change p { margin: 0; font-size: 13px; }
.nn-change p + p { margin-top: 6px; }
.nn-change.applying, .nn-change.waiting { border-left-color: var(--amber, #c98a00); background: color-mix(in srgb, var(--amber, #c98a00) 8%, transparent); }
.nn-change.kept { border-left-color: var(--green); }
.nn-change.back, .nn-change.failed { border-left-color: var(--red); }
.nn-left { font-variant-numeric: tabular-nums; }
.nn-warn, .nn-error { color: var(--red); font-weight: 500; font-size: 13px; }
.nn-ask { margin-top: 12px; border: 1px solid var(--line2); border-radius: 8px; padding: 14px 16px; max-width: 92ch; background: var(--panel2); }
.nn-ask h4 { font-size: 13.5px; font-weight: 700; margin: 0 0 10px; }
.nn-ask label { display: grid; gap: 4px; font-size: 12.5px; font-weight: 600; color: var(--dim); max-width: 44ch; }
.nn-ask select, .nn-ask input { font: inherit; font-size: 13px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; height: 30px; padding: 0 8px; }
.nn-ask small { font-weight: 400; color: var(--dim); font-size: 12.5px; }
.nn-fields { display: flex; flex-wrap: wrap; gap: 14px 24px; align-items: start; }
.nn-plan { margin-top: 12px; border-top: 1px solid var(--line); padding-top: 10px; }
.nn-plan p, .nn-ask > p { margin: 0 0 8px; font-size: 13px; }
.nn-dim { color: var(--dim); }
.nn-m { font-family: 'IBM Plex Mono', monospace; font-size: 12.5px; }
.nn-plan details { margin-top: 6px; }
.nn-plan summary { cursor: pointer; font-size: 13px; font-weight: 600; }
.nn-plan pre { margin: 8px 0 4px; padding: 10px 12px; background: var(--panel); border: 1px solid var(--line); border-radius: 6px; font-family: 'IBM Plex Mono', monospace; font-size: 12px; line-height: 1.55; overflow-x: auto; white-space: pre; }
`
