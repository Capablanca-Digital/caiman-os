import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { getActiveCluster, decodeTokenInfo } from '../components/clusters/ClusterStore.js'
import { draw, ICON, Card, EDS_CSS, useSort } from '../components/eds.jsx'

// Networks a virtual machine can be put on, besides its node's own behind
// NAT: the site's networks, reached through a bridge on each node.

export default function Networks() {
  const order = useSort('networks', { name: n => n.name, vlan: n => n.vlan, range: n => n.cidr, machines: n => n.machines }, 'name')
  const { isLive, showToast } = useApp()
  const [got, setGot] = useState(null)
  const [inner, setInner] = useState(null)
  const [form, setForm] = useState({ name: '', vlan: '', cidr: '', gateway: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const cluster = getActiveCluster()
  const admin = decodeTokenInfo(cluster?.token || '')?.role === 'admin'

  const ask = async () => {
    const d = await clusterFetch('/api/networks'); if (d) setGot(d)
    const o = await clusterFetch('/api/cluster/overlay'); if (o) setInner(o)
  }
  useEffect(() => {
    if (!isLive) return
    ask()
    const timer = setInterval(ask, 5000)
    return () => clearInterval(timer)
  }, [isLive])

  const call = async (method, path, body) => {
    const res = await fetch(`${cluster.url}${path}`, {
      method,
      headers: { Authorization: `Bearer ${cluster.token}`, 'content-type': 'application/json' },
      body: body ? JSON.stringify(body) : undefined,
    })
    const answer = await res.json().catch(() => ({}))
    if (!res.ok) throw new Error(answer.error || 'The node refused')
    return answer
  }

  const create = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      const body = { name: form.name }
      if (form.vlan !== '') body.vlan = Number(form.vlan)
      if (form.cidr.trim()) body.cidr = form.cidr.trim()
      if (form.gateway.trim()) body.gateway = form.gateway.trim()
      await call('POST', '/api/networks', body)
      setForm({ name: '', vlan: '', cidr: '', gateway: '' })
      await ask()
    } catch (err) { setError(err.message) }
    setBusy(false)
  }

  const remove = async (name) => {
    try { await call('DELETE', `/api/networks/${encodeURIComponent(name)}`); await ask() }
    catch (err) { showToast(err.message) }
  }

  const set = (k) => (e) => setForm(f => ({ ...f, [k]: e.target.value }))
  const networks = got?.networks || []

  let summary
  const innerNodes = inner?.nodes || []
  const joined = !!inner?.on && innerNodes.length > 1
  const reaching = innerNodes.filter(n => n.overlay?.state === 'up')
  const notReaching = innerNodes.filter(n => n.overlay?.state !== 'up')
  if (!isLive) summary = 'No node connected.'
  else if (!got) summary = 'Asking the node.'
  else if (networks.length === 0) summary = joined ? 'Every virtual machine is on the cluster’s internal network, behind NAT.' : 'Every virtual machine is on its node’s own network, behind NAT.'
  else summary = `${networks.length} ${networks.length === 1 ? 'network' : 'networks'} of the site, besides ${joined ? 'the cluster’s internal one' : 'each node’s own'} behind NAT.`

  return (
    <div className="nw">
      <style>{CSS}</style>
      <header className="nw-head">
        <h1>Networks</h1>
        <p>{summary}</p>
      </header>

      {got && !got.here && (
        <p className="nw-warn" role="status">
          The node you are signed in to has no bridge named <code>{got.bridge}</code>, so it cannot put a virtual machine on
          any of these. The bridge is made in the node's own network set-up, with its physical interface in it.
        </p>
      )}

      {got && (
        <div className="eds-metrics">
          <Card name="Site networks" icon={ICON.net} color="var(--blue)" value={networks.length}
            note={networks.length === 0 ? 'none added' : `${networks.filter(n => n.vlan != null).length} on a VLAN`} />
          <Card name="Machines on them" icon={ICON.vm} color="var(--green)" value={networks.reduce((n, x) => n + (x.machines || 0), 0)}
            note={joined ? 'the rest are on the internal network' : 'the rest are on their node’s own'} />
          {joined && (
            <Card name="Internal network" icon={ICON.link} color={notReaching.length ? 'var(--amber)' : 'var(--teal)'} value={reaching.length} unit={` of ${innerNodes.length} nodes`}
              pct={(reaching.length / innerNodes.length) * 100} note={`${inner.network}, VXLAN`} />
          )}
          <Card name="Site bridge" icon={ICON.swap} color={got.here ? 'var(--purple)' : 'var(--amber)'} value={got.here ? 'Ready' : 'Missing'}
            note={`${got.bridge} on this node`} />
        </div>
      )}

      {joined && (
        <div className="nw-panel">
          <div className="eds-band"><h2>Internal network</h2><span>between the nodes</span></div>
          <table>
            <thead><tr><th>Name</th><th>Range</th><th>Gateway</th><th>Between nodes</th><th>Nodes it reaches</th></tr></thead>
            <tbody>
              <tr>
                <th scope="row"><span className="eds-name">{draw(ICON.link)}<span>default</span></span></th>
                <td>{inner.network}</td>
                <td>{inner.gateway}<small>The same on every node. Each machine goes out through the node it is on.</small></td>
                <td>VXLAN tunnel, not encrypted<small>New machines use frames of {inner.guest_mtu} bytes.</small></td>
                <td>
                  {reaching.length ? reaching.map(n => n.name).join(', ') : 'none'}
                  {notReaching.map(n => <small key={n.id}>Not {n.name}{n.overlay?.why ? `: ${n.overlay.why}` : ''}</small>)}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      )}

      {networks.length > 0 && (
        <div className="nw-panel">
          <div className="eds-band"><h2>Site networks</h2><span>{networks.length}</span></div>
          <table>
            <thead><tr>{order.th('name', 'Name')}{order.th('vlan', 'VLAN')}{order.th('range', 'Range')}<th>Gateway</th>{order.th('machines', 'Machines')}<th>Nodes that carry it</th>{admin && <th><span className="nw-sr">Remove</span></th>}</tr></thead>
            <tbody>
              {order.rows(networks).map(n => (
                <tr key={n.name}>
                  <th scope="row"><span className="eds-name">{draw(ICON.net)}<span>{n.name}</span></span></th>
                  <td>{n.vlan != null ? <span className="nw-vlan">{n.vlan}</span> : <span className="nw-none">none</span>}</td>
                  <td>{n.cidr || 'the site’s DHCP'}</td>
                  <td>{n.gateway || 'none'}</td>
                  <td>{n.machines}</td>
                  <td>
                    {n.nodes.length ? n.nodes.join(', ') : 'none'}
                    {n.nodesWithout.length > 0 && <small>Not {n.nodesWithout.join(', ')}</small>}
                  </td>
                  {admin && <td><button type="button" disabled={n.machines > 0} title={n.machines > 0 ? 'It has virtual machines on it' : undefined} onClick={() => remove(n.name)}>Remove</button></td>}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {admin && isLive && (
        <form className="nw-new" onSubmit={create}>
          <div className="eds-band"><h2>Add a network</h2></div>
          <p>A virtual machine on it is on your own network, with an address that is the same on whichever node runs it.</p>
          <div className="nw-fields">
            <label>Name<input value={form.name} onChange={set('name')} placeholder="servers" required /></label>
            <label><span>VLAN <em>optional</em></span><input value={form.vlan} onChange={set('vlan')} inputMode="numeric" placeholder="20" /></label>
            <label><span>Range <em>for fixed addresses</em></span><input value={form.cidr} onChange={set('cidr')} placeholder="10.0.20.0/24" /></label>
            <label><span>Gateway <em>optional</em></span><input value={form.gateway} onChange={set('gateway')} placeholder="10.0.20.1" /></label>
          </div>
          {error && <p className="nw-error" role="alert">{error}</p>}
          <button type="submit" disabled={busy || !form.name.trim()}>Add the network</button>
        </form>
      )}
    </div>
  )
}

const CSS = `${EDS_CSS}
.nw { height: 100%; overflow-y: auto; padding: 22px 28px 32px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.nw h1, .nw h2, .nw p { margin: 0; }
.nw-head { margin-bottom: 16px; }
.nw-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.nw-head p { color: var(--dim); font-size: 13px; }
.nw-warn { border-radius: 8px; padding: 12px 16px; margin-bottom: 14px !important; max-width: 80ch;
  border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }
.nw code { font-family: 'IBM Plex Mono', monospace; font-size: 12.5px; }
.nw-panel { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; overflow-x: auto; margin-bottom: 12px; }
.nw .eds-metrics { grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); }
.nw-vlan { font-family: 'IBM Plex Mono', monospace; font-size: 12px; padding: 2px 7px; border-radius: 5px; color: var(--blue); background: color-mix(in srgb, var(--blue) 14%, transparent); }
.nw-none { color: var(--faint); }
.nw tbody tr:hover > th, .nw tbody tr:hover > td { background: color-mix(in srgb, var(--panel2) 55%, transparent); }
.nw table { width: 100%; border-collapse: collapse; }
.nw thead th { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--dim); background: var(--panel2); text-align: left;    padding: 9px 14px; border-bottom: 1px solid var(--line); white-space: nowrap; }
.nw tbody th, .nw tbody td { padding: 10px 14px; border-top: 1px solid var(--line); text-align: left; vertical-align: top; font-variant-numeric: tabular-nums; }
.nw tbody tr:first-child th, .nw tbody tr:first-child td { border-top: 0; }
.nw tbody th { font-weight: 700; }
.nw td small { display: block; color: var(--dim); font-size: 12px; }
.nw button { font: inherit; font-size: 13px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; padding: 5px 12px; cursor: pointer; }
.nw button:disabled { opacity: .5; cursor: default; }
.nw button:focus-visible, .nw input:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.nw-new { margin-top: 12px; max-width: 980px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding-bottom: 14px; }
.nw-new > p { color: var(--dim); max-width: 76ch; margin: 12px 16px 12px; }
.nw-new > button, .nw-new > .nw-error { margin-left: 16px; }
.nw-fields { padding: 0 16px; display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; margin-bottom: 14px; }
.nw label { display: flex; flex-direction: column; gap: 5px; font-size: 13px; font-weight: 500; }
.nw label em { font-style: normal; font-weight: 400; color: var(--dim); }
.nw input { font: inherit; padding: 8px 10px; border-radius: 6px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); min-width: 0; }
.nw-new button[type=submit] { font-weight: 600; height: 34px; padding: 0 16px; background: var(--green); border-color: var(--green); color: var(--on-green); }
.nw-error { color: var(--red); margin-bottom: 12px !important; }
.nw-sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }
@media (max-width: 760px) { .nw { padding: 16px; } .nw-fields { grid-template-columns: 1fr 1fr; } }
`
