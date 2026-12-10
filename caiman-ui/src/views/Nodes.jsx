import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { getActiveCluster, decodeTokenInfo } from '../components/clusters/ClusterStore.js'

// An address without its scheme. A member that cannot be asked its name is
// known only by its address.
const bare = (text) => String(text || '').replace(/^https?:\/\//, '')

// What the leader says about a member, in words.
function standing(node, member) {
  // Whether it is the leader that has lost it or this node that cannot
  // reach it, the administrator's question is the same: is it working.
  // Stopped on purpose by its administrator: nobody takes its machines.
  if (member?.maintenance && (node.status === 'UNREACHABLE' || member?.responding === false)) return ['In maintenance', 'wait']
  if (node.status === 'UNREACHABLE' || member?.responding === false) return ['Not responding', 'bad']
  if (member && !member.voter) return ['Joining', 'wait']
  // Being emptied, or emptied: it runs, and nothing new is put on it.
  const drain = member?.drain
  if (drain?.state === 'draining') return [`Emptying, ${drain.moved} of ${drain.total} moved`, 'wait']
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
  const admin = decodeTokenInfo(cluster?.token || '')?.role === 'admin'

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
  const admin = decodeTokenInfo(cluster?.token || '')?.role === 'admin'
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
function ClusterAddress() {
  const { isLive } = useApp()
  const [got, setGot] = useState(null)
  useEffect(() => {
    if (!isLive) return
    let stopped = false
    const ask = async () => { const a = await clusterFetch('/api/cluster/address'); if (!stopped && a) setGot(a) }
    ask()
    const timer = setInterval(ask, 3000)
    return () => { stopped = true; clearInterval(timer) }
  }, [isLive])
  if (!got?.clustered) return null
  if (!got.address) {
    return (
      <p className="nd-addr">
        This cluster has no address of its own, so the console is lost with the node you reach it through.
        Give it one, on any node: <code>caiman-api cluster address 10.0.0.50</code>
      </p>
    )
  }
  const here = window.location.hostname === got.address
  return (
    <p className="nd-addr">
      Cluster address <strong>{got.address}</strong>{got.heldBy ? <>, on {got.heldBy} now.</> : <>. No node holds it: there is no majority.</>}
      {' '}{here
        ? 'You are using it: if that node stops, this console carries on from another.'
        : 'Open the console there and it stays reachable when a node stops.'}
    </p>
  )
}

export default function Nodes() {
  const { nodes, membership, lastUpdated, unreachable, isLive, showToast } = useApp()
  const cluster = getActiveCluster()
  const admin = decodeTokenInfo(cluster?.token || '')?.role === 'admin'
  // The node somebody is about to empty, until they say yes or no.
  const [asking, setAsking] = useState(null)
  const [busy, setBusy] = useState(false)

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
      <style>{CSS}</style>
      <header className="nd-head">
        <div>
          <h1>Nodes</h1>
          <p>{summary}</p>
        </div>
        {lastUpdated && <p className="nd-when">{unreachable ? 'Not reachable. Last seen ' : 'Updated '}{lastUpdated.toLocaleTimeString()}</p>}
      </header>

      {membership && <ClusterAddress />}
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
            <tr><th>Node</th><th>State</th>{hasStore && <th>Shared store</th>}<th>Role</th><th>CPU</th><th>Memory</th><th className="num">VMs</th><th>Up for</th>{admin && membership && <th><span className="nd-hide">Service</span></th>}</tr>
          </thead>
          <tbody>
            {rows.map(({ node, member }) => {
              const [label, tone] = standing(node, member)
              const gone = tone === 'bad'
              return (
                <tr key={node.clusterId || node.id} className={gone ? 'gone' : ''}>
                  <td>
                    <strong>{bare(node.name)}</strong>
                    {node.addr && bare(node.addr) !== bare(node.name) && <span>{bare(node.addr)}</span>}
                  </td>
                  <td><span className={`nd-pill ${tone}`}>{label}</span></td>
                  {hasStore && <td>{onStore(member)}</td>}
                  <td>{!membership ? 'Single node' : member?.leader ? 'Leader' : 'Member'}</td>
                  <td>{gone ? <i>no data</i> : <Meter pct={node.cpu} note={`${node.cores} threads`} />}</td>
                  <td>{gone ? <i>no data</i> : <Meter pct={node.mem} note={`${node.memUsedGib.toFixed(1)} of ${node.ram} GiB`} />}</td>
                  <td className="num">{gone ? '' : node.vms}</td>
                  <td>{gone ? '' : node.uptime}</td>
                  {admin && membership && (
                    <td>
                      {member && !gone && !member.drain && <button type="button" className="nd-move" disabled={busy} onClick={() => setAsking(member)}>Empty</button>}
                      {member && !gone && member.drain?.state === 'draining' && <button type="button" className="nd-move" disabled={busy} onClick={() => tell(member, 'drain/stop', () => `${bare(node.name)} moves nothing more after the machine it is moving`)}>Stop emptying</button>}
                      {member && !gone && member.drain && member.drain.state !== 'draining' && <button type="button" className="nd-move" disabled={busy} onClick={() => tell(member, 'resume', () => `${bare(node.name)} is back in service`)}>Put back in service</button>}
                    </td>
                  )}
                </tr>
              )
            })}
            {rows.length === 0 && <tr><td colSpan={hasStore ? 8 : 7} className="nd-empty">No node is reporting.</td></tr>}
          </tbody>
        </table>
      </div>

      {asking && (
        <section className="nd-ask" role="dialog" aria-label={`Empty ${bare(rows.find(r => r.member === asking)?.node.name || asking.addr)}`}>
          <h2>Empty {bare(rows.find(r => r.member?.id === asking.id)?.node.name || asking.addr)}?</h2>
          <p>Its machines on the shared store move to the other nodes while they keep running, one after another. Machines with their disk on this node stay where they are. Nothing new is put on the node until you put it back in service.</p>
          <div>
            <button type="button" className="nd-go" disabled={busy} onClick={() => tell(asking, 'drain', (plan) => `Emptying: ${plan.toMove} of ${plan.machines} machines are to move, ${plan.stay} stay`)}>{busy ? 'Starting' : 'Empty it'}</button>
            <button type="button" className="nd-move" disabled={busy} onClick={() => setAsking(null)}>Leave it</button>
          </div>
        </section>
      )}

      {rows.filter(r => r.member?.drain?.stays?.length).map(({ node, member }) => (
        <section key={member.id} className="nd-stays">
          <h2>{member.drain.stays.length === 1 ? 'One machine' : `${member.drain.stays.length} machines`} stayed on {bare(node.name)}</h2>
          <ul>{member.drain.stays.map(s => <li key={s.name}><strong>{s.name}</strong> {s.why}</li>)}</ul>
        </section>
      ))}

      {membership && <Timing hasStore={hasStore} />}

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

function Meter({ pct, note }) {
  const value = Math.max(0, Math.min(100, pct || 0))
  return (
    <div className="nd-meter">
      <div className="nd-track"><div style={{ width: `${value}%` }} className={value > 85 ? 'hot' : ''} /></div>
      <b>{Math.round(value)}%</b>
      <span>{note}</span>
    </div>
  )
}

const CSS = `
.nd { height: 100%; overflow-y: auto; padding: 20px 24px 32px; background: var(--bg); color: var(--text);
  font-family: Roboto, system-ui, sans-serif; font-size: 15px; line-height: 1.45; }
.nd h1, .nd h2, .nd p, .nd pre { margin: 0; }
.nd-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 16px; }
.nd-head h1 { font-size: 30px; font-weight: 700; letter-spacing: -0.01em; }
.nd-head p { color: var(--dim); font-size: 14.5px; }
.nd-when { font-variant-numeric: tabular-nums; white-space: nowrap; padding-top: 12px; }

.nd-alert, .nd-warn { border-radius: 10px; padding: 12px 16px; margin-bottom: 14px; font-size: 15px; max-width: 76ch; }
.nd-alert { border: 1px solid var(--red); background: color-mix(in srgb, var(--red) 12%, transparent); font-weight: 500; }
.nd-warn { border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }

.nd-scroll { overflow-x: auto; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; }
.nd-table { width: 100%; border-collapse: collapse; }
.nd-table th { text-align: left; font-size: 13.5px; font-weight: 700; color: var(--dim); padding: 12px 16px; white-space: nowrap; }
.nd-table td { padding: 12px 16px; border-top: 1px solid var(--line); white-space: nowrap; vertical-align: middle; }
.nd-table .num { text-align: right; font-variant-numeric: tabular-nums; }
.nd-table td strong { display: block; font-weight: 700; }
.nd-table td span { color: var(--dim); font-size: 13.5px; font-family: 'Roboto Mono', monospace; }
.nd-table td i { color: var(--faint); font-style: normal; }
.nd-table tr.gone td strong { color: var(--dim); }
.nd-empty { color: var(--dim); text-align: center; padding: 28px 16px; }

.nd-pill { display: inline-block; font-size: 13.5px; font-weight: 700; padding: 2px 10px; border-radius: 999px; border: 1px solid; font-family: inherit !important; }
.nd-pill.good { color: var(--green) !important; border-color: color-mix(in srgb, var(--green) 55%, transparent); }
.nd-pill.bad { color: var(--red) !important; border-color: var(--red); background: color-mix(in srgb, var(--red) 10%, transparent); }
.nd-pill.wait { color: var(--dim) !important; border-color: var(--line2); }

.nd-meter { display: grid; grid-template-columns: 96px auto; column-gap: 10px; align-items: center; }
.nd-track { height: 6px; border-radius: 3px; background: var(--line); overflow: hidden; }
.nd-track div { height: 100%; background: var(--green); border-radius: 3px; }
.nd-track div.hot { background: var(--red); }
.nd-meter b { font-weight: 500; font-variant-numeric: tabular-nums; }
.nd-meter span { grid-column: 1 / -1; font-family: inherit !important; }

.nd-hide { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
.nd-table td .nd-move { margin-left: 0; }
.nd-ask, .nd-stays { margin-top: 16px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 16px 18px; max-width: 76ch; }
.nd-ask { border-color: var(--green); }
.nd-ask h2, .nd-stays h2 { font-size: 17px; font-weight: 700; margin-bottom: 6px; }
.nd-ask p { color: var(--dim); }
.nd-ask div { display: flex; gap: 8px; margin-top: 12px; }
.nd-go { font: inherit; font-size: 14px; font-weight: 700; color: #fff; background: var(--green); border: 1px solid var(--green); border-radius: 8px; padding: 4px 14px; cursor: pointer; }
.nd-go:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-ask .nd-move { margin-left: 0; }
.nd-stays ul { margin: 0; padding-left: 18px; color: var(--dim); }
.nd-stays li { margin-top: 4px; white-space: normal; }
.nd-stays li strong { color: var(--text); }
.nd-addr { color: var(--dim); max-width: 86ch; margin-bottom: 14px !important; }
.nd-plain { color: var(--text); }
.nd-move { font: inherit; font-size: 14px; font-weight: 700; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 8px; padding: 4px 12px; margin-left: 6px; cursor: pointer; }
.nd-move:hover:not(:disabled) { border-color: var(--green); }
.nd-move:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-addr strong { color: var(--text); font-variant-numeric: tabular-nums; }
.nd-addr code { font-family: 'Roboto Mono', monospace; font-size: 13.5px; color: var(--text); background: var(--panel); border: 1px solid var(--line); border-radius: 6px; padding: 1px 6px; }

.nd-timing { margin-top: 28px; }
.nd-timing h2 { font-size: 19px; font-weight: 700; margin-bottom: 4px; }
.nd-timing > p { color: var(--dim); max-width: 76ch; }
.nd-timing > p.nd-warn { color: var(--text); margin-top: 14px; }
.nd-note { margin-top: 10px; font-size: 14px; }
.nd-profiles { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; margin-top: 14px; }
.nd-profiles button { font: inherit; text-align: left; color: var(--text); background: var(--panel); border: 1px solid var(--line);
  border-radius: 10px; padding: 14px 16px; cursor: pointer; display: flex; flex-direction: column; gap: 6px; }
.nd-profiles button:disabled { cursor: default; }
.nd-profiles button.on { border-color: var(--green); box-shadow: inset 0 0 0 1px var(--green); }
.nd-profiles button:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nd-profiles strong { font-size: 16px; }
.nd-profiles span { color: var(--dim); font-size: 14px; min-height: 3.9em; }
.nd-profiles dl { margin: 6px 0 0; display: grid; gap: 4px; }
.nd-profiles dl div { display: flex; justify-content: space-between; gap: 12px; font-size: 13.5px; border-top: 1px solid var(--line); padding-top: 4px; }
.nd-profiles dt { color: var(--dim); }
.nd-profiles dd { margin: 0; font-variant-numeric: tabular-nums; font-weight: 700; white-space: nowrap; }
@media (max-width: 900px) { .nd-profiles { grid-template-columns: 1fr; } .nd-profiles span { min-height: 0; } }

.nd-how { margin-top: 24px; max-width: 68ch; }
.nd-how h2 { font-size: 19px; font-weight: 700; margin-bottom: 6px; }
.nd-how p { color: var(--dim); }
.nd-how pre { margin: 10px 0; padding: 12px 14px; background: var(--panel); border: 1px solid var(--line); border-radius: 8px;
  font-family: 'Roboto Mono', monospace; font-size: 14px; overflow-x: auto; }

@media (max-width: 720px) {
  .nd { padding: 16px; }
  .nd-head { flex-direction: column; gap: 4px; }
  .nd-when { padding-top: 0; }
}
`
