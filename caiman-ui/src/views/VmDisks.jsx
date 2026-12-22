import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { storageCall, whyNot, gib } from './Storage.jsx'

// A machine's disks in its detail: the one it starts from and the others,
// each with the volume it is. Adding, detaching and deleting are asked of
// the node, which refuses what cannot be done.

export default function VmDisks({ vm, admin, onVolumes }) {
  const { showToast } = useApp()
  const [disks, setDisks] = useState(null)
  const [volumes, setVolumes] = useState([])
  const [asking, setAsking] = useState(null)   // 'add', or { what: 'detach' | 'delete', disk, volume }
  const [form, setForm] = useState({ kind: 'new', size: '10', volume: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const load = async (mine = () => true) => {
    const d = await storageCall('GET', `/api/vms/${vm.id}/disks`).catch(() => null)
    // A node older than volumes, or in demonstration mode, has none to tell of.
    const v = await storageCall('GET', '/api/volumes').catch(() => [])
    if (!mine()) return
    setDisks(Array.isArray(d) ? d : [])
    setVolumes(Array.isArray(v) ? v : [])
    onVolumes?.((Array.isArray(v) ? v : []).filter(x => x.attachedTo === vm.id))
  }
  useEffect(() => {
    let mine = true
    setDisks(null); setAsking(null); setError('')
    load(() => mine)
    return () => { mine = false }
  }, [vm.id, vm.status])

  const held = vm.status === 'UNKNOWN' || vm.status === 'RECOVERING' ? 'Its node is not responding' : whyNot(vm)
  const ofDisk = (d) => volumes.find(v => v.attachedTo === vm.id && v.serial === d.id)
  const free = volumes.filter(v => !v.attachedTo)

  const act = async (call, said) => {
    setBusy(true); setError('')
    try { await call(); showToast(said); setAsking(null); await load() }
    catch (e) { setError(e.message) }
    setBusy(false)
  }
  const add = (e) => {
    e.preventDefault()
    if (form.kind === 'new') return act(() => storageCall('POST', `/api/vms/${vm.id}/disks`, { sizeGib: Number(form.size) }), `Gave ${vm.name} a new disk of ${form.size} GiB`)
    const v = free.find(x => x.id === (form.volume || free[0]?.id))
    return act(() => storageCall('POST', `/api/volumes/${v.id}/attach`, { vm: vm.id }), `Attached ${v.name} to ${vm.name}`)
  }
  const confirm = () => {
    const { what, disk, volume } = asking
    if (what === 'detach') return act(() => storageCall('POST', `/api/volumes/${volume.id}/detach`), `Detached ${volume.name}. It is kept`)
    return act(() => storageCall('DELETE', `/api/vms/${vm.id}/disks/${encodeURIComponent(disk.id)}`), `Deleted the disk ${volume?.name || disk.id}`)
  }
  const sizeOk = Number(form.size) >= 1 && Number.isInteger(Number(form.size))

  return (
    <section className="vd">
      <style>{CSS}</style>
      <div className="vd-head">
        <h3>Disks</h3>
        {admin && disks && asking !== 'add' && (
          <button className="vd-btn" disabled={!!held} title={held || undefined} onClick={() => { setError(''); setForm({ kind: 'new', size: '10', volume: '' }); setAsking('add') }}>Add a disk</button>
        )}
      </div>
      {disks === null ? <p className="vd-note">Asking the node</p> : disks.length === 0 ? <p className="vd-note">The node told of no disks.</p> : (
        <ul>
          {disks.map(d => {
            const v = ofDisk(d)
            const mine = asking && asking !== 'add' && asking.disk.id === d.id
            return (
              <li key={d.id}>
                <div className="vd-row">
                  <div>
                    <b>{d.boot ? 'Boot disk' : v?.name || d.id}</b>
                    <span>{d.bytes ? `${gib(d.bytes)}\u00a0GiB` : 'size unknown'}{d.kind === 'device' ? `, device ${d.path}` : ''}{d.cache === 'direct' ? ', past the node’s cache' : ''}</span>
                    <small>{d.boot ? 'The machine starts from it. Deleted with the machine.'
                      : !v ? 'Deleted with the machine.'
                      : v.withMachine ? 'Made with the machine: deleted with it.'
                      : 'A volume made apart: kept when the machine is deleted.'}</small>
                  </div>
                  {admin && !d.boot && !mine && (
                    <div className="vd-acts">
                      {v && <button className="vd-btn" disabled={!!held} title={held || (v.withMachine ? 'Keeps it as a volume of its own' : undefined)} onClick={() => { setError(''); setAsking({ what: 'detach', disk: d, volume: v }) }}>{v.withMachine ? 'Detach and keep' : 'Detach'}</button>}
                      {(!v || v.withMachine) && <button className="vd-btn danger" disabled={!!held} title={held || undefined} onClick={() => { setError(''); setAsking({ what: 'delete', disk: d, volume: v }) }}>Delete</button>}
                    </div>
                  )}
                </div>
                {mine && (
                  <div className="vd-ask" role="alert">
                    <p>{asking.what === 'detach'
                      ? <>Detach <b>{v.name}</b>? It is kept in Storage, with what is on it, and can be attached again.</>
                      : <>Delete <b>{v?.name || d.id}</b> and everything on it? This cannot be undone.</>}</p>
                    {error && <p className="vd-error">{error}</p>}
                    <div>
                      <button className={'vd-btn ' + (asking.what === 'delete' ? 'danger solid' : 'primary')} onClick={confirm} disabled={busy}>{asking.what === 'delete' ? 'Delete' : 'Detach'}</button>
                      <button className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </div>
                )}
              </li>
            )
          })}
        </ul>
      )}
      {admin && held && disks?.length > 0 && <p className="vd-note">{held} to change its disks.</p>}

      {asking === 'add' && (
        <form className="vd-ask" onSubmit={add}>
          <div className="vd-seg">
            <button type="button" className={form.kind === 'new' ? 'on' : ''} onClick={() => setForm(f => ({ ...f, kind: 'new' }))}>A new disk</button>
            <button type="button" className={form.kind === 'volume' ? 'on' : ''} disabled={!free.length} title={!free.length ? 'No volume is free. Make one in Storage' : undefined}
              onClick={() => setForm(f => ({ ...f, kind: 'volume' }))}>A volume there is</button>
          </div>
          {form.kind === 'new' ? (
            <label>Size, GiB<input autoFocus value={form.size} onChange={e => setForm(f => ({ ...f, size: e.target.value }))} inputMode="numeric" />
              <small>An empty disk kept beside the machine's own. It is deleted with the machine.</small></label>
          ) : (
            <label>Volume
              <select value={form.volume || free[0]?.id || ''} onChange={e => setForm(f => ({ ...f, volume: e.target.value }))}>
                {free.map(v => <option key={v.id} value={v.id}>{v.name}, {gib(v.bytes)} GiB{v.nodeName ? `, ${v.nodeName}` : ', shared store'}</option>)}
              </select>
              <small>It is kept when the machine is deleted.</small></label>
          )}
          {error && <p className="vd-error" role="alert">{error}</p>}
          <div>
            <button type="submit" className="vd-btn primary" disabled={busy || (form.kind === 'new' ? !sizeOk : !free.length)}>{busy ? 'Adding' : 'Add'}</button>
            <button type="button" className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      )}
    </section>
  )
}

const CSS = `
.vd { margin: 4px 0 18px; }
.vd-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: 8px; }
.vd h3 { margin: 0; font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); }
.vd ul { list-style: none; margin: 0; padding: 0; border: 1px solid var(--line); border-radius: 8px; }
.vd li + li { border-top: 1px solid var(--line); }
.vd-row { display: flex; align-items: flex-start; gap: 10px; padding: 10px 12px; }
.vd-row > div:first-child { flex: 1; min-width: 0; }
.vd-row b { font-weight: 600; margin-right: 8px; overflow-wrap: anywhere; }
.vd-row span { color: var(--dim); font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
.vd-row small { display: block; color: var(--faint); font-size: 12px; margin-top: 2px; }
.vd-acts { display: flex; flex-wrap: wrap; justify-content: flex-end; gap: 6px; flex: none; max-width: 50%; }
.vd-btn { font: inherit; font-size: 12.5px; font-weight: 600; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; padding: 0 10px; height: 28px; cursor: pointer; white-space: nowrap; }
.vd-btn:hover:not(:disabled) { background: var(--panel2); }
.vd-btn:disabled { opacity: .55; cursor: default; }
.vd-btn.primary { background: var(--green); border-color: var(--green); color: var(--on-green); }
.vd-btn.primary:hover:not(:disabled) { background: var(--green); filter: brightness(1.08); }
.vd-btn.danger { color: var(--red); border-color: color-mix(in srgb, var(--red) 45%, transparent); }
.vd-btn.danger.solid { background: var(--red); border-color: var(--red); color: var(--bg); }
.vd-btn:focus-visible, .vd input:focus-visible, .vd select:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; }
.vd-note { color: var(--dim); font-size: 12.5px; margin: 8px 0 0; }
.vd-error { color: var(--red); font-weight: 500; }
.vd-ask { display: grid; gap: 10px; padding: 12px; background: var(--panel2); border-top: 1px solid var(--line); }
form.vd-ask { margin-top: 8px; border: 1px solid var(--line); border-radius: 8px; }
.vd-ask p { margin: 0; }
.vd-ask > div:last-child { display: flex; gap: 8px; }
.vd-ask label { display: grid; gap: 5px; font-size: 13px; font-weight: 500; }
.vd-ask small { font-size: 12px; font-weight: 400; color: var(--dim); }
.vd-ask input, .vd-ask select { font: inherit; padding: 7px 10px; border-radius: 6px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); width: 100%; min-width: 0; }
.vd-seg { display: flex; border: 1px solid var(--line2); border-radius: 6px; overflow: hidden; }
.vd-seg button { flex: 1; font: inherit; font-size: 12.5px; font-weight: 500; height: 30px; background: var(--bg); color: var(--dim); border: 0; cursor: pointer; }
.vd-seg button + button { border-left: 1px solid var(--line2); }
.vd-seg button.on { background: var(--green); color: var(--on-green); font-weight: 600; }
.vd-seg button:disabled { opacity: .5; cursor: default; }
`
