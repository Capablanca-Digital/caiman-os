import { useApp } from '../store.jsx'

// An address without its scheme. A member that cannot be asked its name is
// known only by its address.
const bare = (text) => String(text || '').replace(/^https?:\/\//, '')

// What the leader says about a member, in words.
function standing(node, member) {
  // Whether it is the leader that has lost it or this node that cannot
  // reach it, the administrator's question is the same: is it working.
  // Stopped on purpose by its administrator: nobody takes its machines.
  if (member?.maintenance && (node.status === 'UNREACHABLE' || member?.responding === false)) return ['In maintenance', 'wait']
  if (node.status === 'UNREACHABLE' || member?.responding === false) return ['Not responding', 'bad']
  if (member && !member.voter) return ['Joining', 'wait']
  return ['Active', 'good']
}

// What this node has seen of a member on the shared store. A member that
// keeps writing there is alive with its storage even if it stopped
// answering; one that has written nothing for long enough is gone, and its
// machines are started on other nodes.
function onStore(member) {
  if (!member || member.storeSilentSecs == null) return <i>not seen</i>
  if (member.goneFromStore) return member.maintenance ? 'Silent, in maintenance' : `Gone, silent for ${member.storeSilentSecs} s`
  if (member.storeSilentSecs >= 15) return `Silent for ${member.storeSilentSecs} s`
  return 'Writing'
}

export default function Nodes() {
  const { nodes, membership, lastUpdated, unreachable, isLive } = useApp()

  const memberOf = (node) => membership?.members.find(m => String(m.id) === String(node.clusterId))
  const rows = nodes.map(node => ({ node, member: memberOf(node) }))
  const leader = rows.find(r => r.member?.leader)?.node
  const voters = membership ? membership.members.filter(m => m.voter).length : 0
  const down = rows.filter(r => standing(r.node, r.member)[1] === 'bad').length
  const needed = Math.floor(voters / 2) + 1
  // Whether this cluster has a shared store that anyone writes to.
  const hasStore = !!membership?.members.some(m => m.storeSilentSecs != null && m.storeSilentSecs < 45)

  let summary
  if (!isLive) summary = 'No node connected.'
  else if (!membership) summary = 'This node is not part of a cluster.'
  else if (!membership.hasQuorum) summary = `${rows.length} members. No majority active.`
  else summary = `${rows.length} ${rows.length === 1 ? 'member' : 'members'}${leader ? `, led by ${bare(leader.name)}` : ', no leader yet'}.`

  return (
    <div className="nd">
      <style>{CSS}</style>
      <header className="nd-head">
        <div>
          <h1>Nodes</h1>
          <p>{summary}</p>
        </div>
        {lastUpdated && <p className="nd-when">{unreachable ? 'Not reachable. Last seen ' : 'Updated '}{lastUpdated.toLocaleTimeString()}</p>}
      </header>

      {membership && !membership.hasQuorum && (
        <p className="nd-alert" role="alert">
          Fewer than {needed} of {voters} members are active. Nothing in the cluster can be changed
          until {needed} are running again. Virtual machines that are running keep running.
        </p>
      )}
      {membership && membership.hasQuorum && down > 0 && (
        <p className="nd-warn" role="status">
          {down} {down === 1 ? 'member is' : 'members are'} not responding. The cluster still has a
          majority{voters - down === needed ? ', but cannot lose another member.' : '.'}
        </p>
      )}

      <div className="nd-scroll">
        <table className="nd-table">
          <thead>
            <tr><th>Node</th><th>State</th>{hasStore && <th>Shared store</th>}<th>Role</th><th>CPU</th><th>Memory</th><th className="num">VMs</th><th>Up for</th></tr>
          </thead>
          <tbody>
            {rows.map(({ node, member }) => {
              const [label, tone] = standing(node, member)
              const gone = tone === 'bad'
              return (
                <tr key={node.clusterId || node.id} className={gone ? 'gone' : ''}>
                  <td>
                    <strong>{bare(node.name)}</strong>
                    {node.addr && bare(node.addr) !== bare(node.name) && <span>{bare(node.addr)}</span>}
                  </td>
                  <td><span className={`nd-pill ${tone}`}>{label}</span></td>
                  {hasStore && <td>{onStore(member)}</td>}
                  <td>{!membership ? 'Single node' : member?.leader ? 'Leader' : 'Member'}</td>
                  <td>{gone ? <i>no data</i> : <Meter pct={node.cpu} note={`${node.cores} threads`} />}</td>
                  <td>{gone ? <i>no data</i> : <Meter pct={node.mem} note={`${node.memUsedGib.toFixed(1)} of ${node.ram} GiB`} />}</td>
                  <td className="num">{gone ? '' : node.vms}</td>
                  <td>{gone ? '' : node.uptime}</td>
                </tr>
              )
            })}
            {rows.length === 0 && <tr><td colSpan={hasStore ? 8 : 7} className="nd-empty">No node is reporting.</td></tr>}
          </tbody>
        </table>
      </div>

      {isLive && !membership && (
        <section className="nd-how">
          <h2>Make it a cluster</h2>
          <p>A cluster is three or more nodes that keep one shared record of what runs where, and carry on when one of them stops. Run this on the node, with the address the other nodes reach it at:</p>
          <pre>caiman-api cluster init --addr http://THIS-NODE:8765</pre>
          <p>It prints the command to run on each node you add.</p>
        </section>
      )}
    </div>
  )
}

function Meter({ pct, note }) {
  const value = Math.max(0, Math.min(100, pct || 0))
  return (
    <div className="nd-meter">
      <div className="nd-track"><div style={{ width: `${value}%` }} className={value > 85 ? 'hot' : ''} /></div>
      <b>{Math.round(value)}%</b>
      <span>{note}</span>
    </div>
  )
}

const CSS = `
.nd { height: 100%; overflow-y: auto; padding: 20px 24px 32px; background: var(--bg); color: var(--text);
  font-family: Roboto, system-ui, sans-serif; font-size: 15px; line-height: 1.45; }
.nd h1, .nd h2, .nd p, .nd pre { margin: 0; }
.nd-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 16px; }
.nd-head h1 { font-size: 30px; font-weight: 700; letter-spacing: -0.01em; }
.nd-head p { color: var(--dim); font-size: 14.5px; }
.nd-when { font-variant-numeric: tabular-nums; white-space: nowrap; padding-top: 12px; }

.nd-alert, .nd-warn { border-radius: 10px; padding: 12px 16px; margin-bottom: 14px; font-size: 15px; max-width: 76ch; }
.nd-alert { border: 1px solid var(--red); background: color-mix(in srgb, var(--red) 12%, transparent); font-weight: 500; }
.nd-warn { border: 1px solid color-mix(in srgb, var(--amber, #c58a00) 60%, transparent); background: color-mix(in srgb, var(--amber, #c58a00) 10%, transparent); }

.nd-scroll { overflow-x: auto; background: var(--panel); border: 1px solid var(--line); border-radius: 10px; }
.nd-table { width: 100%; border-collapse: collapse; }
.nd-table th { text-align: left; font-size: 13.5px; font-weight: 700; color: var(--dim); padding: 12px 16px; white-space: nowrap; }
.nd-table td { padding: 12px 16px; border-top: 1px solid var(--line); white-space: nowrap; vertical-align: middle; }
.nd-table .num { text-align: right; font-variant-numeric: tabular-nums; }
.nd-table td strong { display: block; font-weight: 700; }
.nd-table td span { color: var(--dim); font-size: 13.5px; font-family: 'Roboto Mono', monospace; }
.nd-table td i { color: var(--faint); font-style: normal; }
.nd-table tr.gone td strong { color: var(--dim); }
.nd-empty { color: var(--dim); text-align: center; padding: 28px 16px; }

.nd-pill { display: inline-block; font-size: 13.5px; font-weight: 700; padding: 2px 10px; border-radius: 999px; border: 1px solid; font-family: inherit !important; }
.nd-pill.good { color: var(--green) !important; border-color: color-mix(in srgb, var(--green) 55%, transparent); }
.nd-pill.bad { color: var(--red) !important; border-color: var(--red); background: color-mix(in srgb, var(--red) 10%, transparent); }
.nd-pill.wait { color: var(--dim) !important; border-color: var(--line2); }

.nd-meter { display: grid; grid-template-columns: 96px auto; column-gap: 10px; align-items: center; }
.nd-track { height: 6px; border-radius: 3px; background: var(--line); overflow: hidden; }
.nd-track div { height: 100%; background: var(--green); border-radius: 3px; }
.nd-track div.hot { background: var(--red); }
.nd-meter b { font-weight: 500; font-variant-numeric: tabular-nums; }
.nd-meter span { grid-column: 1 / -1; font-family: inherit !important; }

.nd-how { margin-top: 24px; max-width: 68ch; }
.nd-how h2 { font-size: 19px; font-weight: 700; margin-bottom: 6px; }
.nd-how p { color: var(--dim); }
.nd-how pre { margin: 10px 0; padding: 12px 14px; background: var(--panel); border: 1px solid var(--line); border-radius: 8px;
  font-family: 'Roboto Mono', monospace; font-size: 14px; overflow-x: auto; }

@media (max-width: 720px) {
  .nd { padding: 16px; }
  .nd-head { flex-direction: column; gap: 4px; }
  .nd-when { padding-top: 0; }
}
`
