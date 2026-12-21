import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { getActiveCluster, decodeTokenInfo, isAdministrator, keepSession, ROLE_WORD } from '../components/clusters/ClusterStore.js'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { draw, ICON, useSort } from '../components/eds.jsx'
import Sources from './Sources.jsx'
import Tokens from './Tokens.jsx'

// Who may sign in to the cluster, and what each may do. Users are the
// cluster's: one added here signs in on every node. `admin`, the
// administrator the node was set up with, is always there.

const ROLES = ['viewer', 'operator', 'admin']
const MAY = {
  viewer: 'Looks at machines, nodes, stores, networks and events. Changes nothing, and does not see consoles.',
  operator: 'Runs the machines: makes, starts, stops, moves, changes and deletes them, their disks and volumes, uses their consoles, and imports.',
  admin: 'Everything: besides running machines, the nodes, stores and SAN, networks, DRS, the cluster and its users.',
}
const NAME = /^[a-z0-9][a-z0-9._-]{1,31}$/
const whyNotName = (name) =>
  !name ? '' : ['admin', 'root', 'guest'].includes(name) ? 'That name is the system’s.'
    : !NAME.test(name) ? '2 to 32 lower-case letters, digits, dots, hyphens and underscores, starting with a letter or a digit.' : ''
const when = (at) => at ? new Date(at).toLocaleString(undefined, { dateStyle: 'short', timeStyle: 'short' }) : 'Never'

function Veil({ busy, onClose, children }) {
  return <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>{children}</div>
}

// Two fields for a new password, and what is wrong with them so far.
function NewPassword({ value, again, onChange, label = 'Password, 12 characters or more' }) {
  const short = value.length > 0 && [...value].length < 12
  const differ = again.length > 0 && again !== value
  return (
    <>
      <label>{label}
        <input type="password" required value={value} onChange={e => onChange({ value: e.target.value, again })} autoComplete="new-password" />
      </label>
      <label>The same again
        <input type="password" required value={again} onChange={e => onChange({ value, again: e.target.value })} autoComplete="new-password" />
      </label>
      {(short || differ) && <small role="status">{short ? 'Too short: 12 characters or more.' : 'The two are not the same.'}</small>}
    </>
  )
}
const passwordOk = (p) => [...p.value].length >= 12 && p.again === p.value

function RolePicker({ value, onChange, disabled }) {
  return (
    <div className="st-field"><span>Role</span>
      <div className="st-seg" role="radiogroup" aria-label="Role">
        {ROLES.map(r => (
          <button type="button" key={r} role="radio" aria-checked={value === r} className={value === r ? 'on' : ''} disabled={disabled} onClick={() => onChange(r)}>{ROLE_WORD[r]}</button>
        ))}
      </div>
      <small>{MAY[value]}</small>
    </div>
  )
}

function AddUser({ onDone, onClose }) {
  const [name, setName] = useState('')
  const [role, setRole] = useState('viewer')
  const [password, setPassword] = useState({ value: '', again: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const wrong = whyNotName(name)
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      await call('POST', '/api/users', { name, role, password: password.value })
      onDone(`Added the user ${name} as ${ROLE_WORD[role].toLowerCase()}`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="us-add">
        <h2 id="us-add">Add a user</h2>
        <label>Name
          <input autoFocus required value={name} onChange={e => setName(e.target.value.trim())} autoComplete="off" spellCheck={false} />
          {wrong && <small role="status">{wrong}</small>}
        </label>
        <RolePicker value={role} onChange={setRole} disabled={busy} />
        <NewPassword {...password} onChange={setPassword} />
        <p>Tell them the password yourself. They can change it once they are in, under Users and roles.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !name || !!wrong || !passwordOk(password)}>{busy ? 'Adding' : 'Add the user'}</button>
        </div>
      </form>
    </Veil>
  )
}

function ChangeRole({ user, onDone, onClose }) {
  const [role, setRole] = useState(user.role)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      await call('PUT', `/api/users/${encodeURIComponent(user.name)}`, { role })
      onDone(`${user.name} is now ${ROLE_WORD[role].toLowerCase()}`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="us-role">
        <h2 id="us-role">Role of {user.name}</h2>
        <RolePicker value={role} onChange={setRole} disabled={busy} />
        <p>Whatever {user.name} has open ends, on every node. They sign in again with the same password.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || role === user.role}>{busy ? 'Saving' : 'Change the role'}</button>
        </div>
      </form>
    </Veil>
  )
}

function GivePassword({ user, onDone, onClose }) {
  const [password, setPassword] = useState({ value: '', again: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      await call('PUT', `/api/users/${encodeURIComponent(user.name)}/password`, { password: password.value })
      onDone(`${user.name} has a new password`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="us-pw">
        <h2 id="us-pw">New password for {user.name}</h2>
        <p>For when they have forgotten theirs. Whatever {user.name} has open ends, and the old password stops working.</p>
        <NewPassword {...password} onChange={setPassword} label="New password, 12 characters or more" />
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !passwordOk(password)}>{busy ? 'Saving' : 'Set the password'}</button>
        </div>
      </form>
    </Veil>
  )
}

// Disabling and removing: asked once more, since both throw someone out.
function Confirm({ user, what, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const removing = what === 'remove'
  const go = async () => {
    setBusy(true); setError('')
    try {
      if (removing) await call('DELETE', `/api/users/${encodeURIComponent(user.name)}`)
      else await call('PUT', `/api/users/${encodeURIComponent(user.name)}`, { active: false })
      onDone(removing ? `Removed the user ${user.name}` : `${user.name} is disabled`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="us-sure">
        <h2 id="us-sure">{removing ? `Remove the user ${user.name}?` : `Disable ${user.name}?`}</h2>
        <p>{removing
          ? 'They can no longer sign in, and whatever they have open ends on every node. What they made stays as it is.'
          : 'They cannot sign in until enabled again, and whatever they have open ends on every node. Their password and role are kept.'}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Doing it' : removing ? 'Remove' : 'Disable'}</button>
        </div>
      </div>
    </Veil>
  )
}

function ChangeMine({ name, onDone, onClose }) {
  const [current, setCurrent] = useState('')
  const [password, setPassword] = useState({ value: '', again: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      const said = await call('PUT', '/api/auth/password', { current, password: password.value })
      // The session this was asked with is over; the node gave another.
      keepSession(said?.token)
      onDone('Your password is changed. Whatever else you had open is over')
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="us-mine">
        <h2 id="us-mine">Change the password of {name}</h2>
        <label>The password you have now
          <input autoFocus type="password" required value={current} onChange={e => setCurrent(e.target.value)} autoComplete="current-password" />
        </label>
        <NewPassword {...password} onChange={setPassword} label="New password, 12 characters or more" />
        <p>You stay signed in here. Any other place where you were signed in has to sign in again.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !current || !passwordOk(password)}>{busy ? 'Saving' : 'Change the password'}</button>
        </div>
      </form>
    </Veil>
  )
}

export default function Users() {
  const order = useSort('users', { name: u => u.name, role: u => u.role, source: u => u.source, state: u => (!u.active ? 2 : u.left ? 1 : 0), last: u => u.lastLogin, added: u => u.created }, 'name')
  const { showToast, isLive } = useApp()
  const cluster = getActiveCluster()
  const me = decodeTokenInfo(cluster?.token || '') || {}
  const admin = isAdministrator(cluster)
  const [users, setUsers] = useState(null)   // null until the node answers
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null) // 'add', 'mine' or { what, user }
  const [busy, setBusy] = useState('')
  const [tab, setTab] = useState('users')

  const load = () => {
    if (!admin) return
    return call('GET', '/api/users')
      .then(d => { setUsers(d?.users || []); setFailed(null) })
      .catch(e => setFailed({ status: e.status, message: e.message }))
  }
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [admin, cluster?.token])
  const done = (said) => { setAsking(null); showToast(said); load() }
  const enable = async (user) => {
    setBusy(user.name)
    try { await call('PUT', `/api/users/${encodeURIComponent(user.name)}`, { active: true }); showToast(`${user.name} can sign in again`) }
    catch (err) { showToast(err.message) }
    setBusy(''); load()
  }
  const myRole = ROLES.includes(me.role) ? me.role : 'viewer'
  const people = (users || []).filter(u => !u.builtIn).length

  return (
    <div className="st us">
      <style>{STORAGE_CSS}{CSS}</style>
      <header className="st-head">
        <div>
          <h1>Users and roles</h1>
          <p>{!admin ? 'Your account on this cluster.' : users === null ? 'Asking the node.' : `${people} ${people === 1 ? 'user' : 'users'}, and the administrator the cluster was set up with.`}</p>
        </div>
        {admin && users && tab === 'users' && <button className="st-btn primary" onClick={() => setAsking('add')}>Add a user</button>}
      </header>

      <section className="us-me" aria-label="Your account">
        <div>
          <h2>{me.name || 'Signed in'}<span className={'us-role ' + myRole}>{ROLE_WORD[myRole]}</span></h2>
          <p>{MAY[myRole]}</p>
          {me.expiresAt && <p className="st-dim">This session lasts until {me.expiresAt.toLocaleString()}.</p>}
        </div>
        {isLive && (me.source
          ? <small className="st-dim">You signed in through {me.source}: your password is changed there, not here.</small>
          : <button className="st-btn" onClick={() => setAsking('mine')}>Change my password</button>)}
      </section>

      {admin && failed && (failed.status === 404
        ? <p className="st-warn" role="status">This node does not know about users: its software is older than them, or it runs in demonstration mode.</p>
        : <p className="st-warn" role="alert">The node did not answer about its users: {failed.message}</p>)}

      {admin && (
        <div className="st-tabs" role="tablist" aria-label="Users and roles">
          <button role="tab" aria-selected={tab === 'users'} className={tab === 'users' ? 'on' : ''} onClick={() => setTab('users')}>Users</button>
          <button role="tab" aria-selected={tab === 'sources'} className={tab === 'sources' ? 'on' : ''} onClick={() => setTab('sources')}>Sign-in sources</button>
          <button role="tab" aria-selected={tab === 'tokens'} className={tab === 'tokens' ? 'on' : ''} onClick={() => setTab('tokens')}>Tokens</button>
        </div>
      )}
      {admin && tab === 'sources' && <Sources onChanged={load} />}
      {admin && tab === 'tokens' && <Tokens />}

      {admin && users && tab === 'users' && (
        <div className="st-panel">
          <table>
            <thead><tr>{order.th('name', 'Name')}{order.th('role', 'Role')}{order.th('source', 'Signs in through')}{order.th('state', 'State')}{order.th('last', 'Last signed in')}{order.th('added', 'Added')}<th><span className="st-sr">Actions</span></th></tr></thead>
            <tbody>
              {order.rows(users).map(u => {
                const mine = u.name === me.name
                return (
                  <tr key={u.name} className={u.active ? '' : 'us-off'}>
                    <th scope="row"><span className="eds-name">{draw(ICON.user)}<span>{u.name}{mine && <small>You</small>}{u.builtIn && <small>The administrator the cluster was set up with</small>}</span></span></th>
                    <td><span className={'us-role ' + u.role}>{ROLE_WORD[u.role] || u.role}</span></td>
                    <td>{u.source ? u.source : <span className="st-dim">Kept here</span>}</td>
                    <td><span className={'st-dot ' + (!u.active ? 'none' : u.left ? 'some' : 'ok')} aria-hidden="true" />{!u.active ? 'Disabled' : u.left ? 'No longer let in' : 'Active'}
                      {u.active && u.left && <small className="us-left">{u.left}</small>}</td>
                    <td>{u.builtIn ? '—' : when(u.lastLogin)}</td>
                    <td>{u.builtIn ? '—' : when(u.created)}</td>
                    <td className="st-acts">
                      {u.builtIn ? <small>Cannot be removed, disabled or given another role</small>
                        : mine ? <small>Another administrator changes your role or removes you</small>
                        : (
                          <>
                            {u.source
                              ? <small>Role and password come from {u.source}</small>
                              : (
                                <>
                                  <button className="st-btn" onClick={() => setAsking({ what: 'role', user: u })}>Role</button>
                                  <button className="st-btn" onClick={() => setAsking({ what: 'password', user: u })}>New password</button>
                                </>
                              )}
                            {u.active
                              ? <button className="st-btn" onClick={() => setAsking({ what: 'disable', user: u })}>Disable</button>
                              : <button className="st-btn" disabled={busy === u.name} onClick={() => enable(u)}>Enable</button>}
                            <button className="st-btn danger" onClick={() => setAsking({ what: 'remove', user: u })}>Remove</button>
                          </>
                        )}
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      {tab === 'users' && (<>
      <h2 className="st-h">What each role may do</h2>
      <dl className="us-roles">
        {ROLES.map(r => <div key={r}><dt><span className={'us-role ' + r}>{ROLE_WORD[r]}</span></dt><dd>{MAY[r]}</dd></div>)}
      </dl>
      <p className="st-foot">
        Users are the cluster’s: one added on any node signs in on every node. Nobody signs in without an account.
        Five wrong passwords in a row make a name wait half a minute. Someone who signs in through a source (a directory, a domain, the accounts of the nodes) gets a user here the first time, with the role of their groups.
        A program comes in with a token, made in Tokens. Not here yet: groups and projects.
      </p>
      </>)}

      {asking === 'add' && <AddUser onDone={done} onClose={() => setAsking(null)} />}
      {asking === 'mine' && <ChangeMine name={me.name} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'role' && <ChangeRole user={asking.user} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'password' && <GivePassword user={asking.user} onDone={done} onClose={() => setAsking(null)} />}
      {(asking?.what === 'disable' || asking?.what === 'remove') && <Confirm user={asking.user} what={asking.what} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.us tbody th[scope=row] { min-width: 104px; }
.us tbody th[scope=row] .eds-name > span { white-space: nowrap; }
.us tbody th[scope=row] small { white-space: normal; min-width: 104px; max-width: 230px; }
@media (max-width: 1320px) {
  .us thead th, .us tbody th, .us tbody td { padding-left: 8px; padding-right: 8px; }
  .us thead th:first-child, .us tbody th:first-child { padding-left: 14px; }
  .us tbody td:nth-child(4) { min-width: 118px; }
  .us thead th { white-space: normal; line-height: 1.3; vertical-align: bottom; }
  .us th.eds-sort > button { white-space: normal; text-align: left; line-height: 1.3; }
  .us .st-acts { white-space: normal; min-width: 168px; }
  .us .st-acts .st-btn { margin: 0 0 4px 4px; }
  .us .st-acts small { margin-top: 0; }
}
.us-me { display: flex; align-items: center; gap: 16px; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 16px 18px; margin-bottom: 16px; }
.us-me > div { margin-right: auto; display: grid; gap: 4px; min-width: 0; }
.us-me h2 { font-size: 16px; font-weight: 700; display: flex; align-items: center; gap: 10px; }
.us-me p { color: var(--dim); max-width: 86ch; }
.us-role { display: inline-flex; align-items: center; height: 22px; padding: 0 8px; border-radius: 5px; font-size: 12px; font-weight: 600; white-space: nowrap;
  color: var(--dim); background: color-mix(in srgb, currentColor 13%, transparent); }
.us-role.admin { color: var(--green); }
.us-role.operator { color: var(--amber); }
.us tr.us-off th, .us tr.us-off td { color: var(--faint); }
.us-left { display: block; color: var(--dim); max-width: 34ch; }
.us .st-h { margin-top: 24px !important; }
.us-roles { margin: 0; display: grid; gap: 8px; max-width: 96ch; }
.us-roles div { display: grid; grid-template-columns: 9.5em 1fr; gap: 10px; align-items: baseline; }
.us-roles dt, .us-roles dd { margin: 0; }
.us-roles dd { color: var(--dim); }
@media (max-width: 760px) { .us-me { flex-direction: column; align-items: flex-start; } .us-roles div { grid-template-columns: 1fr; gap: 2px; } }
`
