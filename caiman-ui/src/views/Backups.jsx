import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useApp, clusterFetch } from '../store.jsx'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { draw, ICON, Card, Bar, EDS_CSS, fmtDate } from '../components/eds.jsx'

// How far a piece of work has gone: a bar that fills, in one color.
const Far = ({ pct, text }) => <span className="bk-prog"><i><b style={{ width: `${Math.max(2, pct)}%` }} /></i><span>{text}</span></span>
import { isAdministrator, mayOperate } from '../components/clusters/ClusterStore.js'

// The backups of the machines: what there is, what is being done now,
// the plans that take them by themselves, and where they go. The nodes do
// the work; this page asks for it and shows how it goes.

const size = (bytes) => {
  if (bytes == null) return '—'
  if (bytes >= 2 ** 30) return `${(bytes / 2 ** 30).toFixed(1)} GiB`
  if (bytes >= 2 ** 20) return `${Math.round(bytes / 2 ** 20)} MiB`
  return `${Math.ceil(bytes / 1024)} KiB`
}
const when = (at) => (at ? fmtDate(new Date(at)) : '—')
const ago = (at) => {
  const mins = Math.max(0, Math.round((Date.now() - new Date(at).getTime()) / 60000))
  if (mins < 60) return `${mins} min ago`
  if (mins < 48 * 60) return `${Math.round(mins / 60)} h ago`
  return `${Math.round(mins / 1440)} days ago`
}
const DAYS = [['mon', 'Mon'], ['tue', 'Tue'], ['wed', 'Wed'], ['thu', 'Thu'], ['fri', 'Fri'], ['sat', 'Sat'], ['sun', 'Sun']]
const daysWord = (days) => (!days?.length ? 'Every day' : DAYS.filter(([key]) => days.includes(key)).map(([, word]) => word).join(', '))
const keepsWord = (keep) => [['last', 'last'], ['daily', 'days'], ['weekly', 'weeks'], ['monthly', 'months']].filter(([key]) => keep?.[key] > 0).map(([key, word]) => `${keep[key]} ${word}`).join(', ')
const WHAT = { backup: 'Backing up', restore: 'Restoring', verify: 'Reading again', clean: 'Cleaning', copy: 'Copying to another store' }
// The same backup can be in more than one store: each call says which.
const at = (b) => `?store=${encodeURIComponent(b.storeId)}`
const day = (at) => new Date(at).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' })
const isVault = (store) => store?.protocol === 'vault'
const daysOf = (n) => `${n} ${Number(n) === 1 ? 'day' : 'days'}`

// What else can be done with a row, under one button: what cannot be done
// right now stays in the list and says why.
function More({ label, items }) {
  const [open, setOpen] = useState(false)
  const box = useRef(null)
  // The list is laid over the page, not inside the table, so a short table does not cut it.
  const [at, setAt] = useState(null)
  const toggle = () => {
    if (!open) {
      const r = box.current.getBoundingClientRect()
      const below = window.innerHeight - r.bottom
      setAt({ position: 'fixed', right: Math.max(8, window.innerWidth - r.right), ...(below < 280 && r.top > below ? { bottom: window.innerHeight - r.top + 4, top: 'auto' } : { top: r.bottom + 4, bottom: 'auto' }) })
    }
    setOpen(o => !o)
  }
  useEffect(() => {
    if (!open) return
    const was = box.current.getBoundingClientRect().top
    const shut = () => { if (!box.current || Math.abs(box.current.getBoundingClientRect().top - was) > 2) setOpen(false) }
    window.addEventListener('scroll', shut, true)
    window.addEventListener('resize', shut)
    return () => { window.removeEventListener('scroll', shut, true); window.removeEventListener('resize', shut) }
  }, [open])
  useEffect(() => {
    if (!open) return
    box.current?.querySelector('[role="menuitem"]:not(:disabled)')?.focus({ preventScroll: true })
    const away = (e) => { if (!box.current?.contains(e.target)) setOpen(false) }
    const keys = (e) => {
      if (e.key === 'Escape') { setOpen(false); box.current?.querySelector('.bk-more-open')?.focus() }
      if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return
      e.preventDefault()
      const all = [...box.current.querySelectorAll('[role="menuitem"]:not(:disabled)')]
      const now = all.indexOf(document.activeElement)
      all[(now + (e.key === 'ArrowDown' ? 1 : all.length - 1)) % all.length]?.focus()
    }
    document.addEventListener('mousedown', away)
    document.addEventListener('keydown', keys)
    return () => { document.removeEventListener('mousedown', away); document.removeEventListener('keydown', keys) }
  }, [open])
  if (!items.length) return null
  return (
    <span className="bk-more" ref={box}>
      <button type="button" className="st-btn bk-more-open" aria-haspopup="menu" aria-expanded={open} aria-label={label} title="More" onClick={toggle}>{draw(ICON.more, 16)}</button>
      {open && (
        <span className="bk-more-list" role="menu" style={at}>
          {items.map(item => (
            <button type="button" key={item.label} role="menuitem" className={item.danger ? 'danger' : ''} disabled={!!item.off} onClick={() => { setOpen(false); item.run() }}>
              <span>{item.label}</span>
              <small>{item.off || item.hint}</small>
            </button>
          ))}
        </span>
      )}
    </span>
  )
}

const pctOf = (job) => (job.total > 0 ? Math.min(100, Math.round((job.done / job.total) * 100)) : 0)

function Veil({ busy, onClose, children }) {
  return <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>{children}</div>
}

// What is asked and waited for in a dialog: its state and how to run it.
function useAsk(onDone) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const run = async (work, said) => {
    setBusy(true); setError('')
    try { const answer = await work(); onDone(typeof said === 'function' ? said(answer) : said) }
    catch (err) { setError(err.message); setBusy(false) }
  }
  return { busy, error, run }
}

function Ends({ busy, onClose, word, doing, danger, disabled }) {
  return (
    <div className="st-ends">
      <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
      <button type="submit" className={'st-btn ' + (danger ? 'danger solid' : 'primary')} disabled={busy || disabled}>{busy ? doing : word}</button>
    </div>
  )
}

function Take({ stores: every, onStarted, onClose }) {
  const { vms, showToast } = useApp()
  // A backup is taken to a store of the cluster, and copied to a vault from there.
  const stores = every.filter(s => !isVault(s))
  const [vm, setVm] = useState('')
  const [store, setStore] = useState(stores[0]?.name || '')
  const [note, setNote] = useState('')
  const [whole, setWhole] = useState(false)
  const one = vms.find(v => v.id === vm)
  const submit = (e) => {
    e.preventDefault()
    // It takes as long as reading the disks: it is left going, and shows above.
    call('POST', `/api/vms/${encodeURIComponent(vm)}/backups`, { store, note: note.trim() || undefined, whole: whole || undefined })
      .then(b => showToast(`Backed up ${one?.name}: ${size(b?.storedBytes)} added to the store`))
      .catch(err => showToast(`The backup of ${one?.name} was not taken: ${err.message}`))
      .finally(onStarted)
    onStarted(`The backup of ${one?.name} has begun`)
  }
  return (
    <Veil onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="bk-take">
        <h2 id="bk-take">Back up a machine</h2>
        <label>Machine
          <select value={vm} onChange={e => setVm(e.target.value)} required>
            <option value="">Choose</option>
            {[...vms].sort((a, b) => a.name.localeCompare(b.name)).map(v => <option key={v.id} value={v.id}>{v.name}</option>)}
          </select>
        </label>
        {stores.length > 1 && (
          <label>To the store
            <select value={store} onChange={e => setStore(e.target.value)}>{stores.map(s => <option key={s.id} value={s.name}>{s.name}</option>)}</select>
          </label>
        )}
        <label>Note
          <input value={note} onChange={e => setNote(e.target.value)} maxLength={500} placeholder="Before the upgrade" autoComplete="off" />
        </label>
        <label className="st-check"><input type="checkbox" checked={whole} onChange={e => setWhole(e.target.checked)} />Read every disk whole, and hold what was noted as not written against the backup before.</label>
        <p>The first backup of a machine to a store reads its disks whole. Those after it read only the pieces written since, which the machine's monitor notes, and take the rest from the backup before: each one still stands alone. One in seven reads whole to check the notes. A stopped machine is taken as it is. A running one is stopped for a moment, where its store shares blocks between files, and what is kept is its disks at that moment, as after a power cut; elsewhere it is refused and says why.</p>
        <Ends onClose={onClose} word="Back it up" disabled={!vm} />
      </form>
    </Veil>
  )
}

// How the disks were read: whole, or only the pieces the machine's
// monitor noted as written since the backup before.
function Read({ backup: b }) {
  const disks = `of ${size(b.bytes)}, `
  const noted = b.disks.filter(d => d.since)
  const from = [...new Set(noted.map(d => d.since))]
  if (b.missed > 0) return <small className="bk-bad"  title="Pieces written without the monitor noting them. The disks were read whole, so this backup is right. The notes of this machine are not gone by any more in this store.">{disks}whole · {b.missed} not noted</small>
  if (b.compared != null) return <small className="bk-whole" title="Every piece noted as not written was held against the backup before, and none had changed.">{disks}whole · {b.compared} checked</small>
  if (from.length) return <small title={`The pieces not written since are taken from ${from.join(', ')}. This backup stands alone all the same.`}>{disks}{noted.length < b.disks.length ? `written only, ${b.disks.length - noted.length} whole` : 'written only'}</small>
  return <small title={b.notesOff ? 'The notes of this machine are not gone by in this store.' : undefined}>{disks}whole{b.notesOff ? ' · notes off' : ''}</small>
}

function Restore({ backup, onDone, onClose }) {
  const admin = isAdministrator()
  const { nodes } = useApp()
  const [how, setHow] = useState('new')
  const [name, setName] = useState(`${backup.machineName}-back`)
  const [node, setNode] = useState('')
  const [disk, setDisk] = useState('')
  const [typed, setTyped] = useState('')
  const { busy, error, run } = useAsk(onDone)
  const submit = (e) => {
    e.preventDefault()
    if (how === 'new') run(() => call('POST', `/api/backups/${backup.id}/restore`, { name: name.trim(), node: node || undefined, from: backup.storeId }), `Restored as ${name.trim()}: it is starting`)
    else run(() => call('POST', `/api/backups/${backup.id}/restore-over`, disk ? { disk, from: backup.storeId } : { from: backup.storeId }), `Put ${backup.machineName} back as it was on ${when(backup.takenAt)}. It is stopped`)
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="bk-restore">
        <h2 id="bk-restore">Restore the backup of {backup.machineName}</h2>
        <p>Taken {when(backup.takenAt)}: {backup.disks.length} {backup.disks.length === 1 ? 'disk' : 'disks'}, {size(backup.bytes)}.</p>
        <div className="st-field"><span>How</span>
          <div className="st-seg" role="radiogroup" aria-label="How">
            <button type="button" role="radio" aria-checked={how === 'new'} className={how === 'new' ? 'on' : ''} disabled={busy} onClick={() => setHow('new')}>As a new machine</button>
            <button type="button" role="radio" aria-checked={how === 'over'} className={how === 'over' ? 'on' : ''} disabled={busy || !admin} title={admin ? undefined : 'The administrator’s'} onClick={() => setHow('over')}>Over the original</button>
          </div>
          {!admin && <small>Putting a backup over its machine is the administrator’s.</small>}
        </div>
        {how === 'new' ? (<>
          <label>Name of the new machine
            <input value={name} onChange={e => setName(e.target.value)} required autoComplete="off" spellCheck={false} />
          </label>
          <label>On the node
            <select value={node} onChange={e => setNode(e.target.value)}>
              <option value="">Where a new machine would go</option>
              {nodes.map(n => <option key={n.name} value={n.name}>{n.name}</option>)}
            </select>
          </label>
          <p>{backup.machineName} is not touched. The new machine gets new addresses and is started; if the original runs with an address set inside it, the two will have the same.</p>
        </>) : (<>
          <label>Which disks
            <select value={disk} onChange={e => setDisk(e.target.value)}>
              <option value="">Every disk the backup has</option>
              {backup.disks.map(d => <option key={d.id} value={d.id}>Only {d.id}, {size(d.bytes)}</option>)}
            </select>
          </label>
          <p className="st-warn">What {backup.machineName} has written since {when(backup.takenAt)} is lost, and this cannot be undone. The machine must be stopped, and is left stopped.</p>
          <label>Type {backup.machineName} to go on
            <input value={typed} onChange={e => setTyped(e.target.value)} autoComplete="off" spellCheck={false} />
          </label>
        </>)}
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} danger={how === 'over'} word={how === 'new' ? 'Restore' : 'Put it back'} doing="Restoring, it takes as long as its disks" disabled={how === 'over' && typed !== backup.machineName} />
      </form>
    </Veil>
  )
}

function Sure({ title, children, word, doing, work, said, onDone, onClose, danger = true }) {
  const { busy, error, run } = useAsk(onDone)
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={e => { e.preventDefault(); run(work, said) }} role="dialog" aria-modal="true" aria-labelledby="bk-sure">
        <h2 id="bk-sure">{title}</h2>
        {children}
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} danger={danger} word={word} doing={doing} />
      </form>
    </Veil>
  )
}

// The same backup in another store too: only the pieces that store lacks travel.
function CopyTo({ backup, others, onStarted, onClose }) {
  const { showToast } = useApp()
  const [to, setTo] = useState(others[0]?.id || '')
  const there = others.find(s => s.id === to)
  const submit = (e) => {
    e.preventDefault()
    // It takes as long as sending the pieces: it is left going, and shows above.
    call('POST', `/api/backups/${backup.id}/copy`, { to, from: backup.storeId })
      .then(c => showToast(`Copied the backup of ${backup.machineName} to ${there?.name}: ${c?.sentChunks ?? 0} of its ${c?.chunks ?? 0} pieces were sent`))
      .catch(err => showToast(`The backup of ${backup.machineName} was not copied: ${err.message}`))
      .finally(onStarted)
    onStarted(`Copying the backup of ${backup.machineName} to ${there?.name} has begun`)
  }
  return (
    <Veil onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="bk-copy">
        <h2 id="bk-copy">Copy this backup of {backup.machineName} to another store</h2>
        <p>Taken {when(backup.takenAt)}, in the store {backup.store}. It stays there, and is the same backup in both, with the same id.</p>
        <label>To the store
          <select value={to} onChange={e => setTo(e.target.value)}>{others.map(s => <option key={s.id} value={s.id}>{s.name}{isVault(s) ? ' (vault)' : ''}</option>)}</select>
        </label>
        {there?.encrypted && <p className="bk-say bk-sealsay">{draw(ICON.shield, 16)}<span>{backup.encrypted
          ? <><b>{there.name} is encrypted too.</b> The pieces go as they are, sealed.</>
          : <><b>{there.name} is encrypted.</b> The backup is sealed on its way. Every piece is read for that, and only those {there.name} lacks are sent.</>}</span></p>}
        {isVault(there)
          ? <p className="bk-say">{draw(ICON.lock, 16)}<span><b>{there.name} is a vault.</b> It keeps the copy for {daysOf(there.minLockDays ?? 14)} at the least and then lets go of it by itself. Until then nobody deletes it, from Caimanos or from anywhere else in the cluster.</span></p>
          : <p>Only the pieces that store lacks are sent, each checked as it leaves. The copy there is of no plan and is not protected: say so there if it should be.</p>}
        <Ends onClose={onClose} word="Copy it" doing="Copying" disabled={!to} />
      </form>
    </Veil>
  )
}

// A lock: until its day nobody deletes the backup, and nothing takes the lock off.
function Lock({ backup, vault, onDone, onClose }) {
  const [days, setDays] = useState(30)
  const { busy, error, run } = useAsk(onDone)
  const until = new Date(Date.now() + (Number(days) || 0) * 86400000)
  const shorter = backup.lockedUntil && until <= new Date(backup.lockedUntil)
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="bk-lock"
        onSubmit={e => { e.preventDefault(); run(() => call('POST', `/api/backups/${backup.id}/lock${at(backup)}`, { days: Number(days) }), `The backup of ${backup.machineName} is locked until ${day(until)}`) }}>
        <h2 id="bk-lock">{backup.locked ? 'Lock for longer' : 'Lock'} this backup of {backup.machineName}?</h2>
        <p>Taken {when(backup.takenAt)}, in the store {backup.store}.{backup.locked ? ` It is locked until ${day(backup.lockedUntil)}.` : ''}</p>
        <label>Locked for, in days from now
          <input type="number" min="1" max="3650" value={days} onChange={e => setDays(e.target.value)} required />
        </label>
        {shorter
          ? <small role="status" className="bk-bad">That ends {day(until)}, before the lock it has: a lock is made longer, never shorter.</small>
          : <small>Until {day(until)}.</small>}
        <p className="bk-say">{draw(ICON.lock, 16)}<span>{vault
          ? <><b>The vault holds it until that day.</b> Nothing in Caimanos deletes from a vault, and this cannot be taken back or made shorter.</>
          : <><b>Until that day nobody deletes it from Caimanos,</b> an administrator neither, and no plan does. This cannot be taken back or made shorter. It does not hold against whoever is root on a node or on the store's server: a vault does.</>}</span></p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} word={backup.locked ? 'Lock for longer' : 'Lock it'} doing="Locking" danger={false} disabled={shorter || !(Number(days) >= 1)} />
      </form>
    </Veil>
  )
}

function PlanForm({ plan, stores: every, onDone, onClose }) {
  const { nodes, vms } = useApp()
  const editing = !!plan
  const [name, setName] = useState(plan?.name || '')
  const which0 = !plan || plan.machines === 'all' ? 'all' : plan.machines.startsWith('node:') ? 'node' : 'some'
  const [which, setWhich] = useState(which0)
  const [node, setNode] = useState(which0 === 'node' ? plan.machines.slice(5) : '')
  const [some, setSome] = useState(which0 === 'some' ? plan.machines.split(',') : [])
  const [at, setAt] = useState(plan?.at || '02:30')
  const [days, setDays] = useState(plan?.days || [])
  // Backups are taken to a store of the cluster; a vault can be the second.
  const stores = every.filter(s => !isVault(s))
  const [store, setStore] = useState(plan?.store || stores[0]?.id || '')
  const [keep, setKeep] = useState(plan?.keep || { last: 0, daily: 7, weekly: 4, monthly: 6 })
  const [also, setAlso] = useState(plan?.alsoTo || '')
  const [keepThere, setKeepThere] = useState(plan?.keepThere || plan?.keep || { last: 0, daily: 30, weekly: 0, monthly: 12 })
  const [lockDays, setLockDays] = useState(plan?.lockDays ?? 14)
  const seconds = every.filter(s => s.id !== store)
  const there = every.find(s => s.id === also && s.id !== store)
  const nothingThere = there && !isVault(there) && !Object.values(keepThere).some(n => Number(n) > 0)
  // What was sealed is not left in the clear.
  const unsealing = !!there && !!every.find(s => s.id === store)?.encrypted && !there.encrypted
  const { busy, error, run } = useAsk(onDone)
  const machines = which === 'all' ? 'all' : which === 'node' ? `node:${node}` : some.join(',')
  const nothing = !Object.values(keep).some(n => Number(n) > 0)
  const ready = name.trim() && at && (which === 'all' || (which === 'node' ? node : some.length)) && !nothing && !nothingThere && !unsealing
  const toggle = (list, set, key) => set(list.includes(key) ? list.filter(k => k !== key) : [...list, key])
  const submit = (e) => {
    e.preventDefault()
    const counts = (k) => Object.fromEntries(Object.entries(k).map(([key, v]) => [key, Number(v) || 0]))
    const body = { name: name.trim(), machines, at, days, store, keep: counts(keep) }
    // An empty second store takes it off; a vault counts none, and keeps by its lock.
    if (there || plan?.alsoTo) body.alsoTo = there ? there.id : ''
    if (there && !isVault(there)) body.keepThere = counts(keepThere)
    if (there) body.lockDays = Number(lockDays) || 0
    if (editing) run(() => call('PUT', `/api/backups/plans/${plan.id}`, body), `The plan ${body.name} is changed`)
    else run(() => call('POST', '/api/backups/plans', body), `Added the plan ${body.name}`)
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog bk-wide" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="bk-plan">
        <h2 id="bk-plan">{editing ? `Change the plan ${plan.name}` : 'Add a plan'}</h2>
        <div className="bk-two">
          <label>Name
            <input value={name} onChange={e => setName(e.target.value)} required maxLength={40} pattern="[A-Za-z0-9_\-]+" placeholder="nightly" autoComplete="off" spellCheck={false} />
          </label>
          <label>To the store
            <select value={store} onChange={e => setStore(e.target.value)}>{stores.map(s => <option key={s.id} value={s.id}>{s.name}</option>)}</select>
          </label>
        </div>
        <div className="st-field"><span>Machines</span>
          <div className="st-seg" role="radiogroup" aria-label="Machines">
            {[['all', 'Every machine'], ['node', 'Those of one node'], ['some', 'These machines']].map(([key, word]) => <button type="button" key={key} role="radio" aria-checked={which === key} className={which === key ? 'on' : ''} disabled={busy} onClick={() => setWhich(key)}>{word}</button>)}
          </div>
          {which === 'all' && <small>Those there are when its time comes, new ones too.</small>}
          {which === 'node' && (
            <select value={node} onChange={e => setNode(e.target.value)} aria-label="Which node" required>
              <option value="">Choose a node</option>
              {nodes.map(n => <option key={n.name} value={n.name}>{n.name}</option>)}
            </select>
          )}
          {which === 'some' && (
            <div className="bk-picks" role="group" aria-label="Which machines">
              {[...vms].sort((a, b) => a.name.localeCompare(b.name)).map(v => (
                <label key={v.id} className="st-check"><input type="checkbox" checked={some.includes(v.name)} onChange={() => toggle(some, setSome, v.name)} />{v.name}</label>
              ))}
            </div>
          )}
        </div>
        <div className="bk-two">
          <label>At, in UTC
            <input type="time" value={at} onChange={e => setAt(e.target.value)} required />
          </label>
          <div className="st-field"><span>On</span>
            <div className="bk-days" role="group" aria-label="Days">
              {DAYS.map(([key, word]) => <button type="button" key={key} aria-pressed={!days.length || days.includes(key)} className={!days.length || days.includes(key) ? 'on' : ''} disabled={busy}
                onClick={() => { const all = DAYS.map(d => d[0]); const now = days.length ? days : all; const next = now.includes(key) ? now.filter(k => k !== key) : [...now, key]; setDays(next.length === 7 || !next.length ? [] : next) }}>{word}</button>)}
            </div>
          </div>
        </div>
        <div className="st-field"><span>Keep, of each machine</span>
          <div className="bk-keep">
            {[['last', 'the newest'], ['daily', 'one a day, for days'], ['weekly', 'one a week, for weeks'], ['monthly', 'one a month, for months']].map(([key, word]) => (
              <label key={key}><input type="number" min="0" max="1000" value={keep[key]} onChange={e => setKeep(k => ({ ...k, [key]: e.target.value }))} aria-label={word} /><span>{word}</span></label>
            ))}
          </div>
          {nothing ? <small role="status" className="bk-bad">A plan keeps something.</small> : <small>After each backup the plan deletes those of its own that it no longer keeps. Never a protected one, nor one taken by hand.</small>}
        </div>
        <div className="st-field bk-away"><span>A second copy, somewhere else</span>
          <select value={there ? also : ''} onChange={e => setAlso(e.target.value)} aria-label="Also copy each backup to">
            <option value="">No second copy</option>
            {seconds.map(s => <option key={s.id} value={s.id}>Also copy each backup to {s.name}{isVault(s) ? ' (vault)' : ''}{s.encrypted ? ', encrypted' : ''}</option>)}
          </select>
          {unsealing && <small role="status" className="bk-bad">The first store is encrypted and {there.name} is not: what was sealed is not copied into the clear. Choose an encrypted second store, or none.</small>}
          {there?.encrypted && !unsealing && !every.find(s => s.id === store)?.encrypted && <small>{there.name} is encrypted: each backup is sealed on its way there.</small>}
          {!there && <small>{seconds.length ? 'Each backup stays in one store only: what happens to that store happens to all of them.' : 'There is one store of backups only. Add another, or a vault, in Stores.'}</small>}
          {there && !isVault(there) && (<>
            <small>Keep there, of each machine</small>
            <div className="bk-keep">
              {[['last', 'the newest'], ['daily', 'one a day, for days'], ['weekly', 'one a week, for weeks'], ['monthly', 'one a month, for months']].map(([key, word]) => (
                <label key={key}><input type="number" min="0" max="1000" value={keepThere[key]} onChange={e => setKeepThere(k => ({ ...k, [key]: e.target.value }))} aria-label={`${word}, in ${there.name}`} /><span>{word}</span></label>
              ))}
            </div>
            {nothingThere && <small role="status" className="bk-bad">The second store keeps something too.</small>}
          </>)}
          {there && (
            <label className="bk-lockdays"><span>{isVault(there) ? 'The vault keeps each copy for' : 'Lock each copy there for'}</span><input type="number" min="0" max="3650" value={lockDays} onChange={e => setLockDays(e.target.value)} aria-label="Days each copy there is locked for" /><span>days from when it was taken</span></label>
          )}
          {there && (isVault(there)
            ? <small>{there.name} is a vault: it keeps each copy until that day, or for its own {daysOf(there.minLockDays ?? 14)} if that is longer, and then lets go of it by itself. Nothing in the cluster deletes from it before.</small>
            : <small>{Number(lockDays) > 0 ? 'Until its lock ends nobody deletes a copy there from Caimanos, and the plan waits for that day.' : 'With no lock, the plan deletes there what it no longer keeps, as it does here.'} A copy that does not get there goes with the next one, and a machine with none there for two days raises an alert.</small>)}
        </div>
        <p>A plan stops no machine: one that cannot be taken as it is, such as a running machine on a store that does not share blocks, is passed over, and an event says why.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} word={editing ? 'Change the plan' : 'Add the plan'} doing="Writing it" disabled={!ready} />
      </form>
    </Veil>
  )
}

// Why a store cannot be made encrypted now, if it cannot.
const keyNotReady = (key) => (!key?.exists ? 'The cluster has no key of backups yet. Make one and write it out first, in Stores.' : !key.exportedAt ? 'The key of backups was never written out. Write it out first, in Stores: a key that is lost takes every encrypted backup with it.' : '')
const Sealed = () => <span className="eds-state bk-kind" style={{ '--s': 'var(--green)' }} title="Sealed on the node with the cluster's key of backups before it leaves">Encrypted</span>

// The key written out: asked for a passphrase twice, and handed to the
// browser as a file. Nothing of it stays in the page.
function KeyOut({ keyNow, onDone, onClose }) {
  const [one, setOne] = useState('')
  const [two, setTwo] = useState('')
  const [file, setFile] = useState(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const id = keyNow.next || keyNow.id
  const name = `caimanos-backups-key-${id}.json`
  const short = one.length > 0 && one.length < 12
  const differ = two.length > 0 && one !== two
  const save = (text) => { const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob([text], { type: 'application/json' })); a.download = name; a.click(); setTimeout(() => URL.revokeObjectURL(a.href), 4000) }
  const submit = async (e) => {
    e.preventDefault(); setBusy(true); setError('')
    try { const out = await call('POST', '/api/backups/key/export', { passphrase: one }); setOne(''); setTwo(''); setFile(out.file); save(out.file) }
    catch (err) { setError(err.message) }
    setBusy(false)
  }
  if (file) return (
    <Veil onClose={() => onDone()}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="bk-keyout">
        <h2 id="bk-keyout">The key was written out</h2>
        <p>Your browser saved <code>{name}</code> where it keeps downloads.{keyNow.next ? ` Backups are sealed with ${id} from now on; the key before is kept, and is in that file too.` : ''}</p>
        <p className="bk-say">{draw(ICON.shield, 16)}<span><b>Keep that file and its passphrase away from the cluster, and not together.</b> The two open every encrypted backup of this cluster, and are the only way back to them if the cluster is lost. Neither is kept anywhere else.{keyNow.older?.length || keyNow.next ? ' This file takes the place of those written before.' : ''}</span></p>
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={() => save(file)}>Save it again</button>
          <button type="button" className="st-btn primary" onClick={() => onDone('The key of backups was written out')}>Done</button>
        </div>
      </div>
    </Veil>
  )
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="bk-keyout">
        <h2 id="bk-keyout">Write the key of backups out</h2>
        <p>{keyNow.next ? <>The new key <code>{keyNow.next}</code> comes into use when it is written out, and not before. The file holds the key before too.</> : <>The key <code>{keyNow.id}</code>{keyNow.older?.length ? ' and those kept from before go' : ' goes'} to a file sealed with a passphrase, which your browser saves.</>}</p>
        <label>A passphrase for the file<input type="password" value={one} onChange={e => setOne(e.target.value)} required minLength={12} autoComplete="new-password" autoFocus />
          <small className={short ? 'bk-bad' : ''}>{short ? `${one.length} of 12 characters at the least` : 'Of 12 characters or more. It is asked for when the file is taken in, and is kept nowhere.'}</small></label>
        <label>The same again<input type="password" value={two} onChange={e => setTwo(e.target.value)} required autoComplete="new-password" />
          {differ && <small role="status" className="bk-bad">The two are not the same.</small>}</label>
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} word="Write it out" doing="Sealing the file" disabled={one.length < 12 || one !== two} />
      </form>
    </Veil>
  )
}

// A file that was written out, on this cluster or on another, taken in.
function KeyIn({ onDone, onClose }) {
  const [text, setText] = useState('')
  const [named, setNamed] = useState('')
  const [pass, setPass] = useState('')
  const { busy, error, run } = useAsk(onDone)
  const pick = (e) => { const f = e.target.files?.[0]; if (!f) return; setNamed(f.name); f.text().then(setText) }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="bk-keyin"
        onSubmit={e => { e.preventDefault(); run(() => call('POST', '/api/backups/key/import', { file: text, passphrase: pass }), a => a?.added?.length ? `Took in ${a.added.join(', ')}: what was sealed with ${a.added.length === 1 ? 'it' : 'them'} is read again` : 'The cluster had every key of that file already') }}>
        <h2 id="bk-keyin">Take in a file of keys</h2>
        <p>A file that <b>Write it out</b> saved, on this cluster or on the one that was lost. Its keys are added to those the cluster has; a cluster with no key takes the file’s as its own.</p>
        <label>The file<input type="file" accept=".json,application/json" onChange={pick} required />
          {named && <small>{named}</small>}</label>
        <label>The passphrase it was sealed with<input type="password" value={pass} onChange={e => setPass(e.target.value)} required autoComplete="off" /></label>
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} word="Take it in" doing="Opening it" disabled={!text || !pass} />
      </form>
    </Veil>
  )
}

function StoreForm({ keyNow, onDone, onClose }) {
  const [sealed, setSealed] = useState(false)
  const notReady = keyNotReady(keyNow)
  const [kind, setKind] = useState('nfs')
  const [form, setForm] = useState({ name: '', server: '', export: '', options: '', url: '', fingerprint: '', token: '' })
  const { busy, error, run } = useAsk(onDone)
  const set = (key) => (e) => setForm(f => ({ ...f, [key]: e.target.value }))
  const name = form.name.trim()
  const print = form.fingerprint.trim().toLowerCase().replace(/[:\s]/g, '')
  const submit = (e) => {
    e.preventDefault()
    const encrypted = sealed && !notReady ? true : undefined
    if (kind === 'vault') run(() => call('POST', '/api/backups/stores', { name, encrypted, vault: { url: form.url.trim(), fingerprint: print, token: form.token.trim() } }), `Added the ${encrypted ? 'encrypted ' : ''}vault ${name}: backups can be copied to it now`)
    else run(() => call('POST', '/api/backups/stores', { name, encrypted, server: form.server.trim(), export: form.export.trim(), options: form.options.trim() || undefined }), `Added the ${encrypted ? 'encrypted ' : ''}store of backups ${name}: every node mounts it within half a minute`)
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="bk-store">
        <h2 id="bk-store">Add a store of backups</h2>
        <div className="st-seg" role="radiogroup" aria-label="What it is">
          {[['nfs', 'A directory, over NFS'], ['vault', 'A vault']].map(([key, word]) => <button type="button" key={key} role="radio" aria-checked={kind === key} className={kind === key ? 'on' : ''} disabled={busy} onClick={() => setKind(key)}>{word}</button>)}
        </div>
        {kind === 'nfs' ? (<>
          <p>A directory that an NFS server exports, empty or one that was a store of backups before: then it comes back with the backups it holds. Not one where machines keep their disks.</p>
          <label>Name<input value={form.name} onChange={set('name')} required placeholder="backups" autoComplete="off" spellCheck={false} /></label>
          <label>Server<input value={form.server} onChange={set('server')} required placeholder="10.0.0.5" autoComplete="off" spellCheck={false} /></label>
          <label>Export<input value={form.export} onChange={set('export')} required placeholder="/srv/backups" autoComplete="off" spellCheck={false} /></label>
          <label>Mount options<input value={form.options} onChange={set('options')} placeholder="vers=4.2,hard,noatime" autoComplete="off" spellCheck={false} /></label>
        </>) : (<>
          <p>A machine apart from the cluster that runs <code>caiman-vault</code>. Backups are copied to it and read back from it, and it has no request that deletes one: whatever happens to the cluster, what the vault holds stays until its day.</p>
          <label>Name<input value={form.name} onChange={set('name')} required placeholder="away" autoComplete="off" spellCheck={false} /></label>
          <label>Address<input value={form.url} onChange={set('url')} required pattern="https://[^/\s]+" placeholder="https://10.0.0.9:8770" autoComplete="off" spellCheck={false} /></label>
          <label>Fingerprint of its certificate<input value={form.fingerprint} onChange={set('fingerprint')} required placeholder="what caiman-vault fingerprint prints there" autoComplete="off" spellCheck={false} className="bk-mono" />
            <small>{print && print.length !== 64 ? `${print.length} of 64 characters` : 'The cluster talks to the vault with this certificate and to nobody else.'}</small></label>
          <label>Token of this cluster<input type="password" value={form.token} onChange={set('token')} required placeholder="what caiman-vault token add printed there" autoComplete="off" spellCheck={false} />
            <small>It is kept in the cluster and never shown again, here or in the commands.</small></label>
        </>)}
        <div className="st-field bk-seal">
          <label className="st-check bk-check"><input type="checkbox" checked={sealed && !notReady} disabled={!!notReady || busy} onChange={e => setSealed(e.target.checked)} /><span>Encrypted</span></label>
          {notReady
            ? <small>{notReady}</small>
            : <small>{sealed
              ? <>Every piece, and what is said of each machine, is sealed on the node with the key <code>{keyNow.id}</code> before it leaves: {kind === 'vault' ? 'the vault cannot read it' : 'whoever reads the server’s disk or the wire reads nothing'}. From its first day and for good. Without the key, its backups are lost with the cluster.</>
              : <>{kind === 'vault' ? 'A vault is the machine kept furthest from you: it is the one that most should be encrypted.' : 'What goes to it can be read by whoever reads the server’s disk.'} This is chosen now and not changed afterwards.</>}</small>}
        </div>
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} word={kind === 'vault' ? 'Add the vault' : 'Add the store'} doing={kind === 'vault' ? 'Asking the vault' : 'Adding it'} disabled={kind === 'vault' && print.length !== 64} />
      </form>
    </Veil>
  )
}

// Cleaning says first what would go, and only then takes it away.
function Clean({ store, onDone, onClose }) {
  const [found, setFound] = useState(null)
  const [all, setAll] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const ask = useCallback(async (dry) => {
    setBusy(true); setError('')
    try {
      const answer = await call('POST', `/api/backups/stores/${store.id}/clean`, { dry, olderThanHours: all ? 0 : undefined })
      if (dry) { setFound(answer); setBusy(false) } else onDone(`Cleaned ${store.name}: ${size(answer.bytes)} given back`)
    } catch (err) { setError(err.message); setBusy(false) }
  }, [store, all, onDone])
  useEffect(() => { ask(true) }, [all]) // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={e => { e.preventDefault(); ask(false) }} role="dialog" aria-modal="true" aria-labelledby="bk-clean">
        <h2 id="bk-clean">Clean the store {store.name}</h2>
        <p>Deleting a backup takes it off the list; its room comes back when the store is cleaned, which takes away the pieces no backup names any more. A plan does it by itself when it has been carried out.</p>
        <dl className="bk-found" aria-live="polite">
          <div><dt>To take away</dt><dd>{found ? `${found.pieces} ${found.pieces === 1 ? 'piece' : 'pieces'}, ${size(found.bytes)}` : 'Looking'}</dd></div>
          <div><dt>In use by some backup</dt><dd>{found ? `${found.inUse} pieces` : '—'}</dd></div>
          <div><dt>Left for being newer than a day</dt><dd>{found ? `${found.tooNew} pieces` : '—'}</dd></div>
        </dl>
        <label className="st-check"><input type="checkbox" checked={all} disabled={busy} onChange={e => setAll(e.target.checked)} />Those newer than a day too. Only when no node is taking a backup to this store.</label>
        {error && <p className="st-error" role="alert">{error}</p>}
        <Ends busy={busy} onClose={onClose} word={found?.pieces ? `Give back ${size(found.bytes)}` : 'Nothing to give back'} doing={found ? 'Cleaning' : 'Looking'} disabled={!found?.pieces} />
      </form>
    </Veil>
  )
}

function useBackups() {
  const [got, setGot] = useState({})
  const load = useCallback(async () => {
    const [backups, plans, stores, running, key] = await Promise.all(['/api/backups', '/api/backups/plans', '/api/backups/stores', '/api/backups/running', '/api/backups/key'].map(path => clusterFetch(path).catch(() => null)))
    setGot(was => ({
      key: key ?? was.key,
      backups: backups?.backups ?? was.backups, unread: backups?.unread ?? [], plans: plans?.plans ?? was.plans, stores: stores?.stores ?? was.stores,
      running: running?.running ?? [], missing: running?.missing ?? [], failed: !backups && !stores,
    }))
  }, [])
  const quick = (got.running || []).length > 0
  useEffect(() => { load(); const t = setInterval(load, quick ? 2000 : 8000); return () => clearInterval(t) }, [load, quick])
  return { ...got, load }
}

export default function Backups() {
  const { showToast, vms } = useApp()
  const { backups, unread, plans, stores, running, missing, failed, key, load } = useBackups()
  const [tab, setTab] = useState('backups')
  const [find, setFind] = useState('')
  const [asking, setAsking] = useState(null)
  const [busy, setBusy] = useState('')
  const [why, setWhy] = useState('')
  const admin = isAdministrator()
  const operator = mayOperate()
  const [read, setRead] = useState({})
  const done = (said) => { setAsking(null); if (said) showToast(said); load() }
  const quietly = async (key, work, said) => {
    setBusy(key)
    try { const answer = await work(); showToast(typeof said === 'function' ? said(answer) : said) } catch (err) { showToast(err.message) }
    await load(); setBusy('')
  }

  const list = backups || []
  const shown = useMemo(() => { const f = find.trim().toLowerCase(); return f ? list.filter(b => [b.machineName, b.id, b.note, b.by, b.store].some(t => t && String(t).toLowerCase().includes(f))) : list }, [list, find])
  const machines = new Set(list.map(b => b.machineId))
  // The newest backup of each machine in each store says whether its notes are gone by.
  const off = list.filter((b, i) => list.findIndex(x => x.machineId === b.machineId && x.store === b.store) === i && b.notesOff)
  const planName = (id) => plans?.find(p => p.id === id)?.name
  const plansOn = (plans || []).filter(p => p.enabled)
  const next = plansOn.map(p => p.next).filter(Boolean).sort()[0]
  const covered = (() => { if (!plansOn.length) return null; if (plansOn.some(p => p.machines === 'all')) return vms.length; const names = new Set(plansOn.flatMap(p => p.machines.startsWith('node:') ? vms.filter(v => v.node === p.machines.slice(5)).map(v => v.name) : p.machines.split(','))); return vms.filter(v => names.has(v.name)).length })()
  const room = (stores || []).filter(s => s.totalBytes)
  const total = room.reduce((n, s) => n + s.totalBytes, 0)
  const free = room.reduce((n, s) => n + s.freeBytes, 0)
  const newest = list[0]
  const noStore = stores && stores.length === 0
  const storeOf = (id) => (stores || []).find(s => s.id === id)
  const away = (stores || []).some(isVault) || list.some((b, i) => list.findIndex(x => x.id === b.id) !== i)

  return (
    <div className="st al bk">
      <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>

      <div className="eds-metrics">
        <Card name="Backups" icon={ICON.copy} color="var(--green)" value={backups ? list.length : '—'} unit={backups && list.length ? `of ${machines.size} ${machines.size === 1 ? 'machine' : 'machines'}` : ''} note={!backups ? 'Reading' : newest ? `The newest, of ${newest.machineName}, ${ago(newest.takenAt)}` : 'None yet'} />
        <Card name="Plans" icon={ICON.restart} color="var(--blue)" value={plans ? plansOn.length : '—'} unit={plans ? `of ${plans.length} on` : ''} note={!plans ? 'Reading' : next ? `Next ${when(next)}${covered != null ? `, ${covered} of ${vms.length} machines covered` : ''}` : plans.length ? 'All switched off' : 'Nothing is backed up by itself'} />
        <Card name="Going on now" icon={ICON.pulse} color={running?.length ? 'var(--amber)' : 'var(--dim)'} value={running ? running.length : '—'} note={running?.length ? running.map(j => `${WHAT[j.what] || j.what} ${j.machine || j.store}`).join(', ') : 'No backup, restore or reading again'} />
        <Card name="Room in the stores" icon={ICON.store} color="var(--teal)" value={total ? size(free).split(' ')[0] : '—'} unit={total ? `${size(free).split(' ')[1]} free of ${size(total)}` : ''} pct={total ? ((total - free) / total) * 100 : undefined} note={!stores ? 'Reading' : noStore ? 'No store of backups yet' : `${stores.length} ${stores.length === 1 ? 'store' : 'stores'}, ${stores.filter(s => s.available).length} ready on this node`} />
      </div>

      {failed && <p className="st-warn" role="alert">The node did not answer about its backups.</p>}
      {key?.exists && !key.exportedAt && <p className="st-warn" role="status">The key of backups was never written out. If the cluster is lost, so is every encrypted backup. {admin ? 'Write it out in Stores.' : 'An administrator writes it out, in Stores.'}</p>}
      {list.some(b => b.keyMissing) && <p className="st-warn" role="status">{list.filter(b => b.keyMissing).length === 1 ? 'One backup is' : `${list.filter(b => b.keyMissing).length} backups are`} sealed with a key this cluster does not have ({[...new Set(list.filter(b => b.keyMissing).map(b => b.key))].join(', ')}): listed, and not read until that key is taken in, in Stores.</p>}
      {off.map(b => <p key={b.machineId + b.store} className="st-warn" role="status">What {b.machineName} writes is no longer noted in a way that can be gone by: a backup to {b.store} found a piece written without a note. Its backups there read the disks whole from now on, and are right.</p>)}
      {(unread || []).map(u => <p key={u.store} className="st-warn" role="status">The backups in the store {u.store} are not shown: {u.reason}.</p>)}
      {(missing || []).length > 0 && <p className="st-warn" role="status">{missing.join(', ')} {missing.length === 1 ? 'is' : 'are'} not answering: what {missing.length === 1 ? 'it is' : 'they are'} doing is not here.</p>}

      {running?.length > 0 && (
        <section className="st-panel bk-going bk-t-going" aria-label="Going on now">
          <div className="eds-band"><h2>Going on now</h2><span>On every node</span></div>
          <table>
            <thead><tr><th>What</th><th>Machine</th><th>How far</th><th>Store</th><th>Node</th><th>Since</th><th>By</th><th><span className="st-sr">Actions</span></th></tr></thead>
            <tbody>
              {running.map(j => (
                <tr key={j.id}>
                  <td><span className="eds-state" style={{ '--s': j.calledOff ? 'var(--dim)' : 'var(--amber)' }}>{j.calledOff ? 'Called off' : WHAT[j.what] || j.what}</span></td>
                  <th scope="row">{j.machine || '—'}<small><code>{j.id}</code></small></th>
                  <td className="bk-far"><Far pct={pctOf(j)} text={j.total ? `${pctOf(j)} %` : 'Starting'} /><small>{j.total ? (j.unit === 'pieces' ? `${j.done} of ${j.total} pieces` : `${size(j.done)} of ${size(j.total)}`) : ''}</small></td>
                  <td>{j.store}</td>
                  <td>{j.node}</td>
                  <td>{when(j.startedAt)}</td>
                  <td>{j.by || 'a plan'}</td>
                  <td className="st-acts">{operator && j.what !== 'clean' && <button className="st-btn danger" disabled={busy === j.id || j.calledOff} onClick={() => quietly(j.id, () => call('DELETE', `/api/backups/running/${j.id}`), `Called off: nothing of it is kept`)}>Call off</button>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      )}

      <div className="st-tabs" role="tablist" aria-label="Backups">
        {[['backups', 'Backups', list.length], ['plans', 'Plans', plans?.length], ['stores', 'Stores', stores?.length]].map(([key, word, n]) => (
          <button key={key} role="tab" aria-selected={tab === key} className={tab === key ? 'on' : ''} onClick={() => setTab(key)}>{word}{n != null && <em>{n}</em>}</button>
        ))}
      </div>

      {tab === 'backups' && (<>
        <div className="st-sub bk-sub">
          <input type="search" value={find} onChange={e => setFind(e.target.value)} placeholder="Find by machine, note or id" aria-label="Find a backup by machine, note or id" spellCheck={false} />
          <p>{find.trim() ? `${shown.length} of ${list.length}` : 'The newest first. Each one stands alone: any can be deleted.'}</p>
          {operator && stores?.some(s => !isVault(s)) && <button className="st-btn primary" onClick={() => setAsking('take')}>Back up a machine</button>}
        </div>
        <section className="st-panel bk-t-backups" aria-label="Backups">
          {backups && list.length === 0 && (
            <p className="al-none">{draw(ICON.copy, 18)}<span><b>There are no backups yet.</b> {noStore ? 'First add a store of backups, in Stores: a directory an NFS server exports.' : 'Back up a machine now, or add a plan that does it every night.'}</span></p>
          )}
          {shown.length > 0 && (
            <table>
              <thead><tr><th>Machine</th><th>Taken</th><th>Read</th><th>Added</th><th>Store</th><th>By</th><th><span className="st-sr">Actions</span></th></tr></thead>
              <tbody>
                {shown.map(b => (
                  <tr key={b.id + b.storeId}>
                    <th scope="row"><span className="eds-name">{draw(ICON.vm)}<span>{b.keyMissing ? <i className="bk-nokey">Sealed, its key is missing</i> : b.machineName}{b.protected && <span className="eds-state bk-kept" style={{ '--s': 'var(--blue)' }}>Protected</span>}{b.locked && <span className="eds-state bk-kept" style={{ '--s': 'var(--amber)' }} title="Nobody deletes it before that day, and the lock cannot be taken off">Locked until {day(b.lockedUntil)}</span>}<small><code>{b.id}</code>{b.running ? ' · taken while it ran' : ''}</small>{b.keyMissing && <small className="bk-bad">Sealed with <code>{b.key}</code>, which this cluster does not have. Take that key in, in Stores, to read it.</small>}<small className="bk-where">In {b.store}{isVault(storeOf(b.storeId)) ? ', a vault' : ''}{b.encrypted ? ', encrypted' : ''}{(() => { const too = list.filter(x => x.id === b.id && x.storeId !== b.storeId).map(x => x.store); return too.length ? `, also in ${too.join(' and ')}` : '' })()}</small>{read[b.id] && <small className={read[b.id].whole ? 'bk-whole' : 'bk-bad'} role="status">{read[b.id].whole ? `Whole, read again at ${new Date(read[b.id].at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}` : `DAMAGED: ${read[b.id].missing} pieces missing, ${read[b.id].changed} changed`}</small>}</span></span></th>
                    <td>{when(b.takenAt)}<small>{ago(b.takenAt)}</small></td>
                    <td className="al-num">{size(b.readBytes)}<Read backup={b} /></td>
                    <td className="al-num">{size(b.storedBytes)}<small>in {b.seconds < 10 ? Math.round(b.seconds * 10) / 10 : Math.round(b.seconds)} s</small></td>
                    <td>{b.store}{isVault(storeOf(b.storeId)) && <span className="eds-state bk-kind" style={{ '--s': 'var(--teal)' }}>Vault</span>}{b.encrypted && <Sealed />}{(() => { const too = list.filter(x => x.id === b.id && x.storeId !== b.storeId).map(x => x.store); return too.length ? <small>Also in {too.join(', ')}</small> : b.copiedFrom ? <small>Copied from another store</small> : null })()}</td>
                    <td>{b.plan ? <>Plan {planName(b.plan) || 'that is gone'}</> : (b.by || '—')}{b.note && !b.plan && <small>{b.note}</small>}</td>
                    <td className="st-acts">
                      {operator && <button className="st-btn primary" disabled={b.keyMissing} title={b.keyMissing ? 'Its key is missing' : undefined} onClick={() => setAsking({ restore: b })}>Restore</button>}
                      {operator && <button className="st-btn" disabled={busy === b.id || b.keyMissing} title={b.keyMissing ? 'Its key is missing' : undefined} onClick={() => quietly(b.id, () => call('POST', `/api/backups/${b.id}/verify${at(b)}`).then(a => { setRead(r => ({ ...r, [b.id]: { whole: !!a?.whole, at: Date.now(), missing: a?.missingCount || 0, changed: a?.damagedCount || 0 } })); return a }), a => a?.whole ? `The backup of ${b.machineName} is whole: ${a.chunks} pieces read again` : `The backup of ${b.machineName} is DAMAGED: ${a?.missingCount} pieces missing, ${a?.damagedCount} changed`)}>{busy === b.id ? 'Reading' : 'Verify'}</button>}
                      <More label={`More for this backup of ${b.machineName}`} items={(() => {
                        const vault = isVault(storeOf(b.storeId))
                        const not_in = (stores || []).filter(x => x.id !== b.storeId && !list.some(y => y.id === b.id && y.storeId === x.id))
                        // What was sealed is not left in the clear.
                        const others = b.encrypted ? not_in.filter(x => x.encrypted) : not_in
                        const items = []
                        if (operator) items.push({ label: 'Copy to another store', hint: 'The same backup, in a second place', off: b.keyMissing ? 'Its key is missing' : (stores || []).length < 2 ? 'There is one store only' : !not_in.length ? 'It is in every store already' : !others.length ? 'The other stores are not encrypted: what was sealed is not copied into the clear' : '', run: () => setAsking({ copy: b, others }) })
                        if (admin) {
                          items.push({ label: b.locked ? 'Lock for longer' : 'Lock', hint: b.locked ? `Locked until ${day(b.lockedUntil)}` : 'Nobody deletes it until a day you say', run: () => setAsking({ lock: b, vault }) })
                          items.push({ label: b.protected ? 'Unprotect' : 'Protect', hint: b.protected ? 'Plans may delete it again' : 'No plan deletes it, until that is taken off', off: vault ? 'A vault keeps it until its day' : b.protected && b.locked ? 'Locked: it stays protected until that day' : '',
                            run: () => quietly(b.id, () => call('PUT', `/api/backups/${b.id}${at(b)}`, { protected: !b.protected }), b.protected ? 'Protected no longer' : 'Protected: no plan deletes it, and nobody does until that is taken off') })
                          items.push({ label: 'Delete', danger: true, off: vault ? 'A vault deletes nothing that is asked of it' : b.locked ? `Locked until ${day(b.lockedUntil)}` : b.protected ? 'Protected: take that off first' : '', run: () => setAsking({ remove: b }) })
                        }
                        return items
                      })()} />
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {backups && list.length > 0 && shown.length === 0 && <p className="al-none"><span>No backup matches “{find.trim()}”.</span></p>}
        </section>
      </>)}

      {tab === 'plans' && (<>
        <div className="st-sub bk-sub">
          <p>A plan takes backups by itself and says how many are kept, and can copy each one to a second store or a vault. The leader carries it out, one machine after another, and a machine without a backup for two days raises an alert.</p>
          {admin && stores?.some(s => !isVault(s)) && <button className="st-btn primary" onClick={() => setAsking('plan')}>Add a plan</button>}
        </div>
        <section className="st-panel bk-t-plans" aria-label="Plans">
          {plans && plans.length === 0 && <p className="al-none">{draw(ICON.restart, 18)}<span><b>There are no plans.</b> Nothing is backed up by itself: every backup is one someone asked for.</span></p>}
          {plans?.length > 0 && (
            <table>
              <thead><tr><th>Plan</th><th>Machines</th><th>When</th><th>Keeps</th><th>Store</th><th>State</th><th>Last time</th><th><span className="st-sr">Actions</span></th></tr></thead>
              <tbody>
                {plans.map(p => {
                  const last = p.last || {}
                  const bad = (last.machines || []).filter(m => m.outcome !== 'done')
                  return (<Fragment key={p.id}>
                    <tr className={(p.enabled ? '' : 'us-off') + (why === p.id ? ' bk-open' : '')}>
                      <th scope="row">{p.name}<small><code>{p.id}</code></small><small className="bk-where">To {p.storeName || p.store}{p.alsoTo ? ` and ${p.alsoToVault ? 'the vault ' : ''}${p.alsoToName || p.alsoTo}` : ''}</small></th>
                      <td>{p.machines === 'all' ? 'Every machine' : p.machines.startsWith('node:') ? `Those of ${p.machines.slice(5)}` : p.machines.split(',').join(', ')}</td>
                      <td style={{ whiteSpace: 'nowrap' }}>{p.at} UTC<small>{daysWord(p.days)}</small></td>
                      <td>{keepsWord(p.keep)}{p.alsoTo && <small>{p.alsoToVault ? 'There, each until its day' : `There, ${keepsWord(p.keepThere)}`}</small>}</td>
                      <td>{p.storeName || p.store}{p.alsoTo && <small>{p.alsoToVault ? 'And the vault ' : 'And '}{p.alsoToName || p.alsoTo}{p.lockDays > 0 ? `, locked ${daysOf(p.lockDays)}` : ''}</small>}</td>
                      <td>{p.carryingOut ? <span className="eds-state" style={{ '--s': 'var(--amber)' }}>Running now</span> : <><span className={'st-dot ' + (p.enabled ? 'ok' : 'none')} aria-hidden="true" />{p.enabled ? 'On' : 'Off'}</>}<small>{p.enabled && p.next ? `Next ${when(p.next)}` : ''}</small></td>
                      <td>
                        {last.finished ? <>{when(last.finished)}<small className={last.failed ? 'bk-bad' : last.skipped ? 'bk-warn' : ''}>{last.done} done{last.skipped ? `, ${last.skipped} passed over` : ''}{last.failed ? `, ${last.failed} failed` : ''}</small>{p.alsoTo && last.notSentAway > 0 && <small className="bk-bad">{last.notSentAway} not copied to {p.alsoToName || 'the second store'}</small>}</> : 'Never'}
                        {bad.length > 0 && <button type="button" className="bk-whybtn" aria-expanded={why === p.id} onClick={() => setWhy(why === p.id ? '' : p.id)}>{why === p.id ? 'Hide why' : 'See why'}</button>}
                      </td>
                      <td className="st-acts">
                        {admin && <>
                          <button className="st-btn primary" disabled={busy === p.id || p.carryingOut} onClick={() => quietly(p.id, () => call('POST', `/api/backups/plans/${p.id}/run`), a => `The plan ${p.name} is being carried out now, for ${a?.machines} machines`)}>Run now</button>
                          <button className="st-btn" onClick={() => setAsking({ plan: p })}>Change</button>
                          <button className="st-btn" disabled={busy === p.id} onClick={() => quietly(p.id, () => call('PUT', `/api/backups/plans/${p.id}`, { enabled: !p.enabled }), p.enabled ? `The plan ${p.name} is off` : `The plan ${p.name} is on`)}>{p.enabled ? 'Switch off' : 'Switch on'}</button>
                          <button className="st-btn danger" onClick={() => setAsking({ unplan: p })}>Remove</button>
                        </>}
                      </td>
                    </tr>
                    {why === p.id && (
                      <tr className="bk-whyrow"><td colSpan={8}>
                        {bad.map(m => <p key={m.id}><span className="eds-state" style={{ '--s': m.outcome.startsWith('failed') ? 'var(--red)' : 'var(--amber)' }}>{m.outcome.startsWith('failed') ? 'Failed' : 'Passed over'}</span><b>{m.name}</b><span>{m.outcome.replace(/^(skipped|failed): /, '')}.</span></p>)}
                      </td></tr>
                    )}
                  </Fragment>)
                })}
              </tbody>
            </table>
          )}
        </section>
        {plans && !admin && <p className="st-foot al-footnote">Plans are the administrator’s to change.</p>}
      </>)}

      {tab === 'stores' && (<>
        <div className="st-sub bk-sub">
          <p>Where backups go: a directory of an NFS server that every node mounts by itself, apart from the stores where machines keep their disks; or a vault, on a machine of its own, that takes copies and deletes none that is asked of it.</p>
          {admin && <button className="st-btn primary" onClick={() => setAsking('store')}>Add a store</button>}
        </div>
        {key && (key.exists || admin) && (
          <section className="st-panel bk-key" aria-label="The key of backups">
            <div className="eds-band"><h2>The key of backups</h2><span>What encrypted stores are sealed with</span></div>
            <div className="bk-keyrow">
              <span className="bk-keyicon" style={{ '--s': !key.exists ? 'var(--dim)' : key.exportedAt && !key.next ? 'var(--green)' : 'var(--amber)' }}>{draw(ICON.shield, 20)}</span>
              {key.exists ? (
                <dl>
                  <div><dt>In use</dt><dd><code>{key.id}</code><small>Made {when(key.createdAt)}</small></dd></div>
                  <div><dt>Written out</dt><dd className={key.exportedAt ? '' : 'bk-bad'}>{key.exportedAt ? <>{when(key.exportedAt)}<small>{key.exportedBy ? `By ${key.exportedBy}` : ''}</small></> : <>Never<small>If the cluster is lost, so is every encrypted backup</small></>}</dd></div>
                  <div><dt>Kept from before</dt><dd>{key.older?.length ? key.older.map(k => <code key={k.id}>{k.id}</code>) : 'None'}<small>{key.older?.length ? 'To open what they sealed' : ''}</small></dd></div>
                  {key.next && <div><dt>Waits</dt><dd className="bk-warn"><code>{key.next}</code><small>Comes into use when it is written out</small></dd></div>}
                </dl>
              ) : <p><b>The cluster has no key of backups.</b> Without one no store can be encrypted. The key is made here, kept in the cluster and never shown; what you keep is a file of it, sealed with a passphrase.</p>}
              {admin && <div className="st-acts">
                {key.exists && <button className={'st-btn' + (!key.exportedAt || key.next ? ' primary' : '')} onClick={() => setAsking('keyout')}>Write it out</button>}
                <button className="st-btn" onClick={() => setAsking('keyin')}>Take in a file</button>
                {!key.next && <button className={'st-btn' + (key.exists ? '' : ' primary')} onClick={() => setAsking('keynew')}>{key.exists ? 'Make a new key' : 'Make the key'}</button>}
              </div>}
            </div>
          </section>
        )}
        <section className="st-panel bk-t-stores" aria-label="Stores of backups">
          {noStore && <p className="al-none">{draw(ICON.store, 18)}<span><b>There is no store of backups yet.</b> Nothing can be backed up until there is one.</span></p>}
          {stores?.length > 0 && (
            <table>
              <thead><tr><th>Store</th><th>From</th><th>Ready on this node</th><th>Backups</th><th>Used</th><th><span className="st-sr">Actions</span></th></tr></thead>
              <tbody>
                {stores.map(s => (
                  <tr key={s.id}>
                    <th scope="row"><span className="eds-name">{draw(isVault(s) ? ICON.lock : ICON.store)}<span>{s.name}{isVault(s) && <span className="eds-state bk-kept" style={{ '--s': 'var(--teal)' }}>Vault</span>}{s.encrypted && <Sealed />}<small><code>{s.id}</code></small>{s.encrypted && <small className="bk-begun">Begun with the key <code>{s.key}</code></small>}</span></span></th>
                    <td>{isVault(s)
                      ? <><code>{s.url}</code><small title={s.fingerprint}>Certificate {String(s.fingerprint || '').slice(0, 8)}…{String(s.fingerprint || '').slice(-8)}</small>{s.available && <small>Keeps each copy {daysOf(s.minLockDays ?? 14)} at the least{s.immutable ? ', marked immutable on its disk' : ', not marked immutable on its disk'}</small>}</>
                      : <><code>{s.server}:{s.export}</code><small>{s.options || 'vers=4.2,hard,noatime'}</small></>}</td>
                    <td><span className={'st-dot ' + (s.available ? 'ok' : 'bad')} aria-hidden="true" />{s.available ? 'Ready' : 'Not ready'}{!s.available && <small>{s.reason}</small>}</td>
                    <td className="al-num">{s.backups ?? '—'}<small>{s.machines != null ? `of ${s.machines} ${s.machines === 1 ? 'machine' : 'machines'}` : ''}</small></td>
                    <td>{s.totalBytes ? <><Bar pct={((s.totalBytes - s.freeBytes) / s.totalBytes) * 100} color="var(--teal)" /><small>{size(s.freeBytes)} free of {size(s.totalBytes)}</small></> : '—'}</td>
                    <td className="st-acts">
                      {admin && <>
                        {!isVault(s) && <button className="st-btn" disabled={!s.available} onClick={() => setAsking({ clean: s })}>Clean</button>}
                        <button className="st-btn danger" onClick={() => setAsking({ unstore: s })}>Remove</button>
                      </>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </section>
        {stores && !admin && <p className="st-foot al-footnote">Stores of backups are the administrator’s to add, clean and remove.</p>}
      </>)}

      {asking === 'take' && <Take stores={stores} onStarted={done} onClose={() => setAsking(null)} />}
      {asking?.restore && <Restore backup={asking.restore} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.remove && (
        <Sure title={`Delete this backup of ${asking.remove.machineName}?`} word="Delete" doing="Deleting" onDone={done} onClose={() => setAsking(null)}
          work={() => call('DELETE', `/api/backups/${asking.remove.id}${at(asking.remove)}`)} said={`Deleted the backup of ${asking.remove.machineName}`}>
          <p>Taken {when(asking.remove.takenAt)}, {size(asking.remove.bytes)}. The other backups stay whole. The room it took comes back when its store is cleaned.</p>
        </Sure>
      )}
      {asking?.copy && <CopyTo backup={asking.copy} others={asking.others} onStarted={done} onClose={() => setAsking(null)} />}
      {asking?.lock && <Lock backup={asking.lock} vault={asking.vault} onDone={done} onClose={() => setAsking(null)} />}
      {asking === 'plan' && <PlanForm stores={stores} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.plan && <PlanForm plan={asking.plan} stores={stores} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.unplan && (
        <Sure title={`Remove the plan ${asking.unplan.name}?`} word="Remove" doing="Removing" onDone={done} onClose={() => setAsking(null)}
          work={() => call('DELETE', `/api/backups/plans/${asking.unplan.id}`)} said={`Removed the plan ${asking.unplan.name}`}>
          <p>The backups it took stay, and nothing deletes them by itself any more.</p>
        </Sure>
      )}
      {asking === 'store' && <StoreForm keyNow={key} onDone={done} onClose={() => setAsking(null)} />}
      {asking === 'keyout' && <KeyOut keyNow={key} onDone={done} onClose={() => setAsking(null)} />}
      {asking === 'keyin' && <KeyIn onDone={done} onClose={() => setAsking(null)} />}
      {asking === 'keynew' && (
        <Sure title={key?.exists ? 'Make a new key of backups?' : 'Make the key of backups?'} word={key?.exists ? 'Make a new key' : 'Make the key'} doing="Making it" danger={false} onDone={done} onClose={() => setAsking(null)}
          work={() => call('POST', '/api/backups/key')} said={key?.exists ? 'A new key was made: it comes into use when it is written out' : 'The key of backups was made: write it out now'}>
          {key?.exists
            ? <><p>The new key waits until it is written out. From then on backups are sealed with it; <code>{key.id}</code> is kept, to open what it sealed, and nothing already stored is sealed again.</p>
              <p className="bk-say">{draw(ICON.shield, 16)}<span><b>The first backup of each machine after the change is read whole and stored whole again,</b> since no piece sealed with the old key is reused. An encrypted store grows by that much until the plans let go of the older backups and it is cleaned.</span></p></>
            : <><p>It is kept in the cluster and never shown. Next, write it out: no store is made encrypted until that is done once.</p>
              <p className="bk-say">{draw(ICON.shield, 16)}<span><b>A key that is lost takes every encrypted backup with it.</b> Nobody can open them again, we neither.</span></p></>}
        </Sure>
      )}
      {asking?.clean && <Clean store={asking.clean} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.unstore && (
        <Sure title={`Remove the store ${asking.unstore.name}?`} word="Remove" doing="Removing" onDone={done} onClose={() => setAsking(null)}
          work={() => call('DELETE', `/api/backups/stores/${asking.unstore.id}`)} said={`Removed the store of backups ${asking.unstore.name}`}>
          <p>{isVault(asking.unstore) ? 'It is taken off the list. The vault keeps what it holds until its day, and it shows again if the vault is added again.' : 'It is taken off the list and the nodes let go of it. What it holds stays on its server, and comes back if it is added again.'}</p>
        </Sure>
      )}
    </div>
  )
}

const CSS = `
.bk-more { position: relative; display: inline-block; margin-left: 6px; }
.bk-more-open { width: 30px; padding: 0 !important; margin-left: 0 !important; display: inline-grid; place-items: center; vertical-align: top; }
.bk-more-list { position: absolute; z-index: 20; top: calc(100% + 4px); right: 0; width: 264px; display: block; text-align: left; white-space: normal;
  background: var(--panel); border: 1px solid var(--line2); border-radius: 8px; padding: 4px; box-shadow: var(--shadow); }
.bk-more-list button { display: grid; gap: 0; width: 100%; text-align: left; font: inherit; color: var(--text); background: transparent; border: 0; border-radius: 5px; padding: 6px 9px; cursor: pointer; }
.bk-more-list button span { font-size: 13px; font-weight: 500; }
.bk-more-list button small { font-size: 12px; color: var(--dim); margin: 0; text-align: left; }
.bk-more-list button:hover:not(:disabled), .bk-more-list button:focus-visible { background: color-mix(in srgb, var(--green) 12%, transparent); outline: none; }
.bk-more-list button:focus-visible { box-shadow: inset 0 0 0 2px var(--green); }
.bk-more-list button.danger span { color: var(--red); }
.bk-more-list button:disabled { cursor: default; }
.bk-more-list button:disabled span { opacity: .5; }
@media (max-width: 1280px) { .bk-t-backups .bk-kept { display: flex; width: fit-content; margin: 3px 0 0; } .bk-t-backups .bk-kind { display: flex; width: fit-content; margin: 3px 0 0; } }
.bk-t-stores td code { overflow-wrap: anywhere; }
.bk-kind { margin-left: 6px; }
.bk-nokey { font-style: normal; color: var(--dim); }
.bk-t-backups small.bk-bad { display: block; white-space: normal; max-width: 52ch; font-weight: 400; }
.bk-t-backups td:nth-child(5) { white-space: normal; min-width: 9ch; }
.bk-t-backups td:nth-child(5) .bk-kind { white-space: nowrap; }
.bk-begun { display: block; white-space: normal; }
@media (max-width: 1280px) { .bk-t-stores .bk-kind, .bk-t-stores .bk-kept { display: flex; width: fit-content; margin: 3px 0 0; } }
.bk-key .bk-keyrow { display: flex; gap: 16px; align-items: center; padding: 14px 16px; flex-wrap: wrap; }
.bk-key .bk-keyrow > p { flex: 1 1 320px; margin: 0; max-width: 78ch; }
.bk-keyicon { flex: none; display: grid; place-items: center; width: 38px; height: 38px; border-radius: 10px; color: var(--s); background: color-mix(in srgb, var(--s) 14%, transparent); }
.bk-key dl { flex: 1 1 420px; display: flex; gap: 10px 32px; flex-wrap: wrap; margin: 0; }
.bk-key dl > div { min-width: 0; }
.bk-key dt { font-size: 11px; letter-spacing: .06em; text-transform: uppercase; color: var(--dim); margin-bottom: 3px; }
.bk-key dd { margin: 0; display: flex; flex-direction: column; gap: 2px; }
.bk-key dd small { color: var(--dim); }
.bk-key dd.bk-bad, .bk-key dd.bk-bad small { color: var(--red); }
.bk-key .st-acts { flex: none; margin-left: auto; }
.bk-check { font-weight: 600 !important; cursor: pointer; }
.bk-seal small { display: block; margin-top: 4px; }
.bk-sealsay svg { color: var(--green); }
.bk .bk-where { display: none; }
.bk .eds-metric-row p { white-space: normal; }
.bk .eds-metric-row small { white-space: nowrap; display: inline-block; line-height: 1.3; }
.bk-say { display: flex; gap: 9px; align-items: flex-start; padding: 9px 11px; border: 1px solid var(--line); border-radius: 8px; background: var(--panel2); }
.bk-say svg { flex: 0 0 auto; margin-top: 2px; color: var(--amber); }
.bk-away { border-top: 1px solid var(--line); padding-top: 12px; }
.bk-away > small { display: block; }
.bk-lockdays { display: flex !important; flex-direction: row !important; align-items: center; gap: 8px; }
.bk-lockdays input { width: 84px; }
.bk-mono { font-family: var(--mono, ui-monospace, monospace); font-size: 12.5px; }
.bk .eds-metric-row small { margin-left: 6px; }
.bk .st-tabs button em { font-style: normal; font-weight: 500; font-size: 11.5px; margin-left: 7px; padding: 1px 6px; border-radius: 9px; color: var(--dim); background: color-mix(in srgb, var(--dim) 16%, transparent); }
.bk-sub { align-items: center; gap: 12px; }
.bk-sub input[type="search"] { flex: 0 1 260px; height: 34px; padding: 0 10px; font: inherit; font-size: 13px; color: var(--text); background: var(--bg); border: 1px solid var(--line2); border-radius: 6px; }
.bk-sub input[type="search"]:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.bk-sub p { flex: 1; }
.bk-dim { color: var(--dim); }
.bk-whole { color: var(--green) !important; font-weight: 600; }
.bk-kept { margin-left: 8px; vertical-align: 1px; }
.bk-bad { color: var(--red) !important; font-weight: 600; }
.bk-warn { color: var(--amber) !important; font-weight: 600; }
.bk-prog { display: inline-flex; align-items: center; gap: 10px; font-variant-numeric: tabular-nums; font-weight: 600; }
.bk-prog > i { width: 120px; height: 6px; border-radius: 3px; background: var(--line); overflow: hidden; flex: none; }
.bk-prog > i b { display: block; height: 100%; border-radius: 3px; background: var(--green); transition: width .6s linear; }
.bk-going { border-color: color-mix(in srgb, var(--amber) 45%, var(--line)); }
.bk-t-backups td, .bk-t-going td, .bk-t-plans td:nth-child(3) { white-space: nowrap; }
.bk-t-backups td:nth-child(3) small { white-space: normal; max-width: 17ch; }
.bk-t-backups td:nth-child(6) small { white-space: normal; max-width: 22ch; }
.bk-whybtn { display: block; margin-top: 3px; padding: 0; font: inherit; font-size: 12.5px; color: var(--dim); background: none; border: 0; text-decoration: underline; cursor: pointer; }
.bk-whybtn:hover { color: var(--text); }
.bk-whybtn:focus-visible { outline: 2px solid var(--green); outline-offset: 2px; border-radius: 3px; }
.bk tr.bk-open td, .bk tr.bk-open th { border-bottom-color: transparent; }
.bk-whyrow td { padding-top: 0 !important; background: color-mix(in srgb, var(--dim) 5%, transparent); }
.bk-whyrow p { display: grid; grid-template-columns: 110px 130px 1fr; gap: 10px; align-items: baseline; margin: 0; padding: 8px 0; color: var(--dim); border-top: 1px solid var(--line); max-width: 120ch; }
.bk-whyrow p:first-child { border-top: 0; }
.bk-whyrow b { color: var(--text); font-weight: 600; }
.bk-whyrow .eds-state { justify-self: start; }
.bk .st-acts { white-space: nowrap; }
.bk .st-acts .st-btn { margin: 0 0 0 6px; }
.bk td code, .bk th code { font-size: 12px; }
.st-dialog.bk-wide { max-width: 620px; }
.bk-two { display: grid; grid-template-columns: 1fr 1fr; gap: 14px; align-items: start; }
.bk-two > label { grid-template-columns: 1fr !important; }
.bk-days { display: flex; gap: 4px; }
.bk-days button { flex: 1; font: inherit; font-size: 12px; font-weight: 600; height: 34px; border-radius: 6px; border: 1px solid var(--line2); background: var(--bg); color: var(--dim); cursor: pointer; }
.bk-days button.on { background: var(--nav-on); color: var(--nav-on-text); border-color: var(--green); }
.bk-keep { display: grid; grid-template-columns: 1fr 1fr; gap: 8px 14px; }
.bk-keep label { display: flex !important; align-items: center; gap: 8px; font-weight: 400 !important; }
.bk-keep input { width: 70px; flex: none; }
.bk-picks { display: grid; grid-template-columns: repeat(3, 1fr); gap: 4px 12px; max-height: 132px; overflow: auto; padding: 8px 10px; border: 1px solid var(--line2); border-radius: 6px; }
.bk-picks label { font-weight: 400 !important; }
.bk-found { display: grid; gap: 0; margin: 0; border: 1px solid var(--line); border-radius: 8px; }
.bk-found > div { display: flex; justify-content: space-between; gap: 12px; padding: 9px 12px; border-top: 1px solid var(--line); }
.bk-found > div:first-child { border-top: 0; }
.bk-found dt { color: var(--dim); } .bk-found dd { margin: 0; font-weight: 600; font-variant-numeric: tabular-nums; }
@media (max-width: 1320px) {
  .bk .bk-where { display: block; white-space: normal; max-width: 26ch; }
  .bk-t-backups th:nth-child(5), .bk-t-backups td:nth-child(5) { display: none; }
  .bk-t-going th:nth-child(4), .bk-t-going td:nth-child(4), .bk-t-going th:nth-child(6), .bk-t-going td:nth-child(6) { display: none; }
  .bk-t-plans th:nth-child(5), .bk-t-plans td:nth-child(5) { display: none; }
  .bk .st-acts { white-space: normal; } .bk .st-acts .st-btn { margin: 0 0 4px 6px; }
}
@media (max-width: 900px) {
  .bk-t-backups th:nth-child(4), .bk-t-backups td:nth-child(4), .bk-t-backups th:nth-child(6), .bk-t-backups td:nth-child(6) { display: none; }
  .bk-t-going th:nth-child(5), .bk-t-going td:nth-child(5), .bk-t-going th:nth-child(7), .bk-t-going td:nth-child(7) { display: none; }
  .bk-t-plans th:nth-child(4), .bk-t-plans td:nth-child(4), .bk-t-stores th:nth-child(2), .bk-t-stores td:nth-child(2) { display: none; }
  .bk-t-backups td, .bk-t-going td { white-space: normal; } .bk-prog > i { width: 60px; }
  .bk-whyrow p { grid-template-columns: 1fr; gap: 2px; }
  .bk-two, .bk-keep { grid-template-columns: 1fr; } .bk-picks { grid-template-columns: 1fr 1fr; }
}
`
