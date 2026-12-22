import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { isAdministrator } from '../components/clusters/ClusterStore.js'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { draw, ICON, Card, useSort } from '../components/eds.jsx'

// Rules between machines. A group is a name for some machines and the
// rules that say what may reach them. A machine in no group is not
// filtered; one in a group takes only what the rules of its groups let
// in, and the answers to what it asked for. Only an administrator
// changes any of it; everyone else reads.

const NAME = /^[a-z0-9][a-z0-9-]{0,31}$/
// An address or a range of IPv4 or of IPv6; the node says whether it is a good one.
const RANGE = /^((\d{1,3}\.){3}\d{1,3}(\/\d{1,2})?|(?=.*:)[0-9a-fA-F:]{2,39}(\/\d{1,3})?)$/
const PORTS = /^\s*\d{1,5}(\s*-\s*\d{1,5})?(\s*,\s*\d{1,5}(\s*-\s*\d{1,5})?)*\s*$/
const PROTOCOL_WORD = { tcp: 'TCP', udp: 'UDP', icmp: 'ICMP' }
// Services with a name. The record keeps protocol and ports; the name is
// only a way to say them and to read them. One that speaks two
// protocols is two rules.
export const SERVICES = [
  { id: 'ssh', word: 'SSH', what: [['tcp', '22']] },
  { id: 'http', word: 'HTTP', what: [['tcp', '80']] },
  { id: 'https', word: 'HTTPS', what: [['tcp', '443']] },
  { id: 'web', word: 'Web (HTTP and HTTPS)', what: [['tcp', '80,443']] },
  { id: 'dns', word: 'DNS', what: [['udp', '53'], ['tcp', '53']] },
  { id: 'postgresql', word: 'PostgreSQL', what: [['tcp', '5432']] },
  { id: 'mysql', word: 'MySQL', what: [['tcp', '3306']] },
  { id: 'rdp', word: 'Remote Desktop', what: [['tcp', '3389']] },
  { id: 'ping', word: 'Ping', what: [['icmp', '']] },
  { id: 'all', word: 'Everything', what: [['', '']] },
]
const NAMED = Object.fromEntries(SERVICES.flatMap(s => s.what.map(([protocol, ports], i) =>
  [`${protocol} ${ports}`, s.what.length > 1 ? `${s.word} (${PROTOCOL_WORD[protocol]})` : s.word])))
// What a rule lets through, as a name where it has one.
export function serviceOf(r) {
  const ports = r.protocol === 'tcp' || r.protocol === 'udp' ? (r.portsText || '') : ''
  const named = NAMED[`${r.protocol || ''} ${ports}`]
  if (named) return named
  return `${PROTOCOL_WORD[r.protocol] || r.protocol} ${ports ? ports.replace(/,/g, ', ') : 'all ports'}`
}
// One end of a rule, as the node says it: "group web", a range, "anywhere".
const End = ({ text }) => text.startsWith('group ') ? <b className="fw-end">{text.slice(6)}</b> : text === 'anywhere' ? <span className="fw-end any">Anywhere</span> : <code className="fw-end">{text}</code>

// A group's rules can be thousands, made by a program: the page shows the first of them.
export const SHOWN = 200
// Where another page leaves what the table of rules is to find when it opens.
export const FIND = 'caiman_firewall_find'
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

// One rule, said as a sentence: from where, to where, what. Which group
// keeps it is worked out here: the one it lets in to, or, when it goes
// to a range or anywhere, the one whose machines open it.
function Side({ label, side, set, groups, busy, focus }) {
  const wrong = side.kind === 'range' && side.range.trim() && !RANGE.test(side.range.trim()) ? 'An address or a range, as 10.20.0.0/24 or 2001:db8::/64.' : ''
  return (
    <div className="st-field"><span>{label}</span>
      <div className="st-seg" role="radiogroup" aria-label={label}>
        {[['group', 'A group'], ['range', 'A range of addresses'], ['any', 'Anywhere']].map(([value, word]) =>
          <button type="button" key={value} role="radio" aria-checked={side.kind === value} className={side.kind === value ? 'on' : ''} disabled={busy} onClick={() => set({ ...side, kind: value })}>{word}</button>)}
      </div>
      {side.kind === 'group' && (
        <select autoFocus={focus} value={side.group} onChange={e => set({ ...side, group: e.target.value })} aria-label={`${label}: group`}>
          {groups.map(g => <option key={g.name} value={g.name}>{g.name}</option>)}
        </select>
      )}
      {side.kind === 'range' && <>
        <input value={side.range} onChange={e => set({ ...side, range: e.target.value })} placeholder="10.20.0.0/24" required autoComplete="off" spellCheck={false} aria-label={`${label}: range`} />
        {wrong && <small role="status">{wrong}</small>}
      </>}
    </div>
  )
}
const sideOk = (side) => side.kind === 'any' || (side.kind === 'group' ? !!side.group : RANGE.test(side.range.trim()))
const sideSays = (side) => side.kind === 'any' ? 'any' : side.kind === 'group' ? side.group : side.range.trim()

// An end of a rule there is, as the dialog holds one.
const sideOf = (text, first) => text.startsWith('group ') ? { kind: 'group', group: text.slice(6), range: '' } : text === 'anywhere' ? { kind: 'any', group: first, range: '' } : { kind: 'range', group: first, range: text }
// The service a rule is, among the ones a single rule can be; or its protocol and ports.
const serviceIdOf = (r) => {
  const ports = r.protocol === 'tcp' || r.protocol === 'udp' ? (r.portsText || '') : ''
  return SERVICES.find(s => s.what.length === 1 && s.what[0][0] === (r.protocol || '') && s.what[0][1] === ports)?.id || 'other'
}

// The same dialog adds a rule and changes one: `editing` is the row of
// the table to change, with the rule that goes with it if it has one.
function AddRule({ start, editing, groups, onDone, onClose }) {
  const first = groups[0]?.name || ''
  // The two ends start as two different groups; with one group only, the
  // other end is a range still to be typed, never "anywhere" by default.
  const second = groups.find(g => g.name !== (start || first))?.name
  const [from, setFrom] = useState(editing ? sideOf(editing.from, first) : second ? { kind: 'group', group: second, range: '' } : { kind: 'range', group: first, range: '' })
  const [to, setTo] = useState(editing ? sideOf(editing.to, first) : { kind: 'group', group: start || first, range: '' })
  const [service, setService] = useState(editing ? serviceIdOf(editing.r) : 'ssh')
  const [protocol, setProtocol] = useState(editing?.r.protocol === 'udp' ? 'udp' : 'tcp')
  const [ports, setPorts] = useState(editing ? (editing.r.portsText || '') : '')
  const [note, setNote] = useState(editing?.r.note || '')
  const [both, setBoth] = useState(editing ? !!editing.pair : true)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const out = to.kind !== 'group'
  const keeper = groups.find(g => g.name === (out ? from.group : to.group))
  const opener = !out && from.kind === 'group' ? groups.find(g => g.name === from.group) : null
  const other = service === 'other'
  const wrongPorts = other && ports.trim() && !PORTS.test(ports) ? 'Numbers from 1 to 65535, ranges as 8000-8100, lists as 80,443.' : ''
  const noGroup = out && from.kind !== 'group'
  const ready = sideOk(from) && sideOk(to) && !noGroup && !wrongPorts
  const whats = other ? [[protocol, ports.replace(/\s+/g, '')]] : SERVICES.find(s => s.id === service).what
  // The leave to open it, for a group that limits what its machines
  // open, or for a rule that came with one.
  const asksBoth = !!opener && (opener.limitOut || !!editing?.pair)
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      const said = note.trim() ? { note: note.trim() } : {}
      for (const [p, ports] of whats) {
        const what = { ...(p ? { protocol: p } : {}), ...(ports ? { ports } : {}), ...said }
        const rule = { [out ? 'to' : 'from']: sideSays(out ? to : from), ...what }
        if (!editing) await call('POST', `${group(keeper.name)}/rules`, rule)
        // In the same group the rule is changed where it is; in another,
        // the new one is there before the old one goes.
        else if (keeper.name === editing.g.name) await call('PUT', `${group(keeper.name)}/rules/${encodeURIComponent(editing.r.id)}`, rule)
        else {
          await call('POST', `${group(keeper.name)}/rules`, rule)
          await call('DELETE', `${group(editing.g.name)}/rules/${encodeURIComponent(editing.r.id)}`)
        }
        const leave = asksBoth && both ? { to: to.group, ...what } : null
        const had = editing?.pair
        if (had && leave && had.g.name === opener.name) await call('PUT', `${group(opener.name)}/rules/${encodeURIComponent(had.r.id)}`, leave)
        else {
          if (leave) await call('POST', `${group(opener.name)}/rules`, leave)
          if (had) await call('DELETE', `${group(had.g.name)}/rules/${encodeURIComponent(had.r.id)}`)
        }
      }
      onDone(editing ? 'The rule is changed' : `The rule is added to ${keeper.name}`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog fw-rule" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="fw-rule">
        <h2 id="fw-rule">{editing ? 'Change a rule' : 'Add a rule'}</h2>
        <Side label="From" side={from} set={setFrom} groups={groups} busy={busy} focus />
        <Side label="To" side={to} set={setTo} groups={groups} busy={busy} />
        <label>Service
          <select value={service} onChange={e => setService(e.target.value)} aria-label="Service">
            {SERVICES.filter(s => !editing || s.what.length === 1).map(s => <option key={s.id} value={s.id}>{s.word}{s.what[0][1] ? ` (${s.what.map(([p, ports]) => `${PROTOCOL_WORD[p]} ${ports}`).filter((x, i, all) => all.indexOf(x) === i).join(', ')})` : ''}</option>)}
            <option value="other">Other: a protocol and ports</option>
          </select>
        </label>
        {other && <>
          <div className="st-field"><span>Protocol</span>
            <div className="st-seg" role="radiogroup" aria-label="Protocol">
              {[['tcp', 'TCP'], ['udp', 'UDP']].map(([value, word]) => <button type="button" key={value} role="radio" aria-checked={protocol === value} className={protocol === value ? 'on' : ''} disabled={busy} onClick={() => setProtocol(value)}>{word}</button>)}
            </div>
          </div>
          <label>Ports<em>empty for all of them</em>
            <input value={ports} onChange={e => setPorts(e.target.value)} placeholder="5432 or 80,443 or 8000-8100" autoComplete="off" spellCheck={false} aria-label="Ports" />
            {wrongPorts && <small role="status">{wrongPorts}</small>}
          </label>
        </>}
        <label>Note<em>optional</em>
          <input value={note} onChange={e => setNote(e.target.value)} maxLength={200} placeholder="Why this rule is there" autoComplete="off" aria-label="Note" />
        </label>
        {noGroup && <p className="st-amber" role="status">One end has to be a group: a rule is about the machines of a group.</p>}
        {!noGroup && !out && <p className="fw-says">The machines of <b>{to.group}</b> will take this from {from.kind === 'group' ? <>the machines of <b>{from.group}</b></> : from.kind === 'any' ? 'anywhere' : (from.range.trim() || 'that range')}.{from.kind === 'any' ? ' That is any machine, and anything outside the cluster that reaches the network.' : ''}{from.kind === 'group' ? ' Between two groups a rule holds on the same network; across two networks give a range.' : ''}</p>}
        {!noGroup && out && <p className="fw-says">The machines of <b>{from.group}</b> may open this towards {to.kind === 'any' ? 'anywhere' : (to.range.trim() || 'that range')}.{keeper && !keeper.limitOut ? ` They open anything today: this rule counts once ${keeper.name} limits what goes out.` : ''}</p>}
        {asksBoth && (
          <label className="fw-check"><input type="checkbox" checked={both} onChange={e => setBoth(e.target.checked)} /> {opener.limitOut ? `${opener.name} limits what its machines open: also let them open this towards ${to.group}.` : `Also keep the leave of ${opener.name} to open this towards ${to.group}, for when it limits what goes out.`}</label>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !ready}>{busy ? (editing ? 'Changing it' : 'Adding it') : editing ? 'Change the rule' : 'Add the rule'}</button>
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
  const { what, of, rule, machine, pair } = asking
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
        : `${rule.says || 'What it lets in'} stops coming in to the machines of ${of.name}.${pair ? ` The leave of ${pair.g.name} to open it goes too.` : ''} Connections open under it go on until they close.`)
      : left.length === 0
        ? `${machine.name} will be in no group: nothing filters what reaches it from then on.`
        : `${machine.name} stays in ${left.join(', ')} and takes only what those rules let in.`
  const go = async () => {
    setBusy(true); setError('')
    try {
      if (what === 'limit') { await call('PUT', group(of.name), { limitOut: !of.limitOut }); onDone(of.limitOut ? `The machines of ${of.name} open anything` : `The machines of ${of.name} open only what its rules let out`) }
      else if (what === 'group') { await call('DELETE', group(of.name)); onDone(`Removed the group ${of.name}`) }
      else if (what === 'rule') {
        await call('DELETE', `${group(of.name)}/rules/${encodeURIComponent(rule.id)}`)
        if (pair) await call('DELETE', `${group(pair.g.name)}/rules/${encodeURIComponent(pair.r.id)}`)
        onDone(`Removed a rule of ${of.name}`)
      }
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
  const order = useSort('rules', { from: x => x.from, to: x => x.to, service: x => x.service }, 'to')
  const { showToast, vms } = useApp()
  const admin = isAdministrator()
  const [data, setData] = useState(null)
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null)
  const [tab, setTab] = useState('rules')
  // The detail of a machine sends here to see one rule: it leaves what to find.
  const [find, setFind] = useState(() => { const asked = sessionStorage.getItem(FIND) || ''; sessionStorage.removeItem(FIND); return asked })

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

  // Every rule of every group, each as from, to and what.
  const every = groups.flatMap(g => (g.rules || []).map(r => {
    const out = r.direction === 'out'
    const [from, to] = out ? [`group ${g.name}`, r.fromText] : [r.fromText, `group ${g.name}`]
    return { g, r, out, from, to, service: serviceOf(r), key: `${g.name}/${r.id}` }
  }))
  // Between two groups, what one lets in and the other's leave to open
  // it are one thing to whoever reads: one line.
  const same = (x) => `${x.from}>${x.to}>${x.r.protocol || ''}>${x.r.portsText || ''}`
  const leaves = new Map(every.filter(x => x.out && x.to.startsWith('group ')).map(x => [same(x), x]))
  const paired = new Set()
  const rules = every.map(x => {
    const pair = !x.out && x.from.startsWith('group ') ? leaves.get(same(x)) : null
    if (pair) paired.add(pair.key)
    return pair ? { ...x, pair } : x
  }).filter(x => !paired.has(x.key)).sort((a, b) => a.to.localeCompare(b.to) || a.from.localeCompare(b.from) || a.service.localeCompare(b.service))
  const total = groups.reduce((n, g) => n + countOf(g), 0)
  const cut = groups.filter(g => countOf(g) > (g.rules || []).length)
  const words = find.trim().toLowerCase().split(/\s+/).filter(Boolean)
  const shown = rules.filter(x => words.every(w => `${x.from} ${x.to} ${x.service} ${x.out ? 'out' : 'in'} ${x.r.note || ''}`.toLowerCase().includes(w)))

  return (
    <div className="st fw">
      <style>{STORAGE_CSS}{CSS}</style>
      <header className="st-head">
        <div>
          <h1>Firewall</h1>
          <p>Which machines may reach which. Rules let traffic in to the machines of a group; a machine in no group is not filtered.</p>
        </div>
        {admin && data?.clustered && (tab === 'rules' && groups.length > 0
          ? <button className="st-btn primary" onClick={() => setAsking({ what: 'rule-add' })}>Add a rule</button>
          : <button className="st-btn primary" onClick={() => setAsking({ what: 'add' })}>Add a group</button>)}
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

      {data?.clustered && (
        <div className="eds-metrics">
          <Card name="Rules" icon={ICON.shield} color="var(--green)" value={total.toLocaleString()}
            note={total === 0 ? 'nothing is let through yet' : cut.length ? 'in ' + groups.length + ' groups' : `${every.filter(x => !x.out).length} let in, ${every.filter(x => x.out).length} let out`} />
          <Card name="Groups" icon={ICON.group} color="var(--purple)" value={groups.length}
            note={groups.length === 0 ? 'none made' : `${groups.filter(g => g.limitOut).length} limit what goes out`} />
          <Card name="Machines filtered" icon={ICON.vm} color="var(--blue)" value={filtered} unit={vms?.length ? ` of ${vms.length}` : undefined}
            pct={vms?.length ? (filtered / vms.length) * 100 : undefined} note={filtered === 0 ? 'no machine is in a group' : 'the rest take anything'} />
          <Card name="Nodes filtering" icon={ICON.nodes} color={cannot.length ? 'var(--red)' : 'var(--teal)'} value={nodes.length - cannot.length} unit={` of ${nodes.length}`}
            pct={nodes.length ? ((nodes.length - cannot.length) / nodes.length) * 100 : 0}
            note={cannot.length ? `${cannot.map(n => n.name).join(', ')} cannot` : behind.length ? `${behind.length} loading the last change` : 'all have these rules'} />
        </div>
      )}

      {data?.clustered && (
        <div className="st-tabs" role="tablist" aria-label="Firewall">
          {[['rules', 'Rules'], ['groups', 'Groups']].map(([id, label]) =>
            <button key={id} type="button" role="tab" aria-selected={tab === id} className={tab === id ? 'on' : ''} onClick={() => setTab(id)}>{label}</button>)}
        </div>
      )}

      {data?.clustered && groups.length === 0 && !failed && (
        <p className="st-empty">There is no group, so nothing filters what reaches a machine. {admin ? 'Make a group, put machines in it, and add the rules that say what may reach them.' : 'An administrator makes groups, puts machines in them and adds the rules.'}</p>
      )}

      {data?.clustered && tab === 'rules' && groups.length > 0 && <>
        {total > 0 && (
          <label className="fw-find">
            <span className="st-sr">Find a rule</span>
            <input type="search" value={find} onChange={e => setFind(e.target.value)} placeholder="Find a rule: a group, an address, a service" autoComplete="off" spellCheck={false} />
            {words.length > 0 && <span role="status">{shown.length} of {rules.length}</span>}
          </label>
        )}
        {total === 0
          ? <p className="st-empty">No rule yet: the machines in a group take nothing but the answers to what they ask for.{admin ? ' Add a rule to let something reach them.' : ''}</p>
          : shown.length === 0
            ? <p className="st-empty">No rule matches “{find.trim()}”.</p>
            : (
              <div className="st-panel">
                <table className="fw-rules">
                  <thead><tr>{order.th('from', 'From')}<th aria-hidden="true" />{order.th('to', 'To')}{order.th('service', 'Service')}<th><span className="st-sr">Actions</span></th></tr></thead>
                  <tbody>
                    {order.rows(shown).map((row) => { const { g, r, out, from, to, service, key, pair } = row; return (
                      <tr key={key}>
                        <th scope="row"><End text={from} /></th>
                        <td className="fw-arrow" aria-hidden="true">→</td>
                        <td><End text={to} />{out && <small>{g.limitOut ? `what ${g.name} may open` : `what ${g.name} may open; not counted, it opens anything`}</small>}{pair && <small>{pair.g.name} has leave to open it</small>}</td>
                        <td>{service}{r.note && <small className="fw-note">{r.note}</small>}</td>
                        <td className="st-acts">{admin && <>
                          <button className="st-btn" aria-label={`Change the rule from ${from} to ${to}, ${service}`} onClick={() => setAsking({ what: 'rule-edit', row })}>Change</button>
                          <button className="st-btn danger" aria-label={`Remove the rule from ${from} to ${to}, ${service}`} onClick={() => setAsking({ what: 'rule', of: g, rule: r, pair })}>Remove</button>
                        </>}</td>
                      </tr>
                    ) })}
                  </tbody>
                </table>
              </div>
            )}
        {cut.map(g => <p className="fw-more" key={g.name}>Of the {countOf(g).toLocaleString()} rules of {g.name}, the first {g.rules.length} are here. The rest are read with <code>caimanos firewall rules {g.name}</code>.</p>)}
      </>}

      {data?.clustered && tab === 'groups' && groups.map(g => (
        <section className="fw-group" key={g.name} aria-label={`Group ${g.name}`}>
          <div className="fw-top">
            <div>
              <h2>{draw(ICON.group)}{g.name}</h2>
              {g.description && <p>{g.description}</p>}
            </div>
            {admin && <>
              <button className="st-btn" onClick={() => setAsking({ what: 'rule-add', start: g.name })}>Add a rule</button>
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

          <p className="fw-out">
            <span>{countOf(g) === 0 ? 'No rule: its machines take nothing but the answers to what they ask for.' : `${countOf(g).toLocaleString()} rule${countOf(g) === 1 ? '' : 's'}.`}</span>
            {countOf(g) > 0 && <button className="st-btn" onClick={() => { setFind(g.name); setTab('rules') }}>See them</button>}
          </p>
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
                    <th scope="row"><span className="eds-name">{draw(ICON.nodes)}<span>{n.name}</span></span></th>
                    <td><span className="eds-state" style={{ '--s': n.ready ? 'var(--green)' : n.reported ? 'var(--red)' : 'var(--dim)' }}>{n.ready ? 'Yes' : n.reported ? 'No' : 'It has not said yet'}</span>{!n.ready && n.reported && n.why ? <small>{n.why}</small> : null}</td>
                    <td>{!n.ready ? '—' : <span className="eds-state" style={{ '--s': n.current ? 'var(--green)' : 'var(--amber)' }}>{n.current ? 'Yes' : 'Not yet'}</span>}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      )}

      {data?.clustered && (
        <p className="st-foot">
          A machine in no group is not filtered. One in a group takes only what the rules to its groups let in, plus the answers to what it asked for. What it opens is not restricted unless one of its groups limits what goes out: then it opens only what a rule lets out.
          Every rule lets something through; none refuses, so their order does not matter. A change reaches every node within five seconds. A rule between two groups holds on the same network; across two networks a rule needs a range of addresses.
          {!admin && ' Only an administrator changes groups, rules and the machines in them.'}
        </p>
      )}

      {asking?.what === 'add' && <AddGroup taken={groups.map(g => g.name)} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'rule-add' && <AddRule start={asking.start} groups={groups} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'rule-edit' && <AddRule editing={asking.row} groups={groups} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'member' && <Member data={data} into={asking.of} vms={vms} onDone={done} onClose={() => setAsking(null)} />}
      {['group', 'rule', 'machine', 'limit'].includes(asking?.what) && <Sure data={data} asking={asking} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.fw-group { margin-bottom: 12px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 14px 16px; }
.fw .eds-metrics { grid-template-columns: repeat(4, minmax(0, 1fr)); }
@media (max-width: 900px) { .fw .eds-metrics { grid-template-columns: 1fr 1fr; } }
.fw-group .st-panel + .st-panel { margin-top: 10px; }
.fw-out { display: flex; align-items: center; gap: 12px; margin: 10px 0 0; font-size: 13px; color: var(--text-dim, inherit); }
.fw-top { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; }
.fw-top > div { margin-right: auto; min-width: 0; }
.fw-top h2 { font-size: 15px; font-weight: 700; display: flex; align-items: center; gap: 8px; }
.fw-top h2 svg { color: var(--purple); }
.fw-nodes h2 { font-size: 11px; font-weight: 600; letter-spacing: 0.09em; text-transform: uppercase; color: var(--dim); }
.fw-top p { color: var(--dim); }
.fw-nodes h2 { margin-bottom: 8px; }
.fw-nodes { margin-top: 28px; }
.fw-machines { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-bottom: 10px; }
.fw-machines > span:first-child { color: var(--faint); font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; margin-right: 4px; }
.fw-machines em { color: var(--dim); font-style: normal; }
.fw-chip { display: inline-flex; align-items: center; gap: 8px; border: 1px solid var(--line2); background: var(--panel2); border-radius: 6px; padding: 2px 6px 2px 12px; min-height: 28px; }
.fw-chip b { font-weight: 600; }
.fw-chip i { font-style: normal; color: var(--dim); font-variant-numeric: tabular-nums; }
.fw-chip button { font: inherit; font-size: 15px; line-height: 1; width: 22px; height: 22px; border-radius: 50%; border: 0; background: transparent; color: var(--dim); cursor: pointer; }
.fw-chip button:hover { background: var(--panel2); color: var(--red); }
.fw-chip button:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.fw-chip:not(:has(button)) { padding-right: 12px; }
.fw-chip i { font-family: 'IBM Plex Mono', monospace; font-size: 12px; }
.fw-out { border-top: 1px solid var(--line); padding-top: 10px; }
.fw-out span { margin-right: auto; }
.fw-out .st-btn { height: 28px; padding: 0 10px; }
.fw-more { color: var(--dim); padding: 10px 14px; border-top: 1px solid var(--line); }
.fw-none { color: var(--dim); border: 1px dashed var(--line2); border-radius: 6px; padding: 12px 16px; }
.fw-find { display: flex; align-items: center; gap: 12px; margin-bottom: 12px; }
.fw-find input { font: inherit; flex: 1; max-width: 420px; padding: 8px 12px; border-radius: 6px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); }
.fw-find input:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.fw-find span[role=status] { color: var(--dim); font-variant-numeric: tabular-nums; }
.fw-rules th[scope=row] { font-weight: 400; }
.fw-rules td small { display: block; color: var(--dim); font-size: 12px; }
.fw-rules .st-acts { white-space: nowrap; }
.fw-rules .st-acts .st-btn + .st-btn { margin-left: 6px; }
.fw-arrow { color: var(--faint); width: 1%; padding-left: 0 !important; padding-right: 0 !important; }
.fw-end { font-weight: 600; }
b.fw-end { display: inline-block; padding: 1px 8px; border-radius: 5px; color: var(--purple); background: color-mix(in srgb, var(--purple) 14%, transparent); }
span.fw-end.any { display: inline-block; padding: 1px 8px; border-radius: 5px; background: color-mix(in srgb, var(--amber) 14%, transparent); }
code.fw-end { font-weight: 400; font-size: 12.5px; }
.fw-end.any { font-weight: 400; color: var(--amber, #b7791f); }
.fw-says { color: var(--dim); }
.fw-check { display: flex !important; flex-direction: row !important; align-items: baseline; gap: 8px; font-weight: 400 !important; }
.fw-check input { width: auto !important; }
.fw .st-field select, .fw .st-field input { margin-top: 8px; }
.fw .st-dialog input:not([type=checkbox]) { min-width: 0; }
.fw .st-note { color: var(--dim); margin-bottom: 14px !important; }
.fw .st-dialog select { font: inherit; padding: 8px 10px; border-radius: 6px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); width: 100%; min-width: 0; }
`
