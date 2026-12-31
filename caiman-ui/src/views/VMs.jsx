import { useState, useEffect, useRef } from 'react'
import { useEvents, EventList, EVENT_CSS } from './Activity.jsx'
import { takeJump } from '../components/jump.js'
import { useApp, normalizeVm, clusterFetch } from '../store.jsx'
import { getActiveCluster, decodeTokenInfo, mayOperate, whereWords, isLinked, loadClusters, fetchFrom, roleOf, labelOf } from '../components/clusters/ClusterStore.js'
import VmDisks from './VmDisks.jsx'
import VmNics from './VmNics.jsx'
import VmScreen, { SCREEN_CSS } from './VmScreen.jsx'
import VmSnapshots from './VmSnapshots.jsx'
import VmGroups from './VmGroups.jsx'
import { draw, ICON, Trend, Bar, Card, Copy, EDS_CSS, fmtDate } from '../components/eds.jsx'
import UsageChart, { RangePicker, useUsage, USAGE_CSS } from '../components/UsageChart.jsx'
import { AlertMark, useAlertRules, marksFor } from './Alerts.jsx'

// The API decides what a token may do; this only keeps the page from
// offering actions it knows will be refused.
// Machines are run by operators and administrators: here `admin` means
// either of them.
function isAdmin() {
  return mayOperate()
}

async function apiCall(method, path, body) {
  const cluster = getActiveCluster()
  if (!cluster) throw new Error('Not signed in to a node')
  const res = await fetch(`${cluster.url}${path}`, {
    method,
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${cluster.token}` },
    body: body ? JSON.stringify(body) : undefined,
  })
  if (!res.ok) {
    const e = await res.json().catch(() => ({}))
    throw new Error(e.error || `The node answered ${res.status}`)
  }
  if (res.status === 204) return null
  return res.json()
}

const STATE = {
  RUNNING: { label: 'Running', color: 'var(--green)' },
  BOOTING: { label: 'Starting', color: 'var(--amber)' },
  STOPPED: { label: 'Stopped', color: 'var(--dim)' },
  ERROR:   { label: 'Error', color: 'var(--red)' },
  // In a cluster: the node that runs it does not answer, so nobody knows.
  UNKNOWN: { label: 'Unknown', color: 'var(--amber)' },
  // Its node was lost; another node is bringing it back.
  RECOVERING: { label: 'Recovering', color: 'var(--amber)' },
}
const isOn = (vm) => vm.status === 'RUNNING' || vm.status === 'BOOTING'
// Held in memory where it was, and written to disk to go on later.
const isPaused = (vm) => isOn(vm) && vm.powerState === 'Paused'
const isSuspended = (vm) => vm.status === 'STOPPED' && vm.powerState === 'Suspended'
const stateOf = (vm) =>
  isPaused(vm) ? { label: 'Paused', color: 'var(--amber)' }
  : isSuspended(vm) ? { label: 'Suspended', color: 'var(--amber)' }
  : STATE[vm.status] || { label: vm.status || 'Unknown', color: 'var(--dim)' }
const isUnknown = (vm) => vm.status === 'UNKNOWN'
const isRecovering = (vm) => vm.status === 'RECOVERING'
const hostOf = (addr) => String(addr || '').replace(/^https?:\/\//, '').replace(/:\d+$/, '')

const fmtMem = (mib) => !mib ? '—' : mib >= 1024 ? `${(mib / 1024).toFixed(mib % 1024 ? 1 : 0)} GiB` : `${mib} MiB`
// A move as the API makes it when nothing else is asked.
const HOW = { way: 'live', downtimeMs: '', allowStop: false, noCompress: false, verify: false }
const bootOf = (vm) => vm.firmware ? 'Own disk (UEFI)' : 'Caimanos kernel'

// What is sent with a move of a running machine: only what was changed.
function howToMove(how) {
  const sent = {}
  if (how.way === 'stop') sent.withStop = true
  else {
    if (Number(how.downtimeMs) > 0) sent.downtimeMs = Math.round(Number(how.downtimeMs))
    if (how.allowStop) sent.allowStop = true
  }
  if (how.noCompress) sent.noCompress = true
  if (how.verify) sent.verify = true
  return sent
}

// What the Edit form changes in a machine: only what is not as it was.
function edited(vm, form) {
  const sent = {}
  if (form.name.trim() && form.name.trim() !== vm.name) sent.name = form.name.trim()
  if (Number(form.cpus) !== vm.cpus) sent.cpus = Number(form.cpus)
  const memMib = Math.round(Number(form.memGib) * 1024)
  if (memMib !== vm.mem) sent.memMib = memMib
  if (vm.firmware) {
    if (form.netModel !== (vm.netModel || 'virtio')) sent.netModel = form.netModel
    if (form.diskBus !== (vm.diskBus || 'virtio')) sent.diskBus = form.diskBus
  }
  Object.assign(sent, rewired(vm, form))
  return sent
}

// The address a machine was given, or none: one that asks the site's DHCP.
const addressOf = (vm) => (vm.ip && vm.ip !== '\u2014' ? vm.ip : '')

// A network as a choice in a list: its name and what sets it apart.
const netChoice = (n) => `${n.name}${n.internal ? (n.internal.wayOut ? ' (internal)' : ' (internal, no way out)') : n.vlan ? ` (VLAN ${n.vlan})` : ''}`

// Another network or another address, if the form asks for one. On
// another network an empty address is that network's own choice; on the
// internal network an empty address keeps the one it has.
function rewired(vm, form) {
  const sent = {}
  const [net, ip] = [form.network || '', (form.ip || '').trim()]
  if (net !== (vm.network || '')) {
    sent.network = net || 'default'
    if (ip && ip !== addressOf(vm)) sent.ip = ip
  } else if (ip !== addressOf(vm) && (ip || net)) {
    sent.ip = ip || 'auto'
  }
  return sent
}

// How it is, as a badge: a dot and a word in its colour, a hollow square
// for what is stopped.
function State({ vm }) {
  const s = stateOf(vm)
  const off = vm.status === 'STOPPED' && !isSuspended(vm)
  return <span className={off ? 'vm-state off' : 'vm-state'} style={{ '--c': s.color }}>{s.label}</span>
}

// ── New VM ────────────────────────────────────────────────────────────────
const SIZES = [
  ['Small', 1, 1024],
  ['Medium', 2, 2048],
  ['Large', 4, 4096],
]

function NewVm({ onClose, onCreated, members }) {
  const [form, setForm] = useState({
    node: '', name: '', cpus: 2, mem: 2048, boot: 'firmware', image: 'debian-12.img',
    kernel: '/var/lib/caiman/kernels/vmlinuz', disk_bus: 'virtio', net_model: 'virtio',
    net_mode: 'nat', ssh_key: '', password: '', network: '', ip: '', storage: '',
  })
  const [networks, setNetworks] = useState([])
  const [stores, setStores] = useState([])
  useEffect(() => { clusterFetch('/api/networks').then(d => setNetworks(d?.networks || [])) }, [])
  // Where its disk can be kept: the stores the cluster has, or the node.
  useEffect(() => { clusterFetch('/api/stores').then(d => setStores(d?.stores || [])) }, [])
  const onStore = stores.find(s => s.name === form.storage)
  const chosen = networks.find(n => n.name === form.network)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const set = (k) => (e) => setForm(f => ({ ...f, [k]: e.target.value }))

  useEffect(() => {
    const onKey = (e) => { if (e.key === 'Escape' && !busy) onClose() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [busy])

  const create = async (e) => {
    e.preventDefault()
    if (!form.name.trim()) { setError('Give the virtual machine a name.'); return }
    setBusy(true); setError('')
    try {
      const body = { name: form.name.trim(), cpus: Number(form.cpus), memMib: Number(form.mem), netMode: form.net_mode }
      if (form.node) body.node = form.node
      if (form.network) { body.network = form.network; if (form.ip.trim()) body.ip = form.ip.trim() }
      if (form.boot === 'firmware') {
        // The VM boots from its own disk: no kernel of ours, and its name,
        // address and credentials reach it through cloud-init.
        Object.assign(body, { firmware: 'default', baseImage: form.image.trim(), diskBus: form.disk_bus, netModel: form.net_model })
        if (form.password) body.rootPassword = form.password
        if (form.ssh_key.trim()) body.sshKeys = [form.ssh_key.trim()]
        if (form.storage) body.storage = form.storage
      } else {
        body.kernel = form.kernel
      }
      const vm = await apiCall('POST', '/api/vms', body)
      onCreated(vm)
      onClose()
    } catch (err) {
      setError(err.message)
      setBusy(false)
    }
  }

  const Choice = ({ field, options }) => (
    <div className="vm-seg" role="radiogroup">
      {options.map(([value, label]) => (
        <button type="button" key={value} role="radio" aria-checked={form[field] === value}
          className={form[field] === value ? 'on' : ''} onClick={() => setForm(f => ({ ...f, [field]: value }))}>{label}</button>
      ))}
    </div>
  )

  return (
    <div className="vm-veil" onMouseDown={(e) => { if (e.target === e.currentTarget && !busy) onClose() }}>
      <form className="vm-dialog wide" role="dialog" aria-modal="true" aria-labelledby="vm-new-title" onSubmit={create}>
        <h2 id="vm-new-title">New virtual machine</h2>
        <div className="vm-cols">
        <section>
        <h3>Machine and network</h3>

        <label>Name
          <input autoFocus value={form.name} onChange={set('name')} placeholder="web-01" />
        </label>

        {members.length > 1 && (
          <label>Node
            <select value={form.node} onChange={set('node')}>
              <option value="">The node you are signed in to</option>
              {members.map(m => <option key={m.addr} value={m.addr} disabled={!m.active}>{m.name}{m.active ? '' : ' (not responding)'}</option>)}
            </select>
          </label>
        )}

        {networks.length > 0 && (
          <label>Network
            <select value={form.network} onChange={set('network')}>
              <option value="">The node's own, behind NAT</option>
              {networks.map(n => <option key={n.name} value={n.name}>{netChoice(n)}</option>)}
            </select>
          </label>
        )}
        {chosen && (
          <label><span>Address <em>{chosen.cidr ? `optional, inside ${chosen.cidr}` : 'given by the network\u2019s DHCP'}</em></span>
            <input value={form.ip} onChange={set('ip')} disabled={!chosen.cidr}
              placeholder={chosen.internal ? 'Leave empty for the first that is free' : chosen.cidr ? 'Leave empty to ask DHCP' : 'This network has no range for fixed addresses'} />
          </label>
        )}
        {chosen?.internal && (
          <p className="vm-note">{chosen.internal.wayOut
            ? 'An internal network: it sees the other machines of it on any node, and goes out through the node it is on.'
            : 'An internal network with no way out: it reaches the other machines of it and nothing else, so it cannot fetch anything from outside.'}</p>
        )}
        {chosen && chosen.nodesWithout.length > 0 && (
          <p className="vm-note">{chosen.nodesWithout.join(', ')} cannot carry this network, so the virtual machine cannot run or be recovered there.</p>
        )}

        <div className="vm-field">
          <span>Network mode</span>
          <Choice field="net_mode" options={[['nat', 'NAT'], ['bridge', 'Bridge'], ['none', 'None']]} />
        </div>

        <h3>Resources</h3>
        <div className="vm-field">
          <span>Size</span>
          <div className="vm-seg">
            {SIZES.map(([label, cpus, mem]) => (
              <button type="button" key={label} className={Number(form.cpus) === cpus && Number(form.mem) === mem ? 'on' : ''}
                onClick={() => setForm(f => ({ ...f, cpus, mem }))}>{label}</button>
            ))}
          </div>
        </div>
        <div className="vm-two">
          <label>vCPU
            <input type="number" min="1" max="64" value={form.cpus} onChange={set('cpus')} />
          </label>
          <label>Memory, MiB
            <input type="number" min="256" step="256" value={form.mem} onChange={set('mem')} />
          </label>
        </div>

        </section>
        <section>
        <h3>System and disk</h3>
        <div className="vm-field">
          <span>Boot from</span>
          <Choice field="boot" options={[['firmware', 'Its own disk (UEFI)'], ['kernel', 'Caimanos kernel']]} />
        </div>

        {form.boot === 'firmware' ? (
          <>
            <label>Image
              <input value={form.image} onChange={set('image')} placeholder="debian-12.img" />
              <small>A file in the image store. It is cloned for this VM and booted unmodified.</small>
            </label>
            {stores.length > 0 && (
              <label>Disk kept on
                <select value={form.storage} onChange={set('storage')}>
                  <option value="">{stores.some(s => s.id === 'shared') ? 'The store shared, if this node can use it' : 'The node it is made on'}</option>
                  {stores.map(s => <option key={s.id} value={s.name} disabled={!s.readyOn}>Store {s.name} ({s.protocol === 'lun' ? 'on a LUN' : 'NFS'}{s.readyOn ? '' : ', no node can use it now'})</option>)}
                  <option value="local">The node it is made on, only</option>
                </select>
                <small>{form.storage === 'local' ? 'It runs on that node only: it cannot move, and is not started elsewhere if the node is lost.'
                  : onStore?.protocol === 'lun' ? 'Its disk is a logical volume on the LUN, and the whole image is copied onto it: making the machine takes as long as that copy, a minute or more for a large image.'
                  : 'On a store, any node can run it: it can move, and is started elsewhere if its node is lost.'}</small>
              </label>
            )}
            <div className="vm-two">
              <div className="vm-field"><span>Disk</span><Choice field="disk_bus" options={[['virtio', 'virtio'], ['nvme', 'NVMe']]} /></div>
              <div className="vm-field"><span>Network card</span><Choice field="net_model" options={[['virtio', 'virtio'], ['e1000', 'e1000']]} /></div>
            </div>
            <p className="vm-note">virtio is fastest. NVMe and e1000 are for guests without virtio drivers, such as VMs imported from another hypervisor.</p>
            <label><span>SSH public key for root <em>optional</em></span>
              <input value={form.ssh_key} onChange={set('ssh_key')} placeholder="ssh-ed25519 AAAA..." />
            </label>
            <label><span>Root password <em>optional</em></span>
              <input type="password" autoComplete="new-password" value={form.password} onChange={set('password')} />
              <small>Handed to the guest through cloud-init, with its name and address.</small>
            </label>
          </>
        ) : (
          <label>Kernel
            <input value={form.kernel} onChange={set('kernel')} />
            <small>A kernel on the node, under /var/lib/caiman. The guest needs virtio drivers built in.</small>
          </label>
        )}

        </section>
        </div>

        {error && <p className="vm-error" role="alert">{error}</p>}

        <div className="vm-actions">
          <button type="button" className="vm-btn" onClick={onClose} disabled={busy}>Cancel</button>
          <button type="submit" className="vm-btn primary" disabled={busy}>{busy ? 'Creating' : 'Create virtual machine'}</button>
        </div>
      </form>
    </div>
  )
}

// ── One VM ────────────────────────────────────────────────────────────────
// Everything that can be done with a machine, in one place. What cannot
// be done right now stays in the list and says why.
function ActionsMenu({ groups, disabled, label = 'Actions', dots = false }) {
  const [open, setOpen] = useState(false)
  const box = useRef(null)
  useEffect(() => {
    if (!open) return
    box.current?.querySelector('[role="menuitem"]:not(:disabled)')?.focus()
    const away = (e) => { if (!box.current?.contains(e.target)) setOpen(false) }
    const keys = (e) => {
      if (e.key === 'Escape') { setOpen(false); box.current?.querySelector('.vm-menu-open')?.focus() }
      if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return
      e.preventDefault()
      const items = [...box.current.querySelectorAll('[role="menuitem"]:not(:disabled)')]
      const at = items.indexOf(document.activeElement)
      items[(at + (e.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length]?.focus()
    }
    document.addEventListener('mousedown', away)
    document.addEventListener('keydown', keys)
    return () => { document.removeEventListener('mousedown', away); document.removeEventListener('keydown', keys) }
  }, [open])
  return (
    <div className="vm-menu" ref={box}>
      <button className={dots ? 'vm-btn vm-menu-open dots' : 'vm-btn vm-menu-open'} aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(o => !o)} disabled={disabled} aria-label={dots ? label : undefined} title={dots ? label : undefined}>
        {dots ? draw(ICON.more, 16) : <>{label}<svg viewBox="0 0 12 12" width="11" height="11" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M2.5 4.5 6 8l3.5-3.5"/></svg></>}
      </button>
      {open && (
        <div className="vm-menu-list" role="menu">
          {groups.map(([title, items]) => (
            <div key={title} role="group" aria-label={title}>
              <h3>{title}</h3>
              {items.map(item => (
                <button key={item.label} role="menuitem" className={item.danger ? 'danger' : ''} disabled={!!item.off}
                  onClick={() => { setOpen(false); item.run() }}>
                  <span>{item.label}</span>
                  <small>{item.off || item.hint}</small>
                </button>
              ))}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

function Detail({ vm, admin, members, trail, want, onAction, onChanged, onClose, onWidth }) {
  const [tab, setTab] = useState('summary')
  // What has happened to it: moves, restarts, recoveries.
  const { events } = useEvents(vm.id, 20)
  const [lines, setLines] = useState([])
  const [busy, setBusy] = useState(false)
  // What the panel is asking about before doing it: 'delete', 'move',
  // 'force-stop', 'reset', 'resize' or 'clone'.
  const [asking, setAsking] = useState(null)
  const [size, setSize] = useState({ name: '', cpus: 1, memGib: 1, netModel: 'virtio', diskBus: 'virtio', network: '', ip: '' })
  // The site's networks, for the Edit form.
  const [nets, setNets] = useState([])
  const [cloneName, setCloneName] = useState('')
  // Moving: only a stopped machine whose disk is on the shared store, and
  // only to a member that is responding and is not where it already is.
  const shared = vm.storage === 'shared'
  const elsewhere = members.filter(m => m.active && m.addr !== vm.ownerAddr)
  const canMove = members.length > 1 && shared
  const [target, setTarget] = useState('')
  // How a running machine is moved; as the API has it when nothing is said.
  const [how, setHow] = useState(HOW)
  // Sending it to a cluster linked with this one: where to, and as what.
  const SEND = { to: '', clone: false, name: '', storage: '', network: '', newAddress: false }
  const [away, setAway] = useState(SEND)
  const [there, setThere] = useState({ stores: null, networks: null })
  const here = getActiveCluster()
  // The linked clusters that let this account make machines there.
  const linked = isLinked(here) ? [] : loadClusters().filter(c => c.via === here?.id && ['operator', 'admin'].includes(roleOf(c)))
  const sendTo = linked.find(c => c.id === away.to)
  // A running machine is handed over running, unless a copy is asked for.
  const handOver = isOn(vm) && !isPaused(vm) && !away.clone
  // The network it is on, as this cluster and that one have it.
  const [mine, setMine] = useState(null)
  const theirs = (there.networks || []).find(n => n.name === vm.network)
  const sameWire = theirs && !theirs.internal && (theirs.vlan || null) === ((mine?.vlan ?? vm.vlan) || null)
  // Why it cannot be handed over running there, known before anything is sent.
  const notThere = !handOver || !there.networks ? null
    : !vm.network || vm.network === 'default' || mine?.internal ? 'inside'
    : !theirs ? 'missing'
    : !sameWire ? 'other'
    : null
  const toAddIt = `caimanos network create ${vm.network}${mine?.vlan ? ` --vlan ${mine.vlan}` : ''}${mine?.cidr ? ` --cidr ${mine.cidr}` : ''}${mine?.gateway ? ` --gateway ${mine.gateway}` : ''}`
  // Adding there the network that is missing, for who administers that cluster too.
  const [adding, setAdding] = useState({ busy: false, error: '', again: 0 })
  const addThere = async () => {
    setAdding(a => ({ ...a, busy: true, error: '' }))
    const made = await fetchFrom(sendTo, '/api/networks', { method: 'POST', body: JSON.stringify({ name: vm.network, vlan: mine?.vlan || undefined, cidr: mine?.cidr || undefined, gateway: mine?.gateway || undefined }) })
    setAdding(a => made.ok ? { busy: false, error: '', again: a.again + 1 } : { ...a, busy: false, error: made.data?.error ? `${sendTo.name} says: ${made.data.error}` : made.status ? `${sendTo.name} refused (${made.status})` : `${sendTo.name} did not answer` })
  }
  useEffect(() => {
    if (asking !== 'send' || !sendTo) return
    let gone = false
    setThere({ stores: null, networks: null })
    clusterFetch('/api/networks').then(d => { if (!gone) setMine((d?.networks || []).find(x => x.name === vm.network) || null) })
    Promise.all([fetchFrom(sendTo, '/api/stores'), fetchFrom(sendTo, '/api/networks')]).then(([s, n]) => {
      if (gone) return
      const networks = n.data?.networks || []
      setThere({ stores: (s.data?.stores || []).filter(x => x.protocol !== 'lun'), networks })
      // The network of the same name, if that cluster has one.
      setAway(f => ({ ...f, network: vm.network && networks.some(x => x.name === vm.network) ? vm.network : vm.network ? '' : 'default', storage: '' }))
    })
    return () => { gone = true }
  }, [asking, away.to, adding.again])
  // The rules of where it may be: a group kept on different nodes, and
  // the only nodes it may be on (none ticked: any).
  const [rules, setRules] = useState({ apart: '', only: [] })
  const termRef = useRef(null)
  const wsRef = useRef(null)
  const [live, setLive] = useState(false)
  const [typed, setTyped] = useState('')
  // A machine with a screen has two consoles: its screen, shown first, and its serial port.
  const [face, setFace] = useState('screen')
  const screen = vm.display && face === 'screen'

  useEffect(() => { setTab(want?.id === vm.id ? want.tab : 'summary'); setAsking(null); setLines([]) }, [vm.id, want?.n])
  // Its volumes, as its list of disks found them: the ones made apart stay
  // when the machine is deleted, and the question to delete it says so.
  const [volumes, setVolumes] = useState([])
  useEffect(() => { setVolumes([]) }, [vm.id])
  const kept = volumes.filter(v => !v.withMachine)
  // Its snapshots, as their list found them: they go with the machine.
  // The entry of the menu opens the form of that list.
  const [snapList, setSnapList] = useState([])
  const snaps = snapList.length
  // What a clone is made of: '' for the machine as it is now, or the id
  // of one of its snapshots.
  const [cloneFrom, setCloneFrom] = useState('')
  const [takeAsked, setTakeAsked] = useState(0)

  useEffect(() => {
    if (tab !== 'console' || screen) return
    const cluster = getActiveCluster()
    if (!cluster) return
    const scroll = () => setTimeout(() => termRef.current?.scrollTo(0, 1e9), 50)
    const fallback = () => fetch(`${cluster.url}/api/vms/${vm.id}/console`, { headers: { Authorization: `Bearer ${cluster.token}` } })
      .then(r => r.json()).then(l => { setLines(Array.isArray(l) ? l : []); scroll() })
      .catch(() => setLines(['The console of this virtual machine could not be read.']))
    // The socket carries the raw bytes of the serial port, in pieces of any
    // size: decode them as a stream and rebuild the lines here.
    let ws
    let text = ''
    const decoder = new TextDecoder()
    const add = (chunk) => {
      text = (text + chunk)
        .replace(/\x1b\[[0-9;?]*[A-Za-z]/g, '')   // cursor and colour sequences
        .replace(/\x1b[()][A-Za-z0-9]/g, '')
        .replace(/\r\n?/g, '\n')
        .replace(/[^\n]\x08/g, '')                // backspace erases a character
        .replace(/[\x00-\x08\x0b-\x1f]/g, '')
        .slice(-60000)
      setLines(text.split('\n').slice(-600))
      scroll()
    }
    // Through a link the console is read, not typed in: no socket goes
    // from one cluster to another.
    if (isLinked(cluster)) { fallback(); return }
    try {
      ws = new WebSocket(`${cluster.url.replace(/^http/, 'ws')}/api/vms/${vm.id}/console/ws?token=${encodeURIComponent(cluster.token || '')}`)
      ws.binaryType = 'arraybuffer'
      ws.onmessage = (e) => add(typeof e.data === 'string' ? e.data + '\n' : decoder.decode(e.data, { stream: true }))
      ws.onopen = () => setLive(true)
      ws.onclose = () => setLive(false)
      ws.onerror = fallback
      wsRef.current = ws
    } catch { fallback() }
    return () => { wsRef.current = null; setLive(false); ws?.close() }
  }, [tab, vm.id, screen])

  const send = (e) => {
    e.preventDefault()
    const ws = wsRef.current
    if (!ws || ws.readyState !== 1) return
    ws.send(new TextEncoder().encode(typed + '\r'))
    setTyped('')
  }

  const run = async (type) => {
    setBusy(true)
    const more = type === 'move' ? { node: target || elsewhere[0]?.addr, ...(on ? howToMove(how) : {}) }
      : type === 'rules' ? { apart: rules.apart.trim(), nodes: rules.only }
      : type === 'resize' ? edited(vm, size)
      : type === 'clone' ? { name: cloneName.trim(), ...(cloneFrom ? { snapshot: cloneFrom } : {}) }
      : type === 'send' ? (handOver
        // Handed over running, it goes with the name, the network and the address it has.
        ? { cluster: sendTo?.at || sendTo?.name, called: sendTo?.name, live: true, clone: false, storage: away.storage || undefined }
        : { cluster: sendTo?.at || sendTo?.name, called: sendTo?.name, live: on || undefined, clone: on ? true : away.clone, name: away.name.trim() || undefined, storage: away.storage || undefined, network: away.network || undefined, newAddress: away.newAddress })
      : undefined
    try { await onAction(type, vm, more) } finally { setBusy(false); setAsking(null) }
  }
  const ask = (what, from) => {
    if (what === 'resize') {
      setSize({ name: vm.name || '', cpus: vm.cpus || 1, memGib: (vm.mem || 1024) / 1024, netModel: vm.netModel || 'virtio', diskBus: vm.diskBus || 'virtio', network: vm.network || '', ip: addressOf(vm) })
      clusterFetch('/api/networks').then(d => setNets(d?.networks || []))
    }
    if (what === 'clone') {
      setCloneName(`${vm.name}-copy`)
      // As it is now needs it stopped: of one that is not, its newest snapshot.
      setCloneFrom(from || (isOn(vm) || isSuspended(vm) ? snapList[snapList.length - 1]?.id || '' : ''))
    }
    if (what === 'move') setHow(HOW)
    if (what === 'send') setAway({ ...SEND, to: linked[0]?.id || '', name: vm.name || '' })
    if (what === 'rules') setRules({ apart: vm.apart || '', only: members.filter(m => (vm.onlyOn || []).includes(m.id)).map(m => m.addr) })
    setAsking(what)
  }

  const on = isOn(vm)
  const paused = isPaused(vm)
  const suspended = isSuspended(vm)
  const running = on && !paused
  const notOn = 'Only while it is running'
  const notOff = 'Stop it first'
  const whileSuspended = 'Start it and shut it down first: part of it is in memory'
  const moveOff = members.length < 2 ? 'This node is in no cluster' : !shared ? 'Only for machines on the shared store' : paused ? 'Continue it first' : suspended ? whileSuspended : elsewhere.length === 0 && 'No other node is responding'
  const takeOne = () => { setTab('snapshots'); setTakeAsked(n => n + 1) }
  const groups = [
    ['Power', [
      { label: suspended ? 'Start from where it was' : 'Start', hint: suspended ? 'Goes on from the moment it was suspended' : 'Turns it on', off: on && 'It is already on', run: () => run('start') },
      { label: 'Shut down', hint: 'Asks its system to shut down', off: !on ? notOn : paused && 'Continue it first', run: () => run('stop') },
      { label: 'Restart', hint: 'Shuts down and starts again', off: !on ? notOn : paused && 'Continue it first', run: () => run('reboot') },
      { label: 'Force stop', hint: 'Ends it at once, like pulling the plug', off: !on && notOn, run: () => ask('force-stop') },
      { label: 'Reset', hint: 'Ends it at once and starts it again', off: !on && notOn, run: () => ask('reset') },
    ]],
    ['Hold', [
      paused
        ? { label: 'Continue', hint: 'Goes on from where it was paused', run: () => run('continue') }
        : { label: 'Pause', hint: 'Holds it in memory where it is', off: !on && notOn, run: () => run('pause') },
      { label: 'Suspend to disk', hint: 'Saves it as it is and frees its memory', off: !on ? notOn : paused && 'Continue it first', run: () => run('suspend') },
    ]],
    ['Move and copy', [
      { label: 'Move to another node', hint: on ? 'It keeps running while it moves' : 'It arrives stopped; start it there',
        off: moveOff, run: () => ask('move') },
      { label: 'Clone', hint: on && snaps ? 'A new machine with a copy of the disks of one of its snapshots' : 'A new machine with a copy of its disks',
        off: snaps ? false : on ? 'Stop it first, or take a snapshot and clone from that' : suspended && whileSuspended, run: () => ask('clone') },
      { label: 'Take a snapshot', hint: on ? 'It as it is now, kept to go back to; it stops for a moment' : 'It as it is now, kept to go back to',
        off: suspended && whileSuspended, run: takeOne },
      { label: 'Send to another cluster', hint: on ? 'To a cluster linked with this one: it goes on running as it moves' : 'To a cluster linked with this one: it arrives switched off',
        off: isLinked(here) ? 'From the cluster that has it: connect to it and sign in there'
          : linked.length === 0 ? 'No linked cluster lets this account make machines there'
          : on && isPaused(vm) ? 'Continue it first' : suspended ? whileSuspended : snaps > 0 && 'Delete its snapshots first: they would not go with it',
        run: () => ask('send') },
    ]],
    ['Change', [
      { label: 'Edit', hint: 'Name, processors, memory, network card and disk bus', off: on ? notOff : suspended && whileSuspended, run: () => ask('resize') },
      { label: 'Change where it may be', hint: 'Nodes it is kept on, machines it is kept apart from', off: members.length < 2 && 'This node is in no cluster', run: () => ask('rules') },
      { label: 'Delete', hint: 'The machine and the disks made with it', danger: true, run: () => ask('delete') },
    ]],
  ]

  const memTotal = vm.mem || 0
  const memUsed = vm.mem_used_mib || 0
  const sections = [
    ['Info', [
      ['State', <State vm={vm} />],
      ['vCPU', vm.cpus],
      ['Memory', fmtMem(memTotal)],
      ['Up', isOn(vm) ? upOf(vm) : '—'],
    ]],
    ['Network', [
      ['Address', vm.ip && vm.ip !== '—' ? vm.ip : 'none', 'm', vm.ip && vm.ip !== '—' ? vm.ip : ''],
      ['MAC', vm.mac || '—', 'm', vm.mac || ''],
      ['Network', vm.network ? `${vm.network}${vm.vlan ? `, VLAN ${vm.vlan}` : ''}` : 'Its node\u2019s own, behind NAT'],
      ['Network card', vm.netModel === 'e1000' ? 'Intel e1000' : 'virtio'],
      ...(vm.nics?.length ? [['More cards', vm.nics.map(n => n.network).join(', ')]] : []),
    ]],
    ['Placement', [
      ['Node', vm.node],
      ...(members.length > 1 ? [['Disk kept', shared ? `On the store ${vm.storeName || 'shared'}` : 'On its node only']] : []),
      ...(vm.onlyOn?.length ? [['Only on', vm.onlyOn.map(id => members.find(m => m.id === id)?.name || `member ${id}`).join(', ')]] : []),
      ...(vm.apart ? [['Kept apart from', `the other machines of the group ${vm.apart}`]] : []),
    ]],
    ['System', [
      ['Boot', bootOf(vm)],
      vm.firmware ? ['Disk', vm.diskBus === 'nvme' ? 'NVMe' : 'virtio'] : ['Kernel', (vm.kernel || '—').split('/').pop()],
      ['Created', fmtDate(vm.createdAt)],
      ['Started', isOn(vm) ? fmtDate(vm.startedAt) : '—'],
      ['Identifier', vm.id, 'm', vm.id],
    ]],
  ]
  // The edge of the panel is dragged, or moved with the arrows, to make
  // it wider or narrower. Twice: back to its usual width.
  const drag = (e) => {
    const box = e.currentTarget.parentElement
    const from = e.clientX, wide = box.getBoundingClientRect().width
    const move = (m) => onWidth(wide + 20 + from - m.clientX)
    const stop = () => { window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', stop); document.body.style.userSelect = ''; document.body.style.cursor = '' }
    document.body.style.userSelect = 'none'; document.body.style.cursor = 'col-resize'
    window.addEventListener('pointermove', move); window.addEventListener('pointerup', stop)
    e.preventDefault()
  }
  const nudge = (e) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
    e.preventDefault()
    onWidth(e.currentTarget.parentElement.getBoundingClientRect().width + 20 + (e.key === 'ArrowLeft' ? 24 : -24))
  }
  const mayConsole = admin && !isUnknown(vm) && !isRecovering(vm)
  // What the nodes kept of it, asked for only while Summary is in sight.
  const [range, setRange] = useState('hour')
  const usage = useUsage(tab === 'summary' ? `/api/usage/vms/${vm.id}` : null, range)
  const { rules: alertRules } = useAlertRules()
  const tabs = [['summary', 'Summary'], ...(mayConsole ? [['console', 'Console']] : []), ['disks', 'Disks'], ['network', 'Network'], ['snapshots', 'Snapshots'], ['firewall', 'Firewall'], ['history', 'History']]

  return (
    <aside className="vm-detail" aria-label={vm.name}>
      <div className="vm-grip" role="separator" aria-orientation="vertical" aria-label="Width of the panel" tabIndex={0} title="Drag to make the panel wider or narrower"
        onPointerDown={drag} onKeyDown={nudge} onDoubleClick={() => onWidth(null)}><i /></div>
      <header>
        <i className={isOn(vm) ? 'vm-tile on' : 'vm-tile'} aria-hidden="true">{draw(ICON.vm, 20)}</i>
        <div>
          <h2>{vm.name}</h2>
          <p className="vm-id">{vm.id}{vm.node && vm.node !== '—' ? ` · on ${vm.node}` : ''}</p>
        </div>
        <State vm={vm} />
        <button className="vm-x" onClick={onClose} aria-label="Close">
          <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round"><path d="M5 5l10 10M15 5L5 15"/></svg>
        </button>
      </header>

      {vm.fault && (
        <p className="vm-error pad" role="alert">{vm.fault} Start it again once the cause is fixed.</p>
      )}
      {isRecovering(vm) ? (
        <p className="vm-note pad" role="status">The node this virtual machine was on is gone. It is being started on {vm.node}; that can take a minute or two, until the shared store lets go of the lost node. Nothing needs doing.</p>
      ) : isUnknown(vm) ? (
        <p className="vm-note pad" role="status">The node that runs this virtual machine, {vm.node}, is not responding. It may still be running there. Nothing can be done with it until that node is back.</p>
      ) : !admin ? (
        <p className="vm-note pad">You have read-only access. An operator or an administrator starts, stops or deletes this virtual machine.</p>
      ) : asking === 'delete' ? (
        <div className="vm-confirm" role="alert">
          <p>Delete <b>{vm.name}</b>{whereWords()}? This cannot be undone.</p>
          <p className="vm-note">{kept.length === 0
            ? 'Its disks are deleted with it.'
            : `Its disks are deleted with it, except ${kept.length === 1 ? 'the volume' : 'the volumes'} ${kept.map(v => v.name).join(', ')}, made apart: ${kept.length === 1 ? 'it is' : 'they are'} detached and kept in Storage.`}{snaps > 0 && ` Its ${snaps === 1 ? 'snapshot is' : `${snaps} snapshots are`} deleted with it too.`}</p>
          <div>
            <button className="vm-btn danger solid" onClick={() => run('delete')} disabled={busy}>Delete</button>
            <button className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Keep it</button>
          </div>
        </div>
      ) : asking === 'force-stop' || asking === 'reset' ? (
        <div className="vm-confirm" role="alert">
          <p>{asking === 'reset' ? <>End <b>{vm.name}</b> at once and start it again?</> : <>End <b>{vm.name}</b> at once?</>}</p>
          <p className="vm-note">Its system gets no chance to shut down. What it had not written to disk is lost.</p>
          <div>
            <button className="vm-btn danger solid" onClick={() => run(asking)} disabled={busy}>{asking === 'reset' ? 'Reset' : 'Force stop'}</button>
            <button className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Leave it running</button>
          </div>
        </div>
      ) : asking === 'move' ? (
        <div className="vm-confirm">
          <label><span>Move <b>{vm.name}</b> to</span>
            <select autoFocus value={target || elsewhere[0]?.addr || ''} onChange={e => setTarget(e.target.value)}>
              {elsewhere.map(m => <option key={m.addr} value={m.addr}>{m.name}</option>)}
            </select>
          </label>
          <p className="vm-note">{on
            ? 'It keeps running while its memory is copied to the other node, and stops only for a moment at the end. Its address and its open connections go with it, and its disk stays on the shared store. If the other node cannot take it, it goes on here.'
            : 'Its disk stays on the shared store. It arrives stopped; start it there.'}</p>
          {on && (
            <details className="vm-how">
              <summary>How it is moved</summary>
              <div className="vm-seg" role="radiogroup" aria-label="How it is moved">
                {[['live', 'While it runs'], ['stop', 'Suspend, send, resume']].map(([way, label]) => (
                  <button type="button" key={way} role="radio" aria-checked={how.way === way} className={how.way === way ? 'on' : ''}
                    onClick={() => setHow(h => ({ ...h, way }))}>{label}</button>
                ))}
              </div>
              {how.way === 'stop' ? (
                <p className="vm-note">It is saved, sent and started from where it was: stopped for seconds, not for a moment.</p>
              ) : (
                <>
                  <label><span>Longest it may be stopped, in milliseconds</span>
                    <input type="number" min="1" max="60000" step="1" placeholder="300" value={how.downtimeMs} onChange={e => setHow(h => ({ ...h, downtimeMs: e.target.value }))} />
                  </label>
                  <label className="vm-tick"><input type="checkbox" checked={how.allowStop} onChange={e => setHow(h => ({ ...h, allowStop: e.target.checked }))} />
                    <span>Finish even if it writes to memory too fast for that: it is stopped for as long as it takes</span></label>
                </>
              )}
              <label className="vm-tick"><input type="checkbox" checked={how.noCompress} onChange={e => setHow(h => ({ ...h, noCompress: e.target.checked }))} />
                <span>Send its memory as it is, not packed: spares this node a processor, and sends more</span></label>
              <label className="vm-tick"><input type="checkbox" checked={how.verify} onChange={e => setHow(h => ({ ...h, verify: e.target.checked }))} />
                <span>Compare every page of memory on arrival before it runs there. Slower; for testing</span></label>
            </details>
          )}
          <div>
            <button className="vm-btn primary" onClick={() => run('move')} disabled={busy || elsewhere.length === 0}>{busy ? 'Moving' : 'Move'}</button>
            <button className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Leave it here</button>
          </div>
        </div>
      ) : asking === 'resize' ? (
        <form className="vm-confirm" onSubmit={e => { e.preventDefault(); run('resize') }}>
          <label><span>Name</span>
            <input autoFocus required maxLength={64} value={size.name} onChange={e => setSize(v => ({ ...v, name: e.target.value }))} autoComplete="off" spellCheck={false} />
          </label>
          {size.name.trim() !== vm.name && <p className="vm-note">Only what Caimanos calls it changes. The host name its own system took when it was made stays.</p>}
          <div className="vm-pair">
            <label><span>vCPU</span>
              <input type="number" min="1" max="64" step="1" required value={size.cpus} onChange={e => setSize(v => ({ ...v, cpus: e.target.value }))} />
            </label>
            <label><span>Memory, GiB</span>
              <input type="number" min="0.125" max="1024" step="0.125" required value={size.memGib} onChange={e => setSize(v => ({ ...v, memGib: e.target.value }))} />
            </label>
          </div>
          {vm.firmware ? (
            <div className="vm-pair">
              <label><span>Network card</span>
                <select value={size.netModel} onChange={e => setSize(v => ({ ...v, netModel: e.target.value }))}>
                  <option value="virtio">virtio</option><option value="e1000">Intel e1000</option>
                </select>
              </label>
              <label><span>Disks on</span>
                <select value={size.diskBus} onChange={e => setSize(v => ({ ...v, diskBus: e.target.value }))}>
                  <option value="virtio">virtio</option><option value="nvme">NVMe</option>
                </select>
              </label>
            </div>
          ) : (
            <p className="vm-note">It starts from the Caimanos kernel, which knows only virtio network cards and disks.</p>
          )}
          {size.diskBus !== (vm.diskBus || 'virtio') && <p className="vm-error" role="alert">A system without the driver for {size.diskBus === 'nvme' ? 'NVMe' : 'virtio'} disks will not start. If it does not, change it back here.</p>}
          {size.netModel !== (vm.netModel || 'virtio') && <p className="vm-error" role="alert">A system without the driver for {size.netModel === 'e1000' ? 'the Intel e1000' : 'a virtio'} card starts with no network at all{size.netModel === 'e1000' ? ': cloud images of Linux often leave it out' : ''}. If that happens, change it back here.</p>}
          <div className="vm-pair">
            <label><span>Network</span>
              <select value={size.network} onChange={e => setSize(v => ({ ...v, network: e.target.value, ip: e.target.value === (vm.network || '') ? addressOf(vm) : '' }))}>
                <option value="">The machines’ own (default)</option>
                {nets.map(n => <option key={n.name} value={n.name}>{netChoice(n)}</option>)}
                {vm.network && !nets.some(n => n.name === vm.network) && <option value={vm.network}>{vm.network}</option>}
              </select>
            </label>
            <label><span>Address</span>
              <input value={size.ip} onChange={e => setSize(v => ({ ...v, ip: e.target.value }))} placeholder={nets.find(n => n.name === size.network)?.internal ? 'the first that is free' : size.network ? 'from the site\u2019s DHCP' : size.network === (vm.network || '') ? 'keeps its own' : 'one of the cluster\u2019s'} inputMode="decimal" autoComplete="off" spellCheck={false} />
            </label>
          </div>
          {Object.keys(rewired(vm, size)).length > 0 && (vm.firmware
            ? <p className="vm-error" role="alert">Its system takes this at its next start. The first time, that sets it up again: it gets new SSH host keys, and the root password, authorized keys and host name it was made with, whatever was changed inside it since. Its disks and what is on them are not touched.</p>
            : <p className="vm-note">It is told its new address at its next start.</p>)}
          <p className="vm-note">It has them from its next start.</p>
          <div>
            <button type="submit" className="vm-btn primary" disabled={busy || !size.name.trim() || Object.keys(edited(vm, size)).length === 0}>Save</button>
            <button type="button" className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      ) : asking === 'rules' ? (
        <form className="vm-confirm" onSubmit={e => { e.preventDefault(); run('rules') }}>
          <fieldset className="vm-only">
            <legend>Nodes <b>{vm.name}</b> may be on</legend>
            {members.map(m => (
              <label className="vm-tick" key={m.addr}>
                <input type="checkbox" checked={rules.only.includes(m.addr)}
                  onChange={e => setRules(r => ({ ...r, only: e.target.checked ? [...r.only, m.addr] : r.only.filter(a => a !== m.addr) }))} />
                <span>{m.name}</span>
              </label>
            ))}
            <p className="vm-note">{rules.only.length === 0 ? 'None ticked: it may be on any node.' : `Only on ${rules.only.length === 1 ? 'that node' : 'those nodes'}.`}</p>
          </fieldset>
          <label><span>Group kept on different nodes</span>
            <input value={rules.apart} onChange={e => setRules(r => ({ ...r, apart: e.target.value }))} maxLength={40} pattern="[A-Za-z0-9._-]*"
              title="Letters, digits, hyphens, underscores and dots" placeholder="none" autoComplete="off" spellCheck={false} />
          </label>
          <p className="vm-note">Machines with the same group name are kept on different nodes: two replicas of one service, say. Nothing moves now. The rules count the next time it is placed or moved.</p>
          <div>
            <button type="submit" className="vm-btn primary" disabled={busy}>Save</button>
            <button type="button" className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      ) : asking === 'send' ? (
        <form className="vm-confirm vm-away" onSubmit={e => { e.preventDefault(); run('send') }}>
          <div className="vm-pair">
            <label><span>Send <b>{vm.name}</b> to</span>
              <select value={away.to} onChange={e => setAway(f => ({ ...f, to: e.target.value }))} disabled={busy}>
                {linked.map(c => <option key={c.id} value={c.id}>{c.name}{labelOf(c) ? ` (${labelOf(c)})` : ''}</option>)}
              </select>
            </label>
            <label><span>Its name there</span>
              <input required value={handOver ? vm.name : away.name} readOnly={handOver} onChange={e => setAway(f => ({ ...f, name: e.target.value }))} autoComplete="off" spellCheck={false} disabled={busy} />
            </label>
          </div>
          {on && (
            <div className="vm-ways" role="radiogroup" aria-label="How it goes">
              <label className={away.clone ? '' : 'on'}><input type="radio" name="vm-way" checked={!away.clone} onChange={() => setAway(f => ({ ...f, clone: false }))} disabled={busy} />
                <span><b>Move it as it runs</b><small>It goes on running there with the address it has, and is deleted here</small></span></label>
              <label className={away.clone ? 'on' : ''}><input type="radio" name="vm-way" checked={away.clone} onChange={() => setAway(f => ({ ...f, clone: true }))} disabled={busy} />
                <span><b>Send a copy</b><small>This one goes on running here; the copy arrives switched off</small></span></label>
            </div>
          )}
          <div className="vm-pair">
            <label><span>Store there</span>
              <select value={away.storage} onChange={e => setAway(f => ({ ...f, storage: e.target.value }))} disabled={busy || !there.stores}>
                <option value="">{there.stores ? 'Where that cluster puts new machines' : 'Asking that cluster'}</option>
                {(there.stores || []).map(s => <option key={s.id} value={s.name}>{s.name}</option>)}
                <option value="local">The disk of the node that takes it</option>
              </select>
            </label>
            {handOver ? (
              <label><span>Network, the one it is on</span>
                <input readOnly value={!there.networks ? 'Asking that cluster' : vm.network && vm.network !== 'default' ? `${vm.network}${mine?.vlan ? `, VLAN ${mine.vlan}` : ''}` : 'The internal network of this cluster'} disabled={busy} />
              </label>
            ) : (
              <label><span>Network there</span>
                <select required value={away.network} onChange={e => setAway(f => ({ ...f, network: e.target.value }))} disabled={busy || !there.networks}>
                  <option value="" disabled>{there.networks ? 'Choose one' : 'Asking that cluster'}</option>
                  <option value="default">The internal network of that cluster</option>
                  {(there.networks || []).filter(n => !n.internal).map(n => <option key={n.name} value={n.name}>{n.name}{n.vlan ? `, VLAN ${n.vlan}` : ''}</option>)}
                </select>
              </label>
            )}
          </div>
          {!handOver && (
            <label className="vm-tick"><input type="checkbox" checked={away.newAddress} onChange={e => setAway(f => ({ ...f, newAddress: e.target.checked }))} disabled={busy} />
              <span>Give it a new address there{addressOf(vm) ? <> instead of keeping <b className="m">{addressOf(vm)}</b></> : null}</span></label>
          )}
          {!on && (
            <label className="vm-tick"><input type="checkbox" checked={away.clone} onChange={e => setAway(f => ({ ...f, clone: e.target.checked }))} disabled={busy} />
              <span>Keep it here too: what arrives there is a copy</span></label>
          )}
          {notThere && !busy && (
            <div className="vm-stop" role="alert">
              {notThere === 'inside' ? <><b>{vm.name} runs on a network that stays inside this cluster.</b> A running machine is moved only on a network of the site that both clusters have. Send a copy, or shut it down and send it.</>
                : notThere === 'missing' ? <><b>{sendTo?.name} has no network named {vm.network}.</b> A running machine keeps its network and its address, so the same network must be there. {roleOf(sendTo) === 'admin'
                    ? <>You administer {sendTo?.name} too, so it can be added from here, as it is in this cluster ({mine?.vlan ? `VLAN ${mine.vlan}` : 'untagged'}{mine?.cidr ? `, ${mine.cidr}` : ''}):
                      <span className="vm-add-there"><button type="button" className="vm-btn" onClick={addThere} disabled={adding.busy || !mine}>{adding.busy ? 'Adding it' : `Add ${vm.network} to ${sendTo?.name}`}</button></span>
                      {adding.error && <span className="vm-add-error">{adding.error}</span>}
                      Or there, with:<code>{toAddIt}</code></>
                    : <>An administrator of {sendTo?.name} adds it with:<code>{toAddIt}</code></>}
                  Adding it names the network; the switches between the two clusters must carry it as well. {sendTo?.name} checks that it hears this cluster on it before anything is sent.</>
                : <><b>The network {vm.network} is not the same in {sendTo?.name}.</b> Here it is {mine?.vlan ? `on VLAN ${mine.vlan}` : 'untagged'} and there {theirs?.internal ? 'an internal network' : theirs?.vlan ? `on VLAN ${theirs.vlan}` : 'untagged'}. Send a copy, or shut it down and send it.</>}
            </div>
          )}
          <p className="vm-note">{busy
            ? handOver
              ? `${vm.name} goes on running while its disks go to ${sendTo?.name}. It shows in Backups, under Going on now, and can be called off there. It stops for an instant only at the end, to be handed over.`
              : `Its disks are going to ${sendTo?.name}. It shows in Backups, under Going on now, and can be called off there. Nothing is deleted here until ${sendTo?.name} has read every disk again, whole, and made the machine.`
            : notThere ? null
            : handOver
              ? <>{sendTo?.name || 'That cluster'} first checks that it hears this node on the network {vm.network || 'of the machine'}. Then the disks go while {vm.name} runs, with what it writes meanwhile sent after them, and it stops for an instant to be handed over: it goes on there with its name, its address and its network card address (MAC), and is deleted here. If it writes faster than its disks can cross, or {sendTo?.name || 'that cluster'} stops answering, the move is given up and it goes on running here. Its firewall groups must exist there under the same names. Its placement rules do not go with it.</>
              : on
                ? <>A copy of its disks as they are now goes over the link while {vm.name} runs, and {sendTo?.name || 'that cluster'} makes a machine of it, switched off. This one stays as it is. The copy keeps its network card{'\u2019'}s kind and its firewall groups, which must exist there under the same names.</>
                : <>Its disks go over the link and {sendTo?.name || 'that cluster'} reads each of them again, whole, before it makes the machine, switched off. {away.clone ? 'This one stays as it is.' : <>Only then is it deleted here. If anything fails before, it stays here as it is.</>} It keeps its network card{away.clone ? '\u2019s kind' : ' address (MAC)'} and its firewall groups, which must exist there under the same names. Its placement rules do not go with it.</>}</p>
          <div>
            <button type="submit" className="vm-btn primary" disabled={busy || !sendTo || (handOver ? !there.networks || !!notThere : !away.name.trim() || !away.network)}>{busy ? (handOver ? 'Moving' : 'Sending') : handOver ? 'Move it running' : away.clone ? 'Send a copy' : 'Send'}</button>
            <button type="button" className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      ) : asking === 'clone' ? (
        <form className="vm-confirm" onSubmit={e => { e.preventDefault(); run('clone') }}>
          <label><span>Name of the copy of <b>{vm.name}</b></span>
            <input autoFocus required value={cloneName} onChange={e => setCloneName(e.target.value)} autoComplete="off" spellCheck={false} />
          </label>
          {snaps > 0 && (
            <label><span>From</span>
              <select value={cloneFrom} onChange={e => setCloneFrom(e.target.value)}>
                <option value="" disabled={on || suspended}>{vm.name} as it is now{on ? ' (stop it first)' : suspended ? ' (it is suspended)' : ''}</option>
                {snapList.map(s => <option key={s.id} value={s.id}>The snapshot {s.name}, {fmtDate(s.takenAt)}</option>)}
              </select>
            </label>
          )}
          <p className="vm-note">{cloneFrom
            ? 'A copy of every disk the snapshot holds, on the same node and store, with the processors and memory of then. The memory a snapshot holds is not used: the copy starts afresh when it is ready, with an address of its own. This machine is not touched.'
            : 'A copy of every disk of it, on the same node and store. The copy starts when it is ready, with an address of its own.'} Where the store cannot share blocks, large disks take a while.</p>
          <div>
            <button type="submit" className="vm-btn primary" disabled={busy || !cloneName.trim()}>{busy ? 'Copying' : 'Clone'}</button>
            <button type="button" className="vm-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      ) : (
        <div className="vm-ops">
          {mayConsole && <button className="vm-btn strong" onClick={() => setTab('console')} disabled={busy}>{draw(ICON.term, 14)}Console</button>}
          {paused ? (
            <button className="vm-btn primary" onClick={() => run('continue')} disabled={busy}>{draw(ICON.play, 14)}Continue</button>
          ) : on ? (
            <button className="vm-btn" onClick={() => run('stop')} disabled={busy} title="Asks its system to shut down">{draw(ICON.power, 14)}Shut down</button>
          ) : (
            <button className="vm-btn primary" onClick={() => run('start')} disabled={busy}>{draw(ICON.play, 14)}{suspended ? 'Start from where it was' : 'Start'}</button>
          )}
          {/* The long name of the start button leaves no room for the word: the icon alone, so the menu stays on this line. */}
          <button className={`vm-btn${suspended ? ' dots' : ''}`} aria-label="Move" onClick={() => ask('move')} disabled={busy || !!moveOff} title={moveOff || (on ? 'It keeps running while it moves' : 'It arrives stopped; start it there')}>{draw(ICON.move, 14)}{suspended ? null : 'Move'}</button>
          <ActionsMenu groups={groups} disabled={busy} label="More actions" dots />
        </div>
      )}

      <div className="vm-tabs" role="tablist">
        {tabs.map(([id, label]) => (
          <button key={id} role="tab" aria-selected={tab === id} className={tab === id ? 'on' : ''} onClick={() => setTab(id)}>{label}</button>
        ))}
      </div>

      {/* Every part stays in place while another is looked at: the questions above count its volumes and its snapshots. */}
      <div className="vm-body" hidden={tab === 'console'}>
        <style>{EVENT_CSS}{USAGE_CSS}{`.vm-used h3 { align-items: center; } .vm-kv.vm-used h3 .uc-range button { padding: 3px 9px; color: var(--dim); border-left: 1px solid var(--line2); } .vm-kv.vm-used h3 .uc-range button:first-child { border-left: 0; } .vm-kv.vm-used h3 .uc-range button:hover { text-decoration: none; color: var(--text); } .vm-kv.vm-used h3 .uc-range button[aria-pressed="true"] { background: var(--green); color: var(--on-mark, #04130c); } .vm-usage { display: flex; min-height: 262px; padding: 10px 12px 12px 6px; } .vm-usage .uc-key { padding-left: 6px; } .vm-usage .uc-key small { margin-left: 0; }`}</style>
        <div className="vm-pane" hidden={tab !== 'summary'}>
          <div className="vm-boxes">
            <section>
              <h3>CPU</h3>
              {isOn(vm) && read.usage
                ? <p><b>{Math.round(vm.cpu)}</b> % of {vm.cpus} vCPU</p>
                : <p><b>{vm.cpus}</b> vCPU assigned</p>}
              <Trend data={trail} dataKey="cpu" color="var(--blue)" />
            </section>
            <section>
              <h3>Memory</h3>
              {isOn(vm) && memUsed > 0 && memTotal > 0
                ? <p><b>{fmtMem(memUsed).split(' ')[0]}</b> {fmtMem(memUsed).split(' ')[1]} of {fmtMem(memTotal)}</p>
                : <p><b>{fmtMem(memTotal).split(' ')[0]}</b> {fmtMem(memTotal).split(' ')[1] || ''} assigned</p>}
              <Trend data={trail} dataKey="mem" color="var(--purple)" />
            </section>
          </div>
          <section className="vm-kv vm-used">
            <h3>What it used<RangePicker value={range} onChange={setRange} /></h3>
            <div className="vm-usage">
              <UsageChart answer={usage.answer} failed={usage.failed} range={range} marks={marksFor(alertRules, 'vm', [vm.name, vm.id])}
                none="Nothing is kept of what it used: it has not run in the last thirty days, or the node that kept it is not answering." />
            </div>
          </section>
          {sections.map(([title, rows]) => (
            <section className="vm-kv" key={title}>
              <h3>{title}</h3>
              <dl>
                {rows.map(([k, v, how, copy]) => <div key={k}><dt>{k}</dt><dd className={how || ''}>{v}</dd>{copy ? <Copy text={copy} what={k} /> : null}</div>)}
              </dl>
            </section>
          ))}
          {events && events.length > 0 && (
            <section className="vm-kv vm-history">
              <h3>Last events <button type="button" onClick={() => setTab('history')}>All history</button></h3>
              <EventList events={events.slice(0, 3)} />
            </section>
          )}
        </div>
        <div className="vm-pane" hidden={tab !== 'disks'}>
          <VmDisks vm={vm} admin={admin} onVolumes={setVolumes} />
        </div>
        <div className="vm-pane" hidden={tab !== 'network'}>
          <VmNics vm={vm} admin={admin} />
        </div>
        <div className="vm-pane" hidden={tab !== 'snapshots'}>
          <VmSnapshots vm={vm} admin={admin} openTake={takeAsked} onList={setSnapList} onClone={(s) => ask('clone', s.id)} onChanged={onChanged} />
        </div>
        <div className="vm-pane" hidden={tab !== 'firewall'}>
          <VmGroups vm={vm} />
        </div>
        <div className="vm-pane vm-history" hidden={tab !== 'history'}>
          {events && events.length > 0 ? <EventList events={events} /> : <p className="vm-note">{events ? 'Nothing is written about it yet.' : 'Asking the node'}</p>}
        </div>
      </div>
      {tab === 'console' && vm.display && (
        <div className="vm-faces">
          <style>{SCREEN_CSS}</style>
          <div className="vm-seg" role="group" aria-label="Which console">
            <button className={screen ? 'on' : ''} aria-pressed={screen} onClick={() => setFace('screen')}>Screen</button>
            <button className={screen ? '' : 'on'} aria-pressed={!screen} onClick={() => setFace('serial')}>Serial port</button>
          </div>
        </div>
      )}
      {tab === 'console' && screen && <VmScreen vm={vm} on={isOn(vm)} />}
      {tab === 'console' && !screen && (
        <div className="vm-console">
          <pre ref={termRef} className="term">{lines.length ? lines.join('\n') : isOn(vm) ? 'Waiting for output from the serial console.' : 'This virtual machine is stopped.'}</pre>
          {live ? (
            <form className="vm-send" onSubmit={send}>
              <input value={typed} onChange={e => setTyped(e.target.value)} placeholder="Type a line and press Enter"
                aria-label="Send a line to the serial console" autoComplete="off" spellCheck={false} />
              <button className="vm-btn" type="submit">Send</button>
            </form>
          ) : (
            <p>Serial console output. Reading only.</p>
          )}
        </div>
      )}
    </aside>
  )
}

// ── What the list adds up to ──────────────────────────────────────────────
// Only what the machines themselves say: how many, what they were given
// and where they are. What a node has left is on the Nodes page.
function Summary({ list, running, stopped, recovering, unknown, clustered, nodes, history }) {
  if (list === null) return <p className="vm-note" style={{ marginBottom: 12 }}>Asking the node</p>
  const cpus = list.reduce((a, v) => a + (Number(v.cpus) || 0), 0)
  const mem = list.reduce((a, v) => a + (Number(v.mem) || 0), 0)
  const per = {}
  list.forEach(v => { if (v.node && v.node !== '—') per[v.node] = (per[v.node] || 0) + 1 })
  const where = Object.entries(per).sort((a, b) => a[0].localeCompare(b[0], undefined, { numeric: true }))
  const most = Math.max(1, ...where.map(([, c]) => c))
  // What the nodes say they are using, when they say it.
  const threads = nodes.reduce((a, n) => a + (n.cores || 0), 0)
  const cpuNow = nodes.some(n => n.cpu > 0) ? nodes.reduce((a, n) => a + (n.cpu || 0), 0) / nodes.length : null
  const memAll = nodes.reduce((a, n) => a + (n.ram || 0), 0)
  const memNow = nodes.reduce((a, n) => a + (n.memUsedGib || 0), 0)
  const gib = (x) => x.toFixed(x < 10 ? 1 : 0)
  const others = list.length - running - stopped
  return (
    <div className="eds-metrics">
      <Card name="Virtual machines" icon={ICON.vm} color="var(--green)" value={list.length}
        note={`${running} running · ${stopped} stopped${recovering ? ` · ${recovering} recovering` : ''}${unknown ? ` · ${unknown} unknown` : ''}`}>
        {list.length > 0 && (
          <div className="eds-split-bar" role="img" aria-label={`${running} running, ${stopped} stopped${others ? `, ${others} other` : ''}`}>
            {running > 0 && <i style={{ flex: running, background: 'var(--green)' }} />}
            {others > 0 && <i style={{ flex: others, background: 'var(--amber)' }} />}
            {stopped > 0 && <i style={{ flex: stopped, background: 'var(--line2)' }} />}
          </div>
        )}
      </Card>
      {cpuNow !== null ? (
        <Card name="CPU in use" icon={ICON.cpu} color="var(--blue)" value={Math.round(cpuNow)} unit="%" pct={cpuNow}
          note={`${cpus} vCPU assigned${threads ? ` on ${threads} threads` : ''}`}>
          <Trend data={history} dataKey="cpu" color="var(--blue)" />
        </Card>
      ) : (
        <Card name="vCPU assigned" icon={ICON.cpu} color="var(--blue)" value={cpus} note={`across ${list.length === 1 ? '1 machine' : `${list.length} machines`}`} />
      )}
      {memAll > 0 ? (
        <Card name="Memory in use" icon={ICON.mem} color="var(--purple)" value={gib(memNow)} unit=" GiB" pct={(memNow / memAll) * 100}
          note={`of ${memAll} GiB · ${gib(mem / 1024)} assigned`}>
          <Trend data={history} dataKey="mem" color="var(--purple)" />
        </Card>
      ) : (
        <Card name="Memory assigned" icon={ICON.mem} color="var(--purple)" value={mem ? fmtMem(mem).split(' ')[0] : '0'} unit={` ${mem ? fmtMem(mem).split(' ')[1] : 'MiB'}`} note={`across ${list.length === 1 ? '1 machine' : `${list.length} machines`}`} />
      )}
      {clustered && where.length > 0 && (
        <section className="eds-metric" style={{ '--c': 'var(--teal)' }}>
          <h2>Machines per node<i aria-hidden="true">{draw(ICON.nodes, 18)}</i></h2>
          <dl className="eds-per">
            {where.slice(0, 4).map(([n, c]) => (
              <div key={n}><dt>{n}</dt><dd><i><b style={{ width: `${(c / most) * 100}%` }} /></i><span>{c}</span></dd></div>
            ))}
          </dl>
          {where.length > 4 && <p className="eds-metric-note">and {where.length - 4} more, on the Nodes page</p>}
        </section>
      )}
    </div>
  )
}

// ── The columns of the list ───────────────────────────────────────────────
// What each shows and what it is put in order by. The name is always
// there; the rest can be hidden, and some are hidden until asked for.
// Whether any machine says what it is using. In a cluster the list comes
// from the registry, which holds no readings: then a nought is not a
// measure, and none is shown as one.
const read = { usage: false }
// How long it has been up: what the node counts, or since it was started.
const upOf = (vm) => {
  if (vm.uptime && vm.uptime !== '—') return vm.uptime
  const since = Date.now() - new Date(vm.startedAt || 0).getTime()
  if (!vm.startedAt || !(since > 0)) return '—'
  const m = Math.floor(since / 60000), h = Math.floor(m / 60), d = Math.floor(h / 24)
  return d ? `${d}d ${h % 24}h` : h ? `${h}h ${m % 60}m` : `${m}m`
}
const ipKey = (vm) => {
  const parts = String(vm.ip || '').split('.').map(Number)
  return parts.length === 4 && parts.every(n => Number.isInteger(n)) ? parts.reduce((a, n) => a * 256 + n, 0) : Number.MAX_SAFE_INTEGER
}
const COLUMNS = [
  { id: 'name', label: 'Name', fixed: true, key: v => (v.name || '').toLowerCase(), cell: v => <><span className={isOn(v) ? 'vm-name on' : 'vm-name'}>{draw(ICON.vm, 15)}{v.name}</span><AlertMark kind="vm" subject={v.id} name={v.name} /></> },
  { id: 'state', label: 'State', key: v => stateOf(v).label, cell: v => <State vm={v} /> },
  { id: 'node', label: 'Node', clustered: true, key: v => String(v.node || ''), cell: v => v.node },
  { id: 'cpus', label: 'vCPU', cls: 'n', key: v => Number(v.cpus) || 0, cell: v => v.cpus },
  { id: 'cpu', label: 'CPU', key: v => (isOn(v) ? Number(v.cpu) || 0 : -1), cell: v => (isOn(v) && read.usage ? <Bar pct={v.cpu} color="var(--blue)" /> : <span className="vm-none" title={isOn(v) ? 'Its node does not say how much it uses' : undefined}>—</span>) },
  { id: 'mem', label: 'Memory', key: v => Number(v.mem) || 0, cell: v => (isOn(v) && v.mem_used_mib > 0 && v.mem > 0
      ? <Bar pct={(v.mem_used_mib / v.mem) * 100} color="var(--purple)" text={`${fmtMem(Math.round(v.mem_used_mib))} / ${fmtMem(v.mem)}`} />
      : <span className="vm-mem">{fmtMem(v.mem)}</span>) },
  { id: 'ip', label: 'Address', cls: 'm', key: ipKey, cell: v => v.ip },
  { id: 'network', label: 'Network', off: true, key: v => String(v.network || ''), cell: v => v.network || 'Internal' },
  { id: 'boot', label: 'Boot', cls: 'd', off: true, key: v => bootOf(v), cell: v => bootOf(v) },
  { id: 'up', label: 'Up', cls: 'n2', off: true, key: v => (isOn(v) ? Number(v.uptime_secs) || 0 : -1), cell: v => (isOn(v) ? upOf(v) : '—') },
  { id: 'created', label: 'Created', cls: 'n2', off: true, key: v => new Date(v.createdAt || 0).getTime() || 0, cell: v => fmtDate(v.createdAt) },
  { id: 'id', label: 'Identifier', cls: 'm', off: true, key: v => String(v.id), cell: v => v.id },
]
const saved = (name, otherwise) => { try { return JSON.parse(localStorage.getItem(name)) ?? otherwise } catch { return otherwise } }
const keep = (name, value) => { try { localStorage.setItem(name, JSON.stringify(value)) } catch {} }

// Which columns are shown: a button and its list of ticks.
function ColumnsMenu({ columns, hidden, onToggle, onReset }) {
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
  return (
    <div className="vm-cols" ref={box}>
      <button type="button" className="vm-btn" aria-haspopup="true" aria-expanded={open} onClick={() => setOpen(o => !o)}>
        <svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true"><rect x="2" y="2.5" width="12" height="11" rx="1.500"/><path d="M6 2.500v11M10 2.500v11"/></svg>
        Columns
      </button>
      {open && (
        <div className="vm-cols-list" role="group" aria-label="Columns shown">
          {columns.filter(c => !c.fixed).map(c => (
            <label key={c.id}><input type="checkbox" checked={!hidden.includes(c.id)} onChange={() => onToggle(c.id)} /><span>{c.label}</span></label>
          ))}
          <button type="button" onClick={onReset}>Back to the usual ones</button>
        </div>
      )}
    </div>
  )
}

// ── The list ──────────────────────────────────────────────────────────────
export default function VMs() {
  const { showToast, membership, nodes, history } = useApp()
  // The members of the cluster, named as the Nodes page names them.
  const members = (membership?.members || []).map(m => ({
    id: String(m.id),
    addr: m.addr,
    name: nodes.find(n => String(n.clusterId) === String(m.id))?.name || hostOf(m.addr),
    active: m.responding !== false,
  }))
  const clustered = members.length > 1
  const [vms, setVms] = useState(null)   // null until the node answers
  const [failed, setFailed] = useState('')
  const [selectedId, setSelectedId] = useState(null)
  const [search, setSearch] = useState('')
  const [filter, setFilter] = useState('all')
  const [creating, setCreating] = useState(false)
  // Which node's machines are listed: '' for every node.
  const [onNode, setOnNode] = useState('')
  // The machines ticked, to do one thing with several.
  const [picked, setPicked] = useState([])
  const [working, setWorking] = useState(false)
  // What each running machine was using at every reading since this page
  // was opened: the node keeps no history of it.
  const trail = useRef({})
  // The part of the panel a row's button asks for.
  const [want, setWant] = useState(null)
  const [panel, setPanel] = useState(() => { const w = saved('caiman_vm_panel', null); return typeof w === 'number' ? w : null })
  const widen = (w) => { const next = w === null ? null : Math.round(Math.max(340, Math.min(820, w))); setPanel(next); keep('caiman_vm_panel', next) }
  // The order of the list and the columns hidden, kept in this browser.
  const [sort, setSort] = useState(() => { const s = saved('caiman_vm_sort', null); return s && COLUMNS.some(c => c.id === s.by) ? s : { by: 'name', down: false } })
  const usual = COLUMNS.filter(c => c.off).map(c => c.id)
  const [hidden, setHidden] = useState(() => { const h = saved('caiman_vm_shown', null); return Array.isArray(h) ? h : usual })
  const sortBy = (id) => setSort(s => { const next = { by: id, down: s.by === id ? !s.down : false }; keep('caiman_vm_sort', next); return next })
  const toggle = (id) => setHidden(h => { const next = h.includes(id) ? h.filter(x => x !== id) : [...h, id]; keep('caiman_vm_shown', next); return next })
  // Sent here from the search in the top bar: open that machine.
  useEffect(() => {
    const open = () => { const id = takeJump('vm'); if (id) { setSearch(''); setFilter('all'); setSelectedId(id) } }
    open()
    window.addEventListener('caiman:jump', open)
    return () => window.removeEventListener('caiman:jump', open)
  }, [])
  const cluster = getActiveCluster()
  const admin = isAdmin()

  const load = async () => {
    try {
      const data = await apiCall('GET', '/api/vms')
      const now = Array.isArray(data) ? data.map(normalizeVm) : []
      const at = Date.now(), t = trail.current
      Object.keys(t).forEach(id => { if (!now.some(v => v.id === id && isOn(v))) delete t[id] })
      now.filter(isOn).forEach(v => {
        const line = (t[v.id] ||= [])
        line.push({ t: at, cpu: Number(v.cpu) || 0, mem: v.mem_used_mib > 0 && v.mem > 0 ? (v.mem_used_mib / v.mem) * 100 : null })
        if (line.length > 120) line.shift()
      })
      setVms(now)
      setFailed('')
    } catch (e) {
      setFailed(e.message)
    }
  }

  useEffect(() => {
    load()
    const t = setInterval(load, 5000)
    window.addEventListener('caiman:cluster-changed', load)
    return () => { clearInterval(t); window.removeEventListener('caiman:cluster-changed', load) }
  }, [cluster?.id])

  const list = vms || []
  const running = list.filter(isOn).length
  const unknown = list.filter(isUnknown).length
  const recovering = list.filter(isRecovering).length
  const stopped = list.length - running - unknown - recovering
  const columns = COLUMNS.filter(c => !c.clustered || clustered)
  const cols = columns.filter(c => c.fixed || !hidden.includes(c.id))
  const order = columns.find(c => c.id === sort.by) || columns[0]
  const word = search.trim().toLowerCase()
  const shown = list.filter(v =>
    (filter === 'all' || (filter === 'on' ? isOn(v) : !isOn(v) && !isUnknown(v) && !isRecovering(v))) &&
    (!onNode || v.node === onNode) &&
    (!word || [v.name, v.ip, v.id, v.node].some(t => String(t || '').toLowerCase().includes(word))))
    .sort((a, b) => {
      const [x, y] = [order.key(a), order.key(b)]
      const first = typeof x === 'number' && typeof y === 'number' ? x - y : String(x).localeCompare(String(y), undefined, { numeric: true })
      return (sort.down ? -first : first) || (a.name || '').localeCompare(b.name || '', undefined, { numeric: true })
    })
  read.usage = list.some(v => isOn(v) && (Number(v.cpu) > 0 || v.mem_used_mib > 0))
  const selected = list.find(v => v.id === selectedId)
  const places = [...new Set(list.map(v => v.node).filter(n => n && n !== '—'))].sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
  // Only what is still in the list stays ticked.
  const ticked = list.filter(v => picked.includes(v.id))
  const allShown = shown.length > 0 && shown.every(v => picked.includes(v.id))
  const tick = (id) => setPicked(p => p.includes(id) ? p.filter(x => x !== id) : [...p, id])
  const settled = (v) => !isUnknown(v) && !isRecovering(v)
  const fits = {
    start: ticked.filter(v => settled(v) && !isOn(v)),
    stop: ticked.filter(v => isOn(v) && !isPaused(v)),
    reboot: ticked.filter(v => isOn(v) && !isPaused(v)),
  }

  const DONE = {
    start: 'started', stop: 'asked to shut down', reboot: 'asked to shut down, to be started again', 'force-stop': 'stopped', reset: 'reset',
    pause: 'paused', continue: 'continued', suspend: 'suspended to disk', resize: 'changed', delete: 'deleted',
  }
  const act = async (type, vm, more) => {
    try {
      if (type === 'move') {
        const moved = await apiCall('POST', `/api/vms/${vm.id}/move`, more)
        showToast(`${vm.name} moved to ${members.find(m => m.addr === more.node)?.name || hostOf(more.node)}${moved?.live ? `, stopped for ${moved.awayMs} ms` : moved?.carried ? `, away ${(moved.awayMs / 1000).toFixed(1)} s` : ''}`)
      } else if (type === 'send') {
        const { called, ...body } = more
        const sent = await apiCall('POST', `/api/vms/${vm.id}/send`, body)
        const mib = (b) => `${fmtMem(Math.max(1, Math.round((b || 0) / 1048576)))}`
        const figures = `${sent?.sentBytes ? mib(sent.sentBytes) : 'nothing but empty space'} sent of ${mib(sent?.bytes)}, in ${Math.max(1, Math.round(sent?.seconds || 0))} s${sent?.address ? `, address ${sent.address}` : ''}`
        if (sent?.handedOver && sent?.deletedHere) {
          showToast(`${vm.name} runs in ${called} now: ${mib(sent.bytes)} of disk, ${mib(sent.sentBytes)} sent, in ${Math.max(1, Math.round(sent.seconds || 0))} s. It was stopped ${sent.stoodStillMs ?? 0} ms as it was handed over${sent.settledThere === false ? `. ${called} did not answer to take it as its own: it shows there as switched off until it does` : ''}`, sent.settledThere === false ? 'error' : undefined)
          setSelectedId(null)
        } else if (sent?.clone) showToast(`A copy of ${vm.name} is in ${called}, switched off: ${figures}`)
        else if (sent?.deletedHere) { showToast(`${vm.name} is in ${called} now, switched off: ${figures}`); setSelectedId(null) }
        else showToast(`${vm.name} is in ${called} now, but could not be deleted here: ${sent?.notDeletedBecause || 'no reason given'}. Delete it by hand and do not start it`, 'error')
      } else if (type === 'clone') {
        const made = await apiCall('POST', `/api/vms/${vm.id}/clone`, more)
        showToast(`${vm.name} cloned as ${made?.name || more.name}`)
        if (made?.id) setSelectedId(made.id)
      } else if (type === 'rules') {
        const now = await apiCall('PUT', `/api/vms/${vm.id}/placement`, more)
        const on = now?.onlyOn?.length ? `only on ${now.onlyOn.join(', ')}` : 'on any node'
        showToast(`${vm.name} may be ${on}${now?.apart ? `, apart from the group ${now.apart}` : ''}`)
      } else {
        if (type === 'delete') await apiCall('DELETE', `/api/vms/${vm.id}`)
        else if (type === 'resize') await apiCall('PUT', `/api/vms/${vm.id}`, more)
        else await apiCall('POST', `/api/vms/${vm.id}/${type}`)
        if (type === 'delete') { setSelectedId(null); setPicked(p => p.filter(x => x !== vm.id)) }
        showToast(type === 'resize' && more?.name ? `${vm.name} is now called ${more.name}` : `${vm.name} ${DONE[type]}`)
      }
      await load()
    } catch (e) {
      showToast(`${vm.name}: ${e.message}`, 'error')
    }
  }

  // One thing done with every ticked machine it can be done with, one
  // after another: each says how it went.
  const several = async (type) => {
    setWorking(true)
    for (const vm of fits[type]) await act(type, vm)
    setWorking(false)
  }

  return (
    <div className={selected ? 'vm vm-split' : 'vm'} style={selected && panel ? { '--panel-w': `${panel}px` } : undefined}>
      <style>{CSS}</style>

      <div className="vm-main">
        <header className="vm-head"><h1 className="shown">Virtual machines</h1></header>

        <Summary list={vms} running={running} stopped={stopped} recovering={recovering} unknown={unknown} clustered={clustered} nodes={nodes} history={history} />

        {failed && <p className="vm-error" role="alert">The list could not be refreshed: {failed}</p>}

        <div className="vm-card">
          <div className="vm-tools">
            <input type="search" value={search} onChange={e => setSearch(e.target.value)} placeholder="Filter by name or address" aria-label="Filter by name or address" />
            <div className="vm-seg">
              {[['all', `All ${list.length}`], ['on', `Running ${running}`], ['off', `Stopped ${stopped}`]].map(([k, label]) => (
                <button key={k} className={filter === k ? 'on' : ''} aria-pressed={filter === k} onClick={() => setFilter(k)}>{label}</button>
              ))}
            </div>
            {places.length > 1 && (
              <select value={onNode} onChange={e => setOnNode(e.target.value)} aria-label="Node">
                <option value="">Any node</option>
                {places.map(n => <option key={n} value={n}>{n}</option>)}
              </select>
            )}
            <span className="vm-gap" />
            <ColumnsMenu columns={columns} hidden={hidden} onToggle={toggle} onReset={() => { setHidden(usual); keep('caiman_vm_shown', usual) }} />
            {admin && <button className="vm-btn primary" onClick={() => setCreating(true)}>New VM</button>}
          </div>

          {admin && ticked.length > 0 && (
            <div className="vm-picked" role="toolbar" aria-label="What to do with the ticked machines">
              <b>{ticked.length} selected</b>
              <button className="vm-btn" disabled={working || fits.start.length === 0} onClick={() => several('start')} title={fits.start.length === ticked.length ? 'Starts them' : `Starts the ${fits.start.length} that are stopped`}>{draw(ICON.play, 14)}Start</button>
              <button className="vm-btn" disabled={working || fits.stop.length === 0} onClick={() => several('stop')} title={fits.stop.length === ticked.length ? 'Asks their systems to shut down' : `Asks the ${fits.stop.length} that are running to shut down`}>{draw(ICON.power, 14)}Shut down</button>
              <button className="vm-btn" disabled={working || fits.reboot.length === 0} onClick={() => several('reboot')} title="Asks their systems to shut down, and starts them again">{draw(ICON.restart, 14)}Restart</button>
              {ticked.length === 1 && <button className="vm-btn" onClick={() => setSelectedId(ticked[0].id)}>{draw(ICON.open, 14)}Details</button>}
              <span className="vm-gap" />
              <button className="vm-link" onClick={() => setPicked([])}>Clear</button>
            </div>
          )}

          {vms === null && !failed ? <p className="vm-empty">Asking the node</p> : shown.length === 0 ? (
            <p className="vm-empty">
              {list.length === 0
                ? (admin ? 'No virtual machines yet. Create the first one with New VM.' : clustered ? 'No virtual machines in this cluster.' : 'No virtual machines on this node.')
                : 'No virtual machine matches.'}
            </p>
          ) : (
            <div className="vm-scroll">
              <table className="vm-table">
                <thead>
                  <tr>
                    {admin && <th className="vm-check"><input type="checkbox" checked={allShown} ref={el => { if (el) el.indeterminate = !allShown && shown.some(v => picked.includes(v.id)) }}
                      onChange={() => setPicked(p => allShown ? p.filter(id => !shown.some(v => v.id === id)) : [...new Set([...p, ...shown.map(v => v.id)])])} aria-label="Select every machine listed" /></th>}
                    {cols.map(c => (
                      <th key={c.id} className={c.cls === 'n' ? 'n' : ''} aria-sort={sort.by === c.id ? (sort.down ? 'descending' : 'ascending') : 'none'}>
                        <button type="button" onClick={() => sortBy(c.id)} title={`Sort by ${c.label.toLowerCase()}`}>
                          {c.label}
                          <svg viewBox="0 0 10 12" width="8" height="10" aria-hidden="true" className={sort.by === c.id ? (sort.down ? 'down' : 'up') : ''}><path d="M5 1 8.500 5h-7z" className="a"/><path d="M5 11 1.500 7h7z" className="b"/></svg>
                        </button>
                      </th>
                    ))}
                    {admin && <th className="vm-acts"><span>Actions</span></th>}
                  </tr>
                </thead>
                <tbody>
                  {shown.map(vm => (
                    <tr key={vm.id} className={(vm.id === selectedId ? 'on' : '') + (picked.includes(vm.id) ? ' picked' : '')} tabIndex={0} aria-selected={vm.id === selectedId}
                      onClick={() => { setWant(null); setSelectedId(vm.id === selectedId ? null : vm.id) }}
                      onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setSelectedId(vm.id) } }}>
                      {admin && <td className="vm-check" onClick={e => e.stopPropagation()} onKeyDown={e => e.stopPropagation()}>
                        <input type="checkbox" checked={picked.includes(vm.id)} onChange={() => tick(vm.id)} aria-label={`Select ${vm.name}`} /></td>}
                      {cols.map(c => <td key={c.id} className={c.cls || ''}>{c.cell(vm)}</td>)}
                      {admin && <td className="vm-acts" onClick={e => e.stopPropagation()} onKeyDown={e => e.stopPropagation()}>
                        {isOn(vm) && !isPaused(vm) ? (
                          <button title={`Shut down ${vm.name}: asks its system to`} aria-label={`Shut down ${vm.name}`} onClick={() => act('stop', vm)}>{draw(ICON.power, 14)}</button>
                        ) : settled(vm) && !isOn(vm) ? (
                          <button className="go" title={`Start ${vm.name}`} aria-label={`Start ${vm.name}`} onClick={() => act('start', vm)}>{draw(ICON.play, 14)}</button>
                        ) : <button disabled aria-hidden="true">{draw(ICON.power, 14)}</button>}
                        <button title={`Console of ${vm.name}`} aria-label={`Console of ${vm.name}`} disabled={!settled(vm)} onClick={() => { setSelectedId(vm.id); setWant(w => ({ id: vm.id, tab: 'console', n: (w?.n || 0) + 1 })) }}>{draw(ICON.term, 14)}</button>
                      </td>}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {vms !== null && (
            <p className="vm-foot">
              {shown.length === list.length ? (list.length === 1 ? '1 machine' : `${list.length} machines`) : `${shown.length} of ${list.length} machines`}
              {shown.length > 1 && ` · Sorted by ${order.label === 'vCPU' || order.label === 'CPU now' ? order.label : order.label.toLowerCase()}${sort.down ? ', last first' : ''}`}
            </p>
          )}
        </div>
      </div>

      {selected && <Detail vm={selected} admin={admin} members={members} trail={trail.current[selected.id]} want={want} onWidth={widen} onAction={act} onChanged={load} onClose={() => setSelectedId(null)} />}
      {creating && <NewVm members={members} onClose={() => setCreating(false)} onCreated={(vm) => { showToast(`${vm.name} created`); load(); setSelectedId(vm.id) }} />}
    </div>
  )
}

const CSS = `
${EDS_CSS}
.vm { height: 100%; display: grid; grid-template-columns: minmax(0, 1fr); background: var(--bg); color: var(--text);
  font-family: Inter, system-ui, sans-serif; font-size: 13px; line-height: 1.45; }
.vm-split { grid-template-columns: minmax(0, 1fr) clamp(340px, var(--panel-w, 420px), 62%); }
.vm-split .vm-main { padding-right: 12px; }
.vm h1, .vm h2, .vm h3, .vm p, .vm dl, .vm dd, .vm pre { margin: 0; }
.vm [hidden] { display: none !important; }
.vm-main { overflow-y: auto; padding: 16px 20px 24px; min-width: 0; }
.vm-head { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }

/* What the list adds up to: a card for each figure, with its drawing,
   its trend where the nodes say what they use, and a line under it. */

.vm-btn { display: inline-flex; align-items: center; justify-content: center; gap: 6px; font: inherit; font-size: 13px; font-weight: 500; color: var(--text); background: var(--panel); border: 1px solid var(--line2);
  border-radius: 6px; padding: 0 11px; height: 28px; cursor: pointer; white-space: nowrap; }
.vm-btn svg { color: var(--dim); flex: none; }
.vm-btn:hover:not(:disabled) { background: var(--panel2); }
.vm-btn:disabled { opacity: .5; cursor: default; }
.vm-btn.primary { background: var(--green); border-color: var(--green); color: var(--on-green); font-weight: 600; }
.vm-btn.primary svg, .vm-btn.strong svg { color: inherit; }
.vm-btn.primary:hover:not(:disabled) { background: var(--green); filter: brightness(1.08); }
.vm-btn.strong { background: var(--text); border-color: var(--text); color: var(--bg); font-weight: 600; }
.vm-btn.strong:hover:not(:disabled) { background: var(--text); filter: brightness(.92); }
.vm-btn.danger { color: var(--red); border-color: color-mix(in srgb, var(--red) 45%, transparent); }
.vm-btn.danger:hover:not(:disabled) { border-color: var(--red); }
.vm-btn.danger.solid { background: var(--red); border-color: var(--red); color: var(--bg); font-weight: 600; }
.vm-link { font: inherit; font-size: 12.5px; color: var(--green); background: none; border: 0; padding: 2px 4px; cursor: pointer; text-decoration: underline; text-underline-offset: 2px; }
.vm button:focus-visible, .vm input:focus-visible, .vm select:focus-visible, .vm-table tr:focus-visible, .vm-grip:focus-visible { outline: 2px solid var(--green); outline-offset: 1px; }
.vm-table tr:focus-visible { outline-offset: -2px; }

.vm input, .vm select { font: inherit; font-size: 13px; color: var(--text); background: var(--panel); border: 1px solid var(--line2); border-radius: 6px; padding: 5px 9px; min-width: 0; }
.vm input[type="checkbox"] { width: 15px; height: 15px; padding: 0; margin: 0; accent-color: var(--green); cursor: pointer; flex: none; }
.vm input::placeholder { color: var(--faint); }
.vm-seg { display: inline-flex; gap: 6px; }
.vm-seg button { font: inherit; font-size: 12.5px; font-weight: 500; color: var(--dim); background: transparent; border: 1px solid var(--line2); border-radius: 14px; height: 26px; padding: 0 11px; cursor: pointer; white-space: nowrap; font-variant-numeric: tabular-nums; }
.vm-seg button:hover { color: var(--text); background: var(--panel2); }
.vm-seg button.on { background: color-mix(in srgb, var(--green) 14%, transparent); border-color: color-mix(in srgb, var(--green) 60%, transparent); color: var(--nav-on-text); font-weight: 600; }

/* The list: its tools, its rows and its count in one frame. */
.vm-card { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; }
.vm-tools { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 10px 12px; }
.vm-tools input[type="search"] { flex: 1 1 130px; max-width: 230px; height: 28px; padding-top: 0; padding-bottom: 0; background: var(--bg); }
.vm-tools select { height: 28px; padding-top: 0; padding-bottom: 0; background: var(--panel); }
.vm-gap { flex: 1; }
.vm-picked { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; padding: 7px 12px; background: color-mix(in srgb, var(--green) 9%, var(--panel)); border-top: 1px solid color-mix(in srgb, var(--green) 30%, var(--line)); }
.vm-picked b { font-weight: 600; margin-right: 6px; font-variant-numeric: tabular-nums; }
.vm-picked .vm-btn { height: 26px; padding: 0 9px; }
.vm-cols { position: relative; }
.vm-cols-list { position: absolute; z-index: 20; top: calc(100% + 4px); right: 0; min-width: 190px; background: var(--panel); border: 1px solid var(--line2); border-radius: 8px; box-shadow: var(--shadow); padding: 4px; }
.vm-cols-list label { display: flex; align-items: center; gap: 8px; padding: 5px 8px; border-radius: 5px; cursor: pointer; }
.vm-cols-list label:hover { background: var(--panel2); }
.vm-cols-list span { flex: 1; white-space: nowrap; }
.vm-cols-list button { width: 100%; font: inherit; font-size: 12.5px; color: var(--dim); background: transparent; border: 0; border-top: 1px solid var(--line); margin-top: 4px; padding: 7px 8px 5px; text-align: left; cursor: pointer; }
.vm-cols-list button:hover { color: var(--text); }
.vm-scroll { overflow: auto; max-height: calc(100vh - 120px); }
/* The headings stay in sight while a long list scrolls under them. */
.vm-table thead th { position: sticky; top: 0; z-index: 2; box-shadow: inset 0 1px 0 var(--line), inset 0 -1px 0 var(--line); }
.vm-table thead th.vm-acts { z-index: 3; }
.vm-table { width: 100%; border-collapse: collapse; }
.vm-table th { text-align: left; font-size: 11px; font-weight: 600; letter-spacing: 0.07em; text-transform: uppercase; color: var(--dim); background: var(--panel2); padding: 0; height: 32px; white-space: nowrap; }
.vm-table th button { display: inline-flex; align-items: center; gap: 5px; width: 100%; height: 30px; padding: 0 10px; font: inherit; letter-spacing: inherit; text-transform: inherit; color: inherit; background: transparent; border: 0; cursor: pointer; }
.vm-table th.n button { justify-content: flex-end; }
.vm-table th button:hover { color: var(--text); }
.vm-table th button:focus-visible { outline-offset: -2px; }
.vm-table th svg path { fill: var(--line2); }
.vm-table th svg.up .a, .vm-table th svg.down .b { fill: var(--text); }
.vm-table th[aria-sort="ascending"], .vm-table th[aria-sort="descending"] { color: var(--text); }
.vm-table td { padding: 0 10px; height: 34px; border-bottom: 1px solid color-mix(in srgb, var(--line) 60%, transparent); white-space: nowrap; }
.vm-table tbody tr:last-child td { border-bottom: 0; }
.vm-table .vm-check { width: 36px; padding: 0 0 0 12px; }
.vm-table .vm-check input { display: block; }
.vm-table th.vm-acts span { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
.vm-table td.vm-acts { width: 1%; padding: 0 10px 0 4px; }
.vm-table .vm-acts { position: sticky; right: 0; }
.vm-table td.vm-acts { background: var(--panel); box-shadow: -8px 0 8px -8px color-mix(in srgb, var(--bg) 70%, transparent); }
.vm-acts button { width: 24px; height: 24px; display: inline-grid; place-items: center; vertical-align: middle; margin-left: 4px; color: var(--dim); background: transparent; border: 1px solid var(--line2); border-radius: 6px; cursor: pointer; }
.vm-acts button:hover:not(:disabled) { color: var(--text); background: var(--panel2); border-color: var(--faint); }
.vm-acts button.go { color: var(--green); }
.vm-acts button:disabled { opacity: .35; cursor: default; }
.vm-name { display: inline-flex; align-items: center; gap: 8px; font-weight: 600; }
.vm-name svg { color: var(--faint); flex: none; }
.vm-name.on svg { color: var(--green); }
.vm-none, .vm-mem { color: var(--dim); font-variant-numeric: tabular-nums; }
.vm-table .n { text-align: right; font-variant-numeric: tabular-nums; }
.vm-table .n2 { font-variant-numeric: tabular-nums; color: var(--dim); }
.vm-table .m { font-family: 'IBM Plex Mono', monospace; font-size: 12px; color: var(--dim); }
.vm-table .d { color: var(--dim); }
.vm-table tbody tr { cursor: pointer; }
.vm-table tbody tr:hover td { background: var(--panel2); }
.vm-table tbody tr.picked td { background: color-mix(in srgb, var(--green) 5%, var(--panel)); }
.vm-table tbody tr.on td { background: color-mix(in srgb, var(--green) 10%, var(--panel)); }
.vm-table tbody tr.on td:first-child { box-shadow: inset 3px 0 0 var(--green); }
.vm-foot { padding: 8px 12px; border-top: 1px solid var(--line); font-size: 12px; color: var(--dim); font-variant-numeric: tabular-nums; }
.vm-state { display: inline-flex; align-items: center; gap: 6px; height: 20px; padding: 0 8px 0 7px; border-radius: 5px; font-size: 12px; font-weight: 600; white-space: nowrap;
  color: color-mix(in srgb, var(--c) 82%, var(--text)); background: color-mix(in srgb, var(--c) 15%, transparent); }
.vm-state::before { content: ''; width: 7px; height: 7px; border-radius: 50%; background: var(--c); flex: none; }
.vm-state.off { color: var(--dim); background: color-mix(in srgb, var(--dim) 14%, transparent); }
.vm-state.off::before { border-radius: 1px; background: transparent; box-shadow: inset 0 0 0 1.5px var(--faint); }
.vm-empty { color: var(--dim); padding: 22px 14px; max-width: 60ch; border-top: 1px solid var(--line); }
.vm-error { color: var(--red); font-weight: 500; margin: 0 0 12px; }
.vm-note { color: var(--dim); font-size: 13px; }
.vm-note.pad, .vm-error.pad { padding: 12px 16px; margin: 0; border-bottom: 1px solid var(--line); }

/* One machine: who it is, what can be done, and what is known of it,
   each in its own band. */
.vm-detail { position: relative; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; margin: 16px 20px 16px 0; display: flex; flex-direction: column; min-width: 0; overflow: hidden; }
.vm-grip { position: absolute; z-index: 5; left: 0; top: 0; bottom: 0; width: 9px; cursor: col-resize; display: grid; place-items: center; touch-action: none; }
.vm-grip i { width: 3px; height: 34px; border-radius: 2px; background: var(--line2); }
.vm-grip:hover i, .vm-grip:focus-visible i { background: var(--green); }
.vm-detail header { display: flex; align-items: center; gap: 12px; padding: 14px 10px 12px 18px; background: var(--panel2); }
.vm-tile { width: 38px; height: 38px; border-radius: 9px; flex: none; display: grid; place-items: center; color: var(--dim); background: var(--panel); border: 1px solid var(--line2); }
.vm-tile.on { color: var(--green); border-color: color-mix(in srgb, var(--green) 45%, var(--line)); background: color-mix(in srgb, var(--green) 10%, var(--panel)); }
.vm-detail header > div { flex: 1; min-width: 0; }
.vm-detail h2 { font-size: 17px; font-weight: 700; letter-spacing: -0.01em; line-height: 1.25; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.vm-id { font-family: 'IBM Plex Mono', monospace; font-size: 11.5px; color: var(--dim); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.vm-x { background: transparent; border: 0; color: var(--dim); padding: 5px; border-radius: 6px; cursor: pointer; flex: none; }
.vm-x:hover { color: var(--text); background: var(--panel); }
.vm-ops, .vm-confirm { padding: 0 16px 12px 18px; }
.vm-ops { display: flex; gap: 6px; flex-wrap: wrap; position: relative; background: var(--panel2); }
.vm-ops .vm-btn { height: 30px; flex: 1 1 auto; padding: 0 9px; white-space: nowrap; }
.vm-ops .vm-btn.dots { width: 32px; padding: 0; }
.vm-ops .vm-menu { flex: 0 0 auto; display: flex; }
.vm-confirm { padding-top: 12px; border-top: 1px solid var(--line); background: var(--panel2); }
.vm-confirm .vm-pair { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; margin-bottom: 8px; }
.vm-confirm .vm-pair label { margin-bottom: 0; }
.vm-confirm input { width: 100%; }
.vm-menu-open svg { color: var(--dim); }
.vm-menu-list { position: absolute; z-index: 20; top: calc(100% - 8px); left: 18px; right: 16px; max-height: min(70vh, 620px); overflow-y: auto;
  background: var(--panel); border: 1px solid var(--line2); border-radius: 8px; padding: 4px; box-shadow: var(--shadow); }
.vm-menu-list h3 { font-size: 11px; font-weight: 600; letter-spacing: 0.07em; text-transform: uppercase; color: var(--faint); padding: 7px 9px 2px; margin: 0; }
.vm-menu-list [role="group"] + [role="group"] { border-top: 1px solid var(--line); margin-top: 4px; }
.vm-menu-list button { display: grid; gap: 0; width: 100%; text-align: left; font: inherit; color: var(--text); background: transparent; border: 0; border-radius: 5px; padding: 5px 9px; cursor: pointer; }
.vm-menu-list button span { font-size: 13px; font-weight: 500; }
.vm-menu-list button small { font-size: 12px; color: var(--dim); }
.vm-menu-list button:hover:not(:disabled), .vm-menu-list button:focus-visible { background: color-mix(in srgb, var(--green) 12%, transparent); outline: none; }
.vm-menu-list button:focus-visible { box-shadow: inset 0 0 0 2px var(--green); }
.vm-menu-list button.danger span { color: var(--red); }
.vm-menu-list button:disabled { cursor: default; }
.vm-menu-list button:disabled span { opacity: .5; }
.vm-confirm p { margin-bottom: 10px; }
.vm-how { margin-bottom: 12px; }
.vm-how summary { cursor: pointer; font-weight: 500; margin-bottom: 8px; }
.vm-how .vm-seg { display: flex; margin-bottom: 10px; } .vm-how .vm-seg button { flex: 1; }
.vm-confirm label.vm-tick { display: flex; align-items: flex-start; gap: 8px; font-size: 13px; }
.vm-confirm .vm-tick input { margin-top: 3px; }
.vm-ways { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; margin-bottom: 12px; }
.vm-confirm .vm-ways label { display: flex; align-items: flex-start; gap: 8px; margin: 0; padding: 9px 10px; border: 1px solid var(--line2); border-radius: 6px; cursor: pointer; }
.vm-confirm .vm-ways label.on { border-color: var(--green); background: color-mix(in srgb, var(--green) 8%, transparent); }
.vm-confirm .vm-ways input { margin-top: 3px; }
.vm-confirm .vm-ways label > span { display: grid; gap: 2px; font-size: 13px; color: var(--text); }
.vm-ways small { font-size: 12px; color: var(--dim); }
.vm-confirm .vm-stop { display: block; margin: 2px 0 10px; padding: 9px 11px; border: 1px solid color-mix(in srgb, var(--amber) 55%, transparent); border-left-width: 3px; border-radius: 6px; background: color-mix(in srgb, var(--amber) 9%, transparent); font-size: 13px; line-height: 1.45; }
.vm-confirm .vm-stop b { display: block; margin-bottom: 3px; }
.vm-add-there { display: block; margin: 8px 0 6px; }
.vm-add-error { display: block; margin: 0 0 6px; color: var(--red); }
.vm-stop code { display: block; margin: 6px 0; padding: 6px 8px; border-radius: 4px; background: color-mix(in srgb, var(--text) 8%, transparent); font-size: 12.5px; overflow-wrap: anywhere; user-select: all; }
@media (max-width: 560px) { .vm-ways { grid-template-columns: 1fr; } }
.vm-only { border: 0; padding: 0; margin: 0 0 10px; min-width: 0; }
.vm-only legend { padding: 0; margin-bottom: 6px; }
.vm-confirm label { display: grid; gap: 5px; margin-bottom: 8px; }
.vm-confirm label > span { font-size: 12.5px; color: var(--dim); }
.vm-confirm select { width: 100%; }
.vm-confirm div { display: flex; gap: 6px; }
.vm-tabs { display: flex; flex-wrap: wrap; gap: 0 11px; padding: 0 14px 0 16px; border-top: 1px solid var(--line); border-bottom: 1px solid var(--line); flex: none; }
.vm-tabs::-webkit-scrollbar { display: none; }
.vm-tabs button { font: inherit; font-size: 12.5px; font-weight: 500; color: var(--dim); background: transparent; border: 0; border-bottom: 2px solid transparent; margin-bottom: -1px; padding: 10px 1px 8px; cursor: pointer; white-space: nowrap; }
.vm-tabs button:hover { color: var(--text); }
.vm-tabs button.on { color: var(--text); font-weight: 600; border-bottom-color: var(--green); }
.vm-tabs button:focus-visible { outline-offset: -2px; }
.vm-body { flex: 1; overflow-y: auto; padding: 14px 16px 20px 18px; }
.vm-boxes { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 10px; margin-bottom: 12px; }
.vm-boxes section { min-width: 0; border: 1px solid var(--line); border-radius: 8px; overflow: hidden; background: var(--panel); }
.vm-boxes h3, .vm-kv h3 { font-family: 'IBM Plex Mono', monospace; font-size: 11px; font-weight: 500; letter-spacing: 0.08em; text-transform: uppercase; color: var(--dim); padding: 6px 11px; background: var(--panel2); border-bottom: 1px solid var(--line); }
.vm-boxes p { padding: 9px 11px 0; font-size: 12px; color: var(--dim); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.vm-boxes p b { font-size: 22px; font-weight: 700; letter-spacing: -0.02em; color: var(--text); font-variant-numeric: tabular-nums; }
.vm-boxes .eds-trend { height: 30px; margin-top: 4px; }
.vm-kv { margin-bottom: 12px; border: 1px solid var(--line); border-radius: 8px; overflow: hidden; }
.vm-kv h3 { display: flex; align-items: baseline; justify-content: space-between; }
.vm-kv h3 button { font: 500 12px Inter, system-ui, sans-serif; letter-spacing: 0; text-transform: none; color: var(--green); background: none; border: 0; padding: 0; cursor: pointer; }
.vm-kv h3 button:hover { text-decoration: underline; }
.vm-kv dl > div { display: grid; grid-template-columns: 112px minmax(0, 1fr) auto; align-items: center; gap: 10px; min-height: 31px; padding: 4px 6px 4px 11px; border-bottom: 1px solid color-mix(in srgb, var(--line) 55%, transparent); }
.vm-kv dl > div:last-child { border-bottom: 0; }
.vm-kv dt { font-weight: 600; white-space: nowrap; }
.vm-kv dd { color: var(--text); overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
.vm-kv dd.m { font-family: 'IBM Plex Mono', monospace; font-size: 12px; }
.vm-kv.vm-history .ev-list { padding: 2px 11px 6px; }
.vm-history .ev-list h2 { padding: 10px 0 2px; }
.vm-history .ev-row { grid-template-columns: auto 1fr; padding: 5px 0; row-gap: 2px; }
.vm-history .ev-row time { white-space: nowrap; font-size: 12.5px; }
.vm-history .ev-row p { grid-column: 1 / -1; }
.vm-pane > .vd { margin: 0; }
.vm-console { flex: 1; display: flex; flex-direction: column; min-height: 0; }
.vm-faces { padding: 8px 12px 8px 18px; border-bottom: 1px solid var(--line); }
.vm-console pre { flex: 1; overflow: auto; padding: 12px 14px 12px 18px; background: #05080c; color: #3fd39a;
  font-family: 'IBM Plex Mono', monospace; font-size: 12px; line-height: 1.55; white-space: pre-wrap; overflow-wrap: anywhere; }
.vm-send { display: flex; gap: 6px; padding: 8px 12px 8px 18px; border-top: 1px solid var(--line); }
.vm-send input { flex: 1; min-width: 0; font-family: 'IBM Plex Mono', monospace; background: var(--bg); }
.vm-console p { padding: 7px 16px 7px 18px; font-size: 12.5px; color: var(--dim); border-top: 1px solid var(--line); }

.vm-veil { position: fixed; inset: 0; z-index: 200; background: rgba(0,0,0,.55); display: flex; align-items: flex-start; justify-content: center; padding: 5vh 16px; overflow-y: auto; }
.vm-dialog { width: 100%; max-width: 520px; background: var(--panel); border: 1px solid var(--line2); border-radius: 10px; padding: 20px; box-shadow: var(--shadow);
  display: grid; gap: 14px; }
.vm-dialog h2 { font-size: 16px; font-weight: 600; }
.vm-dialog label, .vm-field { display: grid; gap: 5px; font-size: 13px; font-weight: 500; }
.vm-dialog label em { font-style: normal; font-weight: 400; color: var(--dim); }
.vm-dialog label small { font-size: 12.5px; font-weight: 400; color: var(--dim); }
.vm-dialog input:not([type="checkbox"]), .vm-dialog select { background: var(--bg); width: 100%; padding: 6px 9px; }
.vm-dialog .vm-seg { display: flex; } .vm-dialog .vm-seg button { flex: 1; height: 28px; border-radius: 6px; }
.vm-two { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.vm-dialog.wide { max-width: 880px; }
.vm-cols { display: grid; grid-template-columns: 1fr 1fr; gap: 0 28px; align-items: start; }
.vm-cols > section { display: grid; gap: 14px; min-width: 0; }
.vm-cols > section + section { border-left: 1px solid var(--line); padding-left: 28px; }
.vm-cols h3 { margin: 0; font-size: 11px; font-weight: 600; letter-spacing: 0.09em; text-transform: uppercase; color: var(--dim); }
.vm-cols h3 + h3, .vm-cols section > * + h3 { margin-top: 6px; }
@media (max-width: 820px) { .vm-cols { grid-template-columns: 1fr; gap: 14px; } .vm-cols > section + section { border-left: 0; padding-left: 0; border-top: 1px solid var(--line); padding-top: 14px; } }
.vm-actions { display: flex; justify-content: flex-end; gap: 6px; padding-top: 4px; }
.vm-actions .vm-btn { height: 30px; padding: 0 14px; }

@media (max-width: 1000px) {
  .vm-split { grid-template-columns: 1fr; }
  .vm-split .vm-main { display: none; }
  .vm-detail { margin: 0; border: 0; border-radius: 0; }
  .vm-grip { display: none; }
}
@media (max-width: 600px) {
  .vm-main { padding: 12px; }
  .vm-two { grid-template-columns: 1fr; }
}
`
