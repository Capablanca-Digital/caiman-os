import { useEffect, useState } from 'react'
import { storageCall, gib } from './Storage.jsx'
import { draw, ICON, useSort } from '../components/eds.jsx'
import { AlertMark } from './Alerts.jsx'

// The cluster's stores: where disks are kept that any node can reach.
// Each is entered once and every node mounts it, or activates it, by
// itself. What is shown is what each node last said of it.

export const PROTOCOL = { nfs: 'NFS', lun: 'LVM on a LUN' }
const NFS_OPTIONS = 'vers=4.2,hard,noatime'

export const sourceOf = (s) => s.protocol === 'lun' ? `LUN ${s.wwid}` : s.server ? `${s.server}:${s.export}` : 'Mounted by the administrator'

// Who may write to a store's LUN, in a sentence.
function reservationOf(store) {
  const r = store.reservation
  if (!r) return null
  const out = r.out || []
  const keys = `${r.registered} of ${r.nodes} ${r.nodes === 1 ? 'node has its' : 'nodes have their'} key on it`
  const head = r.reserved === true ? 'Reserved: only nodes with a key can write'
    : r.reserved === false ? 'Not reserved yet: it is once every node that uses it has its key there'
    : 'No node has said yet whether it is reserved'
  return { head, keys, out, warn: out.length > 0 || r.reserved === false }
}

function AddStore({ onDone, onClose }) {
  const [kind, setKind] = useState('nfs')
  const [form, setForm] = useState({ name: '', server: '', export: '', options: NFS_OPTIONS, wwid: '', erase: false, again: '' })
  const [luns, setLuns] = useState(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const set = (k) => (e) => setForm(f => ({ ...f, [k]: e.target.value }))

  useEffect(() => {
    if (kind !== 'lun') return
    let alive = true
    const ask = () => Promise.all([storageCall('GET', '/api/san/luns'), storageCall('GET', '/api/stores')])
      .then(([l, s]) => {
        if (!alive) return
        const taken = new Map((s?.stores || []).filter(x => x.wwid).map(x => [x.wwid, x.name]))
        setLuns((l?.luns || []).map(lun => ({ ...lun, why: whyNotALun(lun, taken) })))
      })
      .catch(e => { if (alive) { setLuns([]); setError(e.message) } })
    ask()
    const timer = setInterval(ask, 5000)
    return () => { alive = false; clearInterval(timer) }
  }, [kind])

  const chosen = (luns || []).find(l => l.wwid === form.wwid)
  const ready = form.name.trim() && (kind === 'nfs'
    ? form.server.trim() && form.export.trim().startsWith('/')
    : chosen && !chosen.why && (!form.erase || form.again.trim() === form.wwid))

  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      const body = kind === 'nfs'
        ? { name: form.name.trim(), protocol: 'nfs', server: form.server.trim(), export: form.export.trim(), options: form.options.trim() || undefined }
        : { name: form.name.trim(), protocol: 'lun', wwid: form.wwid, erase: form.erase ? form.again.trim() : undefined }
      const made = await storageCall('POST', '/api/stores', body)
      onDone(kind === 'nfs'
        ? `Added the store ${made?.name || body.name}. Every node mounts it by itself within half a minute`
        : `Added the store ${made?.name || body.name} on its LUN`)
    } catch (err) { setError(err.message); setBusy(false) }
  }

  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog wide" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="st-add-store">
        <h2 id="st-add-store">Add a store</h2>
        <div className="st-field"><span>Reached by</span>
          <div className="st-seg">
            {[['nfs', 'NFS'], ['lun', 'A LUN, by iSCSI or Fibre Channel']].map(([id, label]) => (
              <button key={id} type="button" className={kind === id ? 'on' : ''} onClick={() => { setKind(id); setError('') }}>{label}</button>
            ))}
          </div>
          <small>{kind === 'nfs'
            ? 'A directory a server exports. Every node mounts it, and disks are files on it.'
            : 'A LUN every node sees. Caimanos makes a volume group on it, and each disk is a logical volume, active only where its machine runs.'}</small>
        </div>
        <label>Name<input autoFocus value={form.name} onChange={set('name')} placeholder={kind === 'nfs' ? 'second' : 'array-1'} required /></label>
        {kind === 'nfs' ? (
          <>
            <label>Server<input value={form.server} onChange={set('server')} placeholder="10.0.0.5 or nas.example" spellCheck={false} /></label>
            <label>Export<input value={form.export} onChange={set('export')} placeholder="/srv/store" spellCheck={false} /></label>
            <label>Mount options<input value={form.options} onChange={set('options')} spellCheck={false} />
              <small>Only options that say how to talk to the server, such as vers, proto, timeo, rsize, wsize, nconnect. Never soft; nosuid and nodev are always added.
                This node mounts it first, and it is entered only if that works.</small>
            </label>
          </>
        ) : (
          <div className="st-field"><span>LUN</span>
            {luns === null ? <small>Asking the nodes what they see.</small>
              : luns.length === 0 ? <small>No node sees a LUN. Add an iSCSI target in the SAN tab, or look again there if the LUN was presented just now.</small>
              : (
                <div className="st-picks" role="radiogroup" aria-label="LUN">
                  {luns.map(l => (
                    <label key={l.wwid} className={'st-pick' + (form.wwid === l.wwid ? ' on' : '') + (l.why ? ' off' : '')}>
                      <input type="radio" name="lun" checked={form.wwid === l.wwid} disabled={!!l.why}
                        onChange={() => setForm(f => ({ ...f, wwid: l.wwid, erase: false, again: '' }))} />
                      <span>
                        <b><code>{l.wwid}</code></b>
                        <small>{gib(l.sizeBytes)} GiB, {[l.vendor, l.model].filter(Boolean).join(' ') || 'unknown make'}, {l.transport === 'fc' ? 'Fibre Channel' : l.transport === 'iscsi' ? 'iSCSI' : l.transport || 'unknown transport'}.
                          {' '}{l.why || `Seen by all ${l.nodes} ${l.nodes === 1 ? 'node' : 'nodes'}, used by none.`}</small>
                      </span>
                    </label>
                  ))}
                </div>
              )}
            {chosen && !chosen.why && (
              <>
                <label className="st-check"><input type="checkbox" checked={form.erase} onChange={e => setForm(f => ({ ...f, erase: e.target.checked, again: '' }))} />
                  <span>Erase what the LUN holds, if it holds something</span></label>
                <small>A LUN with a partition table, a file system or a volume group on it is refused unless this is ticked. An empty one needs nothing.</small>
                {form.erase && (
                  <label>Type the WWID again to erase it
                    <input value={form.again} onChange={set('again')} spellCheck={false} autoComplete="off" placeholder={form.wwid} />
                    <small>Everything on the LUN is destroyed. This cannot be undone.</small>
                  </label>
                )}
              </>
            )}
          </div>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className={'st-btn ' + (kind === 'lun' && form.erase ? 'danger solid' : 'primary')} disabled={busy || !ready}>
            {busy ? 'Adding it' : kind === 'lun' && form.erase ? 'Erase the LUN and add the store' : 'Add the store'}</button>
        </div>
      </form>
    </div>
  )
}

// Why a LUN cannot be made a store, or nothing.
export function whyNotALun(lun, taken) {
  if (taken.has(lun.wwid)) return `It is the store ${taken.get(lun.wwid)} already.`
  const on = lun.onNodes || []
  if (!lun.everywhere) return `Seen by ${lun.seenBy} of ${lun.nodes} nodes. Every node must see it.`
  const dead = on.filter(n => !n.pathsAlive).map(n => n.node)
  if (dead.length) return `${dead.join(', ')} ${dead.length === 1 ? 'has' : 'have'} no path to it that answers.`
  const using = on.filter(n => n.inUse !== false).map(n => n.node)
  if (using.length) return `In use on ${using.join(', ')}.`
  return ''
}

function RemoveStore({ store, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async () => {
    setBusy(true); setError('')
    try {
      await storageCall('DELETE', `/api/stores/${encodeURIComponent(store.id)}`)
      onDone(`Removed the store ${store.name}`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="st-rm-store">
        <h2 id="st-rm-store">Remove the store {store.name}?</h2>
        <p>{store.protocol === 'lun'
          ? 'Only an empty store is removed. Its volume group is taken off the LUN, the nodes’ keys and the reservation are cleared, and the LUN is free again.'
          : 'Only an empty store is removed. Every node unmounts it by itself; what is on the server stays as it is.'}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Removing it' : 'Remove'}</button>
        </div>
      </div>
    </div>
  )
}

export default function Stores({ admin, showToast }) {
  const order = useSort('stores', { name: s => s.name, kind: s => s.protocol, ready: s => s.readyOn, size: s => s.totalBytes, free: s => s.freeBytes }, 'name')
  const [got, setGot] = useState(null)       // null until the node answers
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null) // 'add' or { remove: store }
  const [open, setOpen] = useState({})

  const load = () => storageCall('GET', '/api/stores')
    .then(d => { setGot(d || { clustered: false, stores: [] }); setFailed(null) })
    .catch(e => setFailed({ status: e.status, message: e.message }))
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [])
  const done = (said) => { setAsking(null); showToast(said); load() }
  const stores = got?.stores || []

  return (
    <>
      <div className="st-sub">
        <p>{failed ? '' : !got ? 'Asking the node.' : !got.clustered ? '' : `${stores.length} ${stores.length === 1 ? 'store' : 'stores'}. Each is entered once, and every node mounts or activates it by itself.`}</p>
        {admin && got?.clustered && <button className="st-btn primary" onClick={() => setAsking('add')}>Add a store</button>}
      </div>

      {failed && (failed.status === 404
        ? <p className="st-warn" role="status">This node has no stores to show. It runs in demonstration mode, or its software is older than stores.</p>
        : <p className="st-warn" role="alert">The node did not answer about its stores: {failed.message}</p>)}

      {got && !got.clustered && !failed && (
        <p className="st-empty">This node is in no cluster, so it has no stores: its machines’ disks are on its own disk. Stores are for a cluster, whose nodes all reach them.</p>
      )}

      {got?.clustered && stores.length === 0 && (
        <p className="st-empty">The cluster has no store yet. With one, a machine’s disk can be reached from every node, so the machine can move and be started elsewhere if its node is lost.</p>
      )}

      {stores.length > 0 && (
        <div className="st-panel">
          <table>
            <thead><tr>{order.th('name', 'Name')}{order.th('kind', 'Kind')}<th>Source</th>{order.th('ready', 'Ready on')}{order.th('size', 'Size')}{order.th('free', 'Free')}{admin && <th><span className="st-sr">Actions</span></th>}</tr></thead>
            <tbody>
              {order.rows(stores).map(s => {
                const all = s.readyOn === s.nodes
                const res = reservationOf(s)
                const shown = open[s.id] ?? !all
                return [
                  <tr key={s.id}>
                    <th scope="row"><span className="eds-name">{draw(ICON.store)}<span>{s.name}<AlertMark kind="store" subject={s.id} name={s.name} /><small><code>{s.id}</code></small></span></span></th>
                    <td>{PROTOCOL[s.protocol] || s.protocol}{s.mountedBy === 'administrator' && <small>Mounted by the administrator</small>}</td>
                    <td><code>{s.protocol === 'lun' ? s.wwid : s.server ? `${s.server}:${s.export}` : s.path}</code>
                      {s.protocol === 'nfs' && s.options && <small><code>{s.options}</code></small>}
                      {res && <small className={res.warn ? 'st-amber' : ''}>{res.head}. {res.keys}.</small>}
                      {res && res.out.map(o => <small key={o.nodeId} className="st-red">{o.node} is put out of it{o.by ? ` by ${o.by}` : ''}: nothing it writes there arrives.</small>)}
                    </td>
                    <td><button type="button" className="st-link" aria-expanded={shown} onClick={() => setOpen(o => ({ ...o, [s.id]: !shown }))}>
                      <span className={'st-dot ' + (all ? 'ok' : s.readyOn ? 'some' : 'none')} aria-hidden="true" />{s.readyOn} of {s.nodes} {s.nodes === 1 ? 'node' : 'nodes'}</button></td>
                    <td>{s.totalBytes ? `${gib(s.totalBytes)} GiB` : '—'}</td>
                    <td>{s.totalBytes ? `${gib(s.freeBytes)} GiB` : '—'}</td>
                    {admin && (
                      <td className="st-acts">
                        {s.mountedBy === 'administrator'
                          ? <small>Not removed from here</small>
                          : <button className="st-btn danger" onClick={() => setAsking({ remove: s })}>Remove</button>}
                      </td>
                    )}
                  </tr>,
                  shown && (
                    <tr key={s.id + '-nodes'} className="st-inner">
                      <td colSpan={admin ? 7 : 6}>
                        <ul className="st-nodes">
                          {(s.onNodes || []).map(n => {
                            const r = n.reservation
                            return (
                              <li key={n.nodeId}>
                                <span className={'st-dot ' + (n.available ? 'ok' : 'none')} aria-hidden="true" />
                                <b>{n.node}</b>
                                <span>{n.available ? 'Ready' : `Not ready: ${n.reason || 'it did not say why'}`}</span>
                                {r && <span className={r.keptOut ? 'st-red' : r.registered ? 'st-dim' : 'st-amber'}>
                                  {r.keptOut ? 'Put out of the LUN' : r.registered ? 'Its key is on the LUN' : 'Its key is not on the LUN'}</span>}
                              </li>
                            )
                          })}
                        </ul>
                      </td>
                    </tr>
                  ),
                ]
              })}
            </tbody>
          </table>
        </div>
      )}

      {asking === 'add' && <AddStore onDone={done} onClose={() => setAsking(null)} />}
      {asking?.remove && <RemoveStore store={asking.remove} onDone={done} onClose={() => setAsking(null)} />}
    </>
  )
}
