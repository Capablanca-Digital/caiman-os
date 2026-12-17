import { useState, useEffect } from 'react'
import { AppProvider, useApp } from './store.jsx'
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
import { AllOverview, AllVms, AllNodes, AllActivity, PickOne } from './views/AllClusters.jsx'
import Planned, { PLANNED } from './views/Planned.jsx'
import ClusterPanel from './components/clusters/ClusterPanel.jsx'
import { getActiveCluster, decodeTokenInfo, signOut, mayOperate, ROLE_WORD } from './components/clusters/ClusterStore.js'
import pkg from '../package.json'
import Login from './views/Login.jsx'

const NAV = [
  { id: 'dashboard', label: 'Overview', group: 'overview',  icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="2" y="2" width="7" height="7" rx="1"/><rect x="11" y="2" width="7" height="7" rx="1"/><rect x="2" y="11" width="7" height="7" rx="1"/><rect x="11" y="11" width="7" height="7" rx="1"/></svg> },
  { id: 'vms',       label: 'Virtual machines', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="5" width="18" height="10" rx="2"/><path d="M5 5V4M15 5V4"/><path d="M5 10h2M9 10h2"/></svg> },
  { id: 'nodes',     label: 'Nodes', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="3" y="2.5" width="14" height="4.5" rx="1"/><rect x="3" y="8" width="14" height="4.5" rx="1"/><rect x="3" y="13.5" width="14" height="4.5" rx="1"/><path d="M6 4.75h.01M6 10.25h.01M6 15.75h.01"/></svg> },
  { id: 'networks',  label: 'Networks', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="7.5" y="2" width="5" height="4" rx="1"/><rect x="2" y="14" width="5" height="4" rx="1"/><rect x="13" y="14" width="5" height="4" rx="1"/><path d="M10 6v4M4.5 14v-4h11v4"/></svg> },
  { id: 'storage',   label: 'Storage', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><ellipse cx="10" cy="6" rx="7" ry="2.5"/><path d="M3 6v8c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5V6"/><path d="M3 10c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5"/></svg> },
  { id: 'drs',       label: 'DRS', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="10" cy="10" r="7"/><path d="M10 6v4l3 1.5"/><path d="M7 3.5L10 6M13 3.5L10 6"/></svg> },
  { id: 'activity',  label: 'Activity', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M4 5h12M4 10h12M4 15h8"/><circle cx="2" cy="5" r=".6"/><circle cx="2" cy="10" r=".6"/><circle cx="2" cy="15" r=".6"/></svg> },
  { id: 'topo',      label: 'Topology', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="10" cy="4" r="2"/><circle cx="4" cy="16" r="2"/><circle cx="16" cy="16" r="2"/><path d="M10 6v4M10 10l-4.5 5M10 10l4.5 5"/></svg> },
  { id: 'import',    label: 'Import', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M10 2v12M6 10l4 4 4-4"/><path d="M3 16h14"/></svg> },
  { id: 'users',     label: 'Users and roles', group: 'access', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="7" cy="6" r="3"/><circle cx="14" cy="8" r="2.5"/><path d="M1 17c0-3.31 2.69-6 6-6s6 2.69 6 6"/><path d="M16 13c1.66 0 3 1.34 3 3"/></svg> },
  { id: 'snapshots', planned: true, label: 'Snapshots', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="10" cy="10" r="7"/><path d="M10 7v3l2 2"/><path d="M3.5 3.5l4 4M12.5 12.5l4 4"/></svg> },
  { id: 'network', planned: true,   label: 'Networking', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="3" width="6" height="4" rx="1"/><rect x="1" y="13" width="6" height="4" rx="1"/><rect x="13" y="8" width="6" height="4" rx="1"/><path d="M7 5h4v10H7M11 10h2"/></svg> },
  { id: 'gpu', planned: true,       label: 'GPU passthrough', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="5" width="18" height="10" rx="2"/><path d="M5 9h2v2H5zM9 9h2v2H9zM13 9h2v2h-2z"/></svg> },
  { id: 'alerts', planned: true,    label: 'Alerts', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M10 2L2 17h16L10 2z"/><path d="M10 8v4M10 14h0"/></svg> },
  { id: 'backup', planned: true,    label: 'Backup', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M10 2a8 8 0 100 16A8 8 0 0010 2z"/><path d="M10 6v4l-3 3"/><path d="M6 2.5A8 8 0 012.5 6"/></svg> },
  { id: 'apikeys', planned: true,   label: 'API keys', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="7.5" cy="10" r="4.5"/><path d="M12 7.5l6 6M16 7.5l2 2"/></svg> },
  { id: 'logs', planned: true,      label: 'Logs and audit', group: 'planned', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M4 5h12M4 9h8M4 13h6M4 17h10"/></svg> },
]

const GROUPS = {
  overview: null,
  compute:  'Compute',
  access:   'Access',
  planned:  'Planned',
}

const K = {
  bg: 'var(--bg)', side: 'var(--side)', panel: 'var(--panel)', line: 'var(--line)', line2: 'var(--line2)',
  text: 'var(--text)', dim: 'var(--dim)', faint: 'var(--faint)', green: 'var(--green)', amber: 'var(--amber)', red: 'var(--red)',
}

function currentTheme() { return document.documentElement.getAttribute('data-theme') === 'light' ? 'light' : 'night' }

// With every cluster on screen at once: what can be shown together is,
// and what is set up cluster by cluster asks which.
const EVERYWHERE = { dashboard: AllOverview, vms: AllVms, nodes: AllNodes, activity: AllActivity }
const VIEWS = { import: Import, dashboard: Dashboard, vms: VMs, nodes: Nodes, activity: Activity, networks: Networks, storage: Storage, drs: Balance, topo: Topology, users: Users }

function Layout() {
  const { view, setView, toast, vms, nodes, alerts, isLive, unreachable, scope, everywhere } = useApp()
  const [menuOpen, setMenuOpen] = useState(false)
  const [theme, setTheme] = useState(currentTheme)
  const switchTheme = () => {
    const next = theme === 'night' ? 'light' : 'night'
    document.documentElement.setAttribute('data-theme', next)
    try { localStorage.setItem('caiman_theme', next) } catch {}
    setTheme(next)
  }
  const current = NAV.find(n => n.id === view)
  const wide = scope === 'all'
  const ActiveView = wide
    ? (EVERYWHERE[view] || (PLANNED[view] ? () => <Planned id={view} /> : () => <PickOne title={current?.label || 'Overview'} view={view} />))
    : (VIEWS[view] || (PLANNED[view] ? () => <Planned id={view} /> : Dashboard))
  const running = vms.filter(v => v.status === 'RUNNING').length
  const cluster = getActiveCluster()
  const who = decodeTokenInfo(cluster?.token || '') || {}

  const groups = {}
  // What waits to be imported is not shown to someone who only looks.
  NAV.filter(item => item.id !== 'import' || mayOperate(cluster)).forEach(item => { (groups[item.group] ||= []).push(item) })
  const go = (id) => { setView(id); setMenuOpen(false) }

  return (
    <div className={menuOpen ? 'sh sh-open' : 'sh'}>
      <style>{SHELL_CSS}</style>

      <aside className="sh-side">
        <div className="sh-brand">
          <i aria-hidden="true"><svg viewBox="0 0 32 24" width="22" height="16"><path d="M1 16c2.6 0 3.9-2.9 6-5.4 2-2.400 5.900-2.900 8.300-.8 1.400 1.200 2.300 2.300 4.600 2.500l5 .3c1.100 0 1.600-1.400 3-1.400 1.500 0 2.300 1.100 2.900 2.200.6 1.100 1.200 2.600 1.200 2.600z" fill="currentColor"/></svg></i>
          <strong>Caimanos</strong>
          <span>Havana</span>
        </div>

        <nav className="sh-nav" aria-label="Sections">
          {Object.entries(groups).map(([group, items]) => (
            <div key={group}>
              {group === 'compute' && (
                <div className="sh-clusters">
                  <h4>Clusters</h4>
                  <ClusterPanel onChoose={() => setMenuOpen(false)} />
                </div>
              )}
              {GROUPS[group] && <h4>{GROUPS[group]}</h4>}
              {items.map(item => (
                <button key={item.id} onClick={() => go(item.id)}
                  className={'sh-item' + (view === item.id ? ' on' : '') + (item.planned ? ' sample' : '')}
                  aria-current={view === item.id ? 'page' : undefined}>
                  {item.icon}
                  <span>{item.label}</span>
                  
                </button>
              ))}
            </div>
          ))}
        </nav>

        <div className="sh-foot">
          <p className={unreachable ? 'bad' : ''}>
            <i />{wide ? `${everywhere.length} clusters` : unreachable ? 'Reconnecting' : nodes.length ? `${cluster?.name || nodes[0].name}, ${nodes.length} ${nodes.length === 1 ? 'node' : 'nodes'}` : 'Connecting'}
          </p>
          <small>{wide ? `${everywhere.reduce((a, e) => a + e.vms.filter(v => v.status === 'RUNNING').length, 0)} of ${everywhere.reduce((a, e) => a + e.vms.length, 0)} VMs running` : `${running} of ${vms.length} VMs running`}</small>
          <small>Console {pkg.version}</small>
        </div>
      </aside>

      <main className="sh-main">
        <div className="sh-top">
          <button className="sh-menu" onClick={() => setMenuOpen(o => !o)} aria-label="Sections" aria-expanded={menuOpen}>
            <svg viewBox="0 0 20 20" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="1.6"><path d="M3 5h14M3 10h14M3 15h14"/></svg>
          </button>
          <div className="sh-title">
            <span>{wide ? 'All clusters' : cluster?.name}{GROUPS[current?.group] ? ` / ${GROUPS[current.group]}` : ''}</span>
            <strong>{current?.label || 'Overview'}</strong>
          </div>
          <button className="sh-theme" onClick={switchTheme} aria-label={theme === 'night' ? 'Switch to the light theme' : 'Switch to the night theme'}>
            {theme === 'night' ? (
              <svg viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round"><circle cx="10" cy="10" r="3.5"/><path d="M10 2v2M10 16v2M2 10h2M16 10h2M4.3 4.3l1.4 1.4M14.3 14.3l1.4 1.4M4.3 15.7l1.4-1.4M14.3 5.7l1.4-1.4"/></svg>
            ) : (
              <svg viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round"><path d="M16.5 12.2A7 7 0 0 1 7.8 3.5a7 7 0 1 0 8.7 8.7z"/></svg>
            )}
            <span>{theme === 'night' ? 'Light' : 'Night'}</span>
          </button>
          <button className="sh-user" onClick={() => go('users')} title="Your account">
            <b>{who.name || 'signed in'}</b>
            <span>{ROLE_WORD[who.role] || ROLE_WORD.viewer}</span>
          </button>
          <button className="sh-theme sh-out" onClick={() => signOut()} aria-label="Sign out">
            <svg viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="M8 3H5a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h3M12.5 6.5L16 10l-3.5 3.5M16 10H8"/></svg>
            <span>Sign out</span>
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
.sh { display: grid; grid-template-columns: 240px minmax(0, 1fr); height: 100vh; background: ${K.bg}; color: ${K.text};
  font-family: Inter, system-ui, sans-serif; }

/* The side is dark in both themes; the colour is kept for what is chosen. */
.sh-side { background: var(--nav); color: var(--nav-text); border-right: 1px solid var(--nav-line); display: flex; flex-direction: column; overflow: hidden; }
.sh-brand { display: flex; align-items: center; gap: 10px; height: 60px; flex: none; padding: 0 20px; }
.sh-brand i { width: 30px; height: 30px; border-radius: 8px; background: var(--nav-on); color: #fff; display: grid; place-items: center; flex: none; }
.sh-brand strong { font-weight: 700; font-size: 16px; letter-spacing: -0.01em; color: #fff; }
.sh-brand span { font-weight: 600; font-size: 11px; color: var(--nav-dim); letter-spacing: 0.16em; text-transform: uppercase; }
.sh-nav { flex: 1; overflow-y: auto; padding: 4px 10px 16px; scrollbar-color: rgba(255,255,255,.18) transparent; }
.sh-nav::-webkit-scrollbar-track { background: transparent; }
.sh-nav::-webkit-scrollbar-thumb { background: rgba(255,255,255,.18); }
.sh-nav h4 { font-size: 11px; font-weight: 600; letter-spacing: 0.12em; text-transform: uppercase; color: var(--nav-dim); margin: 0; padding: 18px 12px 6px; }
.sh-nav .sh-item { width: 100%; display: flex; align-items: center; gap: 11px; height: 36px; padding: 0 12px; margin: 2px 0; background: transparent; border: 0;
  border-radius: 8px; color: var(--nav-text); font: inherit; font-size: 14px; font-weight: 500; text-align: left; cursor: pointer; }
.sh-nav .sh-item svg { flex: none; width: 17px; height: 17px; color: var(--nav-dim); }
.sh-nav .sh-item span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-nav .sh-item:hover { color: #fff; background: rgba(255,255,255,.07); }
.sh-nav .sh-item.on { color: var(--nav-on-text); font-weight: 600; background: var(--nav-on); }
.sh-nav .sh-item.on svg { color: var(--nav-on-text); }
.sh-nav .sh-item:focus-visible, .sh-menu:focus-visible { outline: 2px solid ${K.green}; outline-offset: 1px; }
.sh-nav .sh-item:focus-visible { outline-color: #fff; }
.sh-nav .sh-item.sample { height: 30px; font-size: 13px; font-weight: 400; color: var(--nav-dim); }
.sh-nav .sh-item.sample svg { display: none; }
.sh-nav .sh-item.sample.on { color: #fff; background: rgba(255,255,255,.10); }
.sh-clusters { margin: 0; padding: 0; }
.sh-side .cp-row { color: var(--nav-text); font-size: 14px; }
.sh-side .cp-row.on { background: rgba(255,255,255,.08); border-color: rgba(255,255,255,.16); color: #fff; font-weight: 600; }
.sh-side .cp-row em { color: var(--nav-dim); font-weight: 400; font-size: 12px; }
.sh-side .cp-row i { background: var(--nav-dim); }
.sh-side .cp-row i.good { background: #3ccb7f; } .sh-side .cp-row i.bad { background: #ff8a8e; } .sh-side .cp-row i.wait { background: #f2b046; }
.sh-side .cp-forget { color: var(--nav-dim); } .sh-side .cp-forget:hover { color: #ff8a8e; }
.sh-side .cp-add { color: var(--nav-dim); font-size: 13px; }
.sh-side .cp-add:hover, .sh-side .cp-pick:hover, .sh-side button.cp-row:hover { color: #fff; }
.sh-side .cp button:focus-visible { outline-color: #fff; }
.sh-foot { padding: 12px 22px 14px; border-top: 1px solid var(--nav-line); }
.sh-foot p { margin: 0 0 3px; font-size: 13px; font-weight: 600; color: #fff; display: flex; align-items: center; gap: 8px; }
.sh-foot p i { width: 8px; height: 8px; border-radius: 50%; background: #3ccb7f; flex: none; }
.sh-foot p.bad { color: #ff8a8e; } .sh-foot p.bad i { background: #ff8a8e; }
.sh-foot small { display: block; font-size: 12px; line-height: 1.6; color: var(--nav-dim); font-variant-numeric: tabular-nums; }

.sh-main { display: flex; flex-direction: column; overflow: hidden; min-width: 0; }
.sh-top { height: 60px; flex: none; display: flex; align-items: center; gap: 12px; padding: 0 28px; border-bottom: 1px solid ${K.line}; background: ${K.panel}; }
.sh-menu { display: none; background: transparent; border: 1px solid ${K.line2}; border-radius: 8px; color: ${K.text}; padding: 6px; cursor: pointer; }
.sh-title { margin-right: auto; min-width: 0; line-height: 1.25; }
.sh-title span { display: block; font-size: 12px; color: ${K.faint}; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.sh-title strong { display: block; font-weight: 700; font-size: 19px; letter-spacing: -0.01em; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.sh-theme { display: inline-flex; align-items: center; gap: 7px; height: 34px; font: inherit; font-size: 13px; font-weight: 500; color: ${K.text}; background: ${K.panel};
  border: 1px solid ${K.line2}; border-radius: 8px; padding: 0 12px; cursor: pointer; white-space: nowrap; flex: none; }
.sh-theme svg { width: 16px; height: 16px; color: ${K.dim}; }
.sh-theme:hover { background: var(--panel2); }
.sh-theme:focus-visible { outline: 2px solid ${K.green}; outline-offset: 1px; }
.sh-user { font: inherit; color: inherit; background: none; cursor: pointer; display: inline-flex; align-items: center; gap: 6px; height: 34px; padding: 0 12px; border: 1px solid ${K.line}; border-radius: 17px; font-size: 13px; min-width: 0; white-space: nowrap; }
.sh-user b { font-weight: 600; }
.sh-user span { color: ${K.faint}; overflow: hidden; text-overflow: ellipsis; }
.sh-user span::before { content: '· '; }
.sh-view { flex: 1; overflow: hidden; }
/* The bar above names the page, so the page's own title is kept for screen readers only. */
.sh-view h1 { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.sh-toast { position: fixed; bottom: 20px; right: 20px; background: ${K.panel}; border: 1px solid ${K.line2}; border-radius: 10px; padding: 10px 16px; font-size: 13.5px; color: ${K.text}; box-shadow: var(--shadow); z-index: 1000; animation: fadeIn 0.2s ease; }

@media (max-width: 900px) {
  .sh { grid-template-columns: 1fr; }
  .sh-side { position: fixed; inset: 0 auto 0 0; width: 260px; z-index: 50; transform: translateX(-100%); transition: transform .18s ease; }
  .sh-open .sh-side { transform: none; box-shadow: 0 0 0 100vmax rgba(0,0,0,.6); }
  .sh-menu { display: inline-flex; }
  .sh-top { padding: 0 16px; gap: 10px; }
  .sh-title span, .sh-theme span, .sh-user span { display: none; }
  .sh-theme { padding: 0 9px; }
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
