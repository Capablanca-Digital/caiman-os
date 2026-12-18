import { useEffect, useState } from 'react'
import { useApp, normalizeVm } from '../store.jsx'
import { getActiveCluster, decodeTokenInfo, mayOperate } from '../components/clusters/ClusterStore.js'
import Stores, { PROTOCOL } from './Stores.jsx'
import San from './San.jsx'

// Three things under one page: volumes, the cluster's stores, and the SAN
// the nodes see. Volumes: disks that are objects of their own, made apart from a machine
// or with it, and the disk space each place has promised. The page decides
// nothing: the node says what there is and refuses what cannot be done, and
// its words are shown as they come.

const G = 2 ** 30
export const gib = (bytes) => {
  if (bytes == null) return '—'
  const n = bytes / G
  return n >= 100 || Number.isInteger(n) ? String(Math.round(n)) : n.toFixed(1)
}
export const BACKEND = { shared: 'A store of the cluster', lun: 'A store on a LUN', local: 'A node’s disk', device: 'Block device' }
// A place whose space is counted is a store or a node's own disk.
const isStore = (place) => place === 'shared store' || place.startsWith('store ')

// One request to the node signed in to. `status` goes with the error, so a
// node that has no volumes at all can be told from one that refused.
export async function storageCall(method, path, body) {
  const cluster = getActiveCluster()
  if (!cluster) throw new Error('Not signed in to a node')
  const res = await fetch(`${cluster.url}${path}`, {
    method,
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${cluster.token}` },
    body: body ? JSON.stringify(body) : undefined,
  })
  if (!res.ok) {
    const e = await res.json().catch(() => ({}))
    throw Object.assign(new Error(e.error || `The node answered ${res.status}`), { status: res.status })
  }
  if (res.status === 204) return null
  return res.json().catch(() => null)
}

const isOn = (vm) => vm.status === 'RUNNING' || vm.status === 'BOOTING'
const isSuspended = (vm) => vm.status === 'STOPPED' && vm.powerState === 'Suspended'
// Why a machine's disks cannot be changed right now, or nothing.
export const whyNot = (vm) =>
  !vm ? '' : isOn(vm) ? `${vm.name} is running. Shut it down first` : isSuspended(vm) ? `${vm.name} is suspended. Start it and shut it down first` : ''

function Place({ place, pct }) {
  const shared = isStore(place.place)
  const room = place.forDisksBytes || 0
  const part = room > 0 ? Math.min(100, (place.promisedBytes / room) * 100) : 0
  const over = place.leftBytes <= 0
  return (
    <section className="st-kpi" style={{ '--tint': `var(--tint-${shared ? 'green' : 'blue'})`, '--ink': `var(--${shared ? 'green' : 'blue'})` }}>
      <div>
        <i aria-hidden="true"><svg viewBox="0 0 20 20" width="17" height="17" fill="none" stroke="currentColor" strokeWidth="1.5">
          {shared
            ? <><ellipse cx="10" cy="6" rx="7" ry="2.5"/><path d="M3 6v8c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5V6"/><path d="M3 10c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5"/></>
            : <><rect x="3" y="4" width="14" height="5" rx="1"/><rect x="3" y="11" width="14" height="5" rx="1"/><path d="M6 6.5h0M6 13.5h0"/></>}
        </svg></i>
        <b>{gib(Math.max(0, place.leftBytes))}<small> GiB left</small></b>
      </div>
      <h2>{place.place === 'shared store' ? 'Store shared' : shared ? `Store ${place.place.slice(6)}` : place.place}</h2>
      <p>{gib(place.promisedBytes)} GiB promised of {gib(room)}{pct !== 100 ? ` (${pct} % of ${gib(place.totalBytes)})` : ''}</p>
      <div className="st-bar" role="img" aria-label={`${Math.round(part)} % promised`}>
        <span style={{ width: `${part}%`, background: over ? 'var(--red)' : part > 85 ? 'var(--amber)' : 'var(--ink)' }} />
      </div>
    </section>
  )
}

function Create({ nodes, stores, onDone, onClose }) {
  const usable = stores.filter(s => s.readyOn > 0)
  const hasStore = usable.length > 0
  const [form, setForm] = useState({ name: '', backend: hasStore ? 'shared' : 'local', store: usable[0]?.name || '', size: '10', device: '', node: nodes[0] || '', erase: true })
  const onStore = stores.find(s => s.name === form.store)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const set = (k) => (e) => setForm(f => ({ ...f, [k]: e.target.value }))
  const ofNode = form.backend !== 'shared'
  const onLun = !ofNode && onStore?.protocol === 'lun'
  const sizeOk = form.backend === 'device' ? form.device.trim().startsWith('/') : Number(form.size) >= 1 && Number.isInteger(Number(form.size))
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      const body = { name: form.name.trim(), backend: form.backend }
      if (form.backend === 'device') body.device = form.device.trim(); else body.sizeGib = Number(form.size)
      if (ofNode && nodes.length > 1 && form.node) body.node = form.node
      if (!ofNode && form.store) body.store = form.store
      if (onLun && !form.erase) body.erase = false
      const made = await storageCall('POST', '/api/volumes', body)
      onDone(`Made the volume ${made?.name || body.name}`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="st-new">
        <h2 id="st-new">New volume</h2>
        <label>Name<input autoFocus value={form.name} onChange={set('name')} placeholder="data-1" required /></label>
        <div className="st-field"><span>Kept on</span>
          <div className="st-seg">
            {[['shared', 'A store'], ['local', 'A node’s disk'], ['device', 'Block device']].map(([id, label]) => (
              <button key={id} type="button" className={form.backend === id ? 'on' : ''} disabled={id === 'shared' && !hasStore}
                title={id === 'shared' && !hasStore ? 'The cluster has no store that a node can use' : undefined}
                onClick={() => setForm(f => ({ ...f, backend: id }))}>{label}</button>
            ))}
          </div>
          <small>{form.backend === 'shared' ? (onStore?.protocol === 'lun'
              ? 'A logical volume on the store’s LUN, active only where its machine runs. A machine with it can still move and start again elsewhere.'
              : 'A file on a store every node mounts. A machine with it can still move and start again elsewhere.')
            : form.backend === 'local' ? 'A file on one node. Only machines of that node, kept on that node, can have it.'
            : 'A disk or partition of one node, handed over whole. What is on it is left as it is.'}</small>
        </div>
        {form.backend === 'shared' && (
          <label>Store
            <select value={form.store} onChange={set('store')}>
              {stores.map(s => <option key={s.id} value={s.name} disabled={!s.readyOn}>{s.name} ({PROTOCOL[s.protocol] || s.protocol}{s.readyOn ? `, ${gib(s.freeBytes)} GiB free` : ', no node can use it now'})</option>)}
            </select>
          </label>
        )}
        {form.backend === 'device'
          ? <label>Device<input value={form.device} onChange={set('device')} placeholder="/dev/disk/by-id/…" spellCheck={false} /></label>
          : <label>Size, GiB<input value={form.size} onChange={set('size')} inputMode="numeric" /></label>}
        {onLun && (
          <>
            <label className="st-check"><input type="checkbox" checked={form.erase} onChange={e => setForm(f => ({ ...f, erase: e.target.checked }))} />
              <span>Erase what the LUN held there</span></label>
            <small>{form.erase
              ? 'The new volume is zeroed whole before it is made. That takes as long as writing its size.'
              : 'The volume keeps whatever the LUN held in that place, which may be what a deleted volume had.'}</small>
          </>
        )}
        {ofNode && nodes.length > 1 && (
          <label>Node<select value={form.node} onChange={set('node')}>{nodes.map(n => <option key={n}>{n}</option>)}</select></label>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !form.name.trim() || !sizeOk}>{busy ? 'Making it' : 'Make the volume'}</button>
        </div>
      </form>
    </div>
  )
}

// Attach, detach and delete: one question each, and the node's answer.
function Ask({ what, volume, vms, onDone, onClose }) {
  const machine = vms.find(v => v.id === volume.attachedTo)
  const free = vms.filter(v => !whyNot(v))
  const [vm, setVm] = useState(free[0]?.id || '')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async () => {
    setBusy(true); setError('')
    try {
      if (what === 'attach') {
        await storageCall('POST', `/api/volumes/${volume.id}/attach`, { vm })
        onDone(`Attached ${volume.name} to ${vms.find(v => v.id === vm)?.name || vm}`)
      } else if (what === 'detach') {
        await storageCall('POST', `/api/volumes/${volume.id}/detach`)
        onDone(`Detached ${volume.name}. It is kept`)
      } else {
        await storageCall('DELETE', `/api/volumes/${volume.id}`)
        onDone(`Deleted the volume ${volume.name}`)
      }
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="st-ask">
        {what === 'attach' ? (
          <>
            <h2 id="st-ask">Attach {volume.name}</h2>
            <label>To the machine
              <select autoFocus value={vm} onChange={e => setVm(e.target.value)}>
                {vms.map(v => <option key={v.id} value={v.id} disabled={!!whyNot(v)}>{v.name}{isOn(v) ? ' (running)' : isSuspended(v) ? ' (suspended)' : ''}</option>)}
              </select>
              <small>Only a machine that is shut down. Its system sees the volume the next time it starts, as <code>/dev/disk/by-id/virtio-{volume.serial}</code>.</small>
            </label>
          </>
        ) : what === 'detach' ? (
          <>
            <h2 id="st-ask">Detach {volume.name}{machine ? ` from ${machine.name}` : ''}?</h2>
            <p>{volume.withMachine
              ? 'It was made with the machine and would be deleted with it. Detached, it is kept as a volume of its own, with what is on it.'
              : 'It is kept, with what is on it, and can be attached again.'}</p>
          </>
        ) : (
          <>
            <h2 id="st-ask">Delete {volume.name}?</h2>
            <p>{volume.backend === 'device'
              ? 'The device is no longer a volume. What is on it is left as it is.'
              : `Its ${gib(volume.bytes)} GiB and everything on them are deleted. This cannot be undone.`}</p>
          </>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className={'st-btn ' + (what === 'delete' ? 'danger solid' : 'primary')} onClick={go} disabled={busy || (what === 'attach' && !vm)}>
            {what === 'attach' ? 'Attach' : what === 'detach' ? 'Detach' : 'Delete'}
          </button>
        </div>
      </div>
    </div>
  )
}

export default function Storage() {
  const { showToast } = useApp()
  const [space, setSpace] = useState(null)
  const [volumes, setVolumes] = useState(null)   // null until the node answers
  const [vms, setVms] = useState([])
  const [failed, setFailed] = useState(null)     // { status, message }
  const [asking, setAsking] = useState(null)     // { what, volume } or 'create'
  const [stores, setStores] = useState([])
  const [tab, setTab] = useState('volumes')
  const cluster = getActiveCluster()
  const admin = decodeTokenInfo(cluster?.token || '')?.role === 'admin'
  // Volumes are the operator's too; stores and the SAN are the administrator's.
  const operate = mayOperate(cluster)

  const load = async () => {
    try {
      const list = await storageCall('GET', '/api/volumes')
      setVolumes(Array.isArray(list) ? list : [])
      setFailed(null)
    } catch (e) { setFailed({ status: e.status, message: e.message }); return }
    storageCall('GET', '/api/volumes/space').then(setSpace).catch(() => {})
    storageCall('GET', '/api/stores').then(d => setStores(d?.stores || [])).catch(() => {})
    storageCall('GET', '/api/vms').then(d => setVms(Array.isArray(d) ? d.map(normalizeVm) : [])).catch(() => {})
  }
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [])

  const done = (said) => { setAsking(null); showToast(said); load() }
  const places = space?.places || []
  const pct = space?.diskPct ?? 100
  const nodes = places.filter(p => !isStore(p.place)).map(p => p.place)
  const attached = (volumes || []).filter(v => v.attachedTo).length

  let summary
  if (failed) summary = ''
  else if (!volumes) summary = 'Asking the node.'
  else if (!volumes.length) summary = 'No volumes yet.'
  else summary = `${volumes.length} ${volumes.length === 1 ? 'volume' : 'volumes'}, ${attached} attached to a machine.`

  return (
    <div className="st">
      <style>{CSS}</style>
      <header className="st-head">
        <div>
          <h1>Storage</h1>
          <p>{tab === 'volumes' ? summary : tab === 'stores' ? 'Where disks are kept that every node reaches.' : 'What the nodes see by iSCSI and Fibre Channel.'}</p>
        </div>
        {operate && volumes && tab === 'volumes' && <button className="st-btn primary" onClick={() => setAsking('create')}>New volume</button>}
      </header>

      <div className="st-tabs" role="tablist" aria-label="Storage">
        {[['volumes', 'Volumes'], ['stores', 'Stores'], ['san', 'SAN']].map(([id, label]) => (
          <button key={id} type="button" role="tab" aria-selected={tab === id} className={tab === id ? 'on' : ''} onClick={() => setTab(id)}>{label}</button>
        ))}
      </div>

      {tab === 'stores' && <Stores admin={admin} showToast={showToast} />}
      {tab === 'san' && <San admin={admin} showToast={showToast} />}
      {tab === 'volumes' && <>

      {failed && (failed.status === 404 ? (
        <p className="st-warn" role="status">
          This node has no volumes to show. It runs in demonstration mode, with no virtual machines of its own, or its
          software is older than volumes. Nothing is made up here in their place.
        </p>
      ) : (
        <p className="st-warn" role="alert">The node did not answer about its volumes: {failed.message}</p>
      ))}

      {places.length > 0 && !failed && (
        <>
          <div className="st-kpis">{places.map(p => <Place key={p.place} place={p} pct={pct} />)}</div>
          <p className="st-note">
            Space is counted by what was promised to machines and volumes, not by what they have written so far. Up to {pct} % of each
            place may be promised; that limit is set in DRS.
          </p>
        </>
      )}

      {volumes && volumes.length > 0 && (
        <div className="st-panel">
          <table>
            <thead><tr><th>Name</th><th>Kept on</th><th>Size</th><th>Node</th><th>Attached to</th><th>When its machine is deleted</th>{operate && <th><span className="st-sr">Actions</span></th>}</tr></thead>
            <tbody>
              {volumes.map(v => {
                const machine = vms.find(m => m.id === v.attachedTo)
                const held = whyNot(machine)
                return (
                  <tr key={v.id}>
                    <th scope="row">{v.name}<small><code>{v.id}</code></small></th>
                    <td>{v.storeName ? `Store ${v.storeName}` : BACKEND[v.backend] || v.backend}{v.backend === 'device' && <small><code>{v.path}</code></small>}{v.backend === 'lun' && <small>A logical volume on its LUN</small>}</td>
                    <td>{gib(v.bytes)} GiB</td>
                    <td>{v.nodeName || (v.backend === 'shared' || v.backend === 'lun' ? 'any' : '—')}</td>
                    <td>{v.attachedTo ? (v.attachedName || v.attachedTo) : <span className="st-dim">none</span>}</td>
                    <td>{v.withMachine ? 'Deleted with it' : 'Kept'}</td>
                    {operate && (
                      <td className="st-acts">
                        {v.attachedTo
                          ? <button className="st-btn" disabled={!!held} title={held || undefined} onClick={() => setAsking({ what: 'detach', volume: v })}>Detach</button>
                          : <>
                              <button className="st-btn" disabled={!vms.length} title={!vms.length ? 'There are no machines' : undefined} onClick={() => setAsking({ what: 'attach', volume: v })}>Attach</button>
                              <button className="st-btn danger" onClick={() => setAsking({ what: 'delete', volume: v })}>Delete</button>
                            </>}
                        {held && <small>{held}</small>}
                      </td>
                    )}
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      {volumes && volumes.length === 0 && (
        <p className="st-empty">A volume is a disk with a name of its own. It can be attached to a machine, detached, and attached to another, and it stays when the machine is deleted.</p>
      )}

      {!failed && volumes && (
        <p className="st-foot">Not here yet: disks replicated across the nodes themselves, changing a volume's size, and attaching to a running machine. Snapshots are of a whole machine, in its detail under Virtual machines.</p>
      )}

      </>}

      {asking === 'create' && <Create nodes={nodes} stores={stores} onDone={done} onClose={() => setAsking(null)} />}
      {asking && asking !== 'create' && <Ask what={asking.what} volume={asking.volume} vms={vms} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.st { height: 100%; overflow-y: auto; padding: 22px 28px 32px; background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.st h1, .st h2, .st p { margin: 0; }
.st-head { display: flex; align-items: center; gap: 16px; margin-bottom: 16px; min-height: 36px; }
.st-head > div { margin-right: auto; }
.st-head h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
.st-head p { color: var(--dim); font-variant-numeric: tabular-nums; }
.st code { font-family: 'IBM Plex Mono', monospace; font-size: 12px; }
.st-warn { border-radius: 12px; padding: 12px 16px; margin-bottom: 14px !important; max-width: 80ch;
  border: 1px solid color-mix(in srgb, var(--amber) 60%, transparent); background: color-mix(in srgb, var(--amber) 10%, transparent); }
.st-kpis { display: flex; flex-wrap: wrap; gap: 12px; margin-bottom: 10px; }
.st-kpi { flex: 1 1 190px; max-width: 420px; min-width: 0; background: linear-gradient(180deg, var(--tint) 0%, var(--panel) 85%); border: 1px solid var(--line); border-radius: 12px; padding: 14px 16px; }
.st-kpi > div:first-child { display: flex; align-items: center; gap: 10px; }
.st-kpi i { width: 32px; height: 32px; border-radius: 8px; background: var(--panel); border: 1px solid var(--line); display: grid; place-items: center; flex: none; color: var(--ink); }
.st-kpi b { font-size: 26px; font-weight: 700; letter-spacing: -0.02em; line-height: 1; font-variant-numeric: tabular-nums; }
.st-kpi b small { font-size: 14px; font-weight: 600; letter-spacing: 0; color: var(--faint); }
.st-kpi h2 { font-size: 13px; font-weight: 600; margin: 10px 0 2px; }
.st-kpi p { font-size: 12px; color: var(--faint); font-variant-numeric: tabular-nums; }
.st-bar { margin-top: 10px; height: 6px; border-radius: 3px; background: var(--line); overflow: hidden; }
.st-bar span { display: block; height: 6px; border-radius: 3px; }
.st-note { color: var(--dim); font-size: 12.5px; max-width: 96ch; margin-bottom: 16px !important; }
.st-panel { background: var(--panel); border: 1px solid var(--line); border-radius: 12px; overflow-x: auto; }
.st table { width: 100%; border-collapse: collapse; }
.st thead th { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); background: var(--panel2); text-align: left;
  padding: 10px 14px; border-bottom: 1px solid var(--line); white-space: nowrap; }
.st tbody th, .st tbody td { padding: 10px 14px; border-top: 1px solid var(--line); text-align: left; vertical-align: top; font-variant-numeric: tabular-nums; }
.st tbody tr:first-child th, .st tbody tr:first-child td { border-top: 0; }
.st tbody th { font-weight: 700; }
.st td small, .st tbody th small { display: block; color: var(--dim); font-size: 12px; font-weight: 400; }
.st-dim { color: var(--faint); }
.st-acts { white-space: nowrap; text-align: right !important; }
.st-acts .st-btn { height: 28px; padding: 0 10px; margin-left: 6px; }
.st-acts small { white-space: normal; text-align: right; margin-top: 4px; }
.st-btn { font: inherit; font-size: 13px; font-weight: 600; color: var(--text); background: var(--panel); border: 1px solid var(--line2);
  border-radius: 8px; padding: 0 14px; height: 34px; cursor: pointer; white-space: nowrap; }
.st-btn:hover:not(:disabled) { background: var(--panel2); }
.st-btn:disabled { opacity: .55; cursor: default; }
.st-btn.primary { background: var(--green); border-color: var(--green); color: var(--on-green); }
.st-btn.primary:hover:not(:disabled) { background: var(--green); filter: brightness(1.08); }
.st-btn.danger { color: var(--red); border-color: color-mix(in srgb, var(--red) 45%, transparent); }
.st-btn.danger.solid { background: var(--red); border-color: var(--red); color: var(--bg); }
.st button:focus-visible, .st input:focus-visible, .st select:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.st-empty, .st-foot { color: var(--dim); max-width: 86ch; }
.st-foot { margin-top: 18px !important; font-size: 12.5px; color: var(--faint); }
.st-error { color: var(--red); font-weight: 500; }
.st-sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }
.st-veil { position: fixed; inset: 0; z-index: 200; background: rgba(0,0,0,.6); display: flex; align-items: flex-start; justify-content: center; padding: 8vh 16px; overflow-y: auto; }
.st-dialog { width: 100%; max-width: 500px; background: var(--panel); border: 1px solid var(--line2); border-radius: 12px; padding: 24px; box-shadow: var(--shadow); display: grid; gap: 16px; }
.st-dialog h2 { font-size: 18px; font-weight: 700; }
.st-dialog p { color: var(--dim); }
.st-dialog label, .st-field { display: grid; gap: 6px; font-size: 13px; font-weight: 500; }
.st-dialog small { font-size: 12.5px; font-weight: 400; color: var(--dim); }
.st-dialog input, .st-dialog select { font: inherit; padding: 8px 10px; border-radius: 8px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); width: 100%; min-width: 0; }
.st-seg { display: flex; border: 1px solid var(--line2); border-radius: 8px; overflow: hidden; }
.st-seg button { flex: 1; font: inherit; font-size: 13px; font-weight: 500; height: 34px; background: var(--bg); color: var(--dim); border: 0; border-left: 1px solid var(--line2); cursor: pointer; }
.st-seg button:first-child { border-left: 0; }
.st-seg button.on { background: var(--green); color: var(--on-green); font-weight: 600; }
.st-seg button:disabled { opacity: .5; cursor: default; }
.st-ends { display: flex; justify-content: flex-end; gap: 8px; }
.st-tabs { display: flex; gap: 4px; border-bottom: 1px solid var(--line); margin-bottom: 16px; }
.st-tabs button { font: inherit; font-size: 13px; font-weight: 600; color: var(--dim); background: none; border: 0; border-bottom: 2px solid transparent; padding: 8px 14px; margin-bottom: -1px; cursor: pointer; }
.st-tabs button.on { color: var(--text); border-bottom-color: var(--green); }
.st-sub { display: flex; align-items: center; gap: 8px; margin-bottom: 14px; min-height: 34px; }
.st-sub p { margin-right: auto; color: var(--dim); max-width: 86ch; }
.st-h { font-size: 14px; font-weight: 700; margin: 22px 0 10px !important; }
.st-h:first-of-type { margin-top: 4px !important; }
.st-dot { display: inline-block; width: 8px; height: 8px; border-radius: 50%; margin-right: 7px; background: var(--faint); }
.st-dot.ok { background: var(--green); } .st-dot.some { background: var(--amber); } .st-dot.none { background: var(--red); }
.st-amber { color: var(--amber) !important; } .st-red { color: var(--red) !important; }
.st-link { font: inherit; color: inherit; background: none; border: 0; padding: 0; cursor: pointer; text-decoration: underline dotted; text-underline-offset: 3px; white-space: nowrap; }
.st-line { white-space: nowrap; } .st-line small { white-space: normal; }
.st tr.st-inner td { background: var(--panel2); padding: 8px 14px 10px 28px; }
.st-nodes { list-style: none; margin: 0; padding: 0; display: grid; gap: 4px; }
.st-nodes li { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 12px; }
.st-nodes li b { min-width: 9ch; }
.st-dialog.wide { max-width: 620px; }
.st-dialog em { font-style: normal; font-weight: 400; color: var(--faint); margin-left: 6px; }
.st-two { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.st-picks { display: grid; gap: 6px; max-height: 260px; overflow-y: auto; }
.st-pick { display: flex !important; grid-template-columns: none; align-items: flex-start; gap: 10px !important; border: 1px solid var(--line2); border-radius: 8px; padding: 9px 11px; cursor: pointer; }
.st-pick.on { border-color: var(--green); background: color-mix(in srgb, var(--green) 8%, transparent); }
.st-pick.off { opacity: .6; cursor: default; }
.st-pick input, .st-check input { width: auto !important; margin-top: 3px; }
.st-pick span { display: grid; gap: 2px; min-width: 0; } .st-pick code { word-break: break-all; }
.st-check { display: flex !important; align-items: flex-start; gap: 8px !important; font-weight: 500; }
@media (max-width: 760px) { .st { padding: 16px; } .st-two { grid-template-columns: 1fr; } }
`

export { CSS as STORAGE_CSS }
