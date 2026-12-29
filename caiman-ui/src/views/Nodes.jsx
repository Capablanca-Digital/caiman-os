import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { getActiveCluster, isAdministrator, keepSession, whereWords } from '../components/clusters/ClusterStore.js'
import { draw, ICON, Trend, Card, EDS_CSS, useSort, fmtTime } from '../components/eds.jsx'
import UsageChart, { RangePicker, useUsage, USAGE_CSS } from '../components/UsageChart.jsx'
import { AlertMark, useAlertRules, marksFor } from './Alerts.jsx'
import NodeNetwork from './NodeNetwork.jsx'

// An address without its scheme. A member that cannot be asked its name is
// known only by its address.
const bare = (text) => String(text || '').replace(/^https?:\/\//, '')

// What the leader says about a member, in words.
function standing(node, member) {
  // Whether it is the leader that has lost it or this node that cannot
  // reach it, the administrator's question is the same: is it working.
  // Restarted or switched off by an administrator: it is away on purpose,
  // and until it has gone it still answers.
  const silent = node.status === 'UNREACHABLE' || member?.responding === false
  if (member?.off) {
    if (member.off.how === 'restart') return ['Restarting', 'wait']
    return [silent ? 'Switched off by an administrator' : 'Shutting down', 'wait']
  }
  // Stopped on purpose by its administrator: nobody takes its machines.
  if (member?.maintenance && (node.status === 'UNREACHABLE' || member?.responding === false)) return ['In maintenance', 'wait']
  if (node.status === 'UNREACHABLE' || member?.responding === false) return ['Not responding', 'bad']
  if (member && !member.voter) return ['Joining', 'wait']
  // Being emptied, or emptied: it runs, and nothing new is put on it.
  const drain = member?.drain
  if (drain?.state === 'draining') return ['Emptying', 'wait', `${drain.moved} of ${drain.total} moved`]
  if (drain?.state === 'stopped') return ['Emptying stopped', 'wait']
  if (drain) return ['Emptied', 'wait']
  return ['Active', 'good']
}

// What this node has seen of a member on the shared store. A member that
// keeps writing there is alive with its storage even if it stopped
// answering; one that has written nothing for long enough is gone, and its
// machines are started on other nodes.
function onStore(member) {
  if (!member || member.storeSilentSecs == null) return <i>not seen</i>
  if (member.goneFromStore) return member.maintenance ? 'Silent, in maintenance' : `Gone, silent for ${member.storeSilentSecs} s`
  if (member.storeSilentSecs >= 15) return `Silent for ${member.storeSilentSecs} s`
  return 'Writing'
}

// A change asked of the node: what it answered, or why it refused.
async function change(method, path, body) {
  const cluster = getActiveCluster()
  try {
    const res = await fetch(`${cluster.url}${path}`, {
      method, headers: { Authorization: `Bearer ${cluster.token}`, 'content-type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    const said = await res.json().catch(() => ({}))
    return res.ok ? { said } : { error: said.error || `The node answered ${res.status}` }
  } catch { return { error: 'The node did not answer' } }
}

const PROFILE = {
  patient: ['Patient', 'Rides out a long stall of the shared store. Machines come back slowly.'],
  normal: ['Normal', 'The balance most clusters want.'],
  fast: ['Fast', 'Machines come back sooner. The shared store must answer without stalls, and an NFS server must give up a dead node\u2019s locks in 20 s or less.'],
}

// How long the cluster waits before it acts on a silent node. One choice
// for the whole cluster; a change is safe only once every member has seen
// it, so until then each node applies the careful side of both.
function Timing({ hasStore }) {
  const { isLive, showToast } = useApp()
  const [timing, setTiming] = useState(null)
  const [busy, setBusy] = useState(false)
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)

  useEffect(() => {
    if (!isLive) return
    let stopped = false
    const ask = async () => { const t = await clusterFetch('/api/cluster/timing'); if (!stopped && t) setTiming(t) }
    ask()
    const timer = setInterval(ask, 3000)
    return () => { stopped = true; clearInterval(timer) }
  }, [isLive])

  if (!timing?.clustered || !hasStore) return null

  const choose = async (id) => {
    setBusy(true)
    try {
      const res = await fetch(`${cluster.url}/api/cluster/timing`, {
        method: 'PUT',
        headers: { Authorization: `Bearer ${cluster.token}`, 'content-type': 'application/json' },
        body: JSON.stringify({ profile: id }),
      })
      const body = await res.json().catch(() => ({}))
      if (res.ok) setTiming(body)
      else showToast(body.error || 'The timing could not be changed')
    } catch { showToast('The node did not answer') }
    setBusy(false)
  }

  const target = timing.changingTo || timing.profile
  return (
    <section className="nd-timing" aria-labelledby="nd-timing-h">
      <h2 id="nd-timing-h">When a node goes silent</h2>
      <p>How long the cluster waits before it gives a silent node’s machines to another. The same for every node.</p>
      <div className="nd-profiles" role="radiogroup" aria-labelledby="nd-timing-h">
        {timing.profiles.map(({ id, times }) => {
          const [label, text] = PROFILE[id] || [id, '']
          return (
            <button key={id} type="button" role="radio" aria-checked={target === id} disabled={!admin || busy}
              className={target === id ? 'on' : ''} onClick={() => target !== id && choose(id)}>
              <strong>{label}{timing.profile === id && timing.changingTo && ' (in use)'}</strong>
              <span>{text}</span>
              <dl>
                <div><dt>A node without the store kills its machines after</dt><dd>{times.ownLimit} s</dd></div>
                <div><dt>A hung node is restarted after</dt><dd>{times.watchdog} s</dd></div>
                <div><dt>A silent node’s machines are taken after</dt><dd>{times.takeAfter} s</dd></div>
              </dl>
            </button>
          )
        })}
      </div>
      {timing.changingTo && (
        <p className="nd-warn" role="status">
          Changing to {PROFILE[timing.changingTo]?.[0]}. {timing.waitingFor.length
            ? `Waiting for ${timing.waitingFor.join(', ')} to see the change.`
            : 'Every member has seen it; finishing.'}
          {' '}Meanwhile every node gives up its machines after {timing.applied.ownLimit} s and takes another’s after {timing.applied.takeAfter} s.
          {admin && <> Choose {PROFILE[timing.profile]?.[0]} again to drop the change.</>}
        </p>
      )}
      {!admin && <p className="nd-note">Only an administrator can change this.</p>}
    </section>
  )
}

// Whether members talk over TLS, each known by its key, and the one step
// that moves a cluster there.
function Security() {
  const { isLive, showToast } = useApp()
  const [got, setGot] = useState(null)
  const [busy, setBusy] = useState(false)
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)
  useEffect(() => {
    if (!isLive) return
    let stopped = false
    const ask = async () => { const s = await clusterFetch('/api/cluster/security'); if (!stopped && s) setGot(s) }
    ask()
    const timer = setInterval(ask, 4000)
    return () => { stopped = true; clearInterval(timer) }
  }, [isLive])
  if (!got?.clustered) return null

  const move = async () => {
    setBusy(true)
    try {
      const res = await fetch(`${cluster.url}/api/cluster/security`, { method: 'PUT', headers: { Authorization: `Bearer ${cluster.token}` } })
      const body = await res.json().catch(() => ({}))
      if (res.ok) setGot(body)
      else showToast(body.error || 'The cluster could not be moved')
    } catch { showToast('The node did not answer') }
    setBusy(false)
  }

  if (got.secure) {
    return <p className="nd-addr">Members talk to each other only over TLS, each known by its own key.</p>
  }
  if (got.forcedPlain) {
    return <p className="nd-addr nd-plain">This node was started with CAIMAN_CLUSTER_PLAIN: it talks to the other members in clear, whatever the cluster says.</p>
  }
  return (
    <p className="nd-addr nd-plain">
      Members talk to each other in clear: whoever can read the cluster's network can read what they say.
      {' '}{got.waitingFor.length
        ? `The cluster can move to secure connections once every member runs a version that has them. Waiting for ${got.waitingFor.join(', ')}.`
        : 'Every member is ready for secure connections.'}
      {admin && !got.waitingFor.length && <> <button type="button" className="nd-move" disabled={busy} onClick={move}>Move the cluster to TLS</button></>}
    </p>
  )
}

// The address that is always on a node that is up: the leader holds it.
// An administrator gives it, changes it or takes it away here.
function ClusterAddress({ admin }) {
  const { isLive, showToast } = useApp()
  const [got, setGot] = useState(null)
  const [typed, setTyped] = useState(null)   // null: not being changed
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    if (!isLive) return
    let stopped = false
    const ask = async () => { const a = await clusterFetch('/api/cluster/address'); if (!stopped && a) setGot(a) }
    ask()
    const timer = setInterval(ask, 3000)
    return () => { stopped = true; clearInterval(timer) }
  }, [isLive])
  if (!got?.clustered) return null

  const put = async (address) => {
    setBusy(true)
    const { said, error } = await change('PUT', '/api/cluster/address', { address })
    setBusy(false)
    if (error) return showToast(error)
    setGot(said)
    setTyped(null)
    showToast(said.address ? `The cluster's address is ${said.address}` : 'The cluster has no address of its own now')
  }

  const here = window.location.hostname === got.address
  return (
    <div className="nd-addr">
      {got.address ? (
        <p>
          Cluster address <strong>{got.address}</strong>{got.heldBy ? <>, on {got.heldBy} now.</> : <>. No node holds it: there is no majority.</>}
          {' '}{here
            ? 'You are using it: if that node stops, this console carries on from another.'
            : 'Open the console there and it stays reachable when a node stops.'}
          {admin && typed === null && <> <button type="button" className="nd-move" onClick={() => setTyped(got.address)}>Change</button></>}
        </p>
      ) : (
        <p>
          This cluster has no address of its own, so the console is lost with the node you reach it through.
          {admin
            ? typed === null && <> <button type="button" className="nd-move" onClick={() => setTyped('')}>Give it one</button></>
            : <> An administrator can give it one.</>}
        </p>
      )}
      {typed !== null && (
        <form className="nd-form" onSubmit={e => { e.preventDefault(); put(typed.trim()) }}>
          <label><span>An address of the nodes' network that no machine has</span>
            <input autoFocus required value={typed} onChange={e => setTyped(e.target.value)} placeholder="10.0.0.50" inputMode="decimal" autoComplete="off" spellCheck={false} />
          </label>
          <button type="submit" className="nd-go" disabled={busy || !typed.trim() || typed.trim() === got.address}>Set</button>
          {got.address && <button type="button" className="nd-move" disabled={busy} onClick={() => put(null)}>Take it away</button>}
          <button type="button" className="nd-move" disabled={busy} onClick={() => setTyped(null)}>Cancel</button>
          <p className="nd-small">The leader takes it within seconds. It works only with the nodes on one network. If you are using the present address, this console answers at the new one.</p>
        </form>
      )}
    </div>
  )
}

// One more node: the token it joins with, and the command to run on it.
function AddNode() {
  const { showToast } = useApp()
  const [got, setGot] = useState(null)
  const [busy, setBusy] = useState(false)
  const ask = async () => {
    setBusy(true)
    const { said, error } = await change('GET', '/api/cluster/token')
    setBusy(false)
    if (error) return showToast(error)
    setGot(said)
  }
  const command = got && `caiman-api cluster join --addr http://THAT-NODE:8765 --token ${got.joinToken}`
  const copy = async () => {
    try { await navigator.clipboard.writeText(command); showToast('Copied') } catch { showToast('Select the command and copy it') }
  }
  return (
    <section className="nd-how">
      <h2>Add a node</h2>
      <p>A node with Caimanos installed joins with a token from this cluster. Run the command on the new node, with the address the other nodes reach it at in place of THAT-NODE.</p>
      {got ? (
        <>
          <pre>{command}</pre>
          <p>{got.goodFor ? `The token is good for ${got.goodFor}.` : 'This cluster talks in clear, and its token does not expire: keep it to yourself.'}</p>
          <div className="nd-row">
            <button type="button" className="nd-move" onClick={copy}>Copy the command</button>
            <button type="button" className="nd-move" disabled={busy} onClick={ask}>Another token</button>
            <button type="button" className="nd-move" onClick={() => setGot(null)}>Hide it</button>
          </div>
        </>
      ) : (
        <div className="nd-row"><button type="button" className="nd-move" disabled={busy} onClick={ask}>{busy ? 'Asking' : 'Get a token'}</button></div>
      )}
    </section>
  )
}

// The administrator's password: the cluster's, on every node.
function AdminPassword({ clustered }) {
  const { showToast } = useApp()
  const [open, setOpen] = useState(false)
  const [first, setFirst] = useState('')
  const [again, setAgain] = useState('')
  const [busy, setBusy] = useState(false)
  const short = first.length > 0 && [...first].length < 12
  const differ = again.length > 0 && again !== first
  const close = () => { setOpen(false); setFirst(''); setAgain('') }
  const save = async (e) => {
    e.preventDefault()
    setBusy(true)
    const { said, error } = await change('PUT', '/api/auth/admin-password', { password: first })
    setBusy(false)
    if (error) return showToast(error)
    // The sessions opened with the old one are over, this one too: the
    // node gives another to go on with.
    keepSession(said.token)
    close()
    showToast(`The administrator password was changed. It holds ${said.holds || 'from now on'}`)
  }
  return (
    <section className="nd-how">
      <h2>Administrator password</h2>
      <p>{clustered ? 'One for the whole cluster: it opens the console on every node.' : 'It opens the console of this node.'} Whatever else the administrator has open ends; this session goes on. Users have their own passwords, in Users and roles.</p>
      {!open ? (
        <div className="nd-row"><button type="button" className="nd-move" onClick={() => setOpen(true)}>Change it</button></div>
      ) : (
        <form className="nd-form stack" onSubmit={save}>
          <label><span>New password, 12 characters or more</span>
            <input autoFocus type="password" required minLength={12} value={first} onChange={e => setFirst(e.target.value)} autoComplete="new-password" />
          </label>
          <label><span>The same again</span>
            <input type="password" required value={again} onChange={e => setAgain(e.target.value)} autoComplete="new-password" />
          </label>
          {(short || differ) && <p className="nd-small" role="status">{short ? 'Too short: 12 characters or more.' : 'The two are not the same.'}</p>}
          <div className="nd-row">
            <button type="submit" className="nd-go" disabled={busy || [...first].length < 12 || again !== first}>{busy ? 'Saving' : 'Change the password'}</button>
            <button type="button" className="nd-move" disabled={busy} onClick={close}>Cancel</button>
          </div>
        </form>
      )}
    </section>
  )
}

// One node looked at closely: what it has, what its machines were given,
// and which machines those are.
function NodeDetail({ node, member, clustered, admin, onClose }) {
  const { rules } = useAlertRules()
  const { vms, isLive } = useApp()
  const [given, setGiven] = useState(null)
  const [range, setRange] = useState('hour')
  const usage = useUsage(isLive ? `/api/usage/nodes/${clustered ? encodeURIComponent(bare(node.name)) : 'here'}` : null, range)
  useEffect(() => {
    if (!isLive || !clustered) return
    let stopped = false
    const ask = async () => { const d = await clusterFetch('/api/drs'); if (!stopped && d?.nodes) setGiven(d) }
    ask()
    const timer = setInterval(ask, 5000)
    return () => { stopped = true; clearInterval(timer) }
  }, [isLive, clustered, node.clusterId])

  const [label, tone] = standing(node, member)
  const gone = tone === 'bad'
  const mine = vms.filter(v => clustered ? String(v.ownerId) === String(node.clusterId) : true)
    .sort((a, b) => String(a.name).localeCompare(String(b.name)))
  const on = (v) => v.status === 'RUNNING' || v.status === 'BOOTING'
  const account = given?.nodes.find(n => String(n.id) === String(node.clusterId))
  const gib = (mib) => (mib / 1024).toFixed(1)
  const facts = [
    ['State', label],
    ...(clustered ? [['Role', member?.leader ? 'Leader' : member?.voter === false ? 'Joining' : 'Member']] : []),
    ['Address', bare(node.addr || member?.addr) || 'not known'],
    ...(clustered ? [['Member', String(node.clusterId)]] : []),
    ...(gone ? [] : [
      ['Processor in use', `${Math.round(node.cpu || 0)} % of ${node.cores} threads`],
      ['Memory in use', `${node.memUsedGib.toFixed(1)} of ${node.ram} GiB`],
      ['Up for', node.uptime],
    ]),
    ...(account ? [
      ['Memory given to machines', `${gib(account.memGivenMib)}${account.memMib ? ` of ${gib(account.memMib)}` : ''} GiB, up to ${given.memoryPct} % may be`],
      ['Processors given to machines', `${account.vcpusGiven}${account.cores ? ` on ${account.cores}, up to ${account.cores * given.vcpusPerCore} may be` : ''}`],
      ['Takes new machines', account.takesMachines ? 'Yes' : 'No'],
    ] : []),
    ...(member?.storeSilentSecs != null ? [['Shared store', onStore(member)]] : []),
  ]
  return (
    <section className="nd-detail" aria-label={bare(node.name)}>
      <header>
        <h2>{bare(node.name)}</h2>
        <button type="button" className="nd-move" onClick={onClose}>Close</button>
      </header>
      {gone && <p className="nd-small">It is not answering, so what follows is what the cluster last knew of it.</p>}
      <dl>{facts.map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v}</dd></div>)}</dl>
      <NodeNetwork name={bare(node.name)} addr={bare(member?.addr || node.addr || node.name)} clustered={clustered} admin={admin} gone={gone} />
      <h3 className="nd-used">What it used<RangePicker value={range} onChange={setRange} /></h3>
      <div className="nd-usage"><UsageChart answer={usage.answer} failed={usage.failed} range={range} what={bare(node.name)} marks={marksFor(rules, 'node', [bare(node.name)])} /></div>
      <h3>{mine.length === 0 ? 'No machine is on it' : mine.length === 1 ? 'One machine' : `${mine.length} machines`}{mine.length > 0 && `, ${mine.filter(on).length} running`}</h3>
      {mine.length > 0 && (
        <table className="nd-table nd-inner">
          <thead><tr><th>Name</th><th>State</th><th className="num">vCPU</th><th className="num">Memory</th><th>Disk kept</th></tr></thead>
          <tbody>
            {mine.map(v => (
              <tr key={v.id}>
                <td><strong>{v.name}</strong></td>
                <td>{v.status === 'RUNNING' ? (v.powerState === 'Paused' ? 'Paused' : 'Running') : v.status === 'BOOTING' ? 'Starting' : v.status === 'STOPPED' ? (v.powerState === 'Suspended' ? 'Suspended' : 'Stopped') : v.status === 'UNKNOWN' ? 'Unknown' : v.status === 'RECOVERING' ? 'Recovering' : v.status === 'ERROR' ? 'Error' : v.status}</td>
                <td className="num">{v.cpus}</td>
                <td className="num">{gib(v.mem)} GiB</td>
                <td>{!clustered ? 'On this node' : v.storage === 'shared' ? 'On the shared store' : 'On this node only'}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {clustered && mine.some(v => v.storage !== 'shared') && <p className="nd-small">Machines kept on this node only stay on it when it is emptied, and are not started elsewhere if it is lost.</p>}
    </section>
  )
}

export default function Nodes() {
  const order = useSort('nodes', { name: r => bare(r.node.name), state: r => standing(r.node, r.member)[0], cpu: r => r.node.cpu, mem: r => r.node.mem, vms: r => r.node.vms }, 'name')
  const { nodes, membership, vms, history, lastUpdated, unreachable, isLive, showToast } = useApp()
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)
  // The node somebody is about to empty, until they say yes or no.
  const [asking, setAsking] = useState(null)
  const [busy, setBusy] = useState(false)
  // The node being looked at closely, by what tells it from the others.
  const [looking, setLooking] = useState(null)
  const keyOf = (node) => String(node.clusterId || node.id)
  // The node about to be restarted, switched off or taken out, until yes or no.
  const [power, setPower] = useState(null)
  const [force, setForce] = useState(false)
  const [forget, setForget] = useState(false)
  const ask = (member, what) => { setForce(false); setForget(false); setPower({ member, what }) }

  const act = async () => {
    const { member, what } = power
    const name = bare(nodes.find(n => String(n.clusterId) === String(member.id))?.name || member.addr)
    const at = `/api/nodes/${encodeURIComponent(bare(member.addr))}`
    setBusy(true)
    const { said, error } = what === 'remove'
      ? await change('DELETE', `${at}${forget ? '?forget=true' : ''}`)
      : await change('POST', `${at}/${what}`, { force })
    setBusy(false)
    if (error) { showToast(error); return }
    setPower(null)
    if (what === 'remove') showToast(`${name} is out of the cluster${said.forgotten?.length ? `, and with it ${said.forgotten.join(', ')}` : ''}`)
    else showToast(`${name} is ${said.state}${said.stopping?.length ? `. Shutting down first: ${said.stopping.join(', ')}` : ''}`)
  }

  const tell = async (member, path, done) => {
    setBusy(true)
    try {
      const res = await fetch(`${cluster.url}/api/nodes/${encodeURIComponent(bare(member.addr))}/${path}`, {
        method: 'POST', headers: { Authorization: `Bearer ${cluster.token}` },
      })
      const body = await res.json().catch(() => ({}))
      showToast(res.ok ? done(body) : (body.error || 'The node could not be told'))
    } catch { showToast('The node did not answer') }
    setBusy(false)
    setAsking(null)
  }

  const memberOf = (node) => membership?.members.find(m => String(m.id) === String(node.clusterId))
  const rows = nodes.map(node => ({ node, member: memberOf(node) }))
  const leader = rows.find(r => r.member?.leader)?.node
  const voters = membership ? membership.members.filter(m => m.voter).length : 0
  const down = rows.filter(r => standing(r.node, r.member)[1] === 'bad').length
  const needed = Math.floor(voters / 2) + 1
  // Whether this cluster has a shared store that anyone writes to.
  const hasStore = !!membership?.members.some(m => m.storeSilentSecs != null && m.storeSilentSecs < 45)

  let summary
  if (!isLive) summary = 'No node connected.'
  else if (!membership) summary = 'This node is not part of a cluster.'
  else if (!membership.hasQuorum) summary = `${rows.length} members. No majority active.`
  else summary = `${rows.length} ${rows.length === 1 ? 'member' : 'members'}${leader ? `, led by ${bare(leader.name)}` : ', no leader yet'}.`

  return (
    <div className="nd">
      <style>{CSS}{USAGE_CSS}</style>
      <header className="nd-head">
        <div>
          <h1>Nodes</h1>
          <p>{summary}</p>
        </div>
        {lastUpdated && unreachable && <p className="nd-when">Not reachable. Last seen {fmtTime(lastUpdated)}</p>}
      </header>

      {(() => {
        // What the nodes that answer add up to.
        const up = nodes.filter(n => n.status !== 'UNREACHABLE')
        const cores = up.reduce((a, n) => a + (n.cores || 0), 0)
        const ram = up.reduce((a, n) => a + (n.ram || 0), 0)
        const used = up.reduce((a, n) => a + (n.memUsedGib || 0), 0)
        const measured = up.some(n => n.cpu > 0)
        const cpu = up.length ? up.reduce((a, n) => a + (n.cpu || 0), 0) / up.length : 0
        const held = up.reduce((a, n) => a + (n.vms || 0), 0)
        const healthy = nodes.filter(n => n.status === 'HEALTHY').length
        return (
          <div className="eds-metrics">
            <Card name="Nodes" icon={ICON.nodes} color="var(--teal)" value={nodes.length} pct={nodes.length ? (healthy / nodes.length) * 100 : 0}
              note={nodes.length ? `${healthy} reporting healthy` : 'none reporting'} />
            {measured ? (
              <Card name="CPU in use" icon={ICON.cpu} color="var(--blue)" value={Math.round(cpu)} unit="%" pct={cpu} note={`${cores} threads`}>
                <Trend data={history} dataKey="cpu" color="var(--blue)" />
              </Card>
            ) : (
              <Card name="Processors" icon={ICON.cpu} color="var(--blue)" value={cores} unit=" threads" note={`on ${up.length} ${up.length === 1 ? 'node' : 'nodes'}`} />
            )}
            <Card name="Memory in use" icon={ICON.mem} color="var(--purple)" value={used.toFixed(used < 10 ? 1 : 0)} unit=" GiB" pct={ram ? (used / ram) * 100 : 0} note={`of ${ram} GiB`}>
              <Trend data={history} dataKey="mem" color="var(--purple)" />
            </Card>
            <Card name="Virtual machines" icon={ICON.vm} color="var(--green)" value={held} note={`on ${up.length} ${up.length === 1 ? 'node' : 'nodes'}`} />
          </div>
        )
      })()}

      {membership && <ClusterAddress admin={admin} />}
      {membership && <Security />}

      {membership && !membership.hasQuorum && (
        <p className="nd-alert" role="alert">
          Fewer than {needed} of {voters} members are active. Nothing in the cluster can be changed
          until {needed} are running again. Virtual machines that are running keep running.
        </p>
      )}
      {membership && membership.hasQuorum && down > 0 && (
        <p className="nd-warn" role="status">
          {down} {down === 1 ? 'member is' : 'members are'} not responding. The cluster still has a
          majority{voters - down === needed ? ', but cannot lose another member.' : '.'}
        </p>
      )}

      <div className="nd-scroll">
        <table className="nd-table">
          <thead>
            <tr>{order.th('name', 'Node')}{order.th('state', 'State')}{hasStore && <th>Shared store</th>}<th>Role</th>{order.th('cpu', 'CPU')}{order.th('mem', 'Memory')}{order.th('vms', 'VMs', 'num')}<th>Up for</th>{admin && membership && <th><span className="nd-hide">Service</span></th>}</tr>
          </thead>
          <tbody>
            {order.rows(rows).map(({ node, member }) => {
              const [label, tone, more] = standing(node, member)
              const gone = tone === 'bad'
              // It gives no figures: lost, or away on purpose.
              const silent = gone || node.status === 'UNREACHABLE' || member?.responding === false
              return (
                <tr key={node.clusterId || node.id} className={`${gone ? 'gone' : ''}${looking === keyOf(node) ? ' on' : ''}`}>
                  <td>
                    <div className="nd-named"><button type="button" className="nd-name" aria-expanded={looking === keyOf(node)}
                      onClick={() => setLooking(looking === keyOf(node) ? null : keyOf(node))}>{draw(ICON.nodes, 15)}{bare(node.name)}</button><AlertMark kind="node" subject={bare(node.name)} /></div>
                    {node.addr && bare(node.addr) !== bare(node.name) && <span>{bare(node.addr)}</span>}
                  </td>
                  <td><span className={`nd-pill ${tone}`}>{label}</span>{more && <small className="nd-more">{more}</small>}</td>
                  {hasStore && <td>{onStore(member)}</td>}
                  <td>{!membership ? 'Single node' : member?.leader ? 'Leader' : 'Member'}</td>
                  <td>{silent ? <i>no data</i> : nodes.some(n => n.cpu > 0) ? <Meter pct={node.cpu} note={`${node.cores} threads`} /> : <i>{node.cores} threads</i>}</td>
                  <td>{silent ? <i>no data</i> : <Meter tone="var(--purple)" pct={node.mem} note={`${node.memUsedGib.toFixed(1)} of ${node.ram} GiB`} />}</td>
                  <td className="num">{silent ? '' : node.vms}</td>
                  <td>{silent ? '' : node.uptime}</td>
                  {admin && membership && (
                    <td><div className="nd-acts">
                      {member && !silent && !member.drain && <button type="button" className="nd-move" disabled={busy} onClick={() => setAsking(member)}>Empty</button>}
                      {member && !silent && member.drain?.state === 'draining' && <button type="button" className="nd-move" disabled={busy} onClick={() => tell(member, 'drain/stop', () => `${bare(node.name)} moves nothing more after the machine it is moving`)}>Stop emptying</button>}
                      {member && !silent && !member.off && member.drain && member.drain.state !== 'draining' && <button type="button" className="nd-move" disabled={busy} onClick={() => tell(member, 'resume', () => `${bare(node.name)} is back in service`)}>Put back in service</button>}
                      {member && !silent && !member.off && member.drain?.state === 'drained' && <button type="button" className="nd-move" disabled={busy} onClick={() => ask(member, 'restart')}>Restart</button>}
                      {member && !silent && !member.off && member.drain?.state === 'drained' && <button type="button" className="nd-move" disabled={busy} onClick={() => ask(member, 'shutdown')}>Switch off</button>}
                      {member && member.responding === false && membership.hasQuorum && <button type="button" className="nd-move" disabled={busy} onClick={() => ask(member, 'remove')}>Remove</button>}
                    </div></td>
                  )}
                </tr>
              )
            })}
            {rows.length === 0 && <tr><td colSpan={hasStore ? 8 : 7} className="nd-empty">No node is reporting.</td></tr>}
          </tbody>
        </table>
      </div>

      {rows.filter(r => keyOf(r.node) === looking).map(({ node, member }) => (
        <NodeDetail key={looking} node={node} member={member} clustered={!!membership} admin={admin} onClose={() => setLooking(null)} />
      ))}

      {asking && (
        <section className="nd-ask" role="dialog" aria-label={`Empty ${bare(rows.find(r => r.member === asking)?.node.name || asking.addr)}`}>
          <h2>Empty {bare(rows.find(r => r.member?.id === asking.id)?.node.name || asking.addr)}{whereWords()}?</h2>
          <p>Its machines on the shared store move to the other nodes while they keep running, one after another. Machines with their disk on this node stay where they are. Nothing new is put on the node until you put it back in service.</p>
          <div>
            <button type="button" className="nd-go" disabled={busy} onClick={() => tell(asking, 'drain', (plan) => `Emptying: ${plan.toMove} of ${plan.machines} machines are to move, ${plan.stay} stay`)}>{busy ? 'Starting' : 'Empty it'}</button>
            <button type="button" className="nd-move" disabled={busy} onClick={() => setAsking(null)}>Leave it</button>
          </div>
        </section>
      )}

      {power && (() => {
        const { member, what } = power
        const name = bare(rows.find(r => r.member?.id === member.id)?.node.name || member.addr)
        const running = vms.filter(v => String(v.ownerId) === String(member.id) && (v.status === 'RUNNING' || v.status === 'BOOTING')).map(v => v.name).sort()
        const theirs = vms.filter(v => String(v.ownerId) === String(member.id)).map(v => v.name).sort()
        // With this one away, whether those that answer are still a majority.
        const answering = membership.members.filter(m => m.voter && m.responding !== false && m.id !== member.id).length
        const alone = answering < needed
        const title = what === 'restart' ? `Restart ${name}${whereWords()}?` : what === 'shutdown' ? `Switch off ${name}${whereWords()}?` : `Take ${name} out of the cluster${whereWords().replace(' on ', ' ')}?`
        return (
          <section className="nd-ask nd-care" role="dialog" aria-label={title}>
            <h2>{title}</h2>
            {what === 'restart' && <p>The node shuts down the machines still on it, hands over the lead if it has it, and restarts. When it is back it starts those machines again and stays out of service until you put it back.</p>}
            {what === 'shutdown' && <p>The node shuts down the machines still on it, hands over the lead if it has it, and powers off. Those machines stay stopped until the node is on again. It cannot be switched on from here: that is done at the machine itself.</p>}
            {what === 'remove' && <p>For a node that is lost for good. The cluster stops counting it as a member and stops waiting for it. To come back it has to join again as a new node.</p>}
            {what !== 'remove' && (running.length
              ? <p>Shut down first: <strong>{running.join(', ')}</strong>. Each is asked to shut down and given two minutes; one that has not by then is ended.</p>
              : <p>No machine is running on it.</p>)}
            {what !== 'remove' && alone && (
              <label className="nd-tick"><input type="checkbox" checked={force} onChange={e => setForce(e.target.checked)} />
                <span>With {name} away fewer than {needed} of {voters} members answer: machines go on running, but nothing can be changed and no machine of a lost node is brought back until it returns. Go ahead all the same.</span></label>
            )}
            {what === 'remove' && theirs.length > 0 && (
              <label className="nd-tick"><input type="checkbox" checked={forget} onChange={e => setForget(e.target.checked)} />
                <span>The record still has machines of this node: <strong>{theirs.join(', ')}</strong>. Those whose disk was on the node are gone with it: take them out of the record too. One on the shared store is never taken out this way; move or delete it first.</span></label>
            )}
            <div>
              <button type="button" className="nd-go nd-red" disabled={busy || (what !== 'remove' && alone && !force)} onClick={act}>{busy ? 'Asking' : what === 'restart' ? 'Restart it' : what === 'shutdown' ? 'Switch it off' : 'Take it out'}</button>
              <button type="button" className="nd-move" disabled={busy} onClick={() => setPower(null)}>Leave it</button>
            </div>
          </section>
        )
      })()}

      {rows.filter(r => r.member?.drain?.stays?.length).map(({ node, member }) => (
        <section key={member.id} className="nd-stays">
          <h2>{member.drain.stays.length === 1 ? 'One machine' : `${member.drain.stays.length} machines`} stayed on {bare(node.name)}</h2>
          <ul>{member.drain.stays.map(s => <li key={s.name}><strong>{s.name}</strong> {s.why}</li>)}</ul>
        </section>
      ))}

      {membership && <Timing hasStore={hasStore} />}

      {membership && admin && <AddNode />}
      {isLive && admin && <AdminPassword clustered={!!membership} />}

      {isLive && !membership && (
        <section className="nd-how">
          <h2>Make it a cluster</h2>
          <p>A cluster is three or more nodes that keep one shared record of what runs where, and carry on when one of them stops. Run this on the node, with the address the other nodes reach it at:</p>
          <pre>caiman-api cluster init --addr http://THIS-NODE:8765</pre>
          <p>It prints the command to run on each node you add.</p>
        </section>
      )}
    </div>
  )
}

function Meter({ pct, note, tone = 'var(--blue)' }) {
  const value = Math.max(0, Math.min(100, pct || 0))
  return (
    <div className="nd-meter">
      <div className="nd-track"><div style={{ width: `${value}%`, background: value > 85 ? 'var(--red)' : value > 65 ? 'var(--amber)' : tone }} /></div>
      <b>{Math.round(value)}%</b>
      <span>{note}</span>
    </div>
  )
}

const CSS = `
${EDS_CSS}
.nd { height: 100%; overflow-y: auto; padding: 16px 20px 24px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.nd h1, .nd h2, .nd p, .nd pre { margin: 0; }
.nd-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 16px; }
.nd-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.nd-head { margin-bottom: 12px; }
.nd .eds-metrics { grid-template-columns: repeat(4, minmax(0, 1fr)); }
@media (max-width: 900px) { .nd .eds-metrics { grid-template-columns: 1fr 1fr; } }
.nd-head p { color: var(--dim); font-size: 13px; }
.nd-when { font-variant-numeric: tabular-nums; white-space: nowrap; padding-top: 12px; }

.nd-alert, .nd-warn { border-radius: 8px; padding: 12px 16px; margin-bottom: 14px; font-size: 13px; max-width: 76ch; }
.nd-alert { border: 1px solid var(--red); background: color-mix(in srgb, var(--red) 12%, transparent); font-weight: 500; }
.nd-warn { border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }

.nd-scroll { overflow-x: auto; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; }
.nd-table { width: 100%; border-collapse: collapse; }
.nd-table th { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); background: var(--panel2); text-align: left; padding: 9px 16px; white-space: nowrap; color: var(--dim); border-bottom: 1px solid var(--line); }
.nd-table td { padding: 9px 16px; border-top: 1px solid var(--line); white-space: nowrap; vertical-align: middle; }
.nd-table .num { text-align: right; font-variant-numeric: tabular-nums; }
.nd-table td strong { display: block; font-weight: 700; }
.nd-table td span { color: var(--dim); font-size: 12.5px; font-family: 'IBM Plex Mono', monospace; }
.nd-table td i { color: var(--faint); font-style: normal; }
.nd-table tr.gone td strong { color: var(--dim); }
.nd-empty { color: var(--dim); text-align: center; padding: 28px 16px; }

.nd-pill { display: inline-flex; align-items: center; gap: 6px; height: 20px; font-size: 12px; font-weight: 600; padding: 0 8px 0 7px; border-radius: 5px; border: 0; background: color-mix(in srgb, currentColor 15%, transparent); font-family: inherit !important; }
.nd-pill::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: currentColor; }
.nd-more { display: block; color: var(--dim); font-size: 12px; margin-top: 3px; font-variant-numeric: tabular-nums; }
.nd-pill.good { color: var(--green) !important; }
.nd-pill.bad { color: var(--red) !important; }
.nd-pill.wait { color: var(--dim) !important; }

.nd-meter { display: grid; grid-template-columns: 96px auto; column-gap: 10px; align-items: center; }
@media (max-width: 1320px) { .nd-table th, .nd-table td { padding-left: 8px; padding-right: 8px; } .nd-table th:first-child, .nd-table td:first-child { padding-left: 14px; } .nd-meter { grid-template-columns: 48px auto; column-gap: 8px; } }
.nd-track { height: 4px; border-radius: 2px; background: var(--line); overflow: hidden; }
.nd-track div { height: 100%; border-radius: 2px; }
.nd-track div.hot { background: var(--red); }
.nd-meter b { font-weight: 500; font-variant-numeric: tabular-nums; }
.nd-meter span { grid-column: 1 / -1; font-family: inherit !important; }

.nd-hide { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
.nd-table td .nd-move { margin-left: 0; }
.nd-ask, .nd-stays { margin-top: 16px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 16px 18px; max-width: 76ch; }
.nd-ask { border-color: var(--green); }
.nd-ask.nd-care { border-color: var(--red); }
.nd-ask p + p { margin-top: 8px; }
.nd-go.nd-red { background: var(--red); border-color: var(--red); }
.nd-tick { display: flex; gap: 8px; align-items: flex-start; margin-top: 10px; color: var(--text); }

.nd-acts { display: flex; flex-direction: column; gap: 4px; align-items: flex-start; }
.nd-ask h2, .nd-stays h2 { font-size: 15px; font-weight: 700; margin-bottom: 6px; }
.nd-ask p { color: var(--dim); }
.nd-ask div { display: flex; gap: 8px; margin-top: 12px; }
.nd-go { font: inherit; font-size: 13px; font-weight: 600; color: #fff; background: var(--green); border: 1px solid var(--green); border-radius: 6px; height: 28px; padding: 0 14px; cursor: pointer; }
.nd-go:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-ask .nd-move { margin-left: 0; }
.nd-stays ul { margin: 0; padding-left: 18px; color: var(--dim); }
.nd-stays li { margin-top: 4px; white-space: normal; }
.nd-stays li strong { color: var(--text); }
.nd-addr { color: var(--dim); max-width: 86ch; margin-bottom: 14px !important; }
.nd-name { font: inherit; font-weight: 700; color: var(--text); background: none; border: 0; padding: 0; cursor: pointer; display: flex; align-items: center; gap: 8px; text-align: left; }
.nd-name svg { color: var(--teal); flex: none; }
.nd-named { display: flex; align-items: center; }
.nd-table tr.gone .nd-name svg { color: var(--faint); }
.nd-name:hover { text-decoration: underline; text-decoration-color: var(--green); text-underline-offset: 3px; }
.nd-name:focus-visible, .nd input:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-table tr.on td { background: color-mix(in srgb, var(--green) 10%, transparent); }
.nd-detail { margin-top: 16px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 16px 18px; }
.nd-detail header { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 8px; }
.nd-detail h2 { font-size: 15px; font-weight: 700; }
.nd-detail h3 { font-size: 13px; font-weight: 700; margin: 16px 0 6px; }
.nd-detail h3.nd-used { display: flex; align-items: center; margin-top: 18px; }
.nd-usage { display: flex; height: 268px; margin-bottom: 4px; }
.nd-detail dl { margin: 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(300px, 1fr)); column-gap: 28px; }
.nd-detail dl div { display: flex; justify-content: space-between; gap: 16px; padding: 7px 0; border-top: 1px solid var(--line); }
.nd-detail dt { color: var(--dim); }
.nd-detail dd { margin: 0; font-weight: 500; text-align: right; font-variant-numeric: tabular-nums; }
.nd-inner td, .nd-inner th { padding: 8px 12px 8px 0; }
.nd-small { color: var(--dim); font-size: 13px; margin-top: 8px !important; max-width: 76ch; }
.nd-form { display: flex; flex-wrap: wrap; align-items: flex-end; gap: 8px; margin-top: 10px; }
.nd-form.stack { flex-direction: column; align-items: stretch; max-width: 380px; }
.nd-form label { display: grid; gap: 4px; font-size: 13px; color: var(--dim); }
.nd-form .nd-small { flex-basis: 100%; }
.nd-form .nd-move { margin-left: 0; }
.nd input { font: inherit; font-size: 13px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; padding: 6px 10px; min-width: 220px; }
.nd .nd-tick input { margin-top: 4px; flex: none; min-width: 0; padding: 0; }
.nd-row { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 10px; }
.nd-row .nd-move { margin-left: 0; }
.nd-go:disabled, .nd-move:disabled { opacity: .6; cursor: default; }
.nd-how pre { white-space: pre-wrap; overflow-wrap: anywhere; user-select: all; }
.nd-plain { color: var(--text); }
.nd-move { font: inherit; font-size: 13px; font-weight: 600; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; height: 28px; padding: 0 12px; margin-left: 6px; cursor: pointer; }
.nd-move:hover:not(:disabled) { background: var(--panel2); }
.nd-move:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-addr strong { color: var(--text); font-variant-numeric: tabular-nums; }
.nd-addr code { font-family: 'IBM Plex Mono', monospace; font-size: 12.5px; color: var(--text); background: var(--panel); border: 1px solid var(--line); border-radius: 6px; padding: 1px 6px; }

.nd-timing { margin-top: 28px; }
.nd-timing h2 { font-size: 15px; font-weight: 700; margin-bottom: 4px; }
.nd-timing > p { color: var(--dim); max-width: 76ch; }
.nd-timing > p.nd-warn { color: var(--text); margin-top: 14px; }
.nd-note { margin-top: 10px; font-size: 13px; }
.nd-profiles { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; margin-top: 14px; }
.nd-profiles button { font: inherit; text-align: left; color: var(--text); background: var(--panel); border: 1px solid var(--line);
  border-radius: 8px; padding: 14px 16px; cursor: pointer; display: flex; flex-direction: column; gap: 6px; }
.nd-profiles button:disabled { cursor: default; }
.nd-profiles button.on { border-color: var(--green); box-shadow: inset 0 0 0 1px var(--green); }
.nd-profiles button:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-profiles strong { font-size: 14px; }
.nd-profiles span { color: var(--dim); font-size: 13px; min-height: 3.9em; }
.nd-profiles dl { margin: 6px 0 0; display: grid; gap: 4px; }
.nd-profiles dl div { display: flex; justify-content: space-between; gap: 12px; font-size: 12.5px; border-top: 1px solid var(--line); padding-top: 4px; }
.nd-profiles dt { color: var(--dim); }
.nd-profiles dd { margin: 0; font-variant-numeric: tabular-nums; font-weight: 700; white-space: nowrap; }
@media (max-width: 900px) { .nd-profiles { grid-template-columns: 1fr; } .nd-profiles span { min-height: 0; } }

.nd-how { margin-top: 24px; max-width: 68ch; }
.nd-how h2 { font-size: 15px; font-weight: 700; margin-bottom: 6px; }
.nd-how p { color: var(--dim); }
.nd-how pre { margin: 10px 0; padding: 12px 14px; background: var(--panel); border: 1px solid var(--line); border-radius: 8px;
  font-family: 'IBM Plex Mono', monospace; font-size: 13px; overflow-x: auto; }

@media (max-width: 720px) {
  .nd { padding: 16px; }
  .nd-head { flex-direction: column; gap: 4px; }
  .nd-when { padding-top: 0; }
}
`
