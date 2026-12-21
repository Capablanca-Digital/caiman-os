import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { ROLE_WORD } from '../components/clusters/ClusterStore.js'
import { storageCall as call } from './Storage.jsx'
import { fmtDate } from '../components/eds.jsx'

// Tokens for programs: a long-lived credential with a name and a role,
// sent as "Authorization: Bearer". The cluster keeps only a digest of
// it, so the whole token is on this page once, when it is made, and
// never again.

const ROLES = ['viewer', 'operator', 'admin']
const NAME = /^[a-z0-9][a-z0-9._-]{1,31}$/
const LASTS = [['30d', '30 days'], ['90d', '90 days'], ['365d', 'A year'], ['never', 'No end'], ['other', 'Other']]
const HOW_LONG = /^[1-9][0-9]{0,5}[dhm]$/
const at = (token) => `/api/auth/tokens/${encodeURIComponent(token.id)}`
const when = (at) => fmtDate(at, 'Never')

function Veil({ busy, onClose, children }) {
  return <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>{children}</div>
}

function Add({ taken, onMade, onClose }) {
  const [name, setName] = useState('')
  const [role, setRole] = useState('viewer')
  const [lasts, setLasts] = useState('90d')
  const [other, setOther] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const wrongName = name && (!NAME.test(name) ? '2 to 32 lower-case letters, digits, dots, hyphens and underscores.' : taken.includes(name) ? `There is a token called ${name} already.` : '')
  const expires = lasts === 'other' ? other.trim().toLowerCase() : lasts
  const wrongOther = lasts === 'other' && other.trim() && !HOW_LONG.test(expires) ? 'A number and d, h or m: 45d, 12h, 30m.' : ''
  const ready = name && !wrongName && (lasts !== 'other' || (other.trim() && !wrongOther))
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try { onMade(await call('POST', '/api/auth/tokens', { name, role, expires })) }
    catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="tk-add">
        <h2 id="tk-add">Add a token for a program</h2>
        <label>Name<em>what the events call it</em>
          <input autoFocus value={name} onChange={e => setName(e.target.value)} placeholder="backup-job" required autoComplete="off" spellCheck={false} />
          {wrongName && <small role="status">{wrongName}</small>}
        </label>
        <div className="st-field"><span>Role</span>
          <div className="st-seg" role="radiogroup" aria-label="Role">
            {ROLES.map(r => <button type="button" key={r} role="radio" aria-checked={role === r} className={role === r ? 'on' : ''} disabled={busy} onClick={() => setRole(r)}>{ROLE_WORD[r]}</button>)}
          </div>
          {role === 'admin' && <small className="st-amber">A token with this role changes anything on the cluster except who comes in: users, tokens, sign-in sources and passwords stay out of its reach.</small>}
        </div>
        <div className="st-field"><span>Lasts</span>
          <div className="st-seg" role="radiogroup" aria-label="Lasts">
            {LASTS.map(([value, word]) => <button type="button" key={value} role="radio" aria-checked={lasts === value} className={lasts === value ? 'on' : ''} disabled={busy} onClick={() => setLasts(value)}>{word}</button>)}
          </div>
          {lasts === 'never' && <small className="st-amber">It is good until someone disables or removes it. Prefer an end and a new token before it comes.</small>}
        </div>
        {lasts === 'other' && (
          <label>How long
            <input value={other} onChange={e => setOther(e.target.value)} placeholder="45d" required autoComplete="off" spellCheck={false} aria-label="How long" />
            {wrongOther && <small role="status">{wrongOther}</small>}
          </label>
        )}
        <p>The token is shown once, after this. The cluster keeps only what it takes to recognise it.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !ready}>{busy ? 'Making it' : 'Make the token'}</button>
        </div>
      </form>
    </Veil>
  )
}

// The one time the token is on the page. Closing takes a second, said,
// step: there is no way back to it.
function Made({ made, onClose }) {
  const [copied, setCopied] = useState('')
  const copy = async () => {
    try { await navigator.clipboard.writeText(made.token); setCopied('Copied') }
    catch { setCopied('This browser did not let the page copy: select it and copy it by hand') }
  }
  return (
    <div className="st-veil">
      <div className="st-dialog wide" role="dialog" aria-modal="true" aria-labelledby="tk-made">
        <h2 id="tk-made">The token {made.name}</h2>
        <p>This is the only time it is shown. Keep it where the program reads it and nowhere else; if it is lost, remove it and make another.</p>
        <textarea className="tk-secret" readOnly rows={3} value={made.token} aria-label="The token" spellCheck={false} onFocus={e => e.target.select()} />
        <div className="tk-copy">
          <button type="button" className="st-btn" onClick={copy}>Copy</button>
          <span role="status">{copied}</span>
        </div>
        <p>{ROLE_WORD[made.role] || made.role}. {made.expires ? `It lasts until ${when(made.expires)}.` : 'It has no end.'} A program sends it as <code>Authorization: Bearer</code>, or the command line reads it from <code>CAIMANOS_TOKEN</code>.</p>
        <div className="st-ends">
          <button type="button" className="st-btn primary" onClick={onClose}>I have kept it</button>
        </div>
      </div>
    </div>
  )
}

function Sure({ token, what, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const removing = what === 'remove'
  const go = async () => {
    setBusy(true); setError('')
    try {
      if (removing) await call('DELETE', at(token))
      else await call('PUT', at(token), { active: false })
      onDone(removing ? `Removed the token ${token.name}` : `The token ${token.name} is disabled`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="tk-sure">
        <h2 id="tk-sure">{removing ? `Remove the token ${token.name}?` : `Disable the token ${token.name}?`}</h2>
        <p>{removing
          ? 'The program that has it is refused on every node from now on, and the token cannot be brought back. What the program made stays as it is.'
          : 'The program that has it is refused on every node until the token is enabled again.'}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Doing it' : removing ? 'Remove' : 'Disable'}</button>
        </div>
      </div>
    </Veil>
  )
}

export default function Tokens() {
  const { showToast } = useApp()
  const [tokens, setTokens] = useState(null)
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null) // 'add', { made } or { what, token }
  const [busy, setBusy] = useState('')

  const load = () => call('GET', '/api/auth/tokens')
    .then(d => { setTokens(d?.tokens || []); setFailed(null) })
    .catch(e => setFailed({ status: e.status, message: e.message }))
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [])
  const done = (said) => { setAsking(null); showToast(said); load() }
  const enable = async (token) => {
    setBusy(token.id)
    try { await call('PUT', at(token), { active: true }); showToast(`The token ${token.name} is enabled again`) }
    catch (err) { showToast(err.message) }
    setBusy(''); load()
  }

  return (
    <div className="tk">
      <style>{CSS}</style>
      <div className="st-sub">
        <p>A token lets a program in without anyone’s password: a script, a backup job, a monitor. It has a name, one role and an end, and it never manages who comes in.</p>
        {tokens && <button className="st-btn primary" onClick={() => setAsking('add')}>Add a token</button>}
      </div>

      {failed && (failed.status === 404
        ? <p className="st-warn" role="status">This node does not know about tokens for programs: its software is older than them.</p>
        : <p className="st-warn" role="alert">The node did not answer about its tokens: {failed.message}</p>)}

      {tokens && tokens.length === 0 && !failed && (
        <p className="st-empty">There is no token: programs come in only as a user, with a session that lasts a day.</p>
      )}

      {tokens && tokens.length > 0 && (
        <div className="st-panel">
          <table>
            <thead><tr><th>Name</th><th>Role</th><th>State</th><th>Lasts until</th><th>Last used</th><th>Made</th><th><span className="st-sr">Actions</span></th></tr></thead>
            <tbody>
              {tokens.map(t => {
                const state = !t.active ? ['none', 'Disabled'] : t.expired ? ['some', 'Expired'] : ['ok', 'Active']
                return (
                  <tr key={t.id} className={t.active && !t.expired ? '' : 'us-off'}>
                    <th scope="row">{t.name}<small><code>{t.begins}…</code></small></th>
                    <td><span className={'us-role ' + t.role}>{ROLE_WORD[t.role] || t.role}</span></td>
                    <td><span className={'st-dot ' + state[0]} aria-hidden="true" />{state[1]}</td>
                    <td>{t.expires ? when(t.expires) : <span className="st-amber">No end</span>}</td>
                    <td>{when(t.lastUsed)}</td>
                    <td>{when(t.created)}<small>by {t.createdBy}</small></td>
                    <td className="st-acts">
                      {t.active
                        ? <button className="st-btn" onClick={() => setAsking({ what: 'disable', token: t })}>Disable</button>
                        : <button className="st-btn" disabled={busy === t.id} onClick={() => enable(t)}>Enable</button>}
                      <button className="st-btn danger" onClick={() => setAsking({ what: 'remove', token: t })}>Remove</button>
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      <p className="st-foot">
        A token disabled or removed here is refused on every node within two seconds. An expired one stays in the list until it is removed; it cannot be made to last longer: make another.
        “Last used” is written down every ten minutes at most. Whatever its role, a token never reads or changes users, tokens, sign-in sources or passwords, and never reads what a node needs to join.
      </p>

      {asking === 'add' && <Add taken={(tokens || []).map(t => t.name)} onMade={(made) => { setAsking({ made }); load() }} onClose={() => setAsking(null)} />}
      {asking?.made && <Made made={asking.made} onClose={() => setAsking(null)} />}
      {(asking?.what === 'disable' || asking?.what === 'remove') && <Sure token={asking.token} what={asking.what} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.tk .st-sub { align-items: flex-start; }
.tk td small, .tk th small { display: block; }
.tk-secret { font: inherit; font-family: var(--mono, ui-monospace, monospace); font-size: 13px; padding: 10px 12px; border-radius: 8px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); width: 100%; min-width: 0; resize: none; word-break: break-all; }
.tk-copy { display: flex; align-items: center; gap: 10px; min-height: 34px; }
.tk-copy span { color: var(--dim); }
`
