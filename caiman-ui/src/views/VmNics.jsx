import { useEffect, useState } from 'react'
import { useApp } from '../store.jsx'
import { storageCall, whyNot } from './Storage.jsx'

// A machine's network cards in its detail: the first one, which it always
// had, and those it was given beside it, each on a network with a name:
// of the site, or an internal one.
// Giving and taking away are asked of the node, which refuses what cannot
// be done; the page says beforehand what it can tell without asking.

const MOST = 8

export default function VmNics({ vm, admin }) {
  const { showToast } = useApp()
  const [cards, setCards] = useState(null)
  const [networks, setNetworks] = useState([])
  const [asking, setAsking] = useState(null)   // 'add', or the card to take away
  const [form, setForm] = useState({ network: '', ip: '' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const load = async (mine = () => true) => {
    const c = await storageCall('GET', `/api/vms/${vm.id}/nics`).catch(() => null)
    const n = await storageCall('GET', '/api/networks').catch(() => null)
    if (!mine()) return
    // A node older than cards beside the first tells of none: the first is shown from what the machine says.
    setCards(Array.isArray(c) ? c : [{ n: 0, first: true, network: vm.network || null, ip: vm.ip && vm.ip !== '\u2014' ? vm.ip : null, mac: vm.mac }])
    setNetworks(n?.networks || [])
  }
  useEffect(() => {
    let mine = true
    setCards(null); setAsking(null); setError('')
    load(() => mine)
    return () => { mine = false }
  }, [vm.id, vm.status])

  const net = (name) => networks.find(n => n.name === name)
  const taken = new Set((cards || []).map(c => c.network).filter(Boolean))
  const free = networks.filter(n => !taken.has(n.name))
  const chosen = net(form.network || free[0]?.name)
  // What its node hears of a network, when the nodes ask each other.
  const reachOf = (name) => (vm.node && vm.node !== '\u2014' ? net(name)?.reach?.[vm.node] : null)
  const held = vm.status === 'UNKNOWN' || vm.status === 'RECOVERING' ? 'Its node is not responding' : whyNot(vm)
  const cannotAdd = held
    || (!vm.firmware ? 'A machine that starts from the Caimanos kernel has one card' : '')
    || ((cards?.length || 0) >= MOST ? `A machine has up to ${MOST} cards` : '')
    || (!networks.length ? 'There is no network with a name yet. Make one in Networks' : '')
    || (!free.length ? 'It has a card on every network already' : '')

  const act = async (call, said) => {
    setBusy(true); setError('')
    try { await call(); showToast(said); setAsking(null); await load() }
    catch (e) { setError(e.message) }
    setBusy(false)
  }
  const add = (e) => {
    e.preventDefault()
    const ip = form.ip.trim()
    return act(() => storageCall('POST', `/api/vms/${vm.id}/nics`, { network: chosen.name, ...(ip ? { ip } : {}) }),
      `Gave ${vm.name} a card on the network ${chosen.name}. Its system takes it at its next start`)
  }
  const remove = () => act(() => storageCall('DELETE', `/api/vms/${vm.id}/nics/${asking.n}`),
    `Took the card on ${asking.network} away from ${vm.name}`)

  return (
    <section className="vd vn">
      <style>{CSS}</style>
      <div className="vd-head">
        <h3>Network cards</h3>
        {admin && cards && asking !== 'add' && (
          <button className="vd-btn" disabled={!!cannotAdd} title={cannotAdd || undefined}
            onClick={() => { setError(''); setForm({ network: '', ip: '' }); setAsking('add') }}>Add a card</button>
        )}
      </div>
      {cards === null ? <p className="vd-note">Asking the node</p> : (
        <ul>
          {cards.map(c => {
            const n = c.network ? net(c.network) : null
            const mine = asking && asking !== 'add' && asking.n === c.n
            const reach = c.network ? reachOf(c.network) : null
            return (
              <li key={c.n}>
                <div className="vd-row">
                  <div>
                    <b>{c.first ? 'First card' : `Card ${c.n}`}</b>
                    <span>{c.network ? <>{c.network}{n?.internal ? (n.internal.wayOut ? ', internal' : ', internal with no way out') : n?.vlan ? `, VLAN ${n.vlan}` : ''}</> : 'The machines\u2019 own network, behind NAT'}</span>
                    <dl className="vn-facts">
                      <div><dt>Address</dt><dd className="m">{c.ip || (c.network ? 'From that network\u2019s DHCP' : 'none')}</dd></div>
                      <div><dt>MAC</dt><dd className="m">{c.mac || '\u2014'}</dd></div>
                    </dl>
                    {reach === 'cut-off' && <small className="vn-warn" role="alert">The network {c.network} does not reach {vm.node}: this card has nobody to talk to there.</small>}
                    {reach === 'small-frames' && <small className="vn-warn">Only small frames of {c.network} reach {vm.node}.</small>}
                    <small>{c.first
                      ? 'The machine\u2019s own. Its way out and its name servers come through it. Changed with Edit.'
                      : 'Brings an address and nothing else: the way out stays the first card\u2019s.'}</small>
                  </div>
                  {admin && !c.first && !mine && (
                    <div className="vd-acts">
                      <button className="vd-btn danger" disabled={!!held} title={held || undefined} onClick={() => { setError(''); setAsking(c) }}>Take away</button>
                    </div>
                  )}
                </div>
                {mine && (
                  <div className="vd-ask" role="alert">
                    <p>Take the card on <b>{c.network}</b> away from {vm.name}?{c.ip ? <> Its address <b className="m">{c.ip}</b> is free again.</> : null} The other cards keep their number and their place in the machine.</p>
                    {error && <p className="vd-error">{error}</p>}
                    <div>
                      <button className="vd-btn danger solid" onClick={remove} disabled={busy}>{busy ? 'Taking away' : 'Take away'}</button>
                      <button className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </div>
                )}
              </li>
            )
          })}
        </ul>
      )}
      {admin && cards && cannotAdd && asking !== 'add' && <p className="vd-note">{held ? `${held} to change its cards.` : `${cannotAdd}.`}</p>}

      {asking === 'add' && chosen && (
        <form className="vd-ask" onSubmit={add}>
          <label>Network
            <select autoFocus value={chosen.name} onChange={e => { setError(''); setForm(f => ({ ...f, network: e.target.value })) }}>
              {free.map(n => <option key={n.name} value={n.name}>{n.name}{n.internal ? (n.internal.wayOut ? ', internal' : ', internal with no way out') : n.vlan ? `, VLAN ${n.vlan}` : ''}{n.cidr ? `, ${n.cidr}` : ''}</option>)}
            </select>
            <small>{chosen.internal ? 'An internal network. A machine has one card on each network.' : 'A network of the site. A machine has one card on each network.'}</small></label>
          <label>Address
            <input value={form.ip} onChange={e => { setError(''); setForm(f => ({ ...f, ip: e.target.value })) }} placeholder={chosen.cidr ? `One of ${chosen.cidr}, or empty` : 'Empty'} autoComplete="off" spellCheck={false} disabled={!chosen.cidr} />
            <small>{chosen.internal ? 'Empty: the first of the range that is free. The card brings no gateway: the way out stays the first card\u2019s.' : chosen.cidr ? 'Empty: the machine asks that network\u2019s DHCP.' : `${chosen.name} has no range: the machine asks its DHCP.`}</small></label>
          {reachOf(chosen.name) === 'cut-off' && <p className="vd-error" role="alert">The network {chosen.name} does not reach {vm.node}, where this machine is: it will not start there with this card.</p>}
          <p className="vn-say">Its system takes the card at its next start, from its seed. A system that reads no seed sees the card and is set up from inside.</p>
          {error && <p className="vd-error" role="alert">{error}</p>}
          <div>
            <button type="submit" className="vd-btn primary" disabled={busy}>{busy ? 'Adding' : 'Add'}</button>
            <button type="button" className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
          </div>
        </form>
      )}
    </section>
  )
}

const CSS = `
.vn-facts { display: flex; flex-wrap: wrap; gap: 4px 18px; margin: 6px 0 2px; }
.vn-facts div { display: flex; gap: 6px; align-items: baseline; min-width: 0; }
.vn-facts dt { color: var(--faint); font-size: 12px; }
.vn-facts dd { margin: 0; font-size: 12.5px; overflow-wrap: anywhere; }
.vn-facts dd.m, .vn .m { font-family: var(--mono, ui-monospace, SFMono-Regular, Menlo, monospace); }
.vn .vd-row small.vn-warn { color: var(--red); font-weight: 500; }
.vn-say { color: var(--dim); font-size: 12.5px; }
`
