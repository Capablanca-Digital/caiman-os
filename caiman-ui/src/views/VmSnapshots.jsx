import { useEffect, useRef, useState } from 'react'
import { useApp } from '../store.jsx'
import { storageCall, gib } from './Storage.jsx'

// A machine's snapshots in its detail: the machine as it was at a moment,
// every disk of it and, of a running one, its memory too if asked. The
// node that has the machine keeps the list and refuses what cannot be
// done, in its own words: nothing is guessed here about its stores.
// The look is the one of the list of disks, whose styles this uses.

const MOST = 32
const isOn = (vm) => vm.status === 'RUNNING' || vm.status === 'BOOTING'
const isPaused = (vm) => isOn(vm) && vm.powerState === 'Paused'
const isSuspended = (vm) => vm.status === 'STOPPED' && vm.powerState === 'Suspended'
const when = (d) => d ? new Date(d).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' }) : 'at a time unknown'
const size = (bytes) => bytes == null ? 'size unknown' : bytes < 2 ** 30 ? `${Math.max(1, Math.round(bytes / 2 ** 20))} MiB` : `${gib(bytes)} GiB`
const holds = (s) => `${s.memory ? 'Disks and memory' : 'Disks'}${s.running ? ', taken while running' : ''}`

export default function VmSnapshots({ vm, admin, openTake, onList, onClone, onChanged }) {
  const { showToast } = useApp()
  const [list, setList] = useState(null)
  const [failed, setFailed] = useState('')
  const [asking, setAsking] = useState(null)   // 'take', or { what: 'revert' | 'delete', snap }
  const [form, setForm] = useState({ name: '', description: '', memory: false })
  const [disksOnly, setDisksOnly] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const box = useRef(null)

  const load = async (mine = () => true) => {
    try {
      const l = await storageCall('GET', `/api/vms/${vm.id}/snapshots`)
      if (!mine()) return
      const all = Array.isArray(l) ? l : []
      setList(all); setFailed(''); onList?.(all)
    } catch (e) {
      if (!mine()) return
      // A node older than snapshots has no such list to give.
      setList([]); setFailed(e.status === 404 || e.status === 405 ? 'This node does not keep snapshots yet.' : e.message); onList?.([])
    }
  }
  useEffect(() => {
    let mine = true
    setList(null); setAsking(null); setError(''); onList?.([])
    load(() => mine)
    return () => { mine = false }
  }, [vm.id])
  // What it may be asked changes with the machine's state; the list does not.
  useEffect(() => { setAsking(null); setError('') }, [vm.status, vm.powerState])

  const on = isOn(vm)
  const gone = vm.status === 'UNKNOWN' || vm.status === 'RECOVERING'
  const full = (list?.length || 0) >= MOST
  const noTake = gone ? 'Its node is not responding'
    : isSuspended(vm) ? 'Start it and shut it down first: part of it is in memory'
    : full ? `It has ${MOST} already: delete one first` : ''
  const noRevert = gone ? 'Its node is not responding' : on ? 'Stop it first' : ''

  const take = () => {
    if (noTake) return
    setError(''); setForm({ name: '', description: '', memory: false }); setAsking('take')
    setTimeout(() => box.current?.querySelector('form')?.scrollIntoView({ block: 'nearest', behavior: 'smooth' }), 50)
  }
  // The entry of the Actions menu opens the same form.
  const asked = useRef(openTake)
  useEffect(() => {
    if (openTake === asked.current) return
    asked.current = openTake
    if (list) take()
  }, [openTake, list])

  const act = async (call, said) => {
    setBusy(true); setError('')
    try {
      const answer = await call()
      showToast(said(answer)); setAsking(null)
      await load(); onChanged?.()
    } catch (e) { setError(e.message) }
    setBusy(false)
  }
  const submit = (e) => {
    e.preventDefault()
    const name = form.name.trim()
    return act(
      () => storageCall('POST', `/api/vms/${vm.id}/snapshots`, { name, description: form.description.trim() || undefined, memory: on && form.memory }),
      (taken) => `Snapshot ${name} of ${vm.name} taken${taken?.stoppedMs != null ? `. It was stopped for ${taken.stoppedMs} ms` : ''}`)
  }
  const confirm = () => {
    const { what, snap } = asking
    if (what === 'delete') return act(() => storageCall('DELETE', `/api/vms/${vm.id}/snapshots/${encodeURIComponent(snap.id)}`), () => `Snapshot ${snap.name} deleted`)
    const alone = snap.memory && disksOnly
    return act(
      () => storageCall('POST', `/api/vms/${vm.id}/snapshots/${encodeURIComponent(snap.id)}/revert${alone ? '?disksOnly=true' : ''}`),
      (back) => `${vm.name} is back as the snapshot ${snap.name} has it${back?.wentBackWithMemory ? '. It is suspended at that moment: Start goes on from there' : ''}`)
  }

  return (
    <section className="vd vs" ref={box}>
      <style>{CSS}</style>
      <div className="vd-head">
        <h3>Snapshots{list?.length ? <span className="vs-count"> {list.length} of {MOST}</span> : null}</h3>
        {admin && list && !failed && asking !== 'take' && (
          <button className="vd-btn" disabled={!!noTake} title={noTake || undefined} onClick={take}>Take a snapshot</button>
        )}
      </div>
      {list === null ? <p className="vd-note">Asking the node</p>
        : failed ? <p className="vd-note">{failed}</p>
        : list.length === 0 ? (asking !== 'take' && <p className="vd-note">No snapshot yet. One keeps the machine as it is now, to go back to.</p>) : (
        <ul>
          {list.map(s => {
            const mine = asking && asking !== 'take' && asking.snap.id === s.id
            return (
              <li key={s.id}>
                <div className="vd-row">
                  <div>
                    <b>{s.name}</b>
                    <span>{when(s.takenAt)}{s.by ? `, by ${s.by}` : ''}</span>
                    <small>{holds(s)}. {size(s.bytes)}, {s.sharedBlocks ? 'sharing blocks with the disks' : 'a whole copy'}.</small>
                    {s.description && <small className="vs-desc">{s.description}</small>}
                  </div>
                  {admin && !mine && (
                    <div className="vd-acts">
                      <button className="vd-btn" disabled={!!noRevert} title={noRevert || 'Puts the machine back as it was then'} onClick={() => { setError(''); setDisksOnly(false); setAsking({ what: 'revert', snap: s }) }}>Revert</button>
                      <button className="vd-btn" disabled={gone} title={gone ? 'Its node is not responding' : 'A new machine with a copy of the disks it holds'} onClick={() => onClone?.(s)}>Clone</button>
                      <button className="vd-btn danger" disabled={gone} title={gone ? 'Its node is not responding' : undefined} onClick={() => { setError(''); setAsking({ what: 'delete', snap: s }) }}>Delete</button>
                    </div>
                  )}
                </div>
                {mine && (
                  <div className="vd-ask" role="alert">
                    {asking.what === 'delete' ? (
                      <p>Delete the snapshot <b>{s.name}</b>? The machine is not touched, and there is no going back to that moment after. This cannot be undone.</p>
                    ) : (
                      <>
                        <p>Put <b>{vm.name}</b> back as it was on {when(s.takenAt)}? What its disks hold now is lost{isSuspended(vm) ? ', and so is what it had in memory when it was suspended' : ''}. The snapshot stays.</p>
                        {s.memory && (
                          <div className="vs-how" role="radiogroup" aria-label="What to go back to">
                            <label><input type="radio" name="vs-how" checked={!disksOnly} onChange={() => setDisksOnly(false)} />
                              <span><b>Go on from that moment</b>It is left suspended as it was then, and Start goes on from there.</span></label>
                            <label><input type="radio" name="vs-how" checked={disksOnly} onChange={() => setDisksOnly(true)} />
                              <span><b>Its disks only</b>The memory it holds is left out. It starts afresh from those disks, as after a power cut.</span></label>
                          </div>
                        )}
                      </>
                    )}
                    {error && <p className="vd-error">{error}</p>}
                    <div>
                      <button className={'vd-btn ' + (asking.what === 'delete' ? 'danger solid' : 'primary')} onClick={confirm} disabled={busy}>
                        {asking.what === 'delete' ? (busy ? 'Deleting' : 'Delete') : (busy ? 'Going back' : 'Revert')}</button>
                      <button className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </div>
                )}
              </li>
            )
          })}
        </ul>
      )}
      {admin && !failed && list && asking !== 'take' && noTake && <p className="vd-note">{noTake} to take a snapshot.</p>}

      {asking === 'take' && (
        <form className="vd-ask" onSubmit={submit}>
          <label>Name<input autoFocus required maxLength={64} value={form.name} onChange={e => setForm(f => ({ ...f, name: e.target.value }))} autoComplete="off" spellCheck={false} placeholder="before-the-upgrade" /></label>
          <label>Description, if any<input maxLength={200} value={form.description} onChange={e => setForm(f => ({ ...f, description: e.target.value }))} autoComplete="off" /></label>
          {on && !isPaused(vm) && (
            <label className="vs-tick"><input type="checkbox" checked={form.memory} onChange={e => setForm(f => ({ ...f, memory: e.target.checked }))} />
              <span>With its memory: going back leaves it running as it was at this moment</span></label>
          )}
          <small>{!on
            ? 'Every disk of it is kept as it is now. Where its store can share blocks that takes a moment; elsewhere each disk is copied whole, which takes a while with a large one. This waits until it is done.'
            : isPaused(vm) ? 'It is paused and stays so. Its disks are kept as they are now, without its memory, and only where its store can share blocks.'
            : form.memory ? 'It is stopped while its memory is written beside the snapshot: seconds, more with more memory. Then it goes on. Only where its store can share blocks.'
            : 'It is stopped for a moment, a fraction of a second, and goes on. Its disks are kept as after a power cut at this moment. Only where its store can share blocks.'}</small>
          {error && <p className="vd-error" role="alert">{error}</p>}
          <div>
            <button type="submit" className="vd-btn primary" disabled={busy || !form.name.trim()}>{busy ? 'Taking it' : 'Take the snapshot'}</button>
            <button type="button" className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      )}
    </section>
  )
}

const CSS = `
.vs-count { font-weight: 500; letter-spacing: 0; text-transform: none; margin-left: 6px; }
.vs .vd-row span { display: block; margin-top: 1px; }
.vs .vd-row small.vs-desc { color: var(--dim); overflow-wrap: anywhere; }
.vs-tick, .vs-how label { display: flex !important; align-items: flex-start; gap: 8px; font-weight: 400 !important; cursor: pointer; }
.vs-tick input, .vs-how input { width: auto !important; margin: 3px 0 0; flex: none; padding: 0; }
.vs-how { display: grid; gap: 8px; }
.vs-how span { font-size: 12.5px; color: var(--dim); }
.vs-how span b { display: block; color: var(--text); font-weight: 600; font-size: 13px; }
`
