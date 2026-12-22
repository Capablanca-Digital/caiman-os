import { useEffect, useState } from 'react'
import { storageCall, gib } from './Storage.jsx'
import { draw, ICON, Card, Copy } from '../components/eds.jsx'

// The SAN as the nodes see it: the iSCSI targets the cluster logs in to,
// each node's own names on the SAN, and every LUN with who sees it and by
// how many paths. A target's CHAP secret is sent once and never read back.

const TRANSPORT = { iscsi: 'iSCSI', fc: 'Fibre Channel' }

// Nodes always in the same order, by name, with nodo-2 before nodo-10:
// each node answers when it can, and the rows would move otherwise.
const byNode = (a, b) => String(a.node || '').localeCompare(String(b.node || ''), undefined, { numeric: true })
const inOrder = (list) => [...(list || [])].sort(byNode)

function AddTarget({ onDone, onClose }) {
  const [form, setForm] = useState({ name: '', portals: '', iqn: '', chapUser: '', chapSecret: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const set = (k) => (e) => setForm(f => ({ ...f, [k]: e.target.value }))
  const portals = form.portals.split(/[\s,;]+/).map(p => p.trim()).filter(Boolean)
  const chapHalf = !!form.chapUser.trim() !== !!form.chapSecret
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      const body = { name: form.name.trim(), portals }
      if (form.iqn.trim()) body.iqn = form.iqn.trim()
      if (form.chapUser.trim()) Object.assign(body, { chapUser: form.chapUser.trim(), chapSecret: form.chapSecret })
      const made = await storageCall('POST', '/api/san/targets', body)
      const missed = (made?.notReached || []).map(n => n.portal)
      onDone(`Added the target ${made?.name || body.name}. Every node logs in by itself within a few seconds` +
        (missed.length ? `. This node did not reach ${missed.join(' and ')}` : ''))
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="st-add-target">
        <h2 id="st-add-target">Add an iSCSI target</h2>
        <label>Name<input autoFocus value={form.name} onChange={set('name')} placeholder="array-1" required /></label>
        <label>Portals<input value={form.portals} onChange={set('portals')} placeholder="10.0.0.5, 10.0.1.5:3261" spellCheck={false} />
          <small>IPv4 addresses, with the port if it is not 3260, separated by commas. With more than one, each is a path and multipath joins them.</small>
        </label>
        <label><span>Target name <em>optional</em></span><input value={form.iqn} onChange={set('iqn')} placeholder="iqn.2001-05.com.example:array" spellCheck={false} />
          <small>Left empty, the first portal is asked, and must offer one target only.</small>
        </label>
        <div className="st-two">
          <label><span>CHAP user <em>optional</em></span><input value={form.chapUser} onChange={set('chapUser')} autoComplete="off" spellCheck={false} /></label>
          <label><span>CHAP secret</span><input type="password" value={form.chapSecret} onChange={set('chapSecret')} autoComplete="new-password" /></label>
        </div>
        <small>The secret is kept by the cluster for its nodes to log in with, and is never shown again, here or anywhere.
          This node logs in first, and the target is entered only if it reaches one portal at least.</small>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !form.name.trim() || !portals.length || chapHalf}>{busy ? 'Logging in' : 'Add the target'}</button>
        </div>
      </form>
    </div>
  )
}

function RemoveTarget({ target, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async () => {
    setBusy(true); setError('')
    try {
      await storageCall('DELETE', `/api/san/targets/${encodeURIComponent(target.id)}`)
      onDone(`Removed the target ${target.name}. Every node logs out by itself`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="st-rm-target">
        <h2 id="st-rm-target">Remove the target {target.name}?</h2>
        <p>Every node logs out of <code>{target.iqn}</code> and its LUNs are seen no longer. It is refused while a LUN of it is in use, by a store or by anything else.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Removing it' : 'Remove'}</button>
        </div>
      </div>
    </div>
  )
}

export default function San({ admin, showToast }) {
  const [targets, setTargets] = useState(null)
  const [nodes, setNodes] = useState(null)
  const [luns, setLuns] = useState(null)
  const [stores, setStores] = useState([])
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null)   // 'add' or { remove: target }
  const [looking, setLooking] = useState(false)

  const load = async () => {
    try {
      const n = await storageCall('GET', '/api/san/nodes')
      setNodes(n); setFailed(null)
    } catch (e) { setFailed({ status: e.status, message: e.message }); return }
    storageCall('GET', '/api/san/targets').then(setTargets).catch(() => {})
    storageCall('GET', '/api/san/luns').then(setLuns).catch(() => {})
    storageCall('GET', '/api/stores').then(d => setStores(d?.stores || [])).catch(() => {})
  }
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [])
  const done = (said) => { setAsking(null); showToast(said); load() }

  const rescan = async () => {
    setLooking(true)
    try {
      const said = await storageCall('POST', '/api/san/rescan')
      const not = said?.notYet || []
      showToast(not.length ? `${(said?.looked || []).length} rescanned; ${not.join(', ')} ${not.length === 1 ? 'has' : 'have'} not answered yet` : 'Every node rescanned the SAN')
    } catch (e) { showToast(`The nodes were not asked to rescan: ${e.message}`) }
    setLooking(false); load()
  }

  if (failed) {
    return failed.status === 404
      ? <p className="st-warn" role="status">This node has nothing of a SAN to show. It runs in demonstration mode, or its software is older than this.</p>
      : <p className="st-warn" role="alert">The node did not answer about the SAN: {failed.message}</p>
  }
  if (!nodes) return <div className="st-sub"><p>Asking the node.</p></div>

  const clustered = nodes.clustered
  const all = inOrder(nodes.nodes)
  const tlist = targets?.targets || []
  const llist = luns?.luns || []
  const storeOf = (wwid) => stores.find(s => s.wwid === wwid)?.name
  // What the cards say: sessions against the ones there should be, and
  // paths alive against all of them.
  const wanted = tlist.reduce((n, t) => n + (t.portals || []).length * (t.onNodes || []).length, 0)
  const logged = tlist.reduce((n, t) => n + (t.onNodes || []).reduce((m, o) => m + (o.loggedIn || 0), 0), 0)
  const alive = llist.reduce((n, l) => n + (l.onNodes || []).reduce((m, o) => m + (o.pathsAlive || 0), 0), 0)
  const down = llist.reduce((n, l) => n + (l.onNodes || []).reduce((m, o) => m + (o.pathsDown || 0), 0), 0)
  const free = llist.filter(l => !storeOf(l.wwid) && !(l.onNodes || []).some(n => n.inUse === true)).length
  const speaking = all.filter(n => !n.silent).length

  return (
    <>
      <div className="st-sub">
        <p>{`${tlist.length} iSCSI ${tlist.length === 1 ? 'target' : 'targets'}, ${llist.length} ${llist.length === 1 ? 'LUN' : 'LUNs'} seen. What other nodes see is what each last said, up to half a minute ago.`}</p>
        {admin && <button className="st-btn" onClick={rescan} disabled={looking} title="Asks every node to look at the SAN again now">{looking ? 'Rescanning' : 'Rescan'}</button>}
        {admin && clustered && <button className="st-btn primary" onClick={() => setAsking('add')}>Add an iSCSI target</button>}
      </div>

      <div className="eds-metrics">
        <Card name="iSCSI targets" icon={ICON.link} color={wanted && logged < wanted ? 'var(--amber)' : 'var(--green)'} value={tlist.length}
          pct={wanted ? logged / wanted * 100 : undefined}
          note={tlist.length === 0 ? 'none entered' : `${logged} of ${wanted} sessions logged in`} />
        <Card name="LUNs" icon={ICON.disk} color="var(--blue)" value={llist.length}
          note={llist.length === 0 ? 'none seen' : `${free} free, ${llist.length - free} in use`} />
        <Card name="Paths" icon={ICON.swap} color={down ? 'var(--red)' : 'var(--teal)'} value={alive} unit={alive + down ? ` of ${alive + down}` : undefined}
          pct={alive + down ? alive / (alive + down) * 100 : undefined}
          note={alive + down === 0 ? 'no LUN, no path' : down ? `${down} down` : 'all alive'} />
        <Card name="Nodes on the SAN" icon={ICON.nodes} color="var(--purple)" value={speaking} unit={` of ${all.length}`}
          pct={all.length ? speaking / all.length * 100 : undefined}
          note={speaking === all.length ? 'all have said what they see' : 'some have not answered yet'} />
      </div>

      <h2 className="st-h">iSCSI targets</h2>
      {!clustered ? <p className="st-empty">This node is in no cluster. A target is entered for a cluster, whose nodes all log in to it.</p>
        : tlist.length === 0 ? <p className="st-empty">None entered. A target is entered once; every node logs in to it by all its portals and logs in again after a restart. Fibre Channel needs nothing entered: the LUNs the array presents appear below.</p>
        : (
          <div className="st-panel">
            <table>
              <thead><tr><th>Name</th><th>Target</th><th>Portals</th><th>CHAP</th><th>Sessions</th>{admin && <th><span className="st-sr">Actions</span></th>}</tr></thead>
              <tbody>
                {tlist.map(t => (
                  <tr key={t.id}>
                    <th scope="row"><span className="eds-name">{draw(ICON.link)}<span>{t.name}<small><code>{t.id}</code></small></span></span></th>
                    <td className="st-line"><code>{t.iqn}</code>{t.iqn && <Copy text={t.iqn} what="target name (IQN)" />}</td>
                    <td>{(t.portals || []).map(p => <div key={p} className="st-line"><code>{p}</code></div>)}</td>
                    <td>{t.chap ? <>Yes{t.chapUser && <small>as {t.chapUser}; the secret is not shown</small>}</> : 'No'}</td>
                    <td>
                      {inOrder(t.onNodes).map(n => {
                        const want = (t.portals || []).length
                        return (
                          <div key={n.nodeId} className="st-line">
                            <span className={'st-dot ' + (n.loggedIn >= want ? 'ok' : n.loggedIn ? 'some' : 'none')} aria-hidden="true" />
                            {n.node}: {n.loggedIn} of {want}
                            {(n.failures || []).map(f => <small key={f.portal} className="st-red">{f.portal}: {f.why}</small>)}
                          </div>
                        )
                      })}
                    </td>
                    {admin && <td className="st-acts"><button className="st-btn danger" onClick={() => setAsking({ remove: t })}>Remove</button></td>}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

      <h2 className="st-h">Nodes on the SAN</h2>
      <div className="st-panel">
        <table>
          <thead><tr><th>Node</th><th>iSCSI initiator</th><th>Fibre Channel ports</th><th>Multipath</th><th>LUNs</th></tr></thead>
          <tbody>
            {all.map(n => (
              <tr key={n.nodeId || n.node}>
                <th scope="row"><span className="eds-name">{draw(ICON.nodes)}<span>{n.node}</span></span></th>
                {n.silent ? <td colSpan={4}><span className="st-dim">It has not said what it sees yet.</span></td> : (
                  <>
                    <td className="st-line">{n.initiator ? <><code>{n.initiator}</code><Copy text={n.initiator} what="initiator name (IQN)" /></> : <span className="st-dim">none</span>}
                      {n.iscsiInstalled === false && <small className="st-amber">open-iscsi is not installed</small>}</td>
                    <td>{(n.fcPorts || []).length === 0 ? <span className="st-dim">none</span>
                      : n.fcPorts.map(p => <div key={p.host}><code>{p.wwpn}</code><small>{[p.host, p.state, p.speed].filter(Boolean).join(', ')}</small></div>)}</td>
                    <td>{!n.multipath?.installed ? <span className="eds-state" style={{ '--s': 'var(--amber)' }}>Not installed</span> : n.multipath.running ? <span className="eds-state" style={{ '--s': 'var(--green)' }}>Running</span> : <span className="eds-state" style={{ '--s': 'var(--amber)' }}>Not running</span>}
                      {n.multipath?.installed && <small>{n.multipath.config === 'caimanos' ? 'Configuration written by Caimanos' : n.multipath.config === 'administrator' ? 'The administrator’s configuration' : 'No configuration'}</small>}
                      {n.multipath?.note && n.multipath.config !== 'administrator' && <small className="st-amber">{n.multipath.note}</small>}</td>
                    <td>{(n.luns || []).length}</td>
                  </>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <h2 className="st-h">LUNs</h2>
      {llist.length === 0 ? <p className="st-empty">No node sees a LUN by iSCSI or Fibre Channel. A node’s own disks are not listed here.</p> : (
        <div className="st-panel st-tight">
          <table>
            <thead><tr><th>LUN</th><th>Size</th><th>From</th><th>Seen by</th><th>Paths on each node</th><th>Used</th></tr></thead>
            <tbody>
              {llist.map(l => {
                const store = storeOf(l.wwid)
                const using = (l.onNodes || []).filter(n => n.inUse === true).map(n => n.node)
                return (
                  <tr key={l.wwid}>
                    <th scope="row"><span className="eds-name">{draw(ICON.disk)}<span>{[l.vendor, l.model].filter(Boolean).join(' ') || 'LUN'}<small><code>{l.wwid}</code><Copy text={l.wwid} what="WWID" /></small></span></span></th>
                    <td className="st-line">{gib(l.sizeBytes)} GiB</td>
                    <td>{TRANSPORT[l.transport] || l.transport || '—'}{(l.targets || []).map(t => <small key={t} className="st-line"><code>{t}</code></small>)}</td>
                    <td><span className="eds-state" style={{ '--s': l.everywhere ? 'var(--green)' : 'var(--amber)' }}>{l.seenBy} of {l.nodes}</span></td>
                    <td>{inOrder(l.onNodes).map(n => (
                      <div key={n.nodeId || n.node} className="st-line">
                        {n.node}: {n.pathsAlive} alive{n.pathsDown ? <span className="st-red">, {n.pathsDown} down</span> : ''}
                        {!n.multipath && <small className="st-amber">no multipath map</small>}
                      </div>
                    ))}</td>
                    <td>{store ? <span className="eds-state" style={{ '--s': 'var(--blue)' }}>Store {store}</span> : using.length ? <>In use on {using.join(', ')}</> : <span className="eds-state">Free</span>}</td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      {asking === 'add' && <AddTarget onDone={done} onClose={() => setAsking(null)} />}
      {asking?.remove && <RemoveTarget target={asking.remove} onDone={done} onClose={() => setAsking(null)} />}
    </>
  )
}
