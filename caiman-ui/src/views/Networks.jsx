import { useEffect, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { getActiveCluster, isAdministrator } from '../components/clusters/ClusterStore.js'
import { draw, ICON, Card, EDS_CSS, useSort } from '../components/eds.jsx'

// Networks a virtual machine can be put on, besides its node's own behind
// NAT: the site's networks, reached through a bridge on each node, and
// the internal networks with a name, which Caimanos carries between the
// nodes itself.

export default function Networks() {
  const order = useSort('networks', { name: n => n.name, vlan: n => n.vlan, range: n => n.cidr, machines: n => n.machines }, 'name')
  const { isLive, showToast } = useApp()
  const [got, setGot] = useState(null)
  const [inner, setInner] = useState(null)
  const [form, setForm] = useState({ kind: 'site', name: '', vlan: '', cidr: '', gateway: '', closed: false })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  // What a node answered when asked now who is there on a network, by the network's name.
  const [asked, setAsked] = useState({})
  const [asking, setAsking] = useState('')
  // What goes between nodes: whether it is encrypted, node by node; and the question before changing it.
  const [crypt, setCrypt] = useState(null)
  const [turning, setTurning] = useState(false)
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)

  const ask = async () => {
    const d = await clusterFetch('/api/networks'); if (d) setGot(d)
    const o = await clusterFetch('/api/cluster/overlay'); if (o) setInner(o)
    const c = await clusterFetch('/api/cluster/encryption'); if (c) setCrypt(c)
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
      if (form.cidr.trim()) body.cidr = form.cidr.trim()
      if (form.kind === 'internal') {
        body.internal = true
        if (form.closed) body.wayOut = false
      } else {
        if (form.vlan !== '') body.vlan = Number(form.vlan)
        if (form.gateway.trim()) body.gateway = form.gateway.trim()
      }
      await call('POST', '/api/networks', body)
      setForm(f => ({ kind: f.kind, name: '', vlan: '', cidr: '', gateway: '', closed: false }))
      await ask()
    } catch (err) { setError(err.message) }
    setBusy(false)
  }

  const remove = async (name) => {
    try { await call('DELETE', `/api/networks/${encodeURIComponent(name)}`); await ask() }
    catch (err) { showToast(err.message) }
  }

  const turn = async (on) => {
    setBusy(true)
    try { setCrypt(await call('PUT', '/api/cluster/encryption', { on })); setTurning(false) }
    catch (err) { showToast(err.message) }
    setBusy(false)
  }

  const check = async (name) => {
    setAsking(name)
    try { const answer = await call('POST', `/api/networks/${encodeURIComponent(name)}/check`); setAsked(a => ({ ...a, [name]: answer })) }
    catch (err) { showToast(err.message) }
    setAsking('')
  }

  const set = (k) => (e) => setForm(f => ({ ...f, [k]: e.target.value }))
  // The site's networks, and the internal ones with a name.
  const networks = (got?.networks || []).filter(n => !n.internal)
  const named = (got?.networks || []).filter(n => n.internal)
  const internal = form.kind === 'internal'
  // The nodes each network was found not to reach: set up for it, yet they hear none of the others in it.
  const standing = (n, state) => Object.entries(n.reach || {}).filter(([, s]) => s === state).map(([node]) => node)
  const cut = networks.flatMap(n => standing(n, 'cut-off').map(node => ({ network: n.name, vlan: n.vlan, node })))
  const said = (answer) => {
    const ours = (answer.heard || []).filter(h => h.ours), others = (answer.heard || []).filter(h => !h.ours)
    const names = (list) => list.map(h => h.whole ? h.name : `${h.name} (small frames only)`).join(', ')
    if (!ours.length && !others.length) return `${answer.asker} asked and nobody answered.`
    return `${answer.asker} asked: ${ours.length ? `${names(ours)} answered` : 'no node of this cluster answered'}${others.length ? `; of other clusters, ${names(others)}` : ''}.`
  }

  let summary
  const innerNodes = inner?.nodes || []
  const joined = !!inner?.on && innerNodes.length > 1
  const reaching = innerNodes.filter(n => n.overlay?.state === 'up')
  const cryptNodes = crypt?.nodes || []
  const unable = cryptNodes.filter(n => n.state === 'cannot' || n.state === 'unknown')
  const sealed = !!crypt?.whole
  const notReaching = innerNodes.filter(n => n.overlay?.state !== 'up')
  if (!isLive) summary = 'No node connected.'
  else if (!got) summary = 'Asking the node.'
  else if (networks.length === 0 && named.length === 0) summary = joined ? 'Every virtual machine is on the cluster’s internal network, behind NAT.' : 'Every virtual machine is on its node’s own network, behind NAT.'
  else {
    const said = [networks.length && `${networks.length} ${networks.length === 1 ? 'network' : 'networks'} of the site`, named.length && `${named.length} internal ${named.length === 1 ? 'network' : 'networks'} with a name`].filter(Boolean).join(' and ')
    summary = `${said}, besides ${joined ? 'the cluster’s own' : 'each node’s own'} behind NAT.`
  }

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

      {cut.length > 0 && (
        <p className="nw-cut-warn" role="alert">
          {cut.length === 1
            ? <>The network <b>{cut[0].network}</b>{cut[0].vlan != null ? ` (VLAN ${cut[0].vlan})` : ''} does not reach <b>{cut[0].node}</b>: </>
            : <>{cut.length} networks do not reach a node ({cut.map(c => `${c.network} on ${c.node}`).join(', ')}): </>}
          {cut.length === 1 ? 'it hears' : 'each hears'} none of the other nodes in the network, and they hear each other. No machine of that network is placed, moved or
          recovered there until it does. Look at the port of the switch the node hangs from{cut.some(c => c.vlan != null) ? ': the VLAN is most likely not carried on it' : ''}.
        </p>
      )}

      {got && (
        <div className="eds-metrics">
          <Card name="Site networks" icon={ICON.net} color="var(--blue)" value={networks.length}
            note={networks.length === 0 ? 'none added' : `${networks.filter(n => n.vlan != null).length} on a VLAN`} />
          <Card name="Internal networks" icon={ICON.link} color="var(--teal)" value={named.length}
            note={named.length === 0 ? 'none with a name' : `${named.filter(n => !n.internal.wayOut).length} with no way out`} />
          <Card name="Machines on them" icon={ICON.vm} color="var(--green)" value={[...networks, ...named].reduce((n, x) => n + (x.machines || 0), 0)}
            note={joined ? 'the rest are on the machines’ own network' : 'the rest are on their node’s own'} />
          {joined && (
            <Card name="Default network" icon={ICON.link} color={notReaching.length ? 'var(--amber)' : 'var(--teal)'} value={reaching.length} unit={` of ${innerNodes.length} nodes`}
              pct={(reaching.length / innerNodes.length) * 100} note={`${inner.network}, VXLAN`} />
          )}
          <Card name="Site bridge" icon={ICON.swap} color={got.here ? 'var(--purple)' : 'var(--amber)'} value={got.here ? 'Ready' : 'Missing'}
            note={`${got.bridge} on this node`} />
        </div>
      )}

      {(joined || named.length > 0) && (
        <div className="nw-panel">
          <div className="eds-band"><h2>Internal networks</h2><span>carried by Caimanos between the nodes</span></div>
          <table>
            <thead><tr><th>Name</th><th>Range</th><th>Gateway</th><th>Way out</th><th>Machines</th><th>Nodes</th>{admin && named.length > 0 && <th><span className="nw-sr">Remove</span></th>}</tr></thead>
            <tbody>
              {joined && (
                <tr>
                  <th scope="row"><span className="eds-name">{draw(ICON.link)}<span>default</span></span><small>The machines’ own: where one is when no network is said.</small></th>
                  <td>{inner.network}</td>
                  <td>{inner.gateway}<small>The same on every node.</small></td>
                  <td>Through the node it is on<small>VXLAN between nodes, {sealed ? 'encrypted' : crypt?.on ? 'being encrypted' : 'not encrypted'}. Frames of {inner.guest_mtu} bytes.</small></td>
                  <td><span className="nw-none">the rest</span></td>
                  <td>
                    {reaching.length ? reaching.map(n => n.name).join(', ') : 'none'}
                    {notReaching.map(n => <small key={n.id}>Not {n.name}{n.overlay?.why ? `: ${n.overlay.why}` : ''}</small>)}
                  </td>
                  {admin && named.length > 0 && <td />}
                </tr>
              )}
              {named.map(n => (
                <tr key={n.name}>
                  <th scope="row"><span className="eds-name">{draw(ICON.link)}<span>{n.name}</span></span></th>
                  <td>{n.cidr}</td>
                  <td>{n.internal.wayOut ? <>{n.gateway}<small>The same on every node.</small></> : <span className="nw-none">none</span>}</td>
                  <td>{n.internal.wayOut
                    ? <>Through the node it is on<small>Kept apart from every other network.</small></>
                    : <><span className="nw-closed">No way out</span><small>Its machines reach each other and nothing else.</small></>}</td>
                  <td>{n.machines}</td>
                  <td>
                    {n.nodes.length ? n.nodes.join(', ') : 'none'}
                    <small>Each sets it up while it has a machine of it.</small>
                    {n.nodesWithout.length > 0 && <small>Cannot carry it (an older version): {n.nodesWithout.join(', ')}</small>}
                  </td>
                  {admin && <td className="nw-do">
                    <button type="button" disabled={n.machines > 0} title={n.machines > 0 ? 'It has virtual machines on it' : undefined} onClick={() => remove(n.name)}>Remove</button>
                  </td>}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {joined && crypt?.clustered && (
        <div className="nw-panel nw-crypt">
          <div className="eds-band"><h2>Between the nodes</h2><span>what the internal networks send from one node to another</span></div>
          <div className="nw-crypt-say">
            <span className={`nw-seal ${sealed ? 'on' : crypt.on ? 'half' : ''}`}>{draw(ICON.shield, 14)}{sealed ? 'Encrypted' : crypt.on ? 'Changing' : cryptNodes.some(n => n.state === 'changing') ? 'Changing' : 'Not encrypted'}</span>
            <p>{sealed
              ? <>Everything the internal networks carry between nodes goes encrypted, with WireGuard (UDP {crypt.port}). The machines notice nothing: same addresses, same frames.</>
              : crypt.on
                ? <>Asked for. The nodes change one by one, in seconds, and no machine loses its network meanwhile.</>
                : <>What the machines of an internal network say to each other crosses the cluster's network from node to node as they sent it. Anyone who can listen on that network can read it.</>}</p>
            {admin && !turning && (
              <button type="button" disabled={busy || (!crypt.on && unable.length > 0)} title={!crypt.on && unable.length > 0 ? `${unable.map(n => n.name).join(', ')} cannot encrypt` : undefined}
                onClick={() => setTurning(true)}>{crypt.on ? 'Stop encrypting…' : 'Encrypt it…'}</button>
            )}
          </div>
          {turning && (
            <div className="nw-crypt-ask" role="group" aria-label={crypt.on ? 'Stop encrypting' : 'Encrypt'}>
              <p>{crypt.on
                ? <><b>Stop encrypting what goes between nodes?</b> The nodes go back one by one, in seconds, and the machines keep talking. From then on what they say crosses the cluster's network as they sent it.</>
                : <><b>Encrypt what goes between nodes?</b> The nodes change one by one, in seconds, and the machines keep talking. It costs speed between nodes and processor on them: where it was measured, a tunnel carried a little under half of what it carries in the clear. Every node has to be able to, and one added later that cannot is kept out of the internal networks.</>}</p>
              <button type="button" className="nw-go" disabled={busy} onClick={() => turn(!crypt.on)}>{crypt.on ? 'Stop encrypting' : 'Encrypt'}</button>
              <button type="button" disabled={busy} onClick={() => setTurning(false)}>Leave it</button>
            </div>
          )}
          {!crypt.on && unable.length > 0 && (
            <p className="nw-crypt-no" role="status">It cannot be turned on yet: {unable.map(n => `${n.name}${n.why ? ` (${n.why})` : ' has not said whether it can'}`).join('; ')}.</p>
          )}
          <table>
            <thead><tr><th>Node</th><th>Address</th><th>What it sends</th><th>Encrypts to</th></tr></thead>
            <tbody>
              {cryptNodes.map(n => (
                <tr key={n.id}>
                  <th scope="row"><span className="eds-name">{draw(ICON.node || ICON.link)}<span>{n.name || n.address}</span></span></th>
                  <td>{n.address}</td>
                  <td>{CRYPT_STATE[n.state] || n.state}{n.state === 'cannot' && n.why && <small className="nw-cut">{n.why}</small>}</td>
                  <td>{n.state === 'cannot' || n.state === 'unknown' ? <span className="nw-none">none</span> : `${n.sends.length} of ${cryptNodes.length - 1}`}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {networks.length > 0 && (
        <div className="nw-panel">
          <div className="eds-band"><h2>Site networks</h2><span>{networks.length}</span></div>
          <table>
            <thead><tr>{order.th('name', 'Name')}{order.th('vlan', 'VLAN')}{order.th('range', 'Range')}<th>Gateway</th>{order.th('machines', 'Machines')}<th>Nodes it reaches</th>{admin && <th><span className="nw-sr">Ask and remove</span></th>}</tr></thead>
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
                    {standing(n, 'cut-off').length > 0 && <small className="nw-cut">Does not reach {standing(n, 'cut-off').join(', ')}</small>}
                    {standing(n, 'small-frames').length > 0 && <small className="nw-small">Only small frames come back to {standing(n, 'small-frames').join(', ')}</small>}
                    {n.nodesWithout.filter(x => !standing(n, 'cut-off').includes(x)).length > 0 && <small>Not set up for it: {n.nodesWithout.filter(x => !standing(n, 'cut-off').includes(x)).join(', ')}</small>}
                    {asked[n.name] && <small className="nw-asked">{said(asked[n.name])}</small>}
                  </td>
                  {admin && <td className="nw-do">
                    <button type="button" disabled={asking === n.name} title="Ask now, from the node you are signed in to, which nodes answer on this network" onClick={() => check(n.name)}>{asking === n.name ? 'Asking' : 'Ask now'}</button>
                    <button type="button" disabled={n.machines > 0} title={n.machines > 0 ? 'It has virtual machines on it' : undefined} onClick={() => remove(n.name)}>Remove</button>
                  </td>}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {admin && isLive && (
        <form className="nw-new" onSubmit={create}>
          <div className="eds-band"><h2>Add a network</h2></div>
          <div className="nw-kind" role="radiogroup" aria-label="Kind of network">
            <label className={internal ? '' : 'on'}><input type="radio" name="nw-kind" checked={!internal} onChange={() => { setError(''); setForm(f => ({ ...f, kind: 'site' })) }} />
              <span><b>Of the site</b><small>Your own network, reached through each node’s bridge.</small></span></label>
            <label className={internal ? 'on' : ''}><input type="radio" name="nw-kind" checked={internal} onChange={() => { setError(''); setForm(f => ({ ...f, kind: 'internal' })) }} />
              <span><b>Internal</b><small>Caimanos carries it between the nodes. Nothing to set up on the site.</small></span></label>
          </div>
          {internal
            ? <p>Its machines see each other on whichever nodes they run, each with an address of the range that it keeps when it is moved or recovered. Nothing passes between this network and any other. Between nodes it travels by a VXLAN tunnel, not encrypted.</p>
            : <p>A virtual machine on it is on your own network, with an address that is the same on whichever node runs it.</p>}
          {internal ? (
            <div className="nw-fields">
              <label>Name<input value={form.name} onChange={set('name')} placeholder="dev" required /></label>
              <label><span>Range <em>optional</em></span><input value={form.cidr} onChange={set('cidr')} placeholder="Caimanos picks a free one" />
                <small>A private one, from /16 to /28, such as 10.130.0.0/20.</small></label>
              <label className="nw-tick"><input type="checkbox" checked={form.closed} onChange={e => setForm(f => ({ ...f, closed: e.target.checked }))} />
                <span><b>No way out</b><small>Its machines reach each other and nothing else, the node included.</small></span></label>
            </div>
          ) : (
            <div className="nw-fields">
              <label>Name<input value={form.name} onChange={set('name')} placeholder="servers" required /></label>
              <label><span>VLAN <em>optional</em></span><input value={form.vlan} onChange={set('vlan')} inputMode="numeric" placeholder="20" /></label>
              <label><span>Range <em>for fixed addresses</em></span><input value={form.cidr} onChange={set('cidr')} placeholder="10.0.20.0/24" /></label>
              <label><span>Gateway <em>optional</em></span><input value={form.gateway} onChange={set('gateway')} placeholder="10.0.20.1" /></label>
            </div>
          )}
          {error && <p className="nw-error" role="alert">{error}</p>}
          <button type="submit" disabled={busy || !form.name.trim()}>{internal ? 'Make the internal network' : 'Add the network'}</button>
        </form>
      )}
    </div>
  )
}

const CRYPT_STATE = { encrypted: 'Encrypted', clear: 'In the clear', changing: 'Changing', cannot: 'Cannot encrypt', unknown: 'Has not said' }

const CSS = `${EDS_CSS}
.nw-crypt-say { display: flex; align-items: flex-start; gap: 14px; padding: 12px 16px; }
.nw-crypt-say p { flex: 1; max-width: 86ch; color: var(--dim); }
.nw-crypt-say button { flex: none; margin-left: auto; }
.nw-seal { flex: none; display: inline-flex; align-items: center; gap: 6px; font-size: 12px; font-weight: 600; padding: 3px 9px; border-radius: 6px; color: var(--dim); background: var(--panel2); }
.nw-seal.on { color: var(--green); background: color-mix(in srgb, var(--green) 14%, transparent); }
.nw-seal.half { color: var(--amber, #c58a00); background: color-mix(in srgb, var(--amber, #c58a00) 14%, transparent); }
.nw-crypt-ask { margin: 0 16px 12px; padding: 12px 14px; border: 1px solid var(--line2); border-radius: 8px; background: var(--bg); }
.nw-crypt-ask p { max-width: 90ch; margin-bottom: 10px !important; }
.nw-crypt-ask button + button { margin-left: 8px; }
.nw .nw-go { font-weight: 600; background: var(--green); border-color: var(--green); color: var(--on-green); }
.nw-crypt-no { margin: 0 16px 12px !important; color: var(--amber, #c58a00); max-width: 90ch; }
.nw-crypt table { border-top: 1px solid var(--line); }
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
.nw-closed { font-size: 12px; font-weight: 600; padding: 2px 7px; border-radius: 5px; color: var(--amber, #c58a00); background: color-mix(in srgb, var(--amber, #c58a00) 14%, transparent); }
.nw tbody th small { display: block; font-weight: 400; color: var(--dim); font-size: 12px; margin-top: 2px; }
.nw-kind { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; padding: 12px 16px 0; max-width: 720px; }
.nw .nw-kind label { flex-direction: row; align-items: flex-start; gap: 9px; padding: 10px 12px; border: 1px solid var(--line2); border-radius: 8px; cursor: pointer; }
.nw .nw-kind label.on { border-color: var(--green); background: color-mix(in srgb, var(--green) 8%, transparent); }
.nw-kind input, .nw-tick input { margin-top: 3px; accent-color: var(--green); }
.nw-kind small, .nw-tick small, .nw-fields label > small { display: block; font-weight: 400; color: var(--dim); font-size: 12px; }
.nw label.nw-tick { flex-direction: row; align-items: flex-start; gap: 9px; padding-top: 22px; cursor: pointer; }
.nw-cut-warn { border-radius: 8px; padding: 12px 16px; margin-bottom: 14px !important; max-width: 96ch;
  border: 1px solid color-mix(in srgb, var(--red) 60%, transparent); background: color-mix(in srgb, var(--red) 10%, transparent); }
.nw td small.nw-cut { color: var(--red); font-weight: 600; }
.nw td small.nw-small { color: var(--amber, #c58a00); }
.nw td small.nw-asked { margin-top: 4px; color: var(--text); }
.nw-do { white-space: nowrap; }
.nw-do button + button { margin-left: 8px; }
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
.nw-error, .nw-new > p.nw-error { color: var(--red); margin-bottom: 12px !important; }
.nw-sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }
@media (max-width: 760px) { .nw { padding: 16px; } .nw-fields { grid-template-columns: 1fr 1fr; } }
`
