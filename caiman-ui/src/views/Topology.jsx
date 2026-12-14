import { useApp } from '../store.jsx'

// How loaded something is, as a colour: the same thresholds as before.
const load = pct => pct > 80 ? 'var(--red)' : pct > 60 ? 'var(--amber)' : 'var(--green)'

const mem = mib => mib >= 1024 ? `${+(mib / 1024).toFixed(1)} GiB` : `${Math.round(mib)} MiB`

export default function Topology() {
  const { nodes, vms } = useApp()
  // A machine names its node; sample data uses the node's id instead.
  const on = n => vms.filter(v => v.node === n.name || v.node === n.id)
  const running = vms.filter(v => v.status === 'RUNNING').length

  return (
    <div className="tp">
      <style>{CSS}</style>
      <h1>Topology</h1>
      <p className="tp-sub">The cluster, its nodes and the machines running on each.</p>

      <div className="tp-card">
        {nodes.length === 0 ? (
          <div className="tp-empty">No node has answered yet.</div>
        ) : (
          <div className="tp-tree">
            <div className="tp-hub">
              <span className="tp-label">Cluster</span>
              <b>{nodes.length} {nodes.length === 1 ? 'node' : 'nodes'}</b>
              <span className="tp-dim">{running} running {running === 1 ? 'machine' : 'machines'}</span>
            </div>
            <div className="tp-stem" />
            <div className="tp-row">
              {nodes.map(n => {
                const here = on(n)
                const up = here.filter(v => v.status === 'RUNNING')
                const rest = here.length - up.length
                const c = load(n.cpu)
                return (
                  <div className="tp-col" key={n.id}>
                    <div className="tp-node">
                      <div className="tp-node-top">
                        <span className="tp-dot" style={{ background: c }} />
                        <b title={n.name}>{n.name}</b>
                      </div>
                      <div className="tp-node-cpu">
                        <span className="tp-label">CPU</span>
                        <span className="tp-num" style={{ color: c }}>{Math.round(n.cpu)}%</span>
                      </div>
                      <div className="tp-bar"><i style={{ width: `${Math.min(n.cpu, 100)}%`, background: c }} /></div>
                      <div className="tp-dim">{n.cores} cores · {n.ram} GiB · {n.vms} {n.vms === 1 ? 'VM' : 'VMs'}</div>
                    </div>
                    {up.length > 0 && (
                      <ul className="tp-vms">
                        {up.map(v => (
                          <li key={v.id}>
                            <span className="tp-vm-name" title={v.name}>{v.name}</span>
                            <span className="tp-vm-num"><span style={{ color: load(v.cpu) }}>{Math.round(v.cpu)}%</span> · {mem(v.mem)}</span>
                          </li>
                        ))}
                      </ul>
                    )}
                    {up.length === 0 && <div className="tp-none">No running machines</div>}
                    {rest > 0 && <div className="tp-none">{rest} not running</div>}
                  </div>
                )
              })}
            </div>
          </div>
        )}
      </div>
    </div>
  )
}

const CSS = `
.tp { height: 100%; overflow-y: auto; box-sizing: border-box; padding: 22px 28px 32px; font-size: 13px; line-height: 1.45; color: var(--text); }
.tp-sub { margin: 0 0 16px; color: var(--dim); }
.tp-card { background: var(--panel); border: 1px solid var(--line); border-radius: 12px; box-shadow: var(--shadow); padding: 28px 22px; overflow-x: auto; }
.tp-empty { color: var(--dim); text-align: center; padding: 40px 0; }
.tp-tree { display: flex; flex-direction: column; align-items: center; min-width: min-content; }
.tp-label { font-size: 11px; font-weight: 600; letter-spacing: 0.08em; text-transform: uppercase; color: var(--faint); }
.tp-dim { color: var(--dim); font-size: 12px; }
.tp-hub { display: flex; flex-direction: column; align-items: center; gap: 2px; padding: 12px 26px; border-radius: 12px;
  background: var(--tint-green); border: 1px solid color-mix(in srgb, var(--green) 35%, transparent); }
.tp-hub b { font-size: 16px; font-weight: 700; }
.tp-hub .tp-label { color: var(--green); }
.tp-stem { width: 2px; height: 22px; background: var(--line2); }
.tp-row { display: flex; align-items: flex-start; }
.tp-col { position: relative; flex: 0 0 240px; padding: 22px 12px 0; box-sizing: border-box; }
/* The rail above the nodes and the drop to each of them. */
.tp-col::before { content: ''; position: absolute; top: 0; left: 0; right: 0; height: 2px; background: var(--line2); }
.tp-col:first-child::before { left: 50%; }
.tp-col:last-child::before { right: 50%; }
.tp-col:only-child::before { display: none; }
.tp-col::after { content: ''; position: absolute; top: 0; left: calc(50% - 1px); width: 2px; height: 22px; background: var(--line2); }
.tp-node { background: var(--panel2); border: 1px solid var(--line); border-radius: 10px; padding: 12px 14px; }
.tp-node-top { display: flex; align-items: center; gap: 8px; min-width: 0; }
.tp-node-top b { font-size: 14px; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.tp-dot { flex: none; width: 8px; height: 8px; border-radius: 50%; }
.tp-node-cpu { display: flex; align-items: baseline; justify-content: space-between; margin-top: 10px; }
.tp-num { font-family: 'IBM Plex Mono', ui-monospace, monospace; font-size: 15px; font-weight: 500; }
.tp-bar { height: 4px; border-radius: 2px; background: var(--line); margin: 5px 0 9px; overflow: hidden; }
.tp-bar i { display: block; height: 100%; border-radius: 2px; }
.tp-vms { list-style: none; margin: 0 0 0 20px; padding: 0; border-left: 2px solid var(--line2); }
.tp-vms li { position: relative; display: flex; align-items: center; justify-content: space-between; gap: 10px;
  margin: 10px 0 0 14px; padding: 7px 10px; border: 1px solid var(--line); border-radius: 8px; background: var(--panel); }
.tp-vms li::before { content: ''; position: absolute; left: -15px; top: 50%; width: 14px; height: 2px; background: var(--line2); }
.tp-vm-name { font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.tp-vm-num { flex: none; font-family: 'IBM Plex Mono', ui-monospace, monospace; font-size: 12px; color: var(--dim); }
.tp-none { margin: 10px 0 0 4px; font-size: 12px; color: var(--faint); }
`
