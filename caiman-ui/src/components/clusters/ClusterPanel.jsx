import { useEffect, useState } from 'react'
import { useApp } from '../../store.jsx'
import { loadClusters, getActiveClusterId, setActiveCluster, removeCluster, addCluster, updateCluster, signIn, setScope, TINTS, TINT_WORD, LABELS, LABEL_LENGTH, tintOf, labelOf, learn, knowsItself, isAdministrator, fetchFrom, NAME_PATTERN } from './ClusterStore.js'

// The clusters this browser is signed in to, in the sidebar: which one the
// console is showing, how each is, and the way to add another.

const STATE = {
  ok: ['good', 'Answering'],
  'no-majority': ['bad', 'No majority'],
  silent: ['bad', 'Not answering'],
  expired: ['wait', 'Sign in again'],
}

export default function ClusterPanel({ onChoose }) {
  const { scope, everywhere, refreshEverywhere } = useApp()
  const [clusters, setClusters] = useState(loadClusters)
  const [active, setActive] = useState(getActiveClusterId)
  // null, 'new', or the cluster to sign in to again.
  const [asking, setAsking] = useState(null)
  // The cluster whose name, label and colour are being changed.
  const [marking, setMarking] = useState(null)

  useEffect(() => {
    const again = () => { setClusters(loadClusters()); setActive(getActiveClusterId()) }
    window.addEventListener('caiman:cluster-changed', again)
    window.addEventListener('caiman:cluster-marked', again)
    return () => { window.removeEventListener('caiman:cluster-changed', again); window.removeEventListener('caiman:cluster-marked', again) }
  }, [])

  const stateOf = (c) => {
    if (!c.token) return 'expired'
    const seen = everywhere.find(e => e.cluster.id === c.id)
    return seen ? seen.state : 'ok'
  }
  const choose = (c) => {
    if (!c.token) { setAsking(c); return }
    setActiveCluster(c.id); setScope('one'); onChoose?.()
  }
  const all = () => { setScope('all'); onChoose?.() }
  const forget = (c) => {
    removeCluster(c.id)
    const left = loadClusters()
    if (c.id === active && left.length) setActiveCluster((left.find(x => x.token) || left[0]).id)
    if (left.length === 0) { window.dispatchEvent(new CustomEvent('caiman:signed-out', { detail: { expired: false } })); return }
    setScope(left.length > 1 ? scope : 'one')
  }

  return (
    <div className="cp">
      <style>{CSS}</style>
      {clusters.length > 1 && (
        <button type="button" className={'cp-row' + (scope === 'all' ? ' on' : '')} onClick={all} aria-current={scope === 'all' ? 'true' : undefined}>
          <i className="all" /><span>All clusters</span><em>{clusters.length}</em>
        </button>
      )}
      {clusters.map(c => {
        const [tone, word] = STATE[stateOf(c)] || STATE.ok
        const on = scope === 'one' && c.id === active
        const label = labelOf(c)
        return (
          <div key={c.id} className={'cp-row' + (on ? ' on' : '')}>
            <button type="button" className="cp-pick" onClick={() => choose(c)} aria-current={on ? 'true' : undefined} title={`${c.via ? `Linked with ${clusters.find(x => x.id === c.via)?.name || 'a cluster signed in to'}: reached through it, with the role that link grants` : c.url} · ${label ? `${label} · ` : ''}${word}`}>
              <i className={tone} />{c.via && <svg className="cp-linked" viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" aria-label="Linked"><path d="M6.700 9.300l2.600-2.600"/><path d="M7.300 4.700l1-1a2.300 2.300 0 013.200 3.200l-1 1"/><path d="M8.700 11.300l-1 1a2.300 2.300 0 01-3.200-3.200l1-1"/></svg>}{tintOf(c) && <b className="cp-tint" style={{ background: tintOf(c) }} aria-hidden="true" />}<span>{c.name}</span>{tone !== 'good' && <em>{word}</em>}
            </button>
            <button type="button" className="cp-mark" onClick={() => setMarking(c)} aria-label={`Name, label and colour of ${c.name}`} title="Its name, label and colour on this browser">
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M2.5 13.500l.6-2.700 7.400-7.400 2.100 2.100-7.400 7.400z"/><path d="M9.300 4.600l2.100 2.100"/></svg>
            </button>
            {!c.via && <button type="button" className="cp-forget" onClick={() => forget(c)} aria-label={`Forget ${c.name}`} title="Forget this cluster on this browser">×</button>}
          </div>
        )
      })}
      <button type="button" className="cp-add" onClick={() => setAsking('new')}>Connect a cluster</button>
      {marking && <Mark cluster={marking} onClose={() => setMarking(null)} onDone={() => { setMarking(null); setClusters(loadClusters()); refreshEverywhere(); window.dispatchEvent(new CustomEvent('caiman:cluster-marked')) }} />}
      {asking && <Connect again={asking === 'new' ? null : asking} onClose={() => setAsking(null)} onDone={() => { setAsking(null); setClusters(loadClusters()); refreshEverywhere(); onChoose?.() }} />}
    </div>
  )
}

// The label and the colour a cluster is told apart by: a word, one of a
// few or one's own, and one of six colours or none. The colour never
// stands alone: wherever it shows, the label is written beside it.
// `fixed` names what the cluster itself has set and this person cannot change.
function Marks({ label, tint, onLabel, onTint, fixed = {} }) {
  return (
    <>
      <label>Label, to tell it apart
        <input value={label} onChange={e => onLabel(e.target.value.slice(0, LABEL_LENGTH))} list="cp-labels" maxLength={LABEL_LENGTH} placeholder="Production, Test…" spellCheck={false} disabled={!!fixed.label} />
        <datalist id="cp-labels">{LABELS.map(l => <option key={l} value={l} />)}</datalist>
      </label>
      <fieldset className="cp-tints" disabled={!!fixed.tint}>
        <legend>Colour</legend>
        <label className={!tint ? 'on' : ''}><input type="radio" name="cp-tint" checked={!tint} onChange={() => onTint('')} /><i className="none" aria-hidden="true" /><span>None</span></label>
        {TINTS.map(t => (
          <label key={t} className={tint === t ? 'on' : ''}><input type="radio" name="cp-tint" checked={tint === t} onChange={() => onTint(t)} /><i style={{ background: `var(--${t})` }} aria-hidden="true" /><span>{TINT_WORD[t]}</span></label>
        ))}
      </fieldset>
    </>
  )
}

// Change what a cluster is shown by. A cluster that knows who it is
// keeps its name, label and colour itself, and its administrators change
// them there, for everyone. Otherwise they are kept in this browser, and
// nothing is asked of the cluster.
function Mark({ cluster, onClose, onDone }) {
  const [form, setForm] = useState({ name: cluster.name || '', label: labelOf(cluster), tint: TINTS.includes(cluster.tint) ? cluster.tint : '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const own = knowsItself(cluster)
  const there = own && isAdministrator(cluster)
  // What the cluster has set, a person who is not its administrator sees and cannot change.
  const fixed = own && !there ? { name: !!cluster.own.name, label: !!cluster.own.label, tint: !!cluster.own.tint } : {}
  const save = async (e) => {
    e.preventDefault()
    setError('')
    if (!there) {
      updateCluster(cluster.id, { name: form.name.trim() || cluster.name, label: form.label.trim(), tint: form.tint })
      onDone()
      return
    }
    setBusy(true)
    const got = await fetchFrom(cluster, '/api/cluster/identity', { method: 'PUT', body: JSON.stringify({ name: form.name.trim(), label: form.label.trim(), tint: form.tint || 'none' }) })
    setBusy(false)
    if (!got.ok) { setError(got.data?.error ? `${got.data.error[0].toUpperCase()}${got.data.error.slice(1)}.` : `${cluster.name} did not answer. Nothing was changed.`); return }
    // What this browser had of its own gives way to what the cluster keeps.
    updateCluster(cluster.id, { label: '', tint: '' })
    learn(cluster.id, got.data)
    onDone()
  }
  return (
    <div className="cp-veil" onMouseDown={e => e.target === e.currentTarget && onClose()}>
      <form className="cp-dialog" onSubmit={save} role="dialog" aria-label={`Name, label and colour of ${cluster.name}`}>
        <h2>{there ? `Name, label and colour of ${cluster.name}` : `How ${cluster.name} is shown`}</h2>
        <p>Its label and colour stay in sight at the top of every page, so production is not taken for a test.</p>
        <label>{there ? 'Name of the cluster' : 'Name to show it by'}
          <input value={form.name} onChange={e => setForm(f => ({ ...f, name: e.target.value }))} autoFocus spellCheck={false} disabled={!!fixed.name}
            {...(there ? { required: true, maxLength: 40, pattern: NAME_PATTERN, title: "Letters, digits, '.', '_' and '-', starting with a letter or a digit" } : {})} />
        </label>
        <Marks label={form.label} tint={form.tint} onLabel={label => setForm(f => ({ ...f, label }))} onTint={tint => setForm(f => ({ ...f, tint }))} fixed={fixed} />
        {error && <p className="cp-error" role="alert">{error}</p>}
        <div className="cp-do">
          <button type="submit" className="cp-go" disabled={busy || (fixed.name && fixed.label && fixed.tint)}>{busy ? 'Saving…' : 'Save'}</button>
          <button type="button" className="cp-no" onClick={onClose}>Cancel</button>
        </div>
        <small>{there
          ? 'Kept in the cluster: everyone who opens it sees this name, label and colour, on any browser. Its identifier never changes.'
          : own
            ? 'What an administrator of the cluster has set is the same for everyone and cannot be changed here. The rest is kept in this browser only.'
            : 'Kept in this browser only: the cluster is told nothing, and another browser shows it as it was connected there.'}</small>
        {own && <small className="cp-id">Identifier: <code>{cluster.own.id}</code></small>}
      </form>
    </div>
  )
}

function Connect({ again, onClose, onDone }) {
  const [form, setForm] = useState({ name: again?.name || '', url: again?.url || '', username: 'admin', password: '', label: '', tint: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const set = (key) => (e) => setForm(f => ({ ...f, [key]: e.target.value }))

  const go = async (e) => {
    e.preventDefault()
    setError('')
    let url = form.url.trim()
    if (!url) { setError('Give the address of one of its nodes, or of the cluster.'); return }
    if (!/^https?:\/\//.test(url)) url = `http://${url}`
    if (!/:\d+$/.test(url.replace(/^https?:\/\//, '')) && url.startsWith('http://')) url = `${url}:8765`
    if (!again && loadClusters().some(c => c.url === url.replace(/\/+$/, ''))) { setError('This browser is signed in to that address already.'); return }
    setBusy(true)
    try {
      const signed = await signIn({ url, username: form.username, password: form.password })
      if (again) {
        updateCluster(again.id, { token: signed.token, expired: false, name: form.name.trim() || again.name })
        setActiveCluster(again.id)
      } else {
        const made = addCluster({ name: form.name.trim() || signed.url.replace(/^https?:\/\//, '').replace(/:\d+$/, ''), url: signed.url, token: signed.token, label: form.label, tint: form.tint })
        setActiveCluster(made.id)
      }
      setScope('one')
      onDone()
    } catch (err) { setError(err.message) }
    setBusy(false)
  }

  return (
    <div className="cp-veil" onMouseDown={e => e.target === e.currentTarget && onClose()}>
      <form className="cp-dialog" onSubmit={go} role="dialog" aria-label={again ? `Sign in to ${again.name} again` : 'Connect a cluster'}>
        <h2>{again ? `Sign in to ${again.name} again` : 'Connect a cluster'}</h2>
        <p>{again ? 'Its session on this browser ended.' : 'Sign in to another cluster to see it here beside this one. Give its cluster address if it has one: the console then follows whichever node leads.'}</p>
        <label>Address
          <input value={form.url} onChange={set('url')} placeholder="10.0.0.250 or https://cluster.example.com" autoFocus={!again} disabled={!!again} spellCheck={false} />
        </label>
        <label>Name to show it by
          <input value={form.name} onChange={set('name')} placeholder="production" />
        </label>
        {!again && <Marks label={form.label} tint={form.tint} onLabel={label => setForm(f => ({ ...f, label }))} onTint={tint => setForm(f => ({ ...f, tint }))} />}
        <div className="cp-two">
          <label>User
            <input value={form.username} onChange={set('username')} autoComplete="username" spellCheck={false} />
          </label>
          <label>Password
            <input type="password" value={form.password} onChange={set('password')} autoComplete="current-password" autoFocus={!!again} />
          </label>
        </div>
        {error && <p className="cp-error" role="alert">{error}</p>}
        <div className="cp-do">
          <button type="submit" className="cp-go" disabled={busy}>{busy ? 'Signing in' : again ? 'Sign in' : 'Connect'}</button>
          <button type="button" className="cp-no" onClick={onClose} disabled={busy}>Cancel</button>
        </div>
        <small>The password is sent to that cluster and kept nowhere. What is kept, in this browser, is the session it gives back.</small>
      </form>
    </div>
  )
}

const CSS = `
.cp { display: flex; flex-direction: column; gap: 2px; padding-bottom: 6px; }
.cp-row { display: flex; align-items: center; width: 100%; border: 1px solid transparent; border-radius: 8px; background: none; color: var(--dim); font: inherit; font-size: 14.5px; text-align: left; padding: 0; }
button.cp-row { gap: 10px; padding: 6px 10px; cursor: pointer; }
.cp-row.on { background: var(--green-soft, color-mix(in srgb, var(--green) 12%, transparent)); border-color: var(--green); color: var(--text); font-weight: 700; }
.cp-pick { flex: 1; min-width: 0; display: flex; align-items: center; gap: 10px; padding: 6px 4px 6px 10px; background: none; border: 0; color: inherit; font: inherit; text-align: left; cursor: pointer; border-radius: 6px; }
.cp-row span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.cp-row em { font-style: normal; font-weight: 500; font-size: 12.5px; color: var(--dim); white-space: nowrap; }
.cp-row i { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; background: var(--faint); }
.cp-row i.good { background: var(--green); }
.cp-row i.bad { background: var(--red); }
.cp-row i.wait { background: var(--amber, #c58a00); }
.cp-row i.all { border-radius: 2px; background: none; box-shadow: inset 0 0 0 2px currentColor; }
.cp-tint { width: 4px; height: 16px; border-radius: 2px; flex: none; }
.cp-mark { background: none; border: 0; color: var(--faint); padding: 5px 3px 5px 6px; cursor: pointer; border-radius: 6px; display: grid; place-items: center; }
.cp-mark:hover { color: var(--text); }
.cp-tints { border: 0; margin: 0; padding: 0; display: flex; flex-wrap: wrap; gap: 6px; }
.cp-tints legend { padding: 0; margin-bottom: 5px; font-size: 12.5px; font-weight: 500; color: var(--dim); }
.cp-dialog .cp-tints label { flex-direction: row; align-items: center; gap: 6px; padding: 5px 10px 5px 8px; border: 1px solid var(--line2, var(--line)); border-radius: 999px; color: var(--text); cursor: pointer; }
.cp-dialog .cp-tints label.on { border-color: var(--green); box-shadow: 0 0 0 1px var(--green); }
.cp-tints input { position: absolute; opacity: 0; width: 0; height: 0; }
.cp-tints label:focus-within { outline: 2px solid var(--green); outline-offset: 1px; }
.cp-tints i { width: 12px; height: 12px; border-radius: 50%; flex: none; }
.cp-tints:disabled label { opacity: .55; cursor: default; }
.cp-tints i.none { background: none; box-shadow: inset 0 0 0 1.5px var(--faint); }
.cp-forget { background: none; border: 0; color: var(--faint); font-size: 18px; line-height: 1; padding: 4px 8px; cursor: pointer; border-radius: 6px; }
.cp-linked { color: var(--dim); flex: none; }
.cp-forget:hover { color: var(--red); }
.cp-add { margin-top: 2px; background: none; border: 0; color: var(--dim); font: inherit; font-size: 14px; text-align: left; padding: 6px 10px; cursor: pointer; border-radius: 6px; }
.cp-add::before { content: '+'; display: inline-block; width: 18px; }
.cp-add:hover, .cp-pick:hover, button.cp-row:hover { color: var(--text); }
.cp button:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.cp-veil { position: fixed; inset: 0; z-index: 1000; background: rgba(10, 20, 14, 0.55); display: flex; align-items: center; justify-content: center; padding: 16px; }
.cp-dialog { width: 480px; max-width: 100%; background: var(--panel); color: var(--text); border: 1px solid var(--line2, var(--line)); border-radius: 12px; padding: 22px 24px; display: flex; flex-direction: column; gap: 12px; font-size: 13px; line-height: 1.45; box-shadow: 0 18px 50px rgba(0,0,0,0.25); }
.cp-dialog h2 { margin: 0; font-size: 17px; font-weight: 700; }
.cp-dialog p { margin: 0; color: var(--dim); }
.cp-dialog label { display: flex; flex-direction: column; gap: 5px; font-size: 12.5px; font-weight: 500; color: var(--dim); }
.cp-dialog input { font: inherit; font-size: 13px; color: var(--text); background: var(--bg); border: 1px solid var(--line2, var(--line)); border-radius: 6px; padding: 8px 10px; }
.cp-dialog input:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.cp-dialog input:disabled { color: var(--dim); }
.cp-two { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.cp-error { color: var(--red) !important; }
.cp-do { display: flex; gap: 8px; margin-top: 2px; }
.cp-go { font: inherit; font-weight: 600; color: var(--on-green); background: var(--green); border: 1px solid var(--green); border-radius: 6px; padding: 7px 18px; cursor: pointer; }
.cp-no { font: inherit; font-weight: 600; color: var(--text); background: var(--panel); border: 1px solid var(--line2, var(--line)); border-radius: 6px; padding: 7px 14px; cursor: pointer; }
.cp-go:disabled, .cp-no:disabled { opacity: 0.6; cursor: default; }
.cp-dialog small { color: var(--dim); font-size: 12px; }
@media (max-width: 520px) { .cp-two { grid-template-columns: 1fr; } }
`
