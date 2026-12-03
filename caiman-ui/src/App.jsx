import { useState } from 'react'
import { AppProvider, useApp } from './store.jsx'
import Dashboard from './views/Dashboard.jsx'
import VMs from './views/VMs.jsx'
import Topology from './views/Topology.jsx'
import Console from './views/Console.jsx'
import Snapshots from './views/Snapshots.jsx'
import DRS from './views/DRS.jsx'
import Billing from './views/Billing.jsx'
import Tenants from './views/Tenants.jsx'
import Alerts from './views/Alerts.jsx'
import APIKeys from './views/APIKeys.jsx'
import Backup from './views/Backup.jsx'
import GPU from './views/GPU.jsx'
import Storage from './views/Storage.jsx'
import Network from './views/Network.jsx'
import Logs from './views/Logs.jsx'
import Import from './views/Import.jsx'
import ClusterView from './views/ClusterView.jsx'
import ClusterSidebarList from './components/clusters/ClusterSidebarList.jsx'
import { getActiveCluster, decodeTokenInfo } from './components/clusters/ClusterStore.js'
import pkg from '../package.json'
import Login from './views/Login.jsx'

const NAV = [
  { id: 'dashboard', label: 'Overview', group: 'overview',  icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="2" y="2" width="7" height="7" rx="1"/><rect x="11" y="2" width="7" height="7" rx="1"/><rect x="2" y="11" width="7" height="7" rx="1"/><rect x="11" y="11" width="7" height="7" rx="1"/></svg> },
  { id: 'vms',       label: 'Virtual Machines', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="5" width="18" height="10" rx="2"/><path d="M5 5V4M15 5V4"/><path d="M5 10h2M9 10h2"/></svg> },
  { id: 'topo',      label: 'Topology', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="10" cy="4" r="2"/><circle cx="4" cy="16" r="2"/><circle cx="16" cy="16" r="2"/><path d="M10 6v4M10 10l-4.5 5M10 10l4.5 5"/></svg> },
  { id: 'console', sample: true,   label: 'Console', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="3" width="18" height="14" rx="2"/><path d="M6 8l3 2-3 2M12 12h3"/></svg> },
  { id: 'snapshots', sample: true, label: 'Snapshots', group: 'compute', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="10" cy="10" r="7"/><path d="M10 7v3l2 2"/><path d="M3.5 3.5l4 4M12.5 12.5l4 4"/></svg> },
  { id: 'storage', sample: true,   label: 'Storage', group: 'infra', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><ellipse cx="10" cy="6" rx="7" ry="2.5"/><path d="M3 6v8c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5V6"/><path d="M3 10c0 1.38 3.13 2.5 7 2.5s7-1.12 7-2.5"/></svg> },
  { id: 'network', sample: true,   label: 'Networking', group: 'infra', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="3" width="6" height="4" rx="1"/><rect x="1" y="13" width="6" height="4" rx="1"/><rect x="13" y="8" width="6" height="4" rx="1"/><path d="M7 5h4v10H7M11 10h2"/></svg> },
  { id: 'gpu', sample: true,       label: 'GPU Passthrough', group: 'infra', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="1" y="5" width="18" height="10" rx="2"/><path d="M5 9h2v2H5zM9 9h2v2H9zM13 9h2v2h-2z"/></svg> },
  { id: 'drs', sample: true,       label: 'DRS / Scheduler', group: 'policies', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="10" cy="10" r="7"/><path d="M10 6v4l3 1.5"/><path d="M7 3.5L10 6M13 3.5L10 6"/></svg> },
  { id: 'alerts', sample: true,    label: 'Alerts', group: 'policies', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M10 2L2 17h16L10 2z"/><path d="M10 8v4M10 14h0"/></svg> },
  { id: 'backup', sample: true,    label: 'Backup / DR', group: 'policies', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M10 2a8 8 0 100 16A8 8 0 0010 2z"/><path d="M10 6v4l-3 3"/><path d="M6 2.5A8 8 0 012.5 6"/></svg> },
  { id: 'billing', sample: true,   label: 'Billing', group: 'admin', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><rect x="2" y="4" width="16" height="12" rx="2"/><path d="M2 8h16M6 12h2M10 12h4"/></svg> },
  { id: 'tenants', sample: true,   label: 'Tenants / Roles', group: 'admin', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="7" cy="6" r="3"/><circle cx="14" cy="8" r="2.5"/><path d="M1 17c0-3.31 2.69-6 6-6s6 2.69 6 6"/><path d="M16 13c1.66 0 3 1.34 3 3"/></svg> },
  { id: 'apikeys', sample: true,   label: 'API Keys', group: 'admin', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><circle cx="7.5" cy="10" r="4.5"/><path d="M12 7.5l6 6M16 7.5l2 2"/></svg> },
  { id: 'import',    label: 'Import & Migrate', group: 'admin', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M10 2v12M6 10l4 4 4-4"/><path d="M3 16h14"/></svg> },
  { id: 'logs', sample: true,      label: 'Live Logs', group: 'admin', icon: <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" width="18" height="18"><path d="M4 5h12M4 9h8M4 13h6M4 17h10"/></svg> },
]

const GROUPS = {
  overview: null,
  compute:  'Compute',
  infra:    'Infrastructure',
  policies: 'Policies',
  admin:    'Administration',
}

const K = {
  bg: 'var(--bg)', side: 'var(--side)', panel: 'var(--panel)', line: 'var(--line)', line2: 'var(--line2)',
  text: 'var(--text)', dim: 'var(--dim)', faint: 'var(--faint)', green: 'var(--green)', amber: 'var(--amber)', red: 'var(--red)',
}

function currentTheme() { return document.documentElement.getAttribute('data-theme') === 'light' ? 'light' : 'night' }

const VIEWS = { cluster: ClusterView, import: Import, dashboard: Dashboard, vms: VMs, topo: Topology, console: Console, snapshots: Snapshots, storage: Storage, network: Network, gpu: GPU, drs: DRS, alerts: Alerts, backup: Backup, billing: Billing, tenants: Tenants, apikeys: APIKeys, logs: Logs }

function Layout() {
  const { view, setView, toast, vms, nodes, alerts, isLive, unreachable } = useApp()
  const [menuOpen, setMenuOpen] = useState(false)
  const [theme, setTheme] = useState(currentTheme)
  const switchTheme = () => {
    const next = theme === 'night' ? 'light' : 'night'
    document.documentElement.setAttribute('data-theme', next)
    try { localStorage.setItem('caiman_theme', next) } catch {}
    setTheme(next)
  }
  const ActiveView = VIEWS[view] || Dashboard
  const current = NAV.find(n => n.id === view)
  const running = vms.filter(v => v.status === 'RUNNING').length
  const cluster = getActiveCluster()
  const who = decodeTokenInfo(cluster?.token || '') || {}
  const admin = who.role === 'admin'

  const groups = {}
  NAV.forEach(item => { (groups[item.group] ||= []).push(item) })
  const go = (id) => { setView(id); setMenuOpen(false) }

  return (
    <div className={menuOpen ? 'sh sh-open' : 'sh'}>
      <style>{SHELL_CSS}</style>

      <aside className="sh-side">
        <div className="sh-brand">
          <svg viewBox="0 0 24 24" fill="none" width="30" height="30" aria-hidden="true">
            <ellipse cx="12" cy="12" rx="10" ry="7" stroke={K.green} strokeWidth="1.5"/>
            <circle cx="8" cy="10.5" r="2" fill={K.green}/>
            <circle cx="7.5" cy="10" r="0.8" fill={K.side}/>
            <path d="M12 19C12 19 19 17 21 12" stroke={K.green} strokeWidth="1.2" strokeLinecap="round"/>
            <path d="M3 12C5 16 8 18 12 18" stroke={K.green} strokeWidth="1.2" strokeLinecap="round"/>
          </svg>
          <div>
            <strong>Caimán OS</strong>
            <span>Havana</span>
          </div>
        </div>

        <nav className="sh-nav" aria-label="Sections">
          {Object.entries(groups).map(([group, items]) => (
            <div key={group}>
              {group === 'compute' && (
                <div className="sh-clusters">
                  <h4>Nodes you are signed in to</h4>
                  <ClusterSidebarList onSelect={() => go('cluster')} />
                </div>
              )}
              {GROUPS[group] && <h4>{GROUPS[group]}</h4>}
              {items.map(item => (
                <button key={item.id} onClick={() => go(item.id)}
                  className={'sh-item' + (view === item.id ? ' on' : '') + (item.sample ? ' sample' : '')}
                  aria-current={view === item.id ? 'page' : undefined}>
                  {item.icon}
                  <span>{item.label}</span>
                  {item.sample && <em>planned</em>}
                </button>
              ))}
            </div>
          ))}
        </nav>

        <div className="sh-foot">
          <p className={unreachable ? 'bad' : ''}>
            <i />{unreachable ? 'Node not answering' : nodes.length ? `${nodes[0].name}${nodes.length > 1 ? ` +${nodes.length - 1}` : ''}` : 'Connecting'}
          </p>
          <small>{running} of {vms.length} VMs running</small>
          <small>Console {pkg.version}</small>
        </div>
      </aside>

      <main className="sh-main">
        <div className="sh-top">
          <button className="sh-menu" onClick={() => setMenuOpen(o => !o)} aria-label="Sections" aria-expanded={menuOpen}>
            <svg viewBox="0 0 20 20" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="1.6"><path d="M3 5h14M3 10h14M3 15h14"/></svg>
          </button>
          <div className="sh-title">
            <strong>Havana</strong>
            <span>Infrastructure Command Center</span>
          </div>
          <span className="sh-where">{current?.label || 'Overview'}</span>
          <button className="sh-theme" onClick={switchTheme} aria-label={theme === 'night' ? 'Switch to the light theme' : 'Switch to the night theme'}>
            {theme === 'night' ? (
              <svg viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round"><circle cx="10" cy="10" r="3.5"/><path d="M10 2v2M10 16v2M2 10h2M16 10h2M4.3 4.3l1.4 1.4M14.3 14.3l1.4 1.4M4.3 15.7l1.4-1.4M14.3 5.7l1.4-1.4"/></svg>
            ) : (
              <svg viewBox="0 0 20 20" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round"><path d="M16.5 12.2A7 7 0 0 1 7.8 3.5a7 7 0 1 0 8.7 8.7z"/></svg>
            )}
            <span>{theme === 'night' ? 'Light' : 'Night'}</span>
          </button>
          <div className="sh-user">
            <b>{who.name || 'signed in'}</b>
            <span>{admin ? 'Administrator' : 'Read-only'}{cluster?.name ? `, ${cluster.name}` : ''}</span>
          </div>
        </div>

        {current?.sample && (
          <p className="sh-sample" role="note">
            <b>Sample data.</b> {current.label} is planned and not built yet. Nothing on this page comes from the node, and its buttons change nothing.
          </p>
        )}

        <div className="sh-view">
          <ActiveView />
        </div>
      </main>

      {toast && <div className="sh-toast" role="status">{toast.msg}</div>}
    </div>
  )
}

const SHELL_CSS = `
@keyframes pulse { 0%,100%{opacity:1} 50%{opacity:0.2} }
@keyframes fadeIn { from{opacity:0;transform:translateY(4px)} to{opacity:1;transform:translateY(0)} }
.sh { display: grid; grid-template-columns: 236px minmax(0, 1fr); height: 100vh; background: ${K.bg}; color: ${K.text};
  font-family: 'IBM Plex Sans', system-ui, sans-serif; }
.sh-side { background: ${K.side}; border-right: 1px solid ${K.line}; display: flex; flex-direction: column; overflow: hidden; }
.sh-brand { display: flex; align-items: center; gap: 12px; padding: 18px 18px 16px; border-bottom: 1px solid ${K.line}; }
.sh-brand strong { display: block; font-family: 'Syne', sans-serif; font-weight: 800; font-size: 20px; line-height: 1.1; }
.sh-brand span { display: block; font-family: 'Syne', sans-serif; font-weight: 700; font-size: 14px; color: ${K.green}; letter-spacing: 0.22em; text-transform: uppercase; margin-top: 2px; }
.sh-nav { flex: 1; overflow-y: auto; padding: 10px 10px 16px; }
.sh-nav h4 { font-size: 13px; font-weight: 600; color: ${K.dim}; margin: 0; padding: 14px 10px 6px; }
.sh-nav .sh-item { width: 100%; display: flex; align-items: center; gap: 11px; padding: 8px 10px; margin: 1px 0; background: transparent; border: 1px solid transparent;
  border-radius: 8px; color: ${K.text}; font: inherit; font-size: 15px; font-weight: 500; text-align: left; cursor: pointer; }
.sh-nav .sh-item svg { flex: none; }
.sh-nav .sh-item span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sh-nav .sh-item:hover { color: ${K.text}; background: ${K.panel}; }
.sh-nav .sh-item.on { color: ${K.text}; font-weight: 600; background: color-mix(in srgb, ${K.green} 14%, transparent); border-color: ${K.green}; }
.sh-nav .sh-item.on svg { color: ${K.green}; }
.sh-nav .sh-item:focus-visible, .sh-menu:focus-visible { outline: 2px solid ${K.green}; outline-offset: 1px; }
.sh-nav .sh-item.sample { color: ${K.faint}; font-weight: 400; }
.sh-nav .sh-item.sample.on { color: ${K.dim}; background: ${K.panel}; border-color: ${K.line}; }
.sh-nav .sh-item.sample.on svg { color: ${K.amber}; }
.sh-nav em { font-style: normal; font-size: 12px; color: ${K.amber}; }
.sh-clusters { border-top: 1px solid ${K.line}; border-bottom: 1px solid ${K.line}; margin: 8px -10px 0; padding: 0 10px 6px; }
.sh-foot { padding: 14px 18px; border-top: 1px solid ${K.line}; }
.sh-foot p { margin: 0 0 4px; font-size: 15px; font-weight: 600; display: flex; align-items: center; gap: 8px; }
.sh-foot p i { width: 8px; height: 8px; border-radius: 50%; background: ${K.green}; flex: none; }
.sh-foot p.bad { color: ${K.red}; } .sh-foot p.bad i { background: ${K.red}; }
.sh-foot small { display: block; font-size: 13px; color: ${K.dim}; font-variant-numeric: tabular-nums; }

.sh-main { display: flex; flex-direction: column; overflow: hidden; min-width: 0; }
.sh-top { height: 60px; flex: none; display: flex; align-items: center; gap: 16px; padding: 0 24px; border-bottom: 1px solid ${K.line}; background: ${K.side}; }
.sh-menu { display: none; background: transparent; border: 1px solid ${K.line2}; border-radius: 8px; color: ${K.text}; padding: 6px; cursor: pointer; }
.sh-title { display: flex; align-items: baseline; gap: 10px; min-width: 0; }
.sh-title strong { font-family: 'Syne', sans-serif; font-weight: 800; font-size: 22px; }
.sh-title span { font-size: 15px; color: ${K.dim}; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.sh-where { margin-left: auto; font-size: 14.5px; color: ${K.dim}; }
.sh-theme { display: inline-flex; align-items: center; gap: 7px; font: inherit; font-size: 14px; font-weight: 500; color: ${K.text}; background: transparent;
  border: 1px solid ${K.line2}; border-radius: 8px; padding: 6px 12px; cursor: pointer; }
.sh-theme:hover { border-color: ${K.green}; }
.sh-theme:focus-visible { outline: 2px solid ${K.green}; outline-offset: 1px; }
.sh-user { text-align: right; line-height: 1.25; padding-left: 16px; border-left: 1px solid ${K.line}; }
.sh-user b { display: block; font-weight: 600; font-size: 15px; }
.sh-user span { font-size: 13px; color: ${K.dim}; }
.sh-sample { margin: 0; padding: 10px 24px; font-size: 14.5px; color: ${K.text}; background: color-mix(in srgb, ${K.amber} 14%, transparent); border-bottom: 1px solid color-mix(in srgb, ${K.amber} 45%, transparent); }
.sh-sample b { color: ${K.amber}; font-weight: 700; }
.sh-view { flex: 1; overflow: hidden; }
.sh-toast { position: fixed; bottom: 20px; right: 20px; background: ${K.panel}; border: 1px solid ${K.line2}; border-radius: 8px; padding: 10px 16px; font-size: 14.5px; color: ${K.text}; box-shadow: var(--shadow); z-index: 1000; animation: fadeIn 0.2s ease; }

@media (max-width: 900px) {
  .sh { grid-template-columns: 1fr; }
  .sh-side { position: fixed; inset: 0 auto 0 0; width: 260px; z-index: 50; transform: translateX(-100%); transition: transform .18s ease; }
  .sh-open .sh-side { transform: none; box-shadow: 0 0 0 100vmax rgba(0,0,0,.6); }
  .sh-menu { display: inline-flex; }
  .sh-top { padding: 0 16px; gap: 12px; }
  .sh-title span, .sh-where, .sh-theme span { display: none; }
  .sh-title { margin-right: auto; }
  .sh-theme { padding: 6px; }
  .sh-sample { padding: 9px 16px; }
}
@media (prefers-reduced-motion: reduce) { .sh-side, .sh-toast { transition: none; animation: none; } }
`

export default function App() {
  const [authed, setAuthed] = useState(!!getActiveCluster())
  if (!authed) return <Login onLogin={() => setAuthed(true)} />

  return (
    <AppProvider>
      <Layout />
    </AppProvider>
  )
}
