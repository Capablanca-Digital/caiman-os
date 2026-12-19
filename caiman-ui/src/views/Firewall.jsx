import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { isAdministrator } from '../components/clusters/ClusterStore.js'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'

// Rules between machines. A group is a name for some machines and the
// rules that say what may reach them. A machine in no group is not
// filtered; one in a group takes only what the rules of its groups let
// in, and the answers to what it asked for. Only an administrator
// changes any of it; everyone else reads.

const NAME = /^[a-z0-9][a-z0-9-]{0,31}$/
const RANGE = /^(\d{1,3}\.){3}\d{1,3}(\/\d{1,2})?$/
const PORTS = /^\s*\d{1,5}(\s*-\s*\d{1,5})?(\s*,\s*\d{1,5}(\s*-\s*\d{1,5})?)*\s*$/
const PROTOCOLS = [['', 'Everything'], ['tcp', 'TCP'], ['udp', 'UDP'], ['icmp', 'Ping (ICMP)']]
const PROTOCOL_WORD = { tcp: 'TCP', udp: 'UDP', icmp: 'ICMP' }
// A group's rules can be thousands, made by a program: the page shows the first of them.
export const SHOWN = 200
export const countOf = (g) => g.ruleCount ?? (g.rules || []).length
const group = (name) => `/api/firewall/groups/${encodeURIComponent(name)}`

// The groups a machine is in, from what the node says of each group.
export const groupsOf = (data, id) => (data?.groups || []).filter(g => (g.machines || []).some(m => m.id === id)).map(g => g.name)
export const setGroups = (id, groups) => call('PUT', `/api/firewall/machines/${encodeURIComponent(id)}`, { groups })

function Veil({ busy, onClose, children }) {
  return <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>{children}</div>
}

function AddGroup({ taken, onDone, onClose }) {
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const wrong = name && (!NAME.test(name) ? '1 to 32 lower-case letters, digits and hyphens.' : name === 'any' ? 'A rule says “any” for anywhere: give the group another name.' : taken.includes(name) ? `There is a group called ${name} already.` : '')
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try { await call('POST', '/api/firewall/groups', { name, description: description.trim() || undefined }); onDone(`The group ${name} is made`) }
    catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="fw-add">
        <h2 id="fw-add">Add a group</h2>
        <label>Name
          <input autoFocus value={name} onChange={e => setName(e.target.value.toLowerCase())} placeholder="databases" required autoComplete="off" spellCheck={false} />
          {wrong && <small role="status">{wrong}</small>}
        </label>
        <label>Description<em>optional</em>
          <input value={description} onChange={e => setDescription(e.target.value)} maxLength={120} autoComplete="off" />
        </label>
        <p>A machine put in a group takes nothing from other machines or from outside until a rule of the group lets it in. What it sends, and the answers to it, are not touched.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !name || !!wrong}>{busy ? 'Making it' : 'Make the group'}</button>
        </div>
      </form>
    </Veil>
  )
}

function AddRule({ into, out, groups, onDone, onClose }) {
  const [kind, setKind] = useState('group')
  const [from, setFrom] = useState(groups[0]?.name || '')
  const [range, setRange] = useState('')
  const [protocol, setProtocol] = useState('tcp')
  const [ports, setPorts] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const withPorts = protocol === 'tcp' || protocol === 'udp'
  const wrongRange = kind === 'range' && range.trim() && !RANGE.test(range.trim()) ? 'An address or a range, as 10.20.0.0/24.' : ''
  const wrongPorts = withPorts && ports.trim() && !PORTS.test(ports) ? 'Numbers from 1 to 65535, ranges as 8000-8100, lists as 80,443.' : ''
  const ready = (kind === 'any' || (kind === 'group' ? from : range.trim() && !wrongRange)) && !wrongPorts
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    const body = { [out ? 'to' : 'from']: kind === 'any' ? 'any' : kind === 'group' ? from : range.trim() }
    if (protocol) body.protocol = protocol
    if (withPorts && ports.trim()) body.ports = ports.replace(/\s+/g, '')
    try { await call('POST', `${group(into.name)}/rules`, body); onDone(`A rule is added to ${into.name}`) }
    catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="fw-rule">
        <h2 id="fw-rule">{out ? `Let the machines of ${into.name} open something` : `Let something in to ${into.name}`}</h2>
        {out && !into.limitOut && <p className="st-note">The machines of {into.name} open anything today. This rule counts once the group limits what goes out.</p>}
        <div className="st-field"><span>{out ? 'To' : 'From'}</span>
          <div className="st-seg" role="radiogroup" aria-label={out ? 'To' : 'From'}>
            {[['group', 'A group'], ['range', 'A range of addresses'], ['any', 'Anywhere']].map(([value, word]) =>
              <button type="button" key={value} role="radio" aria-checked={kind === value} className={kind === value ? 'on' : ''} disabled={busy} onClick={() => setKind(value)}>{word}</button>)}
          </div>
          {kind === 'any' && <small className="st-amber">{out ? 'Any machine, and anything outside the cluster.' : 'Any machine, and anything outside the cluster that reaches the network.'}</small>}
        </div>
        {kind === 'group' && (
          <label>Group
            <select value={from} onChange={e => setFrom(e.target.value)} aria-label="Group">
              {groups.map(g => <option key={g.name} value={g.name}>{g.name}{g.name === into.name ? ' (its own machines)' : ''}</option>)}
            </select>
            <small>Its machines are known by their network card, so this holds only between machines on the same network. Across two networks, give a range.</small>
          </label>
        )}
        {kind === 'range' && (
          <label>Range
            <input autoFocus value={range} onChange={e => setRange(e.target.value)} placeholder="10.20.0.0/24" required autoComplete="off" spellCheck={false} aria-label="Range" />
            {wrongRange && <small role="status">{wrongRange}</small>}
          </label>
        )}
        <div className="st-field"><span>What</span>
          <div className="st-seg" role="radiogroup" aria-label="What">
            {PROTOCOLS.map(([value, word]) => <button type="button" key={value} role="radio" aria-checked={protocol === value} className={protocol === value ? 'on' : ''} disabled={busy} onClick={() => setProtocol(value)}>{word}</button>)}
          </div>
        </div>
        {withPorts && (
          <label>Ports<em>empty for all of them</em>
            <input value={ports} onChange={e => setPorts(e.target.value)} placeholder="5432 or 80,443 or 8000-8100" autoComplete="off" spellCheck={false} aria-label="Ports" />
            {wrongPorts && <small role="status">{wrongPorts}</small>}
          </label>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !ready}>{busy ? 'Adding it' : 'Add the rule'}</button>
        </div>
      </form>
    </Veil>
  )
}

// Putting a machine in a group, or taking it out: said before it is done,
// because the first group closes the machine and the last one opens it.
function Member({ data, into, vms, onDone, onClose }) {
  const inside = new Set((into.machines || []).map(m => m.id))
  const free = vms.filter(v => !inside.has(v.id))
  const [id, setId] = useState(free[0]?.id || '')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const vm = free.find(v => v.id === id)
  const already = vm ? groupsOf(data, vm.id) : []
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try { await setGroups(vm.id, [...already, into.name]); onDone(`${vm.name} is in ${into.name}`) }
    catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="fw-member">
        <h2 id="fw-member">Put a machine in {into.name}</h2>
        {free.length === 0 ? <p>Every machine is in this group already.</p> : (
          <label>Machine
            <select autoFocus value={id} onChange={e => setId(e.target.value)} aria-label="Machine">
              {free.map(v => <option key={v.id} value={v.id}>{v.name}{v.node && v.node !== '—' ? `, on ${v.node}` : ''}</option>)}
            </select>
          </label>
        )}
        {vm && (already.length === 0
          ? <p className="st-amber">{vm.name} is in no group, so nothing is filtered for it today. From now on it takes only what the rules of {into.name} let in{countOf(into) === 0 ? ', and the group has no rule: nothing reaches it, not even you through its network' : ''}. Connections open now go on.</p>
          : <p>{vm.name} is in {already.join(', ')} already. It will take what those rules let in and what the rules of {into.name} let in.</p>)}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !vm}>{busy ? 'Putting it in' : 'Put it in'}</button>
        </div>
      </form>
    </Veil>
  )
}

function Sure({ data, asking, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const { what, of, rule, machine } = asking
  const left = machine ? groupsOf(data, machine.id).filter(g => g !== of.name) : []
  const letsOut = (of.rules || []).filter(r => r.direction === 'out').length
  const title = what === 'limit' ? (of.limitOut ? `Let the machines of ${of.name} open anything?` : `Limit what the machines of ${of.name} open?`)
    : what === 'group' ? `Remove the group ${of.name}?` : what === 'rule' ? `Remove this rule of ${of.name}?` : `Take ${machine.name} out of ${of.name}?`
  const says = what === 'limit'
    ? (of.limitOut
      ? `The machines of ${of.name} open anything again. Its rules to let out stay, and count for nothing until it limits again.`
      : `From then on the machines of ${of.name} open only what a rule lets out${letsOut === 0 ? ', and the group has none: they will open nothing' : ''}. They still answer what they are let in. Looking up names (UDP 53) needs a rule too. Connections open now go on.`)
    : what === 'group'
    ? 'The group and its rules are removed. It has to be empty, and no rule of another group may name it.'
    : what === 'rule'
      ? (rule.direction === 'out'
        ? `The machines of ${of.name} stop opening ${rule.says || 'what it lets out'}, if the group limits what goes out. Connections open under it go on until they close.`
        : `${rule.says || 'What it lets in'} stops coming in to the machines of ${of.name}. Connections open under it go on until they close.`)
      : left.length === 0
        ? `${machine.name} will be in no group: nothing filters what reaches it from then on.`
        : `${machine.name} stays in ${left.join(', ')} and takes only what those rules let in.`
  const go = async () => {
    setBusy(true); setError('')
    try {
      if (what === 'limit') { await call('PUT', group(of.name), { limitOut: !of.limitOut }); onDone(of.limitOut ? `The machines of ${of.name} open anything` : `The machines of ${of.name} open only what its rules let out`) }
      else if (what === 'group') { await call('DELETE', group(of.name)); onDone(`Removed the group ${of.name}`) }
      else if (what === 'rule') { await call('DELETE', `${group(of.name)}/rules/${encodeURIComponent(rule.id)}`); onDone(`Removed a rule of ${of.name}`) }
      else { await setGroups(machine.id, left); onDone(`${machine.name} is out of ${of.name}`) }
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="fw-sure">
        <h2 id="fw-sure">{title}</h2>
        <p className={(what === 'machine' && left.length === 0) || (what === 'limit' && !of.limitOut) ? 'st-amber' : ''}>{says}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Doing it' : what === 'limit' ? (of.limitOut ? 'Let anything out' : 'Limit it') : what === 'machine' ? 'Take it out' : 'Remove'}</button>
        </div>
      </div>
    </Veil>
  )
}

export default function Firewall() {
  const { showToast, vms } = useApp()
  const admin = isAdministrator()
  const [data, setData] = useState(null)
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null)

  const load = () => call('GET', `/api/firewall?most=${SHOWN}`)
    .then(d => { setData(d); setFailed(null) })
    .catch(e => setFailed({ status: e.status, message: e.message }))
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [])
  const done = (said) => { setAsking(null); showToast(said); load() }

  const groups = data?.groups || []
  const nodes = data?.nodes || []
  const filtered = new Set(groups.flatMap(g => (g.machines || []).map(m => m.id))).size
  const cannot = nodes.filter(n => !n.ready)
  const behind = nodes.filter(n => n.ready && !n.current)

  return (
    <div className="st fw">
      <style>{STORAGE_CSS}{CSS}</style>
      <header className="st-head">
        <div>
          <h1>Firewall</h1>
          {data && <p>{groups.length === 0 ? 'No group' : `${groups.length} group${groups.length === 1 ? '' : 's'}`}, {filtered === 0 ? 'no machine filtered' : `${filtered} machine${filtered === 1 ? '' : 's'} filtered`}</p>}
        </div>
        {admin && data?.clustered && <button className="st-btn primary" onClick={() => setAsking({ what: 'add' })}>Add a group</button>}
      </header>

      {failed && (failed.status === 404
        ? <p className="st-warn" role="status">This node does not know about rules between machines: its software is older than them.</p>
        : <p className="st-warn" role="alert">The node did not answer about its rules: {failed.message}</p>)}
      {data && !data.clustered && <p className="st-warn" role="status">This node is in no cluster. Rules between machines are kept in a cluster’s record, so there are none here.</p>}

      {cannot.length > 0 && (
        <p className="st-warn" role="alert">
          {cannot.map(n => n.name).join(', ')} cannot load the rules{cannot[0].why ? `: ${cannot[0].why}` : ''}. A machine that is in a group does not start there, and is not moved or recovered there.
        </p>
      )}
      {cannot.length === 0 && behind.length > 0 && data?.filtering && (
        <p className="st-note" role="status">{behind.map(n => n.name).join(', ')} {behind.length === 1 ? 'is' : 'are'} loading the last change. It takes up to five seconds.</p>
      )}

      {data?.clustered && groups.length === 0 && !failed && (
        <p className="st-empty">There is no group, so nothing filters what reaches a machine. {admin ? 'Make a group, give it rules, and put machines in it.' : 'An administrator makes groups, gives them rules and puts machines in them.'}</p>
      )}

      {groups.map(g => (
        <section className="fw-group" key={g.name} aria-label={`Group ${g.name}`}>
          <div className="fw-top">
            <div>
              <h2>{g.name}</h2>
              {g.description && <p>{g.description}</p>}
            </div>
            {admin && <>
              <button className="st-btn" onClick={() => setAsking({ what: 'rule-add', of: g })}>Let something in</button>
              <button className="st-btn" onClick={() => setAsking({ what: 'rule-add', of: g, out: true })}>Let something out</button>
              <button className="st-btn" onClick={() => setAsking({ what: 'member', of: g })}>Put a machine in</button>
              <button className="st-btn danger" onClick={() => setAsking({ what: 'group', of: g })}>Remove</button>
            </>}
          </div>

          <div className="fw-machines">
            <span>Machines</span>
            {(g.machines || []).length === 0
              ? <em>None. Its rules apply to no machine yet.</em>
              : g.machines.map(m => (
                <span className="fw-chip" key={m.id}>
                  <b>{m.name}</b>{m.ip ? <i>{m.ip}</i> : null}{m.node ? <i>{m.node}</i> : null}
                  {admin && <button aria-label={`Take ${m.name} out of ${g.name}`} title="Take it out" onClick={() => setAsking({ what: 'machine', of: g, machine: m })}>×</button>}
                </span>
              ))}
          </div>

          {countOf(g) === 0 && <p className="fw-none">No rule: its machines take nothing but the answers to what they ask for.</p>}
          {[false, true].map(out => {
            const rules = g.rules.filter(r => (r.direction === 'out') === out)
            if (rules.length === 0) return null
            return (
              <div className="st-panel" key={out ? 'out' : 'in'}>
                <table>
                  <thead><tr><th>{out ? 'Lets out to' : 'Lets in from'}</th><th>What</th><th>Ports</th><th><span className="st-sr">Actions</span></th></tr></thead>
                  <tbody>
                    {rules.map(r => (
                      <tr key={r.id}>
                        <th scope="row">{r.fromText}</th>
                        <td>{r.protocol ? PROTOCOL_WORD[r.protocol] || r.protocol : 'Everything'}</td>
                        <td>{r.protocol === 'tcp' || r.protocol === 'udp' ? (r.portsText || 'All') : '—'}</td>
                        <td className="st-acts">{admin && <button className="st-btn danger" aria-label={`Remove the rule ${out ? 'to' : 'from'} ${r.fromText}`} onClick={() => setAsking({ what: 'rule', of: g, rule: r })}>Remove</button>}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )
          })}
          {countOf(g) > g.rules.length && <p className="fw-more">These are the first {g.rules.length} of its {countOf(g).toLocaleString()} rules. The rest are read with <code>caimanos firewall rules {g.name}</code>.</p>}
          <p className="fw-out">
            <span>{g.limitOut ? 'Its machines open only what its rules let out.' : 'Its machines open anything.'}</span>
            {admin && <button className="st-btn" onClick={() => setAsking({ what: 'limit', of: g })}>{g.limitOut ? 'Let anything out' : 'Limit what goes out'}</button>}
          </p>
        </section>
      ))}

      {data?.clustered && nodes.length > 0 && (
        <section className="fw-nodes" aria-label="Nodes">
          <h2>On each node</h2>
          <div className="st-panel">
            <table>
              <thead><tr><th>Node</th><th>Can filter</th><th>Has these rules</th></tr></thead>
              <tbody>
                {nodes.map(n => (
                  <tr key={n.name}>
                    <th scope="row">{n.name}</th>
                    <td><span className={'st-dot ' + (n.ready ? 'ok' : 'none')} aria-hidden="true" />{n.ready ? 'Yes' : n.reported ? `No${n.why ? `: ${n.why}` : ''}` : 'It has not said yet'}</td>
                    <td>{!n.ready ? '—' : n.current ? 'Yes' : 'Not yet'}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      )}

      {data?.clustered && (
        <p className="st-foot">
          A machine in no group is not filtered. One in a group takes only what the rules of its groups let in, plus the answers to what it asked for. What it opens is not restricted unless one of its groups limits what goes out: then it opens only what a rule lets out.
          A change reaches every node within five seconds. A rule from a group holds between machines on the same network; across two networks a rule needs a range of addresses.
          {!admin && ' Only an administrator changes groups, rules and the machines in them.'}
        </p>
      )}

      {asking?.what === 'add' && <AddGroup taken={groups.map(g => g.name)} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'rule-add' && <AddRule into={asking.of} out={!!asking.out} groups={groups} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'member' && <Member data={data} into={asking.of} vms={vms} onDone={done} onClose={() => setAsking(null)} />}
      {['group', 'rule', 'machine', 'limit'].includes(asking?.what) && <Sure data={data} asking={asking} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.fw-group { margin-bottom: 22px; }
.fw-group .st-panel + .st-panel { margin-top: 10px; }
.fw-out { display: flex; align-items: center; gap: 12px; margin: 10px 0 0; font-size: 13px; color: var(--text-dim, inherit); }
.fw-top { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; }
.fw-top > div { margin-right: auto; min-width: 0; }
.fw-top h2, .fw-nodes h2 { font-size: 15px; font-weight: 700; }
.fw-top p { color: var(--dim); }
.fw-nodes h2 { margin-bottom: 10px; }
.fw-nodes { margin-top: 28px; }
.fw-machines { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-bottom: 10px; }
.fw-machines > span:first-child { color: var(--faint); font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; margin-right: 4px; }
.fw-machines em { color: var(--dim); font-style: normal; }
.fw-chip { display: inline-flex; align-items: center; gap: 8px; border: 1px solid var(--line2); background: var(--panel); border-radius: 999px; padding: 2px 6px 2px 12px; min-height: 28px; }
.fw-chip b { font-weight: 600; }
.fw-chip i { font-style: normal; color: var(--dim); font-variant-numeric: tabular-nums; }
.fw-chip button { font: inherit; font-size: 15px; line-height: 1; width: 22px; height: 22px; border-radius: 50%; border: 0; background: transparent; color: var(--dim); cursor: pointer; }
.fw-chip button:hover { background: var(--panel2); color: var(--red); }
.fw-chip button:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.fw-chip:not(:has(button)) { padding-right: 12px; }
.fw-more { color: var(--dim); padding: 10px 14px; border-top: 1px solid var(--line); }
.fw-none { color: var(--dim); border: 1px dashed var(--line2); border-radius: 12px; padding: 12px 16px; }
.fw .st-note { color: var(--dim); margin-bottom: 14px !important; }
.fw .st-dialog select { font: inherit; padding: 8px 10px; border-radius: 8px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); width: 100%; min-width: 0; }
`
