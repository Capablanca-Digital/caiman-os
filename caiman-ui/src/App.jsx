import { useState, useEffect, useRef } from 'react'
import { AppProvider, useApp, clusterFetch } from './store.jsx'
import { jumpTo } from './components/jump.js'
import Dashboard from './views/Dashboard.jsx'
import VMs from './views/VMs.jsx'
import Topology from './views/Topology.jsx'
import Nodes from './views/Nodes.jsx'
import Activity from './views/Activity.jsx'
import Networks from './views/Networks.jsx'
import Balance from './views/Balance.jsx'
import Import from './views/Import.jsx'
import Storage from './views/Storage.jsx'
import Users from './views/Users.jsx'
import Firewall from './views/Firewall.jsx'
import Backups from './views/Backups.jsx'
import Alerts, { LEVEL, lasting, nowWord, MARK_CSS } from './views/Alerts.jsx'
import { draw, ICON } from './components/eds.jsx'
import { AllOverview, AllVms, AllNodes, AllActivity, PickOne } from './views/AllClusters.jsx'
import Audit from './views/Audit.jsx'
import { STORAGE_CSS } from './views/Storage.jsx'
import Links from './views/Links.jsx'
import Logs from './views/Logs.jsx'
import ClusterPanel from './components/clusters/ClusterPanel.jsx'
import { getActiveCluster, decodeTokenInfo, roleOf, isLinked, entryOf, signOut, mayOperate, ROLE_WORD, fetchFrom, setActiveCluster, setScope, tintOf, labelOf, isMarked } from './components/clusters/ClusterStore.js'
import pkg from '../package.json'
import Login from './views/Login.jsx'

const NAV = [
  { id: 'dashboard', label: 'Overview', group: 'overview',  icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><rect x="2" y="2" width="7" height="7" rx="1"/><rect x="11" y="2" width="7" height="7" rx="1"/><rect x="2" y="11" width="7" height="7" rx="1"/><rect x="11" y="11" width="7" height="7" rx="1"/></svg> },
  { id: 'vms',       label: 'Virtual machines', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><rect x="2" y="3.5" width="16" height="10.5" rx="1.5"/><path d="M7 17h6M10 14v3"/></svg> },
  { id: 'nodes',     label: 'Nodes', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><rect x="3" y="2.5" width="14" height="4.5" rx="1"/><rect x="3" y="8" width="14" height="4.5" rx="1"/><rect x="3" y="13.5" width="14" height="4.5" rx="1"/><path d="M6 4.75h.01M6 10.25h.01M6 15.75h.01"/></svg> },
  { id: 'networks',  label: 'Networks', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><rect x="7.5" y="2" width="5" height="4" rx="1"/><rect x="2" y="14" width="5" height="4" rx="1"/><rect x="13" y="14" width="5" height="4" rx="1"/><path d="M10 6v4M4.5 14v-4h11v4"/></svg> },
  { id: 'firewall',  label: 'Firewall', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M10 2l6.5 2.5v5c0 4-2.7 7-6.5 8.5-3.8-1.500-6.5-4.5-6.5-8.5v-5L10 2z"/><path d="M7.200 10l2 2 3.600-4"/></svg> },
  { id: 'storage',   label: 'Storage', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><ellipse cx="10" cy="6" rx="7" ry="2.5"/><path d="M3 6v8c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5V6"/><path d="M3 10c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5"/></svg> },
  { id: 'drs',       label: 'DRS', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M3 7h13M13 4l3 3-3 3"/><path d="M17 13H4M7 10l-3 3 3 3"/></svg> },
  { id: 'alerts',    label: 'Alerts', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M10 2L2 17h16L10 2z"/><path d="M10 8v4M10 14h0"/></svg> },
  { id: 'backup',    label: 'Backups', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M10 2a8 8 0 100 16A8 8 0 0010 2z"/><path d="M10 6v4l-3 3"/><path d="M6 2.5A8 8 0 012.5 6"/></svg> },
  { id: 'activity',  label: 'Activity', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M2 10h3.5l2-5 3.5 10 2.5-7 1.5 2H18"/></svg> },
  { id: 'logs',      label: 'Logs', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M4 5h12M4 9h8M4 13h6M4 17h10"/></svg> },
  { id: 'topo',      label: 'Topology', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><circle cx="10" cy="4" r="2"/><circle cx="4" cy="16" r="2"/><circle cx="16" cy="16" r="2"/><path d="M10 6v4M10 10l-4.5 5M10 10l4.5 5"/></svg> },
  { id: 'import',    label: 'Import', group: 'ops', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M10 2v12M6 10l4 4 4-4"/><path d="M3 16h14"/></svg> },
  { id: 'users',     label: 'Users and roles', group: 'access', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><circle cx="7" cy="6" r="3"/><circle cx="14" cy="8" r="2.5"/><path d="M1 17c0-3.31 2.69-6 6-6s6 2.69 6 6"/><path d="M16 13c1.66 0 3 1.34 3 3"/></svg> },
  { id: 'links',     label: 'Links', group: 'access', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M8.5 11.5a3.2 3.2 0 0 0 4.5 0l3-3a3.2 3.2 0 0 0-4.5-4.5l-1 1"/><path d="M11.5 8.5a3.2 3.2 0 0 0-4.5 0l-3 3a3.2 3.2 0 0 0 4.5 4.5l1-1"/></svg> },
  { id: 'audit',     label: 'Audit', group: 'access', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" width="18" height="18"><path d="M10 2.5l6 2.2v4.6c0 3.8-2.5 6.6-6 8.2-3.5-1.6-6-4.4-6-8.2V4.7z"/><path d="M7.3 10l1.9 1.9 3.5-3.8"/></svg> },
]

const GROUPS = {
  overview: null,
  compute:  'Compute',
  ops:      'Operations',
  access:   'Access',
}

const K = {
  bg: 'var(--bg)', side: 'var(--side)', panel: 'var(--panel)', line: 'var(--line)', line2: 'var(--line2)',
  text: 'var(--text)', dim: 'var(--dim)', faint: 'var(--faint)', green: 'var(--green)', amber: 'var(--amber)', red: 'var(--red)',
}

function currentTheme() { return document.documentElement.getAttribute('data-theme') === 'light' ? 'light' : 'night' }

// With every cluster on screen at once: what can be shown together is,
// and what is set up cluster by cluster asks which.
const EVERYWHERE = { dashboard: AllOverview, vms: AllVms, nodes: AllNodes, activity: AllActivity }
const VIEWS = { links: Links, audit: Audit, logs: Logs, import: Import, dashboard: Dashboard, vms: VMs, nodes: Nodes, activity: Activity, networks: Networks, storage: Storage, drs: Balance, topo: Topology, users: Users, firewall: Firewall, alerts: Alerts, backup: Backups }

// The search in the top bar: machines, nodes, networks and sections by
// name. Choosing one goes to it. With more than one cluster signed in to,
// it looks in all of them from wherever one is, says which cluster each
// thing is in, and choosing one changes to that cluster first.
// In place of Users and roles and of Links, when the cluster in sight is
// one reached through a link.
function NotFromHere() {
  const cluster = getActiveCluster()
  const through = entryOf(cluster)?.name || 'the cluster you signed in to'
  return (
    <div className="st">
      <style>{STORAGE_CSS}</style>
      <header className="st-head"><div><h1>Not from here</h1><p>Who comes in to {cluster?.name} is decided by signing in to it.</p></div></header>
      <p className="st-empty">You reach {cluster?.name} through {through}, which vouches for you, and here you are {ROLE_WORD[roleOf(cluster)] || 'Read-only'}: the lesser of your role in {through} and what {cluster?.name} grants its people. Its users, tokens, sign-in sources and links are managed by connecting to {cluster?.name} itself and signing in there.</p>
    </div>
  )
}

function Search({ wide, go }) {
  const { vms, nodes, everywhere } = useApp()
  const [q, setQ] = useState('')
  const [open, setOpen] = useState(false)
  const [at, setAt] = useState(0)
  const [nets, setNets] = useState([])
  // With several clusters: the networks of each, by the cluster's id.
  const [netsOf, setNetsOf] = useState({})
  const box = useRef(null)
  const field = useRef(null)
  const many = everywhere.length > 1
  const here = getActiveCluster()
  const answering = everywhere.filter(e => e.state === 'ok' || e.state === 'no-majority')
  const unsought = many ? everywhere.filter(e => e.state === 'silent' || e.state === 'expired') : []

  useEffect(() => {
    const keys = (e) => {
      if (e.key !== '/' || e.ctrlKey || e.metaKey || e.altKey) return
      const el = document.activeElement
      if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable)) return
      e.preventDefault(); field.current?.focus()
    }
    const away = (e) => { if (!box.current?.contains(e.target)) setOpen(false) }
    document.addEventListener('keydown', keys)
    document.addEventListener('mousedown', away)
    return () => { document.removeEventListener('keydown', keys); document.removeEventListener('mousedown', away) }
  }, [])
  const asked = () => {
    setOpen(true)
    if (!many) { if (!wide) clusterFetch('/api/networks').then(d => setNets(d?.networks || [])).catch(() => {}); return }
    // The lists of machines and nodes of every cluster are kept up to
    // date already; their networks are asked for when someone searches.
    answering.forEach(e => fetchFrom(e.cluster, '/api/networks').then(got => { if (got.ok) setNetsOf(n => ({ ...n, [e.cluster.id]: got.data?.networks || [] })) }))
  }

  const word = q.trim().toLowerCase()
  const has = (...texts) => texts.some(t => String(t || '').toLowerCase().includes(word))
  const vmNote = (v) => [v.ip && v.ip !== '—' ? v.ip : '', v.node && v.node !== '—' ? v.node : ''].filter(Boolean).join(' · ')
  const netNote = (n) => [n.vlan ? `VLAN ${n.vlan}` : '', n.cidr || ''].filter(Boolean).join(' · ')
  // Go to a section of a cluster, changing to it when it is not the one shown.
  const reach = (cluster, view, vm) => () => {
    if (wide || cluster.id !== here?.id) { setActiveCluster(cluster.id); setScope('one') }
    go(view)
    if (vm) jumpTo('vm', vm)
  }
  const inOne = () => [
    ...vms.filter(v => has(v.name, v.id, v.ip)).slice(0, 8).map(v => ({ kind: 'Machine', name: v.name, note: vmNote(v), run: () => { go('vms'); jumpTo('vm', v.id) } })),
    ...nodes.filter(n => has(n.name, n.addr, n.ip)).slice(0, 5).map(n => ({ kind: 'Node', name: n.name, note: '', run: () => go('nodes') })),
    ...nets.filter(n => has(n.name, n.cidr)).slice(0, 5).map(n => ({ kind: 'Network', name: n.name, note: netNote(n), run: () => go('networks') })),
  ]
  // The cluster one is in comes first; the rest in the order of the list.
  const inAll = () => [...answering].sort((a, b) => (wide ? 0 : (b.cluster.id === here?.id) - (a.cluster.id === here?.id))).flatMap(e => [
    ...e.vms.filter(v => has(v.name, v.id, v.ip)).slice(0, 6).map(v => ({ kind: 'Machine', name: v.name, note: vmNote(v), cluster: e.cluster, run: reach(e.cluster, 'vms', v.id) })),
    ...e.nodes.filter(n => has(n.name, n.addr, n.ip)).slice(0, 4).map(n => ({ kind: 'Node', name: n.name, note: '', cluster: e.cluster, run: reach(e.cluster, 'nodes') })),
    ...(netsOf[e.cluster.id] || []).filter(n => has(n.name, n.cidr)).slice(0, 4).map(n => ({ kind: 'Network', name: n.name, note: netNote(n), cluster: e.cluster, run: reach(e.cluster, 'networks') })),
  ])
  const found = !word ? [] : [
    ...(many ? inAll() : wide ? [] : inOne()),
    ...NAV.filter(n => has(n.label)).map(n => ({ kind: 'Section', name: n.label, note: '', run: () => go(n.id) })),
  ]
  const choose = (item) => { item.run(); setQ(''); setOpen(false); field.current?.blur() }
  const onKey = (e) => {
    if (e.key === 'Escape') { setQ(''); setOpen(false); field.current?.blur() }
    else if (e.key === 'ArrowDown') { e.preventDefault(); setAt(i => Math.min(found.length - 1, i + 1)) }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setAt(i => Math.max(0, i - 1)) }
    else if (e.key === 'Enter' && found[at]) { e.preventDefault(); choose(found[at]) }
  }

  return (
    <div className="sh-search" ref={box}>
      <svg viewBox="0 0 20 20" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" aria-hidden="true"><circle cx="9" cy="9" r="5.5"/><path d="M13.2 13.2 17 17"/></svg>
      <input ref={field} value={q} onChange={e => { setQ(e.target.value); setAt(0); setOpen(true) }} onFocus={asked} onKeyDown={onKey}
        placeholder={many ? 'Search every cluster' : wide ? 'Search sections' : 'Search machines, nodes, networks'} aria-label="Search" role="combobox" aria-expanded={open && !!word} aria-controls="sh-found" autoComplete="off" spellCheck={false} />
      {!q && <kbd aria-hidden="true">/</kbd>}
      {open && word && (
        <div className={'sh-found' + (many ? ' many' : '')} id="sh-found" role="listbox">
          {found.length === 0 ? <p>Nothing is called that{many ? ' in any cluster' : ''}.</p> : found.map((item, i) => (
            <button key={item.kind + item.name + (item.cluster?.id || '') + i} type="button" role="option" aria-selected={i === at} className={i === at ? 'at' : ''}
              onMouseEnter={() => setAt(i)} onClick={() => choose(item)}>
              <em>{item.kind}</em><b>{item.name}</b>
              {many && (item.cluster
                ? <u><i style={{ background: tintOf(item.cluster) || 'var(--faint)' }} aria-hidden="true" />{item.cluster.name}{labelOf(item.cluster) && ` · ${labelOf(item.cluster)}`}</u>
                : <u />)}
              <span>{item.note}</span>
            </button>
          ))}
          {unsought.length > 0 && <p className="sh-unsought" role="note">Not searched: {unsought.map(e => `${e.cluster.name}${labelOf(e.cluster) ? ` (${labelOf(e.cluster)})` : ''}, ${e.state === 'expired' ? 'its session ended' : 'not answering'}`).join('; ')}.</p>}
        </div>
      )}
    </div>
  )
}

// The bell in the top bar: how many alerts wait for someone, and which.
function Bell({ go }) {
  const { alerts } = useApp()
  const [open, setOpen] = useState(false)
  const box = useRef(null)
  useEffect(() => {
    if (!open) return
    const away = (e) => { if (!box.current?.contains(e.target)) setOpen(false) }
    const keys = (e) => { if (e.key === 'Escape') setOpen(false) }
    document.addEventListener('mousedown', away)
    document.addEventListener('keydown', keys)
    return () => { document.removeEventListener('mousedown', away); document.removeEventListener('keydown', keys) }
  }, [open])
  if (!alerts) return null
  const waiting = alerts.filter(a => !a.seenBy)
  const grave = waiting.some(a => a.level === 'error')
  const said = !alerts.length ? 'No alert holds now' : waiting.length ? `${waiting.length} ${waiting.length === 1 ? 'alert waits' : 'alerts wait'} for someone` : `${alerts.length} ${alerts.length === 1 ? 'alert holds' : 'alerts hold'}, all seen`
  return (
    <div className="sh-bell" ref={box}>
      <button type="button" className={'sh-icon' + (waiting.length ? (grave ? ' grave' : ' warn') : '')} onClick={() => setOpen(o => !o)} aria-haspopup="dialog" aria-expanded={open} title={said} aria-label={`Alerts: ${said}`}>
        <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M5 8.5a5 5 0 0 1 10 0c0 4 1.5 5 1.5 5h-13s1.500-1 1.500-5z"/><path d="M8.3 16.200a1.900 1.900 0 0 0 3.400 0"/></svg>
        {waiting.length > 0 && <em>{waiting.length > 9 ? '9+' : waiting.length}</em>}
      </button>
      {open && (
        <div className="sh-bell-list" role="dialog" aria-label="Alerts">
          <h3>{said}</h3>
          {alerts.slice(0, 6).map(a => (
            <button type="button" key={a.id} className={a.seenBy ? 'seen' : ''} onClick={() => { setOpen(false); go('alerts') }}>
              <i style={{ color: LEVEL[a.level]?.[0] }}>{draw(ICON.alert, 15)}</i>
              <span><b>{a.name}</b>{a.says}<small>{nowWord(a)} · {lasting(a.since)}{a.seenBy ? ` · seen by ${a.seenBy}` : ''}</small></span>
            </button>
          ))}
          {alerts.length > 6 && <p>And {alerts.length - 6} more.</p>}
          <button type="button" className="all" onClick={() => { setOpen(false); go('alerts') }}>{alerts.length ? 'Open Alerts' : 'See the rules'}</button>
        </div>
      )}
    </div>
  )
}

function fmtClock(d) {
  const two = (n) => String(n).padStart(2, '0')
  return `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`
}

function Layout() {
  const { view, setView, toast, vms, nodes, alerts, lastUpdated, unreachable, scope, everywhere } = useApp()
  const [menuOpen, setMenuOpen] = useState(false)
  const [clustersOpen, setClustersOpen] = useState(false)
  const [userOpen, setUserOpen] = useState(false)
  const userBox = useRef(null)
  const [theme, setTheme] = useState(currentTheme)
  const switchTheme = () => {
    const next = theme === 'night' ? 'light' : 'night'
    document.documentElement.setAttribute('data-theme', next)
    try { localStorage.setItem('caiman_theme', next) } catch {}
    setTheme(next)
  }
  useEffect(() => {
    if (!userOpen) return
    const away = (e) => { if (!userBox.current?.contains(e.target)) setUserOpen(false) }
    const keys = (e) => { if (e.key === 'Escape') setUserOpen(false) }
    document.addEventListener('mousedown', away)
    document.addEventListener('keydown', keys)
    return () => { document.removeEventListener('mousedown', away); document.removeEventListener('keydown', keys) }
  }, [userOpen])
  const current = NAV.find(n => n.id === view)
  const wide = scope === 'all'
  const cluster = getActiveCluster()
  // Who comes in to a cluster is managed by signing in to it: not from
  // the console of a cluster linked with it.
  const kept = !wide && isLinked(cluster) && (view === 'users' || view === 'links')
  const ActiveView = wide
    ? (EVERYWHERE[view] || (() => <PickOne title={current?.label || 'Overview'} view={view} />))
    : kept ? NotFromHere : (VIEWS[view] || Dashboard)
  // A cluster's name, label or colour was changed: draw them again.
  const [, drawAgain] = useState(0)
  useEffect(() => {
    const marked = () => drawAgain(n => n + 1)
    window.addEventListener('caiman:cluster-marked', marked)
    return () => window.removeEventListener('caiman:cluster-marked', marked)
  }, [])
  // The colour and the label of the cluster in sight, at the top of every
  // page; with all clusters in sight, no colour and their name.
  const tint = wide ? null : tintOf(cluster)
  const label = wide ? '' : labelOf(cluster)
  const marked = wide || isMarked(cluster)
  const who = decodeTokenInfo(cluster?.token || '') || {}
  const name = who.name || 'signed in'
  const seen = lastUpdated ? new Date(lastUpdated) : null

  const groups = {}
  // What waits to be imported is not shown to someone who only looks.
  NAV.filter(item => item.id !== 'import' || mayOperate(cluster)).forEach(item => { (groups[item.group] ||= []).push(item) })
  const go = (id) => { setView(id); setMenuOpen(false) }

  // The side can be folded to its icons, to leave the room to the page.
  const [folded, setFolded] = useState(() => { try { return localStorage.getItem('caiman_nav') === 'folded' } catch { return false } })
  const fold = (to) => { setFolded(to); setClustersOpen(false); setUserOpen(false); try { localStorage.setItem('caiman_nav', to ? 'folded' : 'open') } catch {} }
  const role = ROLE_WORD[roleOf(cluster)] || ROLE_WORD.viewer
  const waiting = wide || !alerts ? 0 : alerts.filter(a => !a.seenBy).length
  const count = { vms: wide ? null : vms.length, nodes: wide ? null : nodes.length, alerts: waiting }

  return (
    <div className={'sh' + (menuOpen ? ' sh-open' : '') + (folded ? ' sh-folded' : '')}>
      <style>{SHELL_CSS}{MARK_CSS}</style>

      <aside className="sh-side">
        <div className="sh-brand">
          <i aria-hidden="true"><svg viewBox="0 0 32 24" width="20" height="15"><path d="M1 16c2.6 0 3.9-2.9 6-5.4 2-2.4 5.9-2.9 8.3-.8 1.4 1.2 2.3 2.3 4.6 2.5l5 .3c1.1 0 1.6-1.4 3-1.4 1.5 0 2.3 1.1 2.9 2.2.6 1.1 1.2 2.6 1.2 2.6z" fill="currentColor"/></svg></i>
          <p><strong>Caimanos</strong><span>Havana</span></p>
          <button type="button" className="sh-fold" onClick={() => fold(!folded)} aria-pressed={folded} title={folded ? 'Show the names of the sections' : 'Fold the menu to its icons'} aria-label={folded ? 'Show the names of the sections' : 'Fold the menu to its icons'}>
            <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><rect x="3" y="4" width="14" height="12" rx="2"/><path d="M8 4v12"/><path d={folded ? 'M11.5 8.5 13 10l-1.5 1.5' : 'M13 8.5 11.5 10l1.5 1.5'}/></svg>
          </button>
        </div>

        <div className="sh-clusters">
          <button type="button" className="sh-cl" onClick={() => { if (folded) { fold(false); setClustersOpen(true) } else setClustersOpen(o => !o) }} aria-expanded={clustersOpen} aria-controls="sh-cl-list"
            title={folded ? `${wide ? 'All clusters' : cluster?.name || 'Cluster'}: clusters this browser is signed in to` : 'Clusters this browser is signed in to'}>
            <i className={unreachable && !wide ? 'bad' : ''} />
            <b>{wide ? 'All clusters' : cluster?.name || 'Cluster'}</b>
            <span>{wide ? `${everywhere.length}` : unreachable ? 'Reconnecting' : nodes.length ? `${nodes.length} ${nodes.length === 1 ? 'node' : 'nodes'}` : 'Connecting'}</span>
            <svg viewBox="0 0 12 12" width="10" height="10" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d={clustersOpen ? 'M2.5 7.5 6 4l3.5 3.5' : 'M2.5 4.5 6 8l3.5-3.5'}/></svg>
          </button>
          <div id="sh-cl-list" className="sh-cl-list" hidden={!clustersOpen || folded}>
            <ClusterPanel onChoose={() => { setMenuOpen(false); setClustersOpen(false) }} />
          </div>
        </div>

        <nav className="sh-nav" aria-label="Sections">
          {Object.entries(groups).map(([group, items]) => (
            <div key={group}>
              {GROUPS[group] && <h4><span>{GROUPS[group]}</span></h4>}
              {items.map(item => (
                <button key={item.id} onClick={() => go(item.id)} title={folded ? item.label : undefined}
                  className={'sh-item' + (view === item.id ? ' on' : '')}
                  aria-current={view === item.id ? 'page' : undefined}>
                  {item.icon}
                  <span>{item.label}</span>
                  {count[item.id] > 0 && <em className={item.id === 'alerts' ? 'hot' : undefined}>{count[item.id]}</em>}
                </button>
              ))}
            </div>
          ))}
        </nav>

        <div className="sh-who" ref={userBox}>
          {userOpen && (
            <div className="sh-user-menu" role="menu">
              <p><b>{name}</b><span>{role}{cluster?.name ? ` on ${cluster.name}` : ''}</span></p>
              <button role="menuitem" onClick={() => { setUserOpen(false); go('users') }}>Users and roles</button>
              <button role="menuitem" onClick={() => { setUserOpen(false); switchTheme() }}>{theme === 'night' ? 'Havana Light' : 'Havana Dark'}</button>
              <button role="menuitem" onClick={() => signOut()}>Sign out</button>
              <small>Console {pkg.version}</small>
            </div>
          )}
          <button className="sh-user" onClick={() => setUserOpen(o => !o)} aria-haspopup="menu" aria-expanded={userOpen} title={folded ? `${name}, ${role}` : 'Your account'}>
            <i aria-hidden="true">{name.slice(0, 1).toUpperCase()}</i>
            <span><b>{name}</b><small>{role}</small></span>
            <svg viewBox="0 0 12 12" width="10" height="10" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M2.5 7.5 6 4l3.5 3.5"/></svg>
          </button>
        </div>
      </aside>

      <main className="sh-main">
        <div className={'sh-top' + (tint ? ' tinted' : '')} style={tint ? { '--env': tint } : undefined}>
          <button className="sh-menu" onClick={() => setMenuOpen(o => !o)} aria-label="Sections" aria-expanded={menuOpen}>
            <svg viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6"><path d="M3 5h14M3 10h14M3 15h14"/></svg>
          </button>
          {marked && (
            <p className="sh-env" title={wide ? 'Every cluster this browser is signed in to' : `You are on ${cluster?.name}${label ? `, ${label}` : ''}`}>
              <i aria-hidden="true" /><b>{wide ? 'All clusters' : cluster?.name}</b>{label && <span>{label}</span>}
            </p>
          )}
          <div className="sh-title">
            <p>{!marked && <span>{wide ? 'All clusters' : cluster?.name}</span>}{GROUPS[current?.group] && <span>{GROUPS[current.group]}</span>}</p>
            <strong>{current?.label || 'Overview'}</strong>
          </div>
          <Search wide={wide} go={go} />
          <p className={'sh-live' + (unreachable && !wide ? ' bad' : '')} role="status">
            <i />{unreachable && !wide ? 'Reconnecting' : seen ? `Live · ${fmtClock(seen)}` : 'Connecting'}
          </p>
          {!wide && <Bell go={go} />}
          <button className="sh-icon" onClick={switchTheme} title={theme === 'night' ? 'Havana Light' : 'Havana Dark'} aria-label={theme === 'night' ? 'Switch to Havana Light' : 'Switch to Havana Dark'}>
            {theme === 'night' ? (
              <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round"><circle cx="10" cy="10" r="3.5"/><path d="M10 2v2M10 16v2M2 10h2M16 10h2M4.3 4.3l1.4 1.4M14.3 14.3l1.4 1.4M4.3 15.7l1.4-1.4M14.3 5.7l1.4-1.4"/></svg>
            ) : (
              <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round"><path d="M16.5 12.2A7 7 0 0 1 7.8 3.5a7 7 0 1 0 8.7 8.7z"/></svg>
            )}
          </button>
        </div>

        <div className="sh-view">
          <ActiveView key={wide ? "all" : cluster?.id} />
        </div>
      </main>

      {toast && <div className="sh-toast" role="status">{toast.msg}</div>}
    </div>
  )
}

const SHELL_CSS = `
@keyframes pulse { 0%,100%{opacity:1} 50%{opacity:0.2} }
@keyframes fadeIn { from{opacity:0;transform:translateY(4px)} to{opacity:1;transform:translateY(0)} }
.sh { display: grid; grid-template-columns: 224px minmax(0, 1fr); height: 100vh; background: ${K.bg}; color: ${K.text};
  font-family: Inter, system-ui, sans-serif; font-size: 13px; }
.sh.sh-folded { grid-template-columns: 60px minmax(0, 1fr); }

/* The side: the mark, the cluster, the sections and who is signed in. */
.sh-side { background: var(--nav); color: var(--nav-text); border-right: 1px solid var(--nav-line); display: flex; flex-direction: column; min-width: 0; min-height: 0; position: relative; z-index: 40; }
.sh-brand { display: flex; align-items: center; gap: 10px; height: 56px; flex: none; padding: 0 10px 0 12px; border-bottom: 1px solid var(--nav-line); }
.sh-brand i { width: 34px; height: 34px; border-radius: 9px; background: var(--mark); color: var(--on-mark); display: grid; place-items: center; flex: none; }
.sh-brand p { margin: 0; flex: 1; min-width: 0; display: grid; line-height: 1.15; }
.sh-brand strong { font-weight: 700; font-size: 15px; letter-spacing: -0.01em; color: var(--nav-strong); }
.sh-brand span { font-weight: 600; font-size: 10px; letter-spacing: 0.16em; text-transform: uppercase; color: var(--nav-dim); }
.sh-fold { width: 28px; height: 28px; flex: none; display: grid; place-items: center; color: var(--nav-dim); background: transparent; border: 0; border-radius: 6px; cursor: pointer; }
.sh-fold:hover { color: var(--nav-strong); background: var(--nav-hover); }
.sh-clusters { flex: none; padding: 10px 8px 4px; }
.sh-cl { width: 100%; display: flex; align-items: center; gap: 8px; height: 36px; padding: 0 10px; font: inherit; font-size: 13px; color: var(--nav-strong); background: var(--panel);
  border: 1px solid var(--nav-line); border-radius: 8px; cursor: pointer; text-align: left; }
.sh-cl:hover { border-color: var(--line2); }
.sh-cl i { width: 8px; height: 8px; border-radius: 50%; background: var(--green); flex: none; box-shadow: 0 0 0 3px color-mix(in srgb, var(--green) 22%, transparent); }
.sh-cl i.bad { background: var(--red); box-shadow: 0 0 0 3px color-mix(in srgb, var(--red) 22%, transparent); }
.sh-cl b { font-weight: 600; flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-cl span { color: var(--nav-dim); font-size: 12px; white-space: nowrap; font-variant-numeric: tabular-nums; }
.sh-cl svg { color: var(--nav-dim); flex: none; }
.sh-cl-list { padding-top: 6px; }
.sh-side button:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.sh-nav { flex: 1; min-height: 0; overflow-y: auto; overflow-x: hidden; padding: 2px 8px 12px; scrollbar-width: thin; scrollbar-color: var(--nav-line) transparent; }
.sh-nav::-webkit-scrollbar-track { background: transparent; }
.sh-nav::-webkit-scrollbar-thumb { background: var(--nav-line); }
.sh-nav h4 { font-size: 10.5px; font-weight: 600; letter-spacing: 0.12em; text-transform: uppercase; color: var(--nav-dim); margin: 0; padding: 16px 10px 6px; white-space: nowrap; }
.sh-nav > div:first-child { padding-top: 6px; }
.sh-nav .sh-item { width: 100%; display: flex; align-items: center; gap: 10px; height: 34px; padding: 0 9px; margin: 2px 0; background: transparent; border: 1px solid transparent;
  border-radius: 8px; color: var(--nav-text); font: inherit; font-size: 13px; font-weight: 500; text-align: left; cursor: pointer; }
.sh-nav .sh-item svg { flex: none; width: 17px; height: 17px; color: var(--nav-dim); }
.sh-nav .sh-item span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-nav .sh-item em { font-style: normal; font-size: 11px; font-weight: 600; font-variant-numeric: tabular-nums; color: var(--nav-dim); background: var(--nav-hover); border-radius: 9px; padding: 0 7px; line-height: 18px; }
.sh-nav .sh-item:hover { color: var(--nav-strong); background: var(--nav-hover); }
.sh-nav .sh-item:hover svg { color: var(--nav-text); }
.sh-nav .sh-item.on { color: var(--nav-on-text); font-weight: 600; background: var(--nav-on); border-color: var(--nav-on-line); }
.sh-nav .sh-item.on svg, .sh-nav .sh-item.on em { color: var(--nav-on-text); }
.sh-nav .sh-item.on em { background: color-mix(in srgb, var(--green) 18%, transparent); }
.sh-nav .sh-item em.hot, .sh-nav .sh-item.on em.hot { color: var(--on-mark, #04130c); background: var(--amber); }
.sh-bell { position: relative; }
.sh-bell .sh-icon { position: relative; }
.sh-bell .sh-icon.warn { color: var(--amber); border-color: color-mix(in srgb, var(--amber) 55%, transparent); }
.sh-bell .sh-icon.grave { color: var(--red); border-color: color-mix(in srgb, var(--red) 55%, transparent); }
.sh-bell .sh-icon em { position: absolute; top: -6px; right: -6px; min-width: 17px; height: 17px; padding: 0 4px; border-radius: 9px; font-style: normal; font-size: 10.5px; font-weight: 700; line-height: 17px; text-align: center;
  font-variant-numeric: tabular-nums; color: var(--on-mark, #04130c); background: var(--amber); box-shadow: 0 0 0 2px var(--panel); }
.sh-bell .sh-icon.grave em { background: var(--red); color: #fff; }
.sh-bell-list { position: absolute; z-index: 60; top: calc(100% + 6px); right: 0; width: 340px; max-width: calc(100vw - 24px); background: var(--panel); border: 1px solid var(--line2); border-radius: 8px; box-shadow: var(--shadow); padding: 4px; }
.sh-bell-list h3 { margin: 0; padding: 8px 10px; font-size: 12.5px; font-weight: 600; color: var(--text); border-bottom: 1px solid var(--line); }
.sh-bell-list p { margin: 0; padding: 6px 10px; color: var(--dim); font-size: 12px; }
.sh-bell-list button { width: 100%; display: flex; align-items: flex-start; gap: 9px; font: inherit; font-size: 13px; color: var(--text); background: transparent; border: 0; border-radius: 5px; padding: 8px 10px; text-align: left; cursor: pointer; }
.sh-bell-list button:hover, .sh-bell-list button:focus-visible { background: color-mix(in srgb, var(--green) 12%, transparent); outline: none; }
.sh-bell-list button i { flex: none; display: grid; margin-top: 1px; }
.sh-bell-list button span { min-width: 0; display: grid; gap: 1px; }
.sh-bell-list button b { font-weight: 600; }
.sh-bell-list button small { color: var(--dim); font-size: 12px; font-variant-numeric: tabular-nums; }
.sh-bell-list button.seen { opacity: .7; }
.sh-bell-list button.all { justify-content: center; font-weight: 600; color: var(--green); border-top: 1px solid var(--line); border-radius: 0 0 5px 5px; margin-top: 4px; }
.sh-menu:focus-visible { outline: 2px solid ${K.green}; outline-offset: 1px; }
.sh-side .cp-row { color: var(--nav-text); font-size: 13px; }
.sh-side .cp-row.on { background: var(--nav-hover); border-color: var(--nav-line); color: var(--nav-strong); font-weight: 600; }
.sh-side .cp-row em { color: var(--nav-dim); font-weight: 400; font-size: 12px; }
.sh-side .cp-row i { background: var(--nav-dim); }
.sh-side .cp-row i.good { background: var(--green); } .sh-side .cp-row i.bad { background: var(--red); } .sh-side .cp-row i.wait { background: var(--amber); }
.sh-side .cp-mark { color: var(--nav-dim); } .sh-side .cp-mark:hover { color: var(--nav-strong); }
.sh-side .cp-forget { color: var(--nav-dim); } .sh-side .cp-forget:hover { color: var(--red); }
.sh-side .cp-add { color: var(--nav-dim); font-size: 12.5px; }
.sh-side .cp-add:hover, .sh-side .cp-pick:hover, .sh-side button.cp-row:hover { color: var(--nav-strong); }

/* Who is signed in, at the foot of the side. */
.sh-who { position: relative; flex: none; padding: 8px; border-top: 1px solid var(--nav-line); }
.sh-user { width: 100%; font: inherit; color: var(--nav-text); background: var(--panel); cursor: pointer; display: flex; align-items: center; gap: 9px; height: 46px; padding: 0 10px 0 7px;
  border: 1px solid var(--nav-line); border-radius: 8px; text-align: left; }
.sh-user:hover { border-color: var(--line2); }
.sh-user i { width: 30px; height: 30px; border-radius: 50%; flex: none; background: color-mix(in srgb, var(--green) 18%, transparent); color: var(--nav-on-text); box-shadow: inset 0 0 0 1px var(--nav-on-line);
  font-style: normal; font-size: 13px; font-weight: 700; display: grid; place-items: center; }
.sh-user > span { flex: 1; min-width: 0; display: grid; line-height: 1.25; }
.sh-user b { font-weight: 600; color: var(--nav-strong); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-user small { font-size: 11.5px; color: var(--nav-dim); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-user svg { color: var(--nav-dim); flex: none; }
.sh-user-menu { position: absolute; z-index: 60; bottom: calc(100% - 2px); left: 8px; width: 208px; background: ${K.panel}; border: 1px solid ${K.line2}; border-radius: 8px; box-shadow: var(--shadow); padding: 4px; }
.sh-user-menu p { margin: 0 0 4px; padding: 8px 10px; border-bottom: 1px solid ${K.line}; display: grid; gap: 1px; }
.sh-user-menu p b { font-weight: 600; color: ${K.text}; } .sh-user-menu p span { color: ${K.dim}; font-size: 12px; }
.sh-user-menu button { width: 100%; font: inherit; font-size: 13px; color: ${K.text}; background: transparent; border: 0; border-radius: 5px; padding: 7px 10px; text-align: left; cursor: pointer; }
.sh-user-menu button:hover, .sh-user-menu button:focus-visible { background: color-mix(in srgb, var(--green) 12%, transparent); outline: none; }
.sh-user-menu small { display: block; margin-top: 4px; padding: 7px 10px 5px; border-top: 1px solid ${K.line}; font-size: 11.5px; color: ${K.faint}; font-variant-numeric: tabular-nums; }

/* Folded: the icons only. */
.sh-folded .sh-brand { justify-content: center; flex-direction: column; height: auto; gap: 6px; padding: 11px 0 8px; }
.sh-folded .sh-brand p, .sh-folded .sh-cl b, .sh-folded .sh-cl span, .sh-folded .sh-cl svg, .sh-folded .sh-nav .sh-item span, .sh-folded .sh-nav .sh-item em,
.sh-folded .sh-user > span, .sh-folded .sh-user svg { display: none; }
.sh-folded .sh-cl, .sh-folded .sh-nav .sh-item, .sh-folded .sh-user { justify-content: center; padding: 0; }
.sh-folded .sh-user { background: transparent; border-color: transparent; }
.sh-folded .sh-nav h4 { padding: 9px 0 8px; }
.sh-folded .sh-nav h4 span { display: none; }
.sh-folded .sh-nav h4::after { content: ''; display: block; border-top: 1px solid var(--nav-line); margin: 0 8px; }

.sh-main { display: flex; flex-direction: column; overflow: hidden; min-width: 0; }
.sh-top { height: 56px; flex: none; display: flex; align-items: center; gap: 10px; padding: 0 20px; border-bottom: 1px solid ${K.line}; background: ${K.panel}; }
.sh-top.tinted { box-shadow: inset 0 3px 0 var(--env); }
.sh-env { margin: 0; flex: none; max-width: 280px; display: inline-flex; align-items: center; gap: 7px; height: 26px; padding: 0 11px 0 9px; border-radius: 13px; font-size: 12.5px; white-space: nowrap;
  border: 1px solid color-mix(in srgb, var(--env, ${K.faint}) 60%, transparent); background: color-mix(in srgb, var(--env, transparent) 12%, transparent); color: ${K.text}; }
.sh-env i { width: 8px; height: 8px; border-radius: 50%; flex: none; background: var(--env, ${K.faint}); }
.sh-env b { font-weight: 700; min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.sh-env span { font-weight: 600; color: ${K.dim}; } .sh-env span::before { content: '·'; margin-right: 7px; color: ${K.faint}; }
.sh-menu { display: none; background: transparent; border: 1px solid ${K.line2}; border-radius: 6px; color: ${K.text}; padding: 5px; cursor: pointer; }
.sh-title { margin-right: auto; min-width: 0; display: grid; line-height: 1.25; white-space: nowrap; overflow: hidden; }
.sh-title p { margin: 0; font-size: 11.5px; color: ${K.faint}; overflow: hidden; text-overflow: ellipsis; }
.sh-title p span + span::before { content: '/'; margin: 0 6px; color: ${K.line2}; }
.sh-title strong { font-size: 16px; font-weight: 700; letter-spacing: -0.01em; overflow: hidden; text-overflow: ellipsis; }
.sh-search { position: relative; flex: 0 1 300px; min-width: 150px; height: 32px; display: flex; align-items: center; gap: 7px; padding: 0 9px; background: ${K.bg};
  border: 1px solid ${K.line2}; border-radius: 8px; color: ${K.faint}; }
.sh-search:focus-within { border-color: ${K.green}; box-shadow: 0 0 0 1px ${K.green}; }
.sh-search svg { flex: none; }
.sh-search input { flex: 1; min-width: 0; height: 100%; font: inherit; font-size: 13px; color: ${K.text}; background: transparent; border: 0; outline: 0; padding: 0; }
.sh-search input::placeholder { color: ${K.faint}; }
.sh-search kbd { font: 500 11px 'IBM Plex Mono', monospace; color: ${K.faint}; border: 1px solid ${K.line2}; border-radius: 4px; padding: 0 5px; line-height: 16px; background: ${K.panel}; }
.sh-found { position: absolute; z-index: 60; top: calc(100% + 4px); left: 0; right: 0; min-width: 320px; max-height: 60vh; overflow-y: auto; background: ${K.panel};
  border: 1px solid ${K.line2}; border-radius: 8px; box-shadow: var(--shadow); padding: 4px; }
.sh-found p { margin: 0; padding: 8px 10px; color: ${K.dim}; }
.sh-found.many { min-width: 460px; }
.sh-found.many button { grid-template-columns: 62px minmax(0, auto) minmax(0, auto) minmax(0, 1fr); }
.sh-found u { text-decoration: none; display: inline-flex; align-items: center; gap: 6px; min-width: 0; font-size: 12px; color: ${K.dim}; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.sh-found u i { width: 7px; height: 7px; border-radius: 50%; flex: none; }
.sh-found p.sh-unsought { border-top: 1px solid ${K.line}; margin-top: 4px; font-size: 12px; }
.sh-found button { width: 100%; display: grid; grid-template-columns: 62px minmax(0, auto) minmax(0, 1fr); align-items: baseline; gap: 8px; font: inherit; font-size: 13px; color: ${K.text};
  background: transparent; border: 0; border-radius: 5px; padding: 6px 8px; text-align: left; cursor: pointer; }
.sh-found button.at { background: color-mix(in srgb, var(--green) 12%, transparent); }
.sh-found em { font-style: normal; font-size: 11px; font-weight: 600; letter-spacing: 0.04em; text-transform: uppercase; color: ${K.faint}; }
.sh-found b { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-found span { color: ${K.dim}; font-size: 12px; text-align: right; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-variant-numeric: tabular-nums; }
.sh-live { margin: 0; display: inline-flex; align-items: center; gap: 7px; height: 32px; padding: 0 11px; border: 1px solid ${K.line}; border-radius: 8px; font-size: 12px; color: ${K.dim}; white-space: nowrap; font-variant-numeric: tabular-nums; }
.sh-live i { width: 7px; height: 7px; border-radius: 50%; background: ${K.green}; box-shadow: 0 0 0 3px color-mix(in srgb, var(--green) 22%, transparent); }
.sh-live.bad { color: ${K.red}; } .sh-live.bad i { background: ${K.red}; box-shadow: none; }
.sh-icon { width: 32px; height: 32px; display: grid; place-items: center; flex: none; color: ${K.dim}; background: transparent; border: 1px solid ${K.line2}; border-radius: 8px; cursor: pointer; }
.sh-icon:hover { background: var(--panel2); color: ${K.text}; }
.sh-icon:focus-visible { outline: 2px solid ${K.green}; outline-offset: 1px; }
.sh-view { flex: 1; overflow: hidden; }
/* The bar above names the page: a page's own title is kept for screen
   readers, unless the page shows it on purpose. */
.sh-view h1:not(.shown) { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.sh-toast { position: fixed; bottom: 20px; right: 20px; background: ${K.panel}; border: 1px solid ${K.line2}; border-radius: 8px; padding: 9px 14px; font-size: 13px; color: ${K.text}; box-shadow: var(--shadow); z-index: 1000; animation: fadeIn 0.2s ease; }

@media (max-width: 1100px) { .sh-live { display: none; } }
@media (max-width: 900px) {
  .sh, .sh.sh-folded { grid-template-columns: 1fr; }
  .sh-side { position: fixed; inset: 0 auto 0 0; width: 250px; z-index: 50; transform: translateX(-100%); transition: transform .18s ease; }
  .sh-folded .sh-side { width: 60px; }
  .sh-open .sh-side { transform: none; box-shadow: 0 0 0 100vmax rgba(0,0,0,.6); }
  .sh-menu { display: inline-flex; }
  .sh-top { padding: 0 12px; gap: 8px; }
  .sh-title p, .sh-search kbd, .sh-env span { display: none; }
  .sh-env { max-width: 120px; }
  .sh-search { flex: 1 1 120px; min-width: 90px; }
  .sh-found, .sh-found.many { min-width: 0; left: auto; width: min(320px, 90vw); }
  .sh-found.many { width: min(460px, 94vw); }
}
@media (prefers-reduced-motion: reduce) { .sh-side, .sh-toast { transition: none; animation: none; } }
`

export default function App() {
  const [authed, setAuthed] = useState(!!getActiveCluster())
  const [expired, setExpired] = useState(false)
  useEffect(() => {
    const left = (e) => { setExpired(!!e.detail?.expired); setAuthed(false) }
    window.addEventListener('caiman:signed-out', left)
    return () => window.removeEventListener('caiman:signed-out', left)
  }, [])
  if (!authed) return <Login onLogin={() => { setExpired(false); setAuthed(true) }} notice={expired ? 'Your session ended. Sign in again.' : ''} />

  return (
    <AppProvider>
      <Layout />
    </AppProvider>
  )
}
