import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { ROLE_WORD } from '../components/clusters/ClusterStore.js'
import { storageCall as call } from './Storage.jsx'

// Where else a password is checked: an LDAP directory, an Active
// Directory domain, the accounts of the nodes themselves. The source
// says who someone is and which groups they are in; the table of each
// source says which role a group gets here. Users kept by Caimanos are
// never checked against a source.

const ROLES = ['viewer', 'operator', 'admin']
const KIND = { ldap: 'LDAP directory', ad: 'Active Directory domain', pam: 'Accounts of the nodes' }
const NAME = /^[a-z0-9][a-z0-9._-]{1,31}$/
const at = (name) => `/api/auth/sources/${encodeURIComponent(name)}`
const lines = (text) => text.split(/[\n,]/).map(s => s.trim()).filter(Boolean)
const short = (group) => /^cn=/i.test(group) ? group.split(',')[0].slice(3) : group

function Veil({ busy, onClose, children }) {
  return <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>{children}</div>
}

function Add({ hasPam, onDone, onClose }) {
  const [kind, setKind] = useState('ldap')
  const [f, setF] = useState({
    name: '', servers: '', startTls: false, plaintext: false, base: '', nameAttr: 'uid', bindDn: '', bindPassword: '',
    groupsBy: 'memberof', groupAttr: 'memberOf', groupBase: '', ca: '', domain: '', netbios: '',
  })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const set = (key) => (e) => setF(v => ({ ...v, [key]: e.target.type === 'checkbox' ? e.target.checked : e.target.value }))
  const pam = kind === 'pam', ad = kind === 'ad'
  const name = pam ? (f.name || 'node') : f.name
  const servers = lines(f.servers)
  const overLdap = servers.some(s => /^ldap:\/\//i.test(s))
  const wrongName = name && (name === 'local' ? 'local is the name of the users kept here.' : !NAME.test(name) ? '2 to 32 lower-case letters, digits, dots, hyphens and underscores.' : '')
  const ready = name && !wrongName && (pam || (servers.length > 0 && (ad ? f.domain && f.bindDn && f.bindPassword : f.base)))
  const submit = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    const said = { name, kind }
    if (!pam) {
      Object.assign(said, { servers, startTls: f.startTls })
      if (f.ca.trim()) said.ca = f.ca.trim() + '\n'
      if (f.bindDn.trim()) Object.assign(said, { bindDn: f.bindDn.trim(), bindPassword: f.bindPassword })
      if (f.base.trim()) said.base = f.base.trim()
    }
    if (ad) {
      said.domain = f.domain.trim()
      if (f.netbios.trim()) said.netbios = f.netbios.trim()
    }
    if (kind === 'ldap') {
      Object.assign(said, { plaintext: f.plaintext, nameAttr: f.nameAttr.trim() || 'uid', groupsBy: f.groupsBy, groupAttr: f.groupAttr.trim() || 'memberOf' })
      if (f.groupBase.trim()) said.groupBase = f.groupBase.trim()
    }
    try {
      await call('POST', '/api/auth/sources', said)
      onDone(pam ? `Added the source ${name}: the accounts of the nodes` : `Added the source ${name}. Nobody signs in through it until a group has a role`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog wide" onSubmit={submit} role="dialog" aria-modal="true" aria-labelledby="so-add">
        <h2 id="so-add">Add a sign-in source</h2>
        <div className="st-field"><span>Kind</span>
          <div className="st-seg" role="radiogroup" aria-label="Kind">
            {Object.keys(KIND).map(k => (
              <button type="button" key={k} role="radio" aria-checked={kind === k} className={kind === k ? 'on' : ''}
                disabled={busy || (k === 'pam' && hasPam)} title={k === 'pam' && hasPam ? 'The accounts of the nodes are a source already' : undefined}
                onClick={() => setKind(k)}>{KIND[k]}</button>
            ))}
          </div>
          <small>{pam ? 'Each node checks its own accounts, through PAM. Someone signs in on the nodes where they have an account; root never does. The role comes from the account’s groups on that node, to begin with caiman-admins, caiman-operators and caiman-viewers.'
            : ad ? 'People sign in with their logon name, alone or as name@example.org or EXAMPLE\\name. A group counts for whoever is in it directly or through another group.'
            : 'People sign in with their name in the directory and its password. The directory says which groups they are in.'}</small>
        </div>
        <label>Name here
          <input autoFocus value={f.name} onChange={set('name')} placeholder={pam ? 'node' : ad ? 'corp' : 'office'} required={!pam} autoComplete="off" spellCheck={false} />
          {wrongName && <small role="status">{wrongName}</small>}
        </label>
        {ad && <label>Domain<input value={f.domain} onChange={set('domain')} placeholder="example.org" required autoComplete="off" spellCheck={false} /></label>}
        {!pam && (
          <>
            <label>{ad ? 'Domain controllers' : 'Servers'}<em>one a line, tried in turn</em>
              <textarea rows={2} value={f.servers} onChange={set('servers')} placeholder={ad ? 'ldaps://dc1.example.org' : 'ldaps://directory.example.org'} required spellCheck={false} />
            </label>
            {overLdap && (
              <label className="st-check"><input type="checkbox" checked={f.startTls} onChange={set('startTls')} />
                <span>Over ldap://, encrypt before anything is sent (StartTLS)</span></label>
            )}
            {overLdap && !ad && !f.startTls && (
              <label className="st-check"><input type="checkbox" checked={f.plaintext} onChange={set('plaintext')} />
                <span className="st-red">Send every password in the clear. Anyone on the network between the nodes and the server can read them.</span></label>
            )}
            {!ad && <label>Where people are<input value={f.base} onChange={set('base')} placeholder="ou=people,dc=example,dc=org" required spellCheck={false} /></label>}
            <div className="st-two">
              <label>{ad ? 'Account that looks people up' : 'Account that looks people up'}{!ad && <em>optional</em>}
                <input value={f.bindDn} onChange={set('bindDn')} placeholder={ad ? 'reader@example.org' : 'cn=reader,dc=example,dc=org'} required={ad} autoComplete="off" spellCheck={false} />
              </label>
              <label>Its password
                <input type="password" value={f.bindPassword} onChange={set('bindPassword')} required={ad || !!f.bindDn} disabled={!ad && !f.bindDn} autoComplete="new-password" />
              </label>
            </div>
            {!ad && (
              <>
                <div className="st-two">
                  <label>Attribute with the name<input value={f.nameAttr} onChange={set('nameAttr')} spellCheck={false} /></label>
                  <div className="st-field"><span>Groups are found</span>
                    <div className="st-seg">
                      <button type="button" className={f.groupsBy === 'memberof' ? 'on' : ''} onClick={() => setF(v => ({ ...v, groupsBy: 'memberof' }))}>On the person</button>
                      <button type="button" className={f.groupsBy === 'search' ? 'on' : ''} onClick={() => setF(v => ({ ...v, groupsBy: 'search' }))}>By searching</button>
                    </div>
                  </div>
                </div>
                {f.groupsBy === 'memberof'
                  ? <label>Attribute of the person with their groups<input value={f.groupAttr} onChange={set('groupAttr')} spellCheck={false} /></label>
                  : <label>Where groups are<em>without it, the same as people</em><input value={f.groupBase} onChange={set('groupBase')} placeholder="ou=groups,dc=example,dc=org" spellCheck={false} /></label>}
              </>
            )}
            {ad && (
              <div className="st-two">
                <label>Look only under<em>optional</em><input value={f.base} onChange={set('base')} placeholder="all of the domain" spellCheck={false} /></label>
                <label>Short name of the domain<em>optional</em><input value={f.netbios} onChange={set('netbios')} placeholder="EXAMPLE" spellCheck={false} /></label>
              </div>
            )}
            <label>Certificate of the authority that signs the servers’, in PEM<em>without it, the authorities the node trusts</em>
              <textarea rows={3} value={f.ca} onChange={set('ca')} placeholder="-----BEGIN CERTIFICATE-----" spellCheck={false} />
            </label>
            <p>The servers’ certificate is always checked. The password of the account is kept by the cluster and never shown again.</p>
          </>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !ready}>{busy ? 'Adding' : 'Add the source'}</button>
        </div>
      </form>
    </Veil>
  )
}

// Which role a group of the source gets here.
function Roles({ source, onDone, onClose }) {
  const [rows, setRows] = useState(source.roles.map(r => ({ ...r })))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const pam = source.kind === 'pam'
  const clean = rows.map(r => ({ group: r.group.trim(), role: r.role })).filter(r => r.group)
  const same = JSON.stringify(clean) === JSON.stringify(source.roles)
  const twice = new Set(clean.map(r => r.group.toLowerCase())).size !== clean.length
  const change = (i, key, value) => setRows(all => all.map((r, j) => j === i ? { ...r, [key]: value } : r))
  const go = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      await call('PUT', at(source.name), { roles: clean })
      onDone(`The roles of ${source.name} are changed`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog wide" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="so-roles">
        <h2 id="so-roles">Roles through {source.name}</h2>
        <p>{pam ? 'A group of the node, by its name.' : 'A group of the directory, by its name or by its whole entry (cn=…).'} Someone in several groups gets the highest role. Someone in none of them does not sign in.</p>
        <div className="so-rows">
          {rows.map((r, i) => (
            <div key={i} className="so-row">
              <input aria-label="Group" value={r.group} onChange={e => change(i, 'group', e.target.value)} placeholder={pam ? 'caiman-viewers' : 'Platform Team'} spellCheck={false} />
              <select aria-label={`Role of ${r.group || 'the group'}`} value={r.role} onChange={e => change(i, 'role', e.target.value)}>
                {ROLES.map(role => <option key={role} value={role}>{ROLE_WORD[role]}</option>)}
              </select>
              <button type="button" className="st-btn danger" onClick={() => setRows(all => all.filter((_, j) => j !== i))} aria-label={`Take the role from ${r.group || 'this group'}`}>Remove</button>
            </div>
          ))}
          {rows.length === 0 && <p className="st-dim">No group has a role: nobody signs in through this source.</p>}
          <div><button type="button" className="st-btn" onClick={() => setRows(all => [...all, { group: '', role: 'viewer' }])}>Add a group</button></div>
        </div>
        {twice && <small role="status" className="st-red">A group is there twice.</small>}
        <p>{pam
          ? 'Saving ends whatever everyone who came in through this source has open: they sign in again and get the role of the new table.'
          : 'Saving asks the directory again at once: whoever is left with no role has what they had open ended, and whoever has another role signs in again with it.'}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || same || twice}>{busy ? 'Saving' : 'Save the roles'}</button>
        </div>
      </form>
    </Veil>
  )
}

// Ask the source, from the node this page talks to, and show what it says.
function Test({ source, onClose }) {
  const [who, setWho] = useState('')
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState(null)
  const [error, setError] = useState('')
  const pam = source.kind === 'pam'
  const go = async (e) => {
    e.preventDefault()
    setBusy(true); setError(''); setSaid(null)
    try { setSaid(await call('POST', `${at(source.name)}/test`, { username: who.trim() || null })) }
    catch (err) { setError(err.message) }
    setBusy(false)
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="so-test">
        <h2 id="so-test">Test {source.name}</h2>
        <p>{pam ? 'Asks the node this page talks to. Every node has its own accounts.' : 'Asks the directory from the node this page talks to.'} No password is needed, and nothing changes.</p>
        <label>Someone to look for<em>optional</em>
          <input autoFocus value={who} onChange={e => setWho(e.target.value)} placeholder="ana" autoComplete="off" spellCheck={false} />
        </label>
        {said && (
          <div className="so-said" role="status">
            {!said.answers
              ? <p className="st-red"><b>{pam ? 'PAM does not answer on this node.' : 'It does not answer this node.'}</b> {said.why}</p>
              : (
                <>
                  <p><span className="st-dot ok" aria-hidden="true" />{pam ? 'PAM answers on this node.' : 'It answers.'}</p>
                  {said.username && (said.shut
                    ? <p className="st-amber">{said.username} is there, and could not sign in: {said.shut}.</p>
                    : !said.found ? <p>It has nobody called {said.username}.</p>
                    : (
                      <>
                        <p><b>{said.username}</b> is <code>{said.dn}</code></p>
                        <p>Groups: {said.groups?.length ? said.groups.map(short).join(', ') : 'none'}</p>
                        <p>{said.role ? <>Would sign in as <b>{ROLE_WORD[said.role] || said.role}</b>.</> : <span className="st-amber">Could not sign in: none of those groups has a role here.</span>}</p>
                      </>
                    ))}
                </>
              )}
          </div>
        )}
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Close</button>
          <button type="submit" className="st-btn primary" disabled={busy}>{busy ? 'Asking' : 'Ask'}</button>
        </div>
      </form>
    </Veil>
  )
}

function ReaderPassword({ source, onDone, onClose }) {
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async (e) => {
    e.preventDefault()
    setBusy(true); setError('')
    try {
      await call('PUT', at(source.name), { bindPassword: password })
      onDone(`${source.name} has the new password of its account`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  return (
    <Veil busy={busy} onClose={onClose}>
      <form className="st-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="so-pw">
        <h2 id="so-pw">Password of the account of {source.name}</h2>
        <p>For when the password of <code>{source.bindDn}</code> was changed in the directory. It is kept by the cluster and never shown again.</p>
        <label>Its password now
          <input autoFocus type="password" required value={password} onChange={e => setPassword(e.target.value)} autoComplete="new-password" />
        </label>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !password}>{busy ? 'Saving' : 'Set the password'}</button>
        </div>
      </form>
    </Veil>
  )
}

function Sure({ source, what, onDone, onClose }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const removing = what === 'remove'
  const go = async () => {
    setBusy(true); setError('')
    try {
      if (removing) await call('DELETE', at(source.name))
      else await call('PUT', at(source.name), { active: false })
      onDone(removing ? `Removed the source ${source.name}` : `The source ${source.name} is disabled`)
    } catch (err) { setError(err.message); setBusy(false) }
  }
  const users = source.users === 1 ? 'the 1 user' : `the ${source.users} users`
  return (
    <Veil busy={busy} onClose={onClose}>
      <div className="st-dialog" role="dialog" aria-modal="true" aria-labelledby="so-sure">
        <h2 id="so-sure">{removing ? `Remove the source ${source.name}?` : `Disable the source ${source.name}?`}</h2>
        <p>{removing
          ? `Nobody signs in through it any more, and ${users} that came in through it ${source.users === 1 ? 'is' : 'are'} removed: whatever they have open ends on every node. What they made stays as it is.`
          : 'Nobody new signs in through it until it is enabled again. Its roles and its users are kept.'}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Doing it' : removing ? 'Remove' : 'Disable'}</button>
        </div>
      </div>
    </Veil>
  )
}

export default function Sources({ onChanged }) {
  const { showToast } = useApp()
  const [sources, setSources] = useState(null)
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null) // 'add' or { what, source }
  const [busy, setBusy] = useState('')

  const load = () => call('GET', '/api/auth/sources')
    .then(d => { setSources(d?.sources || []); setFailed(null) })
    .catch(e => setFailed({ status: e.status, message: e.message }))
  useEffect(() => {
    load()
    const timer = setInterval(load, 5000)
    return () => clearInterval(timer)
  }, [])
  const done = (said) => { setAsking(null); showToast(said); load(); onChanged?.() }
  const act = async (source, doing) => {
    setBusy(source.name)
    try { showToast(await doing()) } catch (err) { showToast(err.message) }
    setBusy(''); load(); onChanged?.()
  }
  const enable = (s) => act(s, async () => { await call('PUT', at(s.name), { active: true }); return `The source ${s.name} is enabled` })
  const again = (s) => act(s, async () => {
    const said = await call('POST', `${at(s.name)}/recheck`)
    return said?.answers ? `Asked about ${said.askedAbout} ${said.askedAbout === 1 ? 'user' : 'users'} of ${s.name}; ${said.changed} changed` : `The directory of ${s.name} does not answer: nothing was changed`
  })
  const current = asking?.source && (sources || []).find(s => s.name === asking.source.name) || asking?.source

  return (
    <div className="so">
      <style>{CSS}</style>
      <div className="st-sub">
        <p>Where else a password is checked. A source says who someone is and which groups they are in; here each group gets a role. Users kept here, and <b>admin</b>, never depend on a source.</p>
        {sources && <button className="st-btn primary" onClick={() => setAsking('add')}>Add a source</button>}
      </div>

      {failed && (failed.status === 404
        ? <p className="st-warn" role="status">This node does not know about sign-in sources: its software is older than them.</p>
        : <p className="st-warn" role="alert">The node did not answer about its sources: {failed.message}</p>)}

      {sources && sources.length === 0 && !failed && (
        <p className="st-empty">There is no source: only the users kept here sign in. Add a directory (LDAP or LDAPS), an Active Directory domain, or the accounts of the nodes themselves.</p>
      )}

      {sources && sources.length > 0 && (
        <div className="st-panel">
          <table>
            <thead><tr><th>Name</th><th>Kind</th><th>Asked at</th><th>Roles</th><th>Users</th><th>State</th><th><span className="st-sr">Actions</span></th></tr></thead>
            <tbody>
              {sources.map(s => {
                const pam = s.kind === 'pam'
                return (
                  <tr key={s.name} className={s.active ? '' : 'us-off'}>
                    <th scope="row">{s.name}<small>Asked {s.order === 1 ? 'first' : `in place ${s.order}`}</small></th>
                    <td className="so-nw">{KIND[s.kind] || s.kind}{s.domain && <small>{s.domain}</small>}</td>
                    <td>
                      {pam ? <span>Each node, through PAM</span> : s.servers.map(u => <div key={u}><code>{u}</code></div>)}
                      {!pam && (s.passwordsInTheClear
                        ? <small className="st-red">Not encrypted: passwords cross the network in the clear</small>
                        : <small>{s.startTls ? 'Encrypted (StartTLS)' : 'Encrypted'}{s.ca ? ', its own authority' : ''}</small>)}
                    </td>
                    <td>
                      {s.roles.length === 0 ? <span className="st-amber so-nw">No group has a role</span>
                        : s.roles.map(r => <div key={r.group} className="so-role" title={r.group}><span>{short(r.group)}</span><span className={'us-role ' + r.role}>{ROLE_WORD[r.role] || r.role}</span></div>)}
                    </td>
                    <td>{s.users}</td>
                    <td className="so-nw"><span className={'st-dot ' + (s.active ? 'ok' : 'none')} aria-hidden="true" />{s.active ? 'Active' : 'Disabled'}</td>
                    <td className="st-acts">
                      <button className="st-btn" onClick={() => setAsking({ what: 'roles', source: s })}>Roles</button>
                      <button className="st-btn" onClick={() => setAsking({ what: 'test', source: s })}>Test</button>
                      {!pam && <button className="st-btn" disabled={busy === s.name || !s.active} onClick={() => again(s)} title="Ask the directory again now about everyone who came in through it">Ask again</button>}
                      {!pam && s.bindDn && <button className="st-btn" onClick={() => setAsking({ what: 'password', source: s })}>Account password</button>}
                      {s.active
                        ? <button className="st-btn" onClick={() => setAsking({ what: 'disable', source: s })}>Disable</button>
                        : <button className="st-btn" disabled={busy === s.name} onClick={() => enable(s)}>Enable</button>}
                      <button className="st-btn danger" onClick={() => setAsking({ what: 'remove', source: s })}>Remove</button>
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      <p className="st-foot">
        A directory or a domain is asked again every five minutes about whoever came in through it: someone gone from it, or left with no role,
        has what they had open ended. The accounts of the nodes are not asked about again. A source that does not answer ends nobody’s session;
        nobody new signs in through it meanwhile. Not here yet: changing the servers or the certificate of a source (remove it and add it again, or use the command line).
      </p>

      {asking === 'add' && <Add hasPam={(sources || []).some(s => s.kind === 'pam')} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'roles' && <Roles source={current} onDone={done} onClose={() => setAsking(null)} />}
      {asking?.what === 'test' && <Test source={current} onClose={() => setAsking(null)} />}
      {asking?.what === 'password' && <ReaderPassword source={current} onDone={done} onClose={() => setAsking(null)} />}
      {(asking?.what === 'disable' || asking?.what === 'remove') && <Sure source={current} what={asking.what} onDone={done} onClose={() => setAsking(null)} />}
    </div>
  )
}

const CSS = `
.so .st-sub { align-items: flex-start; }
.so td small, .so th small { display: block; }
/* Six actions do not fit beside the rest at every width: they fold onto a second line instead of leaving the table. */
.so .st-acts { white-space: normal; min-width: 180px; }
.so .st-acts .st-btn { margin-bottom: 4px; }
.so-nw { white-space: nowrap; }
.so-role { display: flex; align-items: center; gap: 8px; margin: 2px 0; }
.so-role > span:first-child { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 22ch; }
.so-rows { display: grid; gap: 8px; }
.so-row { display: grid; grid-template-columns: 1fr 9.5em auto; gap: 8px; align-items: center; }
.so-said { display: grid; gap: 6px; border: 1px solid var(--line2); border-radius: 8px; padding: 12px 14px; background: var(--bg); }
.so-said p { color: var(--text); } .so-said code { word-break: break-all; }
.st-dialog textarea { font: inherit; font-family: var(--mono, ui-monospace, monospace); font-size: 12.5px; padding: 8px 10px; border-radius: 6px; border: 1px solid var(--line2); background: var(--bg); color: var(--text); width: 100%; min-width: 0; resize: vertical; }
@media (max-width: 760px) { .so-row { grid-template-columns: 1fr; } }
`
