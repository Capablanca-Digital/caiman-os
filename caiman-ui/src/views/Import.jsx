import { useState, useEffect, useRef } from 'react'
import { useApp } from '../store.jsx'
import { C, alpha, Card, Btn, Scroller, Badge } from '../components/UI.jsx'
import { getActiveCluster } from '../components/clusters/ClusterStore.js'

// ── Sources ───────────────────────────────────────────────────────────────
// The first is the only one that brings a machine over today. The rest can
// be asked what they run, and no more: the API moves no disk from them yet.
const SOURCES = [
  { id: 'image',      label: 'Disk image on the node', icon: 'IM', desc: 'A qcow2 or raw disk already copied to the node', auth: 'image' },
  { id: 'proxmox',    label: 'Proxmox VE',        icon: 'PX', desc: 'List its machines through the Proxmox API',   auth: 'api'  },
  { id: 'vsphere',    label: 'VMware vSphere',     icon: 'VS', desc: 'List its machines through vCenter',           auth: 'api'  },
  { id: 'aws',        label: 'AWS EC2',            icon: 'EC', desc: 'List its instances with AWS credentials',     auth: 'aws'  },
  { id: 'libvirt',    label: 'KVM / libvirt',      icon: 'KV', desc: 'List the machines of a libvirt host',         auth: 'ssh'  },
  { id: 'openstack',  label: 'OpenStack',          icon: 'OS', desc: 'List its servers through the OpenStack API',  auth: 'openstack' },
  { id: 'oraclevm',   label: 'Oracle VM',          icon: 'OV', desc: 'List its machines through Oracle VM Manager', auth: 'api'  },
  { id: 'olvm',       label: 'oVirt / OLVM',       icon: 'oV', desc: 'List its machines through the oVirt API',     auth: 'api'  },
  { id: 'nutanix',    label: 'Nutanix AHV',        icon: 'NX', desc: 'List its machines through Prism Central',     auth: 'api'  },
]

const CHOSEN = 'color-mix(in srgb, var(--green) 7%, var(--panel))'

// The source's initials on a quiet tile, where a picture of its logo would go.
function Mark({ children, size = 36 }) {
  return (
    <span aria-hidden="true" style={{ width:size, height:size, flex:'none', borderRadius: 6, display:'grid', placeItems:'center',
      background:'var(--panel2)', border:`1px solid ${C.brd}`, color:C.dim, fontSize:size > 30 ? 12 : 11, fontWeight:700, letterSpacing:'0.02em' }}>{children}</span>
  )
}

// ── Step components ───────────────────────────────────────────────────────
function StepSource({ onNext }) {
  const [selected, setSelected] = useState(null)
  return (
    <div>
      <div style={{ fontSize:13, color:C.dim, marginBottom:16 }}>Where the virtual machine comes from</div>
      <div style={{ display:'grid', gridTemplateColumns:'repeat(auto-fill, minmax(260px, 1fr))', gap:10, marginBottom:24 }}>
        {SOURCES.map(s => (
          <button key={s.id} onClick={() => setSelected(s.id)}
            aria-pressed={selected === s.id}
            style={{ display:'flex', alignItems:'center', gap:12, padding:'12px 14px', font:'inherit',
              background: selected === s.id ? CHOSEN : C.bg2,
              border: `1px solid ${selected === s.id ? 'var(--green)' : C.brd}`,
              boxShadow: selected === s.id ? 'inset 0 0 0 1px var(--green)' : 'none',
              borderRadius: 6, cursor:'pointer', textAlign:'left' }}>
            <Mark>{s.icon}</Mark>
            <div style={{ flex:1 }}>
              <div style={{ fontSize:13, color:C.txt, fontWeight:600 }}>{s.label}</div>
              <div style={{ fontSize:12, color:C.muted, marginTop:2 }}>{s.desc}</div>
            </div>
            {selected === s.id && <span style={{ color:'var(--green)', fontSize:14, fontWeight:700 }}>✓</span>}
          </button>
        ))}
      </div>
      <Btn primary onClick={() => selected && onNext(SOURCES.find(s => s.id === selected))} disabled={!selected}>
        Continue
      </Btn>
    </div>
  )
}

function StepCredentials({ source, onNext, onBack }) {
  const [form, setForm] = useState({ host:'', user:'', pass:'', port:'', region:'', key:'', secret:'' })
  const set = (k, v) => setForm(f => ({ ...f, [k]: v }))

  const inputStyle = { width:'100%', boxSizing:'border-box', background:'var(--panel)',
    border:`1px solid ${C.brd2}`, color:C.txt, height:36, padding:'0 12px',
    fontSize:13, fontFamily:'Inter, system-ui, sans-serif', borderRadius: 6 }
  const labelStyle = { fontSize:13, fontWeight:500, color:C.txt, marginBottom:6, display:'block' }

  const renderFields = () => {
    if (source.auth === 'api') return (
      <>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>{source.id === 'vsphere' ? 'vCenter URL' : source.id === 'proxmox' ? 'Proxmox host' : 'Address'}</label>
          <input style={inputStyle} placeholder={source.id === 'vsphere' ? 'https://vcenter.company.com' : source.id === 'proxmox' ? 'https://proxmox.local:8006' : 'https://manager.company.com'} value={form.host} onChange={e => set('host', e.target.value)} />
        </div>
        <div style={{ display:'grid', gridTemplateColumns:'1fr 1fr', gap:12, marginBottom:14 }}>
          <div>
            <label style={labelStyle}>Username</label>
            <input style={inputStyle} placeholder={source.id === 'vsphere' ? 'administrator@vsphere.local' : source.id === 'proxmox' ? 'root@pam' : 'admin'} value={form.user} onChange={e => set('user', e.target.value)} />
          </div>
          <div>
            <label style={labelStyle}>Password</label>
            <input style={inputStyle} type="password" placeholder="••••••••" value={form.pass} onChange={e => set('pass', e.target.value)} />
          </div>
        </div>
        {source.id === 'proxmox' && (
          <div style={{ marginBottom:14 }}>
            <label style={labelStyle}>Node name (optional)</label>
            <input style={inputStyle} placeholder="pve" value={form.port} onChange={e => set('port', e.target.value)} />
          </div>
        )}
      </>
    )
    if (source.auth === 'aws') return (
      <>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>AWS Access Key ID</label>
          <input style={inputStyle} placeholder="AKIAIOSFODNN7EXAMPLE" value={form.key} onChange={e => set('key', e.target.value)} />
        </div>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>AWS Secret Access Key</label>
          <input style={inputStyle} type="password" placeholder="••••••••" value={form.secret} onChange={e => set('secret', e.target.value)} />
        </div>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>Region</label>
          <input style={inputStyle} placeholder="us-east-1" value={form.region} onChange={e => set('region', e.target.value)} />
        </div>
      </>
    )
    if (source.auth === 'openstack') return (
      <>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>Keystone URL</label>
          <input style={inputStyle} placeholder="https://openstack.company.com:5000" value={form.host} onChange={e => set('host', e.target.value)} />
        </div>
        <div style={{ display:'grid', gridTemplateColumns:'1fr 1fr', gap:12, marginBottom:14 }}>
          <div>
            <label style={labelStyle}>Username</label>
            <input style={inputStyle} placeholder="admin" value={form.user} onChange={e => set('user', e.target.value)} />
          </div>
          <div>
            <label style={labelStyle}>Password</label>
            <input style={inputStyle} type="password" placeholder="••••••••" value={form.pass} onChange={e => set('pass', e.target.value)} />
          </div>
        </div>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>Project / Tenant</label>
          <input style={inputStyle} placeholder="admin" value={form.port} onChange={e => set('port', e.target.value)} />
        </div>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>Region</label>
          <input style={inputStyle} placeholder="RegionOne" value={form.region} onChange={e => set('region', e.target.value)} />
        </div>
      </>
    )
    if (source.auth === 'ssh') return (
      <>
        <div style={{ marginBottom:14 }}>
          <label style={labelStyle}>Host</label>
          <input style={inputStyle} placeholder="192.168.1.100" value={form.host} onChange={e => set('host', e.target.value)} />
        </div>
        <div style={{ display:'grid', gridTemplateColumns:'1fr 1fr', gap:12, marginBottom:14 }}>
          <div>
            <label style={labelStyle}>SSH User</label>
            <input style={inputStyle} placeholder="root" value={form.user} onChange={e => set('user', e.target.value)} />
          </div>
          <div>
            <label style={labelStyle}>SSH Password / Key</label>
            <input style={inputStyle} type="password" placeholder="••••••••" value={form.pass} onChange={e => set('pass', e.target.value)} />
          </div>
        </div>
      </>
    )
  }

  const canContinue = source.auth === 'aws' ? (form.key && form.secret && form.region) :
    (form.host && form.user && form.pass)

  return (
    <div>
      <div style={{ display:'flex', alignItems:'center', gap:10, marginBottom:20 }}>
        <Mark size={30}>{source.icon}</Mark>
        <div style={{ fontSize:15, fontWeight:700, color:C.txt }}>{source.label}</div>
      </div>
      {renderFields()}
      <div style={{ display:'flex', gap:10, marginTop:8 }}>
        <Btn onClick={onBack}>Back</Btn>
        <Btn primary onClick={() => canContinue && onNext(form)} disabled={!canContinue}>
          List its VMs
        </Btn>
      </div>
    </div>
  )
}

// What the node answered, in its own words when it gave any.
async function ask(cluster, path, body) {
  const res = await fetch(`${cluster.url}${path}`, {
    method: body ? 'POST' : 'GET',
    headers: { 'Content-Type':'application/json', Authorization:`Bearer ${cluster.token}` },
    body: body ? JSON.stringify(body) : undefined,
  })
  const data = await res.json().catch(() => null)
  if (!res.ok) throw new Error((data && data.error) || `The node answered ${res.status}`)
  return data
}

const size = bytes => {
  if (bytes == null) return ''
  const gib = bytes / 2 ** 30
  return gib >= 1 ? `${+gib.toFixed(1)} GiB` : `${Math.max(1, Math.round(bytes / 2 ** 20))} MiB`
}

function Problem({ children }) {
  return (
    <div role="alert" style={{ color:C.red, background:alpha(C.red, 8), border:`1px solid ${alpha(C.red, 30)}`,
      borderRadius: 6, padding:'10px 12px', fontSize:13, marginBottom:16, overflowWrap:'anywhere' }}>{children}</div>
  )
}

// ── A remote source: what it runs, and how to bring one over ─────────────
function StepDiscover({ source, creds, onBack, onImage }) {
  const [status, setStatus] = useState('loading') // loading | done | error
  const [vms, setVms]       = useState([])
  const [error, setError]   = useState('')
  const cluster = getActiveCluster()

  const discover = async () => {
    if (!cluster) { setError('No cluster connected'); setStatus('error'); return }
    setStatus('loading'); setError('')
    try {
      const data = await ask(cluster, '/api/import/discover', { source: source.id, credentials: creds })
      setVms(data?.vms || [])
      setStatus('done')
    } catch (e) {
      setError(e.message || 'The node could not be reached')
      setStatus('error')
    }
  }
  useEffect(() => { discover() }, [])

  return (
    <div>
      {status === 'loading' && (
        <div style={{ textAlign:'center', padding:'48px 0', fontSize:13, color:C.dim }}>Asking {source.label} what it runs…</div>
      )}

      {status === 'error' && (
        <>
          <div style={{ fontSize:14, fontWeight:600, marginBottom:10 }}>{source.label} could not be listed</div>
          <Problem>{error}</Problem>
          <div style={{ display:'flex', gap:10 }}>
            <Btn onClick={onBack}>Back</Btn>
            <Btn primary onClick={discover}>Try again</Btn>
          </div>
        </>
      )}

      {status === 'done' && (
        <>
          <div style={{ fontSize:13, color:C.dim, marginBottom:12 }}>
            {vms.length === 0 ? `${source.label} answered, and has no virtual machines.`
              : `${vms.length} virtual ${vms.length === 1 ? 'machine' : 'machines'} on ${source.label}`}
          </div>
          {vms.length > 0 && (
            <div style={{ display:'flex', flexDirection:'column', gap:6, marginBottom:16, maxHeight:320, overflowY:'auto' }}>
              {vms.map(vm => (
                <div key={vm.id} style={{ display:'flex', alignItems:'center', gap:12, padding:'10px 14px',
                  background:C.bg2, border:`1px solid ${C.brd}`, borderRadius: 6 }}>
                  <div style={{ flex:1, minWidth:0 }}>
                    <div style={{ fontSize:13, color:C.txt, fontWeight:600 }}>{vm.name}</div>
                    <div style={{ fontSize:12, color:C.muted, marginTop:2, fontVariantNumeric:'tabular-nums' }}>
                      {vm.cpus} vCPU · {vm.mem_mib >= 1024 ? `${+(vm.mem_mib / 1024).toFixed(1)} GiB` : `${vm.mem_mib} MiB`} RAM · {vm.disk_gb} GB disk · {vm.os}
                    </div>
                  </div>
                  <Badge color={vm.status === 'running' ? C.g : C.dim}>
                    {vm.status === 'running' ? 'Running' : 'Stopped'}
                  </Badge>
                </div>
              ))}
            </div>
          )}
          <div style={{ background:'var(--tint-amber)', border:`1px solid ${alpha(C.amb, 30)}`, borderRadius: 6,
            padding:'12px 14px', fontSize:13, marginBottom:20 }}>
            <b>Caimanos cannot yet move a machine straight from {source.label}.</b>
            <div style={{ color:C.dim, marginTop:4 }}>
              To bring one over: shut it down, export its disk as qcow2 or raw, copy the file
              to <code>/var/lib/caiman/imports</code> on a node, and import it there as a disk image.
            </div>
          </div>
          <div style={{ display:'flex', gap:10 }}>
            <Btn onClick={onBack}>Back</Btn>
            <Btn primary onClick={onImage}>Import a disk image</Btn>
          </div>
        </>
      )}
    </div>
  )
}

// ── A disk image already on the node ──────────────────────────────────────
function StepImage({ onNext, onBack }) {
  const cluster = getActiveCluster()
  const [status, setStatus] = useState('loading') // loading | done | error
  const [dir, setDir]       = useState('/var/lib/caiman/imports')
  const [files, setFiles]   = useState([])
  const [error, setError]   = useState('')
  const [refused, setRefused] = useState('')
  const [busy, setBusy]     = useState(false)
  const [image, setImage]   = useState(null)
  const [form, setForm]     = useState({ name:'', cpus:'2', mem:'2048', firmware:'default' })
  const set = (k, v) => setForm(f => ({ ...f, [k]: v }))

  const load = async () => {
    if (!cluster) { setError('No cluster connected'); setStatus('error'); return }
    setStatus('loading'); setError('')
    try {
      const data = await ask(cluster, '/api/imports/files')
      setDir(data?.directory || dir)
      setFiles(data?.files || [])
      setStatus('done')
    } catch (e) {
      setError(e.message || 'The node could not be reached')
      setStatus('error')
    }
  }
  useEffect(() => { load() }, [])

  const choose = f => {
    setImage(f.name); setRefused('')
    // The file's name without its ending is a fair first guess.
    set('name', f.name.replace(/\.[^.]+$/, '').replace(/[^a-zA-Z0-9-]+/g, '-'))
  }

  const cpus = Number(form.cpus), mem = Number(form.mem)
  const ready = image && form.name.trim() && Number.isInteger(cpus) && cpus >= 1 && Number.isInteger(mem) && mem >= 128

  const start = async () => {
    setBusy(true); setRefused('')
    try {
      const job = await ask(cluster, '/api/imports', { image, name: form.name.trim(), cpus, memMib: mem, firmware: form.firmware })
      onNext(job)
    } catch (e) {
      setRefused(e.message || 'The node could not be reached')
      setBusy(false)
    }
  }

  const inputStyle = { width:'100%', boxSizing:'border-box', background:'var(--panel)',
    border:`1px solid ${C.brd2}`, color:C.txt, height:36, padding:'0 12px',
    fontSize:13, fontFamily:'Inter, system-ui, sans-serif', borderRadius: 6 }
  const labelStyle = { fontSize:13, fontWeight:500, color:C.txt, marginBottom:6, display:'block' }

  return (
    <div>
      <div style={{ display:'flex', alignItems:'center', justifyContent:'space-between', gap:12, marginBottom:14 }}>
        <div style={{ fontSize:13, color:C.dim }}>
          Images in <code>{dir}</code> on the node this console is connected to.
        </div>
        <Btn small onClick={load} disabled={status === 'loading'}>Refresh</Btn>
      </div>

      {status === 'loading' && <div style={{ padding:'32px 0', textAlign:'center', color:C.dim }}>Looking…</div>}
      {status === 'error' && <Problem>{error}</Problem>}
      {status === 'done' && files.length === 0 && (
        <div style={{ border:`1px dashed ${C.brd2}`, borderRadius: 6, padding:'24px', textAlign:'center', color:C.dim, marginBottom:16, background:'var(--panel2)' }}>
          No image there yet. Copy a qcow2 or raw disk to <code>{dir}</code> on the node, then refresh.
        </div>
      )}

      {status === 'done' && files.length > 0 && (
        <div role="radiogroup" aria-label="Image" style={{ display:'flex', flexDirection:'column', gap:6, marginBottom:20 }}>
          {files.map(f => {
            const on = image === f.name, usable = !!f.format
            return (
              <button key={f.name} role="radio" aria-checked={on} disabled={!usable} onClick={() => choose(f)}
                style={{ display:'flex', alignItems:'center', gap:12, padding:'10px 14px', font:'inherit', textAlign:'left',
                  background: on ? CHOSEN : C.bg2, border:`1px solid ${on ? 'var(--green)' : C.brd}`,
                  boxShadow: on ? 'inset 0 0 0 1px var(--green)' : 'none',
                  borderRadius: 6, cursor: usable ? 'pointer' : 'not-allowed', opacity: usable ? 1 : 0.7 }}>
                <div style={{ flex:1, minWidth:0 }}>
                  <div style={{ fontSize:13, color:C.txt, fontWeight:600, overflowWrap:'anywhere' }}>{f.name}</div>
                  <div style={{ fontSize:12, color: usable ? C.muted : C.red, marginTop:2, fontVariantNumeric:'tabular-nums' }}>
                    {usable ? `${size(f.sizeBytes)} file · ${size(f.virtualSizeBytes)} disk` : `Cannot be imported: ${f.error}`}
                  </div>
                </div>
                {usable && <Badge color={C.dim}>{f.format}</Badge>}
              </button>
            )
          })}
        </div>
      )}

      {image && (
        <>
          <div style={{ display:'grid', gridTemplateColumns:'repeat(auto-fit, minmax(180px, 1fr))', gap:12, marginBottom:8 }}>
            <div>
              <label style={labelStyle} htmlFor="imp-name">Name of the new machine</label>
              <input id="imp-name" style={inputStyle} value={form.name} onChange={e => set('name', e.target.value)} />
            </div>
            <div>
              <label style={labelStyle} htmlFor="imp-cpus">vCPUs</label>
              <input id="imp-cpus" style={inputStyle} type="number" min="1" value={form.cpus} onChange={e => set('cpus', e.target.value)} />
            </div>
            <div>
              <label style={labelStyle} htmlFor="imp-mem">Memory (MiB)</label>
              <input id="imp-mem" style={inputStyle} type="number" min="128" step="128" value={form.mem} onChange={e => set('mem', e.target.value)} />
            </div>
            <div>
              <label style={labelStyle} htmlFor="imp-fw">Firmware</label>
              <select id="imp-fw" style={inputStyle} value={form.firmware} onChange={e => set('firmware', e.target.value)}>
                <option value="default">UEFI</option>
                <option value="compat">UEFI for older boot loaders</option>
              </select>
            </div>
          </div>
          <div style={{ fontSize:12, color:C.muted, marginBottom:16 }}>
            The image is converted into the machine's disk and the machine is started. The file itself is left where it is.
          </div>
        </>
      )}

      {refused && <Problem>{refused}</Problem>}
      <div style={{ display:'flex', gap:10 }}>
        <Btn onClick={onBack}>Back</Btn>
        <Btn primary onClick={start} disabled={!ready || busy}>{busy ? 'Starting…' : 'Import'}</Btn>
      </div>
    </div>
  )
}

const STAGE = {
  converting: ['Converting the disk', C.blu],
  creating:   ['Creating the machine', C.blu],
  done:       ['Imported', C.g],
  failed:     ['Failed', C.red],
}

// Follows one import by asking the node, once a second, how far it is.
function StepProgress({ first, onAgain }) {
  const cluster = getActiveCluster()
  const { setView } = useApp()
  const [job, setJob]   = useState(first)
  const [lost, setLost] = useState('')
  const over = job.stage === 'done' || job.stage === 'failed'
  const timer = useRef(null)

  useEffect(() => {
    if (over) return
    let alive = true
    const look = async () => {
      try {
        const now = await ask(cluster, `/api/imports/${first.id}`)
        if (!alive) return
        setJob(now); setLost('')
        if (now.stage === 'done' || now.stage === 'failed') return
      } catch (e) {
        if (!alive) return
        setLost(e.message || 'The node could not be reached')
      }
      timer.current = setTimeout(look, 1000)
    }
    timer.current = setTimeout(look, 600)
    return () => { alive = false; clearTimeout(timer.current) }
  }, [over])

  const [word, color] = STAGE[job.stage] || [job.stage, C.dim]
  const pct = job.stage === 'done' ? 100 : job.totalBytes ? Math.min(100, (job.doneBytes / job.totalBytes) * 100) : 0

  return (
    <div>
      <div style={{ display:'flex', alignItems:'center', justifyContent:'space-between', gap:12, marginBottom:10 }}>
        <div style={{ minWidth:0 }}>
          <div style={{ fontSize:14, fontWeight:600 }}>{job.name}</div>
          <div style={{ fontSize:12, color:C.muted, marginTop:2 }}>from {job.image}</div>
        </div>
        <Badge color={color}>{word}</Badge>
      </div>
      <div role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(pct)}
        style={{ height:6, background:C.brd, borderRadius:3, marginBottom:6, overflow:'hidden' }}>
        <div style={{ height:'100%', borderRadius:3, transition:'width 0.3s ease', width:`${pct}%`, background: color }} />
      </div>
      <div style={{ fontSize:12, color:C.muted, marginBottom:16, fontVariantNumeric:'tabular-nums' }}>
        {size(job.doneBytes)} of {size(job.totalBytes)} read
        {job.writtenBytes != null && ` · ${size(job.writtenBytes)} of real data written`}
      </div>

      {job.stage === 'failed' && <Problem>{job.error || 'The node gave no reason.'}</Problem>}
      {lost && !over && <Problem>Lost sight of the import, still asking: {lost}</Problem>}
      {job.stage === 'done' && (
        <div style={{ fontSize:13, color:C.dim, marginBottom:16 }}>
          The machine <b style={{ color:C.txt }}>{job.name}</b> ({job.vmId}) was created and started.
        </div>
      )}

      {over && (
        <div style={{ display:'flex', gap:10 }}>
          <Btn onClick={onAgain}>Import another</Btn>
          {job.stage === 'done' && <Btn primary onClick={() => setView('vms')}>View virtual machines</Btn>}
        </div>
      )}
    </div>
  )
}

// ── Main Wizard ───────────────────────────────────────────────────────────
const STEPS = {
  image:  ['Source', 'Image', 'Import'],
  remote: ['Source', 'Credentials', 'Machines'],
}
const IMAGE = SOURCES[0]

export default function Import() {
  const [step, setStep]     = useState(0)
  const [source, setSource] = useState(null)
  const [creds, setCreds]   = useState(null)
  const [job, setJob]       = useState(null)

  const reset = () => { setStep(0); setSource(null); setCreds(null); setJob(null) }
  const image = !source || source.auth === 'image'
  const steps = image ? STEPS.image : STEPS.remote

  return (
    <Scroller>
      <h1>Import</h1>
      <p style={{ margin:'0 0 18px', color:C.dim }}>Bring a virtual machine to Caimanos from a disk image</p>

      {/* Steps indicator */}
      <ol style={{ display:'flex', alignItems:'center', flexWrap:'wrap', gap:'8px 0', listStyle:'none', margin:'0 0 18px', padding:0 }}>
        {steps.map((s, i) => (
          <li key={s} aria-current={i === step ? 'step' : undefined} style={{ display:'flex', alignItems:'center' }}>
            <span style={{ display:'flex', alignItems:'center', gap:8 }}>
              <span style={{ width:24, height:24, borderRadius:'50%', display:'grid', placeItems:'center', fontSize:12, fontWeight:700, fontVariantNumeric:'tabular-nums',
                background: i < step ? alpha(C.g, 13) : i === step ? C.g2 : 'var(--panel)',
                color: i < step ? C.g : i === step ? 'var(--on-green)' : C.muted,
                border: `1px solid ${i < step ? 'transparent' : i === step ? C.g2 : C.brd2}` }}>
                {i < step ? '✓' : i + 1}
              </span>
              <span style={{ fontSize:13, fontWeight: i === step ? 600 : 400, color: i === step ? C.txt : C.dim }}>{s}</span>
            </span>
            {i < steps.length - 1 && (
              <span aria-hidden="true" style={{ width:32, height:1, background: i < step ? C.g : C.brd2, margin:'0 12px' }} />
            )}
          </li>
        ))}
      </ol>

      {/* Step content */}
      <Card style={{ padding:22, maxWidth:920 }}>
        {step === 0 && (
          <StepSource onNext={src => { setSource(src); setStep(1) }} />
        )}
        {step === 1 && source && image && (
          <StepImage onBack={() => setStep(0)} onNext={j => { setJob(j); setStep(2) }} />
        )}
        {step === 2 && image && job && (
          <StepProgress key={job.id} first={job} onAgain={reset} />
        )}
        {step === 1 && source && !image && (
          <StepCredentials source={source} creds={creds}
            onBack={() => setStep(0)}
            onNext={c => { setCreds(c); setStep(2) }} />
        )}
        {step === 2 && source && !image && (
          <StepDiscover source={source} creds={creds}
            onBack={() => setStep(1)}
            onImage={() => { setSource(IMAGE); setCreds(null); setStep(1) }} />
        )}
      </Card>
    </Scroller>
  )
}
