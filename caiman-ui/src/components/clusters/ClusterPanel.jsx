import { useEffect, useState } from 'react'
import { useApp } from '../../store.jsx'
import { loadClusters, getActiveClusterId, setActiveCluster, removeCluster, addCluster, updateCluster, signIn, setScope } from './ClusterStore.js'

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

  useEffect(() => {
    const again = () => { setClusters(loadClusters()); setActive(getActiveClusterId()) }
    window.addEventListener('caiman:cluster-changed', again)
    return () => window.removeEventListener('caiman:cluster-changed', again)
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
        return (
          <div key={c.id} className={'cp-row' + (on ? ' on' : '')}>
            <button type="button" className="cp-pick" onClick={() => choose(c)} aria-current={on ? 'true' : undefined} title={`${c.url} · ${word}`}>
              <i className={tone} /><span>{c.name}</span>{tone !== 'good' && <em>{word}</em>}
            </button>
            <button type="button" className="cp-forget" onClick={() => forget(c)} aria-label={`Forget ${c.name}`} title="Forget this cluster on this browser">×</button>
          </div>
        )
      })}
      <button type="button" className="cp-add" onClick={() => setAsking('new')}>Connect a cluster</button>
      {asking && <Connect again={asking === 'new' ? null : asking} onClose={() => setAsking(null)} onDone={() => { setAsking(null); setClusters(loadClusters()); refreshEverywhere(); onChoose?.() }} />}
    </div>
  )
}

function Connect({ again, onClose, onDone }) {
  const [form, setForm] = useState({ name: again?.name || '', url: again?.url || '', username: 'admin', password: '' })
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
        const made = addCluster({ name: form.name.trim() || signed.url.replace(/^https?:\/\//, '').replace(/:\d+$/, ''), url: signed.url, token: signed.token })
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
.cp-forget { background: none; border: 0; color: var(--faint); font-size: 18px; line-height: 1; padding: 4px 8px; cursor: pointer; border-radius: 6px; }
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
