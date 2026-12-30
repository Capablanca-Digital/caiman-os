import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { getActiveCluster, isAdministrator, ROLE_WORD, roleOf } from '../components/clusters/ClusterStore.js'
import { storageCall as call, STORAGE_CSS } from './Storage.jsx'
import { draw, ICON, Card, Copy, EDS_CSS, fmtDay, fmtTime } from '../components/eds.jsx'

// The clusters this one is linked with. A link is an agreement between
// two clusters, kept by both: each knows who the other is, where to reach
// it, and the most it lets the other's people do. Each side decides what
// it grants; either side can undo the link, and that cuts both ways.

const GRANT_WORD = { none: 'Nothing', viewer: 'Read-only', operator: 'Operator', admin: 'Administrator' }
const GRANT_SAYS = {
  none: 'They see nothing of this cluster and change nothing.',
  viewer: 'They look, and change nothing.',
  operator: 'They run machines and their disks.',
  admin: 'They change anything, as an administrator here does.',
}
const STATE = {
  answering: ['ok', 'Answering'],
  'no-majority': ['some', 'Answering, without a majority'],
  silent: ['none', 'Not answering'],
  refused: ['none', 'Undone on the other side'],
  unknown: ['some', 'Not asked yet'],
}
const nameOf = (link) => link.name || link.id
const sentence = (text) => text ? `${text[0].toUpperCase()}${text.slice(1)}${/[.!?]$/.test(text) ? '' : '.'}` : ''

function Grants({ value, onChange, name }) {
  return (
    <fieldset className="lk-grants">
      {Object.keys(GRANT_WORD).map(g => (
        <label key={g} className={value === g ? 'on' : ''}>
          <input type="radio" name={name} checked={value === g} onChange={() => onChange(g)} />
          <b>{GRANT_WORD[g]}</b><span>{GRANT_SAYS[g]}</span>
        </label>
      ))}
    </fieldset>
  )
}

// An invitation is made here and presented on the other cluster.
function Invite({ own, onClose }) {
  const [grant, setGrant] = useState('none')
  const [made, setMade] = useState(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setError('')
    try { setMade(await call('POST', '/api/links/invitation', { grant })) } catch (err) { setError(sentence(err.message)) }
    setBusy(false)
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog lk-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="lk-inv">
        <h2 id="lk-inv">Invite a cluster to link with {own}</h2>
        {!made ? (
          <>
            <p className="lk-say">The invitation is good once, for an hour. An administrator of the other cluster presents it there, under Links, with “Link with an invitation”.</p>
            <div className="st-field"><span>What {own} lets that cluster’s people do here</span>
              <Grants value={grant} onChange={setGrant} name="lk-inv-grant" />
              <small>It can be changed at any time. Whoever asks from there is attended with the lesser of their role there and this one. Nobody from there manages who comes in here.</small>
            </div>
            {error && <p className="st-error" role="alert">{error}</p>}
            <div className="st-ends">
              <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
              <button type="submit" className="st-btn primary" disabled={busy}>{busy ? 'Making it' : 'Make the invitation'}</button>
            </div>
          </>
        ) : (
          <>
            <p className="lk-say">Give this to an administrator of the other cluster. It names this node, so that cluster knows who it is talking to, and it works once, until {fmtTime(new Date(made.expiresAt))}.</p>
            <div className="lk-token"><code>{made.invitation}</code><Copy text={made.invitation} what="the invitation" /></div>
            <p className="lk-say">On the command line of the other cluster: <code>caimanos link add INVITATION --grant ROLE</code></p>
            <div className="st-ends"><button type="button" className="st-btn primary" onClick={onClose}>Done</button></div>
          </>
        )}
      </form>
    </div>
  )
}

// An invitation from the other cluster is presented here.
function Present({ own, onClose, onDone }) {
  const [invitation, setInvitation] = useState('')
  const [grant, setGrant] = useState('none')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const looks = /^caimanlink1\.[0-9a-f]{32}\.[0-9a-f]{64}@[^/\s]+:\d+$/.test(invitation.trim())
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setError('')
    try { onDone(await call('POST', '/api/links', { invitation: invitation.trim(), grant })) } catch (err) { setError(sentence(err.message)); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog lk-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="lk-add">
        <h2 id="lk-add">Link {own} with another cluster</h2>
        <p className="lk-say">Paste the invitation an administrator of the other cluster made there. This cluster calls the node it names, at its secure port, so that node must be reachable from here.</p>
        <label>Invitation
          <textarea autoFocus rows={3} value={invitation} onChange={e => setInvitation(e.target.value)} placeholder="caimanlink1.…" spellCheck={false} />
          {invitation.trim() && !looks && <small className="lk-bad">That does not look like an invitation to link clusters.</small>}
        </label>
        <div className="st-field"><span>What {own} lets that cluster’s people do here</span>
          <Grants value={grant} onChange={setGrant} name="lk-add-grant" />
        </div>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !looks}>{busy ? 'Linking' : 'Link'}</button>
        </div>
      </form>
    </div>
  )
}

function Change({ own, link, onClose, onDone }) {
  const [grant, setGrant] = useState(link.gives)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setError('')
    try { onDone(await call('PUT', `/api/links/${encodeURIComponent(link.id)}`, { grant })) } catch (err) { setError(sentence(err.message)); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog lk-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="lk-chg">
        <h2 id="lk-chg">What {own} lets the people of {nameOf(link)} do</h2>
        <Grants value={grant} onChange={setGrant} name="lk-chg-grant" />
        <p className="lk-say">{nameOf(link)} learns of the change at once if it answers, and otherwise when it next does. What it lets this cluster’s people do there is for its administrators to change.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || grant === link.gives}>{busy ? 'Saving' : 'Save'}</button>
        </div>
      </form>
    </div>
  )
}

function Find({ own, link, onClose, onDone }) {
  const [at, setAt] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const where = at.trim()
  const looks = /^[^\s/@]+:\d{1,5}$/.test(where)
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setError('')
    try { onDone(await call('POST', `/api/links/${encodeURIComponent(link.id)}/refresh`, { at: where })) } catch (err) { setError(sentence(err.message)); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="st-dialog lk-dialog" onSubmit={go} role="dialog" aria-modal="true" aria-labelledby="lk-find">
        <h2 id="lk-find">Find {nameOf(link)} again</h2>
        <p className="lk-say">For when {nameOf(link)} or {own} changed all its nodes and the two no longer know where the other is. The link is not made again: what each lets the other’s people do stays as it is.</p>
        <label>A node {nameOf(link)} has now, at its secure port
          <input autoFocus value={at} onChange={e => setAt(e.target.value)} placeholder="10.0.0.5:8766" spellCheck={false} />
        </label>
        <p className="lk-say">That node must prove it is of {nameOf(link)} with the key the link was made with, and {own} proves itself to it the same way. If it does not, nothing changes.</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="st-btn primary" disabled={busy || !looks}>{busy ? 'Asking it' : 'Find it'}</button>
        </div>
      </form>
    </div>
  )
}

function Undo({ own, link, onClose, onDone }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const go = async () => {
    setBusy(true); setError('')
    try { onDone(await call('DELETE', `/api/links/${encodeURIComponent(link.id)}`)) } catch (err) { setError(sentence(err.message)); setBusy(false) }
  }
  return (
    <div className="st-veil" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <div className="st-dialog lk-dialog" role="dialog" aria-modal="true" aria-labelledby="lk-undo">
        <h2 id="lk-undo">Undo the link between {own} and {nameOf(link)}?</h2>
        <p className="lk-say">Nothing passes between the two clusters, either way, until they are linked again with a new invitation. Neither cluster stops, and nothing inside them changes.</p>
        <p className="lk-say">{link.state === 'refused' ? `${nameOf(link)} has undone it already.` : link.state === 'silent' ? `${nameOf(link)} is not answering: it finds out when it next asks.` : `${nameOf(link)} is told now.`}</p>
        {error && <p className="st-error" role="alert">{error}</p>}
        <div className="st-ends">
          <button type="button" className="st-btn" onClick={onClose} disabled={busy}>Keep it</button>
          <button type="button" className="st-btn danger solid" onClick={go} disabled={busy}>{busy ? 'Undoing' : 'Undo the link'}</button>
        </div>
      </div>
    </div>
  )
}

export default function Links() {
  const { isLive, showToast } = useApp()
  const cluster = getActiveCluster()
  const admin = isAdministrator(cluster)
  const [said, setSaid] = useState(null)
  const [failed, setFailed] = useState(null)
  const [asking, setAsking] = useState(null)
  const [again, setAgain] = useState(0)

  useEffect(() => {
    if (!admin || !isLive) return
    let stopped = false
    const ask = async () => {
      try { const answer = await call('GET', '/api/links'); if (!stopped) { setSaid(answer); setFailed(null) } }
      catch (err) { if (!stopped) setFailed(err) }
    }
    ask()
    const timer = setInterval(ask, 15000)
    return () => { stopped = true; clearInterval(timer) }
  }, [admin, isLive, cluster?.id, again])

  const head = <header className="st-head"><div><h1>Links</h1><p>The clusters this one is linked with, and what each lets the other’s people do.</p></div></header>
  if (!admin) {
    return (
      <div className="st lk">
        <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>
        {head}
        <p className="st-empty">Only an administrator sees and changes the links with other clusters. Your account is {ROLE_WORD[roleOf(cluster)] || 'Read-only'}.</p>
      </div>
    )
  }

  const links = said?.links || []
  const own = said?.cluster?.name || cluster?.name || 'this cluster'
  const count = (state) => links.filter(l => l.state === state).length
  const cut = links.filter(l => l.state === 'refused')
  const can = said?.clustered && said?.secure
  const done = (text) => { setAsking(null); setAgain(n => n + 1); showToast?.(text) }

  let summary
  if (!isLive) summary = 'No node connected.'
  else if (failed) summary = 'The node did not answer about the links.'
  else if (said === null) summary = 'Asking the linked clusters.'
  else if (!said.clustered) summary = 'This node is in no cluster. Links are between clusters.'
  else if (!links.length) summary = `${own} is linked with no other cluster.`
  else summary = `${own} is linked with ${links.length} ${links.length === 1 ? 'cluster' : 'clusters'}. Each is asked how it is every few seconds while this page is open.`

  return (
    <div className="st lk">
      <style>{STORAGE_CSS}{EDS_CSS}{CSS}</style>
      <header className="st-head">
        <div><h1>Links</h1><p>{summary}</p></div>
        <button className="st-btn" disabled={!can} onClick={() => setAsking({ what: 'invite' })}>Invite a cluster</button>
        <button className="st-btn primary" disabled={!can} onClick={() => setAsking({ what: 'present' })}>Link with an invitation</button>
      </header>

      {failed && (failed.status === 404
        ? <p className="st-warn" role="status">This cluster cannot be linked yet: its software is older than links.</p>
        : <p className="st-warn" role="alert">The node did not answer about the links: {failed.message}</p>)}
      {said?.clustered && !said.secure && <p className="st-warn" role="status">The members of this cluster do not talk over their secure port yet, which is where another cluster reaches it. Make it secure first, under Nodes.</p>}
      {cut.map(l => (
        <p key={l.id} className="st-warn" role="status"><b>{nameOf(l)} undid its link with this cluster{l.undone ? `, ${fmtDay(new Date(l.undone))} at ${fmtTime(new Date(l.undone))}` : ''}.</b> Nothing passes between the two. Undo it here as well, or link again with a new invitation. If what happened is that this cluster changed all its nodes, {nameOf(l)} only stopped knowing them: use <b>Find again</b> on its row.</p>
      ))}

      {said?.clustered && links.length > 0 && (
        <div className="eds-metrics">
          <Card name="Linked clusters" icon={ICON.link} color="var(--blue)" value={links.length} note={`with ${own}`} />
          <Card name="Answering" icon={ICON.done} color="var(--green)" value={count('answering') + count('no-majority')} pct={(count('answering') + count('no-majority')) / links.length * 100} note={count('no-majority') ? `${count('no-majority')} without a majority` : 'asked just now'} />
          <Card name="Not answering" icon={ICON.alert} color={count('silent') ? 'var(--red)' : 'var(--dim)'} value={count('silent')} pct={count('silent') / links.length * 100} note="none of their nodes answered" />
          <Card name="Undone there" icon={ICON.lock} color={cut.length ? 'var(--amber)' : 'var(--dim)'} value={cut.length} pct={cut.length / links.length * 100} note="cut by the other side" />
        </div>
      )}

      {said?.clustered && links.length > 0 && (
        <div className="st-panel">
          <table>
            <thead><tr><th>Cluster</th><th>State</th><th>{own} lets its people</th><th>It lets {own}’s people</th><th>Its nodes</th><th>Linked since</th><th><span className="lk-hid">Actions</span></th></tr></thead>
            <tbody>
              {links.map(l => {
                const [tone, word] = STATE[l.state] || STATE.unknown
                return (
                  <tr key={l.id} className={l.state === 'refused' ? 'lk-cut' : ''}>
                    <th scope="row"><span className="eds-name">{draw(ICON.link)}<span>{nameOf(l)}<small>{l.id}</small></span></span></th>
                    <td><span className="lk-state"><span className={'st-dot ' + tone} aria-hidden="true" />{word}</span>
                      {l.state === 'silent' && <small className="lk-under">{l.answeredAt ? `last answered ${fmtDay(new Date(l.answeredAt))} at ${fmtTime(new Date(l.answeredAt))}` : 'has not answered this node yet'}</small>}
                      {(l.state === 'silent' || l.state === 'refused') && <button className="st-btn lk-find" onClick={() => setAsking({ what: 'find', link: l })}>Find again</button>}</td>
                    <td><b>{GRANT_WORD[l.gives] || l.gives}</b></td>
                    <td>{l.state === 'refused' ? <span className="st-dim">—</span> : (GRANT_WORD[l.gets] || l.gets)}</td>
                    <td><span title={(l.nodes || []).join('\n')}>{(l.nodes || []).length}</span><small className="lk-under">{(l.nodes || [])[0]}{(l.nodes || []).length > 1 ? ` and ${(l.nodes || []).length - 1} more` : ''}</small></td>
                    <td><time dateTime={l.since}>{fmtDay(new Date(l.since))}</time></td>
                    <td className="st-acts">
                      <button className="st-btn" disabled={l.state === 'refused'} title={l.state === 'refused' ? 'The link is cut: link again first' : undefined} onClick={() => setAsking({ what: 'change', link: l })}>Change</button>
                      <button className="st-btn danger" onClick={() => setAsking({ what: 'undo', link: l })}>Undo</button>
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      {said?.clustered && !links.length && !failed && (
        <div className="st-empty lk-first">
          <p><b>No links yet.</b> A link lets two clusters know each other: who the other is, where its nodes are, and what each lets the other’s people do. Neither depends on the other, and there is nothing above the two.</p>
          <ol>
            <li>On one cluster, <b>Invite a cluster</b> makes an invitation, good once and for an hour.</li>
            <li>On the other, <b>Link with an invitation</b> presents it.</li>
          </ol>
          <p>The two must reach each other at their secure port, the one after the API’s (8766 unless it was moved).</p>
        </div>
      )}

      {said?.clustered && <p className="lk-foot">Linked clusters talk the way the members of one do, over TLS with a key on each side, and a node of another cluster is never taken for a member. A person signed in to one cluster asks the other through their own, which vouches for them for five minutes at a time: that is how this console lists the machines of every linked cluster together, opens them and moves them from one cluster to another, and how caimanos --cluster does the same.</p>}

      {asking?.what === 'invite' && <Invite own={own} onClose={() => setAsking(null)} />}
      {asking?.what === 'present' && <Present own={own} onClose={() => setAsking(null)} onDone={(l) => done(`Linked with ${nameOf(l)}`)} />}
      {asking?.what === 'change' && <Change own={own} link={asking.link} onClose={() => setAsking(null)} onDone={() => done(`Changed what ${nameOf(asking.link)}’s people may do here`)} />}
      {asking?.what === 'find' && <Find own={own} link={asking.link} onClose={() => setAsking(null)} onDone={() => done(`${nameOf(asking.link)} proved to be the same cluster. The link is as it was, with its nodes of now.`)} />}
      {asking?.what === 'undo' && <Undo own={own} link={asking.link} onClose={() => setAsking(null)} onDone={() => done(`The link with ${nameOf(asking.link)} is undone`)} />}
    </div>
  )
}

const CSS = `
.lk .st-head { gap: 8px; }
.lk-hid { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }
.lk-state { display: inline-flex; align-items: baseline; gap: 7px; }
.lk-state .st-dot { flex: none; }
.lk td.st-acts { white-space: nowrap; }
.lk-state .st-dot { margin: 0; }
.lk-find { display: block; margin-top: 8px; padding: 3px 10px; font-size: 13px; }
.lk-under { display: block; color: var(--dim); font-size: 12px; margin-top: 2px; font-weight: 400; }
.lk tr.lk-cut th, .lk tr.lk-cut td { color: var(--dim); }
.lk .eds-name small { font-family: var(--mono, ui-monospace, monospace); font-size: 11.5px; }
.lk-dialog { width: min(560px, calc(100vw - 32px)); }
.lk-say { color: var(--dim); font-size: 13px; line-height: 1.5; margin: 0; }
.lk-say code { font-size: 12px; }
.lk-grants { border: 0; margin: 0; padding: 0; display: grid; gap: 6px; }
.st-dialog .lk-grants label { display: grid !important; grid-template-columns: 16px 120px 1fr; align-items: baseline; flex-direction: unset; gap: 8px; padding: 8px 10px; border: 1px solid var(--line2, var(--line)); border-radius: 8px; cursor: pointer; color: var(--text); }
.st-dialog .lk-grants label.on { border-color: var(--green); box-shadow: 0 0 0 1px var(--green); }
.st-dialog .lk-grants input { margin: 0; align-self: center; accent-color: var(--green); width: 16px; height: 16px; padding: 0; border: 0; }
.st-dialog .lk-grants label > * { grid-column: auto; }
@media (max-width: 900px) { .st-dialog .lk-grants label > span { grid-column: 2; } }
.lk .st-panel table { min-width: 720px; }
.lk-grants span { color: var(--dim); font-size: 12.5px; }
.lk-dialog textarea { font: inherit; font-family: var(--mono, ui-monospace, monospace); font-size: 12px; color: var(--text); background: var(--bg); border: 1px solid var(--line2, var(--line)); border-radius: 6px; padding: 8px 10px; resize: vertical; word-break: break-all; }
.lk-dialog textarea:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.lk-bad { color: var(--red) !important; }
.lk-token { display: flex; align-items: flex-start; gap: 8px; padding: 10px 12px; border: 1px solid var(--line2, var(--line)); border-radius: 8px; background: var(--bg); }
.lk-token code { flex: 1; font-size: 12px; word-break: break-all; line-height: 1.5; }
.lk-first { text-align: left; max-width: 76ch; }
.lk-first p, .lk-first ol { margin: 0 0 10px; line-height: 1.55; }
.lk-first ol { padding-left: 20px; }
.lk-foot { color: var(--dim); font-size: 12.5px; max-width: 100ch; margin: 18px 0 0 !important; line-height: 1.5; }
@media (max-width: 900px) { .lk .st-head { flex-wrap: wrap; } .st-dialog .lk-grants label { grid-template-columns: 16px 1fr; } }
`
