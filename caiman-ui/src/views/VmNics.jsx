import { useEffect, useRef, useState } from 'react'
import { useApp } from '../store.jsx'
import { getActiveCluster } from '../components/clusters/ClusterStore.js'
import { storageCall, whyNot } from './Storage.jsx'

// A machine's network cards in its detail: the first one, which it always
// had, and those it was given beside it, each on a network with a name:
// of the site, or an internal one, or several of the site's at once (a
// trunk). Each card says what it carries now, and an administrator can
// hold it to a speed, capture what it carries, or copy it to another
// machine of the node.
// Everything is asked of the node, which refuses what cannot be done; the
// page says beforehand what it can tell without asking.

const MOST = 8
const EVERY = 5000   // the node reads a card's counters every five seconds

const speed = (kbps) => {
  const trim = (v) => String(Number(v.toFixed(2)))
  return kbps >= 1e6 ? `${trim(kbps / 1e6)} Gbit/s` : kbps >= 1e3 ? `${trim(kbps / 1e3)} Mbit/s` : `${kbps} kbit/s`
}
const rate = (mbps) => (mbps >= 100 ? mbps.toFixed(0) : mbps >= 10 ? mbps.toFixed(1) : mbps.toFixed(2))
const size = (bytes) => (bytes >= 1e9 ? `${(bytes / 1e9).toFixed(2)} GB` : bytes >= 1e6 ? `${(bytes / 1e6).toFixed(1)} MB` : bytes >= 1e3 ? `${(bytes / 1e3).toFixed(1)} kB` : `${bytes} bytes`)
const cardName = (c) => (c.first ? 'the first card' : `the card ${c.n}`)
// What a limit field holds as the node reads it: 200M, 1G, 500K, or none.
const limitWord = (text) => text.trim().replace(/\s+/g, '') || 'none'
const limitText = (kbps) => (kbps ? (kbps >= 1e6 && kbps % 1e6 === 0 ? `${kbps / 1e6}G` : kbps >= 1e3 && kbps % 1e3 === 0 ? `${kbps / 1e3}M` : `${kbps}K`) : '')

export default function VmNics({ vm, admin }) {
  const { showToast } = useApp()
  const [cards, setCards] = useState(null)
  const [networks, setNetworks] = useState([])
  const [asking, setAsking] = useState(null)   // 'add', or { what: 'remove' | 'limit' | 'capture' | 'mirror', n }
  const [form, setForm] = useState({ network: '', ip: '' })
  const [kind, setKind] = useState('one')      // 'one' network, or a 'trunk'
  const [trunk, setTrunk] = useState({ tagged: [], native: '' })
  const [limit, setLimit] = useState({ in: '', out: '' })
  const [wanted, setWanted] = useState({ seconds: '30', megabytes: '', host: '', port: '' })
  const [capture, setCapture] = useState(null) // what the node says of the card's capture, or null
  const [others, setOthers] = useState(null)   // the machines a card can be copied to
  const [mirror, setMirror] = useState({ to: '', card: '0' })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const askingRef = useRef(null)
  askingRef.current = asking

  const running = vm.status === 'RUNNING' || vm.status === 'BOOTING'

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
    setCards(null); setAsking(null); setError(''); setCapture(null)
    load(() => mine)
    // What a card carries changes while the machine runs: look again as often as the node counts.
    const again = running ? setInterval(() => load(() => mine), EVERY) : null
    return () => { mine = false; if (again) clearInterval(again) }
  }, [vm.id, vm.status])

  // A capture that runs is looked at every second, as long as its panel is open.
  const capturePath = (n) => `/api/vms/${vm.id}/nics/${n}/capture`
  useEffect(() => {
    if (asking?.what !== 'capture' || !capture?.running) return
    const n = asking.n
    const again = setInterval(async () => {
      const said = await storageCall('GET', capturePath(n)).catch(() => null)
      if (askingRef.current?.what === 'capture' && askingRef.current.n === n && said?.capture) {
        setCapture(said.capture)
        if (!said.capture.running) load()
      }
    }, 1000)
    return () => clearInterval(again)
  }, [asking, capture?.running])

  const net = (name) => networks.find(n => n.name === name)
  const taken = new Set((cards || []).map(c => c.network).filter(Boolean))
  const free = networks.filter(n => !taken.has(n.name))
  const chosen = net(form.network || free[0]?.name)
  // A trunk carries networks of the site: with a tag those that have a VLAN, without one any of them.
  const ofSite = networks.filter(n => !n.internal)
  const taggable = ofSite.filter(n => n.vlan)
  // What its node hears of a network, when the nodes ask each other.
  const reachOf = (name) => (vm.node && vm.node !== '\u2014' ? net(name)?.reach?.[vm.node] : null)
  const held = vm.status === 'UNKNOWN' || vm.status === 'RECOVERING' ? 'Its node is not responding' : whyNot(vm)
  const gone = vm.status === 'UNKNOWN' || vm.status === 'RECOVERING' ? 'Its node is not responding' : ''
  const cannotAdd = held
    || (!vm.firmware ? 'A machine that starts from the Caimanos kernel has one card' : '')
    || ((cards?.length || 0) >= MOST ? `A machine has up to ${MOST} cards` : '')
    || (!networks.length ? 'There is no network with a name yet. Make one in Networks' : '')
    || (!free.length && !taggable.length ? 'It has a card on every network already' : '')

  const act = async (call, said) => {
    setBusy(true); setError('')
    try { await call(); showToast(said); setAsking(null); await load() }
    catch (e) { setError(e.message) }
    setBusy(false)
  }
  const open = (what, c) => { setError(''); setAsking({ what, n: c.n }) }
  const add = (e) => {
    e.preventDefault()
    if (kind === 'trunk') {
      const said = `Gave ${vm.name} a trunk carrying ${trunk.tagged.join(', ')}${trunk.native ? ` and ${trunk.native} without a tag` : ''}. It is set up from inside the machine`
      return act(() => storageCall('POST', `/api/vms/${vm.id}/nics/trunk`, { networks: trunk.tagged, ...(trunk.native ? { native: trunk.native } : {}) }), said)
    }
    const ip = form.ip.trim()
    return act(() => storageCall('POST', `/api/vms/${vm.id}/nics`, { network: chosen.name, ...(ip ? { ip } : {}) }),
      `Gave ${vm.name} a card on the network ${chosen.name}. Its system takes it at its next start`)
  }
  const remove = (c) => act(() => storageCall('DELETE', `/api/vms/${vm.id}/nics/${c.n}`),
    c.trunk ? `Took the trunk away from ${vm.name}` : `Took the card on ${c.network} away from ${vm.name}`)

  const openLimit = (c) => { setLimit({ in: limitText(c.limit?.inKbps), out: limitText(c.limit?.outKbps) }); open('limit', c) }
  const setTheLimit = (e, c) => {
    e.preventDefault()
    const [into, out] = [limitWord(limit.in), limitWord(limit.out)]
    return act(() => storageCall('PUT', `/api/vms/${vm.id}/nics/${c.n}`, { limitIn: into, limitOut: out }),
      into === 'none' && out === 'none' ? `${vm.name}: ${cardName(c)} goes as fast as it can again` : `${vm.name}: ${cardName(c)} is held to ${into === 'none' ? 'no limit' : into} in and ${out === 'none' ? 'no limit' : out} out`)
  }

  const openCapture = async (c) => {
    setCapture(null); setWanted({ seconds: '30', megabytes: '', host: '', port: '' }); open('capture', c)
    // One that runs, or one that ended within the hour and can still be downloaded.
    const said = await storageCall('GET', capturePath(c.n)).catch(() => null)
    if (askingRef.current?.what === 'capture' && askingRef.current.n === c.n) setCapture(said?.capture || null)
  }
  const startCapture = async (e, c) => {
    e.preventDefault()
    setBusy(true); setError('')
    const num = (text) => (text.trim() ? Number(text) : undefined)
    try {
      const said = await storageCall('POST', capturePath(c.n), { seconds: num(wanted.seconds), megabytes: num(wanted.megabytes), host: wanted.host.trim() || undefined, port: num(wanted.port) })
      setCapture(said?.capture || null)
      await load()
    } catch (err) { setError(err.message) }
    setBusy(false)
  }
  const stopCapture = async (c) => {
    setBusy(true); setError('')
    try { const said = await storageCall('DELETE', capturePath(c.n)); setCapture(said?.capture || null); await load() }
    catch (err) { setError(err.message) }
    setBusy(false)
  }
  // The file comes with the session, which a plain link would not carry.
  const download = async (c) => {
    setBusy(true); setError('')
    try {
      const cluster = getActiveCluster()
      const res = await fetch(`${cluster.url}${capturePath(c.n)}/file`, { headers: { Authorization: `Bearer ${cluster.token}` } })
      if (!res.ok) { const why = await res.json().catch(() => ({})); throw new Error(why.error || `The node answered ${res.status}`) }
      const link = document.createElement('a')
      link.href = URL.createObjectURL(await res.blob())
      link.download = `${vm.name}-nic${c.n}.pcap`
      document.body.appendChild(link); link.click(); link.remove()
      setTimeout(() => URL.revokeObjectURL(link.href), 10000)
    } catch (err) { setError(err.message) }
    setBusy(false)
  }

  const openMirror = async (c) => {
    setOthers(null); setMirror({ to: '', card: '0' }); open('mirror', c)
    const all = await storageCall('GET', '/api/vms').catch(() => null)
    // A copy is made by the node: only to a machine that runs on the same one.
    setOthers((Array.isArray(all) ? all : []).filter(o => o.id !== vm.id && o.nodeName === vm.node && o.status === 'ACTIVE').sort((a, b) => a.name.localeCompare(b.name)))
  }
  const setTheMirror = (e, c) => {
    e.preventDefault()
    const to = (others || []).find(o => o.id === (mirror.to || others?.[0]?.id))
    return act(() => storageCall('PUT', `/api/vms/${vm.id}/nics/${c.n}/mirror`, { to: to.id, toCard: Number(mirror.card) || 0 }),
      `What ${cardName(c)} of ${vm.name} carries is copied to ${to.name}`)
  }
  const stopMirror = (c) => act(() => storageCall('DELETE', `/api/vms/${vm.id}/nics/${c.n}/mirror`), `What ${cardName(c)} of ${vm.name} carries is no longer copied`)

  const trunkOk = trunk.tagged.length > 0
  const flip = (name) => setTrunk(t => ({ native: t.native === name ? '' : t.native, tagged: t.tagged.includes(name) ? t.tagged.filter(x => x !== name) : [...t.tagged, name] }))

  return (
    <section className="vd vn">
      <style>{CSS}</style>
      <div className="vd-head">
        <h3>Network cards</h3>
        {admin && cards && asking !== 'add' && (
          <button className="vd-btn" disabled={!!cannotAdd} title={cannotAdd || undefined}
            onClick={() => { setError(''); setForm({ network: '', ip: '' }); setKind(free.length ? 'one' : 'trunk'); setTrunk({ tagged: [], native: '' }); setAsking('add') }}>Add a card</button>
        )}
      </div>
      {cards === null ? <p className="vd-note">Asking the node</p> : (
        <ul>
          {cards.map(c => {
            const n = c.network ? net(c.network) : null
            const mine = asking && asking !== 'add' && asking.n === c.n ? asking.what : null
            const reach = c.network ? reachOf(c.network) : null
            const t = c.traffic
            const dropped = t ? (t.droppedIn || 0) + (t.droppedOut || 0) : 0
            const copying = c.mirror?.state === 'copying'
            return (
              <li key={c.n}>
                <div className="vd-row">
                  <div>
                    <b>{c.first ? 'First card' : `Card ${c.n}`}</b>
                    {c.trunk
                      ? <span>A trunk: {c.trunk.networks.map(name => `${name}${net(name)?.vlan ? ` (VLAN ${net(name).vlan})` : ''}`).join(', ')} with {c.trunk.networks.length === 1 ? 'its VLAN tag' : 'their VLAN tags'}{c.trunk.native ? <>, and {c.trunk.native} without one</> : null}</span>
                      : <span>{c.network ? <>{c.network}{n?.internal ? (n.internal.wayOut ? ', internal' : ', internal with no way out') : n?.vlan ? `, VLAN ${n.vlan}` : ''}</> : 'The machines\u2019 own network, behind NAT'}</span>}
                    <dl className="vn-facts">
                      <div><dt>Address</dt><dd className="m">{c.trunk ? 'Set from inside the machine' : c.ip || (c.network ? 'From that network\u2019s DHCP' : 'none')}</dd></div>
                      <div><dt>MAC</dt><dd className="m">{c.mac || '\u2014'}</dd></div>
                    </dl>
                    {t && running && (
                      <dl className="vn-facts vn-now" aria-label="What the card carries now">
                        <div><dt>In</dt><dd className="m">{rate(t.inMbps || 0)} Mbit/s</dd></div>
                        <div><dt>Out</dt><dd className="m">{rate(t.outMbps || 0)} Mbit/s</dd></div>
                        <div><dt>Dropped</dt><dd className={dropped ? 'm vn-bad' : 'm'}>{dropped ? `${t.droppedIn || 0} in, ${t.droppedOut || 0} out` : 'none'}</dd></div>
                      </dl>
                    )}
                    {c.limit && <small className="vn-state">Held to {c.limit.inKbps ? speed(c.limit.inKbps) : 'no limit'} into the machine and {c.limit.outKbps ? speed(c.limit.outKbps) : 'no limit'} out of it.</small>}
                    {c.capturing && <small className="vn-state">Being captured.</small>}
                    {c.mirror && <small className={copying ? 'vn-state' : 'vn-state vn-wait'}>{copying ? 'Copied' : 'To be copied'} to {c.mirror.card === 0 ? 'the first card' : `the card ${c.mirror.card}`} of {c.mirror.toName || c.mirror.to}{copying ? '.' : `: ${c.mirror.state}.`} Neither machine moves to another node meanwhile.</small>}
                    {reach === 'cut-off' && <small className="vn-warn" role="alert">The network {c.network} does not reach {vm.node}: this card has nobody to talk to there.</small>}
                    {reach === 'small-frames' && <small className="vn-warn">Only small frames of {c.network} reach {vm.node}.</small>}
                    <small>{c.first
                      ? 'The machine\u2019s own. Its way out and its name servers come through it. Changed with Edit.'
                      : c.trunk
                        ? 'Set up from inside the machine, with an interface for each VLAN. The machines\u2019 firewall does not look into it.'
                        : 'Brings an address and nothing else: the way out stays the first card\u2019s.'}</small>
                  </div>
                  {admin && !mine && (
                    <div className="vd-acts">
                      <button className="vd-btn" disabled={!!gone} title={gone || undefined} onClick={() => openLimit(c)}>Limit</button>
                      <button className="vd-btn" disabled={!running} title={running ? undefined : `${vm.name} is not running`} onClick={() => openCapture(c)}>Capture</button>
                      <button className="vd-btn" disabled={!!gone} title={gone || undefined} onClick={() => openMirror(c)}>Mirror</button>
                      {!c.first && <button className="vd-btn danger" disabled={!!held} title={held || undefined} onClick={() => open('remove', c)}>Take away</button>}
                    </div>
                  )}
                </div>

                {mine === 'remove' && (
                  <div className="vd-ask" role="alert">
                    <p>{c.trunk ? <>Take the trunk away from {vm.name}?</> : <>Take the card on <b>{c.network}</b> away from {vm.name}?</>}{c.ip ? <> Its address <b className="m">{c.ip}</b> is free again.</> : null} The other cards keep their number and their place in the machine.</p>
                    {error && <p className="vd-error">{error}</p>}
                    <div>
                      <button className="vd-btn danger solid" onClick={() => remove(c)} disabled={busy}>{busy ? 'Taking away' : 'Take away'}</button>
                      <button className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </div>
                )}

                {mine === 'limit' && (
                  <form className="vd-ask" onSubmit={(e) => setTheLimit(e, c)}>
                    <div className="vn-two">
                      <label>Into the machine
                        <input autoFocus value={limit.in} onChange={e => { setError(''); setLimit(l => ({ ...l, in: e.target.value })) }} placeholder="No limit" autoComplete="off" spellCheck={false} /></label>
                      <label>Out of the machine
                        <input value={limit.out} onChange={e => { setError(''); setLimit(l => ({ ...l, out: e.target.value })) }} placeholder="No limit" autoComplete="off" spellCheck={false} /></label>
                    </div>
                    <p className="vn-say">A speed in bits per second: 500K, 200M, 1G. Empty: no limit. It takes effect at once, with the machine running or stopped, and goes with the machine to whatever node runs it. What goes over it waits a moment and then is dropped.</p>
                    {error && <p className="vd-error" role="alert">{error}</p>}
                    <div>
                      <button type="submit" className="vd-btn primary" disabled={busy}>{busy ? 'Setting' : 'Set the limit'}</button>
                      <button type="button" className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </form>
                )}

                {mine === 'capture' && (capture?.running ? (
                  <div className="vd-ask" role="status">
                    <p><b>Capturing.</b> <span className="m">{capture.packets}</span> frames, {size(capture.bytes)}, {Math.round(capture.lastedSeconds)} of {capture.seconds} seconds.{capture.host || capture.port ? <> Only {capture.host ? <>to or from <span className="m">{capture.host}</span></> : null}{capture.host && capture.port ? ', ' : ''}{capture.port ? <>port <span className="m">{capture.port}</span></> : null}.</> : null}</p>
                    {error && <p className="vd-error" role="alert">{error}</p>}
                    <div>
                      <button className="vd-btn primary" onClick={() => stopCapture(c)} disabled={busy}>{busy ? 'Stopping' : 'Stop now'}</button>
                      <button className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Close</button>
                    </div>
                  </div>
                ) : (
                  <form className="vd-ask" onSubmit={(e) => startCapture(e, c)}>
                    {capture && (
                      <p className="vn-last">The last capture: <span className="m">{capture.packets}</span> frames, {size(capture.bytes)}, in {Math.round(capture.lastedSeconds)} seconds, asked by {capture.by}. It ended because {capture.ended || 'it was over'}.{capture.missed ? <> <span className="vn-bad">{capture.missed} frames were missed: the node could not keep up.</span></> : null}{' '}
                        <button type="button" className="vd-btn" onClick={() => download(c)} disabled={busy}>Download the file</button></p>
                    )}
                    <div className="vn-two">
                      <label>For how long, in seconds
                        <input autoFocus value={wanted.seconds} onChange={e => { setError(''); setWanted(w => ({ ...w, seconds: e.target.value })) }} inputMode="numeric" autoComplete="off" />
                        <small>Up to 300.</small></label>
                      <label>At most, in megabytes
                        <input value={wanted.megabytes} onChange={e => { setError(''); setWanted(w => ({ ...w, megabytes: e.target.value })) }} placeholder="100" inputMode="numeric" autoComplete="off" />
                        <small>It ends at whichever comes first.</small></label>
                      <label>Only to or from this address
                        <input value={wanted.host} onChange={e => { setError(''); setWanted(w => ({ ...w, host: e.target.value })) }} placeholder="Any" autoComplete="off" spellCheck={false} /></label>
                      <label>Only this TCP or UDP port
                        <input value={wanted.port} onChange={e => { setError(''); setWanted(w => ({ ...w, port: e.target.value })) }} placeholder="Any" inputMode="numeric" autoComplete="off" /></label>
                    </div>
                    <p className="vn-say">Everything {cardName(c)} carries, both ways, into a file for Wireshark. It shows what the machine says to others: who asked is noted in the cluster{'\u2019'}s events. The file is kept for an hour on the node.</p>
                    {error && <p className="vd-error" role="alert">{error}</p>}
                    <div>
                      <button type="submit" className="vd-btn primary" disabled={busy}>{busy ? 'Starting' : 'Start capturing'}</button>
                      <button type="button" className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Close</button>
                    </div>
                  </form>
                ))}

                {mine === 'mirror' && (c.mirror ? (
                  <div className="vd-ask" role="alert">
                    <p>What {cardName(c)} carries is {copying ? 'copied' : 'to be copied'} to {c.mirror.card === 0 ? 'the first card' : `the card ${c.mirror.card}`} of <b>{c.mirror.toName || c.mirror.to}</b>{copying ? '' : <>, and now it is <b>{c.mirror.state}</b></>}. Stop copying it? Both machines can then move to another node again.</p>
                    {error && <p className="vd-error">{error}</p>}
                    <div>
                      <button className="vd-btn danger solid" onClick={() => stopMirror(c)} disabled={busy}>{busy ? 'Stopping' : 'Stop copying'}</button>
                      <button className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </div>
                ) : (
                  <form className="vd-ask" onSubmit={(e) => setTheMirror(e, c)}>
                    {others === null ? <p className="vd-note">Asking the node</p> : !others.length ? (
                      <p>No other machine is running on {vm.node}. A copy is made by the node, so the machine that receives it has to run on the same one.</p>
                    ) : (
                      <div className="vn-two">
                        <label>Copy it to the machine
                          <select autoFocus value={mirror.to || others[0].id} onChange={e => { setError(''); setMirror(m => ({ ...m, to: e.target.value })) }}>
                            {others.map(o => <option key={o.id} value={o.id}>{o.name}</option>)}
                          </select>
                          <small>The machines running on {vm.node}.</small></label>
                        <label>To its card number
                          <input value={mirror.card} onChange={e => { setError(''); setMirror(m => ({ ...m, card: e.target.value })) }} inputMode="numeric" autoComplete="off" />
                          <small>0 is its first card. Better a card it uses for nothing else.</small></label>
                      </div>
                    )}
                    <p className="vn-say">Everything {cardName(c)} carries, both ways, is copied to that machine, for an analyzer or an intrusion detector. While it lasts, neither machine is moved to another node. Who set it is noted in the cluster{'\u2019'}s events.</p>
                    {error && <p className="vd-error" role="alert">{error}</p>}
                    <div>
                      <button type="submit" className="vd-btn primary" disabled={busy || !others?.length}>{busy ? 'Setting' : 'Start copying'}</button>
                      <button type="button" className="vd-btn" onClick={() => setAsking(null)} disabled={busy}>Cancel</button>
                    </div>
                  </form>
                ))}
              </li>
            )
          })}
        </ul>
      )}
      {admin && cards && cannotAdd && asking !== 'add' && <p className="vd-note">{held ? `${held} to give it a card or take one away.` : `${cannotAdd}.`}</p>}

      {asking === 'add' && (
        <form className="vd-ask" onSubmit={add}>
          <div className="vd-seg" role="group" aria-label="What kind of card">
            <button type="button" className={kind === 'one' ? 'on' : ''} disabled={!free.length} onClick={() => { setError(''); setKind('one') }}>On one network</button>
            <button type="button" className={kind === 'trunk' ? 'on' : ''} disabled={!taggable.length} title={taggable.length ? undefined : 'No network of the site has a VLAN'} onClick={() => { setError(''); setKind('trunk') }}>A trunk: several networks</button>
          </div>
          {kind === 'one' && chosen && <>
            <label>Network
              <select autoFocus value={chosen.name} onChange={e => { setError(''); setForm(f => ({ ...f, network: e.target.value })) }}>
                {free.map(n => <option key={n.name} value={n.name}>{n.name}{n.internal ? (n.internal.wayOut ? ', internal' : ', internal with no way out') : n.vlan ? `, VLAN ${n.vlan}` : ''}{n.cidr ? `, ${n.cidr}` : ''}</option>)}
              </select>
              <small>{chosen.internal ? 'An internal network. A machine has one card on each network.' : 'A network of the site. A machine has one card on each network.'}</small></label>
            <label>Address
              <input value={form.ip} onChange={e => { setError(''); setForm(f => ({ ...f, ip: e.target.value })) }} placeholder={chosen.cidr ? `One of ${chosen.cidr}, or empty` : 'Empty'} autoComplete="off" spellCheck={false} disabled={!chosen.cidr} />
              <small>{chosen.internal ? 'Empty: the first of the range that is free. The card brings no gateway: the way out stays the first card\u2019s.' : chosen.cidr ? 'Empty: the machine asks that network\u2019s DHCP.' : `${chosen.name} has no range, so the machine asks its DHCP.`}</small></label>
            {reachOf(chosen.name) === 'cut-off' && <p className="vd-error" role="alert">The network {chosen.name} does not reach {vm.node}, where this machine is: it will not start there with this card.</p>}
            <p className="vn-say">Its system takes the card at its next start, from its seed. A system that reads no seed sees the card and is set up from inside.</p>
          </>}
          {kind === 'trunk' && <>
            <fieldset className="vn-pick">
              <legend>Networks it carries with their VLAN tags</legend>
              {taggable.map(n => (
                <label key={n.name}><input type="checkbox" checked={trunk.tagged.includes(n.name)} onChange={() => { setError(''); flip(n.name) }} /> {n.name}<span>VLAN {n.vlan}</span>{reachOf(n.name) === 'cut-off' ? <span className="vn-bad">does not reach {vm.node}</span> : null}</label>
              ))}
            </fieldset>
            <label>One network more, without a tag
              <select value={trunk.native} onChange={e => { setError(''); setTrunk(t => ({ ...t, native: e.target.value })) }}>
                <option value="">None: what the machine sends without a tag goes nowhere</option>
                {ofSite.filter(n => !trunk.tagged.includes(n.name)).map(n => <option key={n.name} value={n.name}>{n.name}{n.vlan ? `, VLAN ${n.vlan}` : ''}</option>)}
              </select></label>
            <p className="vn-say">For a router, a firewall or a machine that hosts others. The machine is set up from inside, with an interface for each VLAN: Caimanos gives a trunk no address. <b>The machines{'\u2019'} firewall does not look into a trunk</b>: filtering there is the machine{'\u2019'}s own work. It runs only on nodes that carry every one of these networks. To change the list, take the card away and give it again.</p>
          </>}
          {error && <p className="vd-error" role="alert">{error}</p>}
          <div>
            <button type="submit" className="vd-btn primary" disabled={busy || (kind === 'trunk' ? !trunkOk : !chosen)}>{busy ? 'Adding' : kind === 'trunk' ? 'Add the trunk' : 'Add'}</button>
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
.vn-facts dd { margin: 0; font-size: 12.5px; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
.vn-facts dd.m, .vn .m { font-family: var(--mono, ui-monospace, SFMono-Regular, Menlo, monospace); }
.vn-now { margin-top: 2px; }
/* Four things can be done to a card: they go under what it says, not beside it. */
.vn .vd-row { flex-direction: column; gap: 8px; }
.vn .vd-row > div:first-child { width: 100%; }
.vn .vd-acts { max-width: none; justify-content: flex-start; }
.vn .vd-row small.vn-warn { color: var(--red); font-weight: 500; }
.vn .vd-row small.vn-state { color: var(--text); }
.vn .vd-row small.vn-wait { color: var(--amber, var(--red)); font-weight: 500; }
.vn .vn-bad { color: var(--red); font-weight: 500; }
.vn-say { color: var(--dim); font-size: 12.5px; }
.vn-say b { color: var(--text); font-weight: 600; }
.vn-last { font-size: 13px; }
.vn-last .vd-btn { margin-left: 6px; }
.vn-two { display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); gap: 10px 14px; }
.vn-pick { border: 1px solid var(--line2); border-radius: 6px; padding: 8px 12px 10px; margin: 0; display: grid; gap: 6px; }
.vn-pick legend { font-size: 13px; font-weight: 500; padding: 0 4px; }
.vd-ask .vn-pick label { display: flex; align-items: center; gap: 8px; font-weight: 400; }
.vd-ask .vn-pick input { width: auto; }
.vn-pick label span { color: var(--dim); font-size: 12px; }
`
