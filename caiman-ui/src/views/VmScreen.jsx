import { useEffect, useRef, useState } from 'react'
import { getActiveCluster, isLinked } from '../components/clusters/ClusterStore.js'

// A machine's screen in its console: what its system draws, as it draws
// it, and its keyboard and mouse.
//
// The node sends the size of the screen and then each piece of it that
// changes, as a small PNG with where it belongs; the pieces are drawn on a
// canvas in the order they came. Keys go back by the name the browser
// gives them (KeyA, Enter), which says where the key is on the board: the
// machine's system makes of it the letter its own layout says.
//
// The machine's mouse only knows how far it moved, not where the pointer
// is. So the screen takes the pointer while it is used (a click on it),
// and gives it back on Escape: the browser's own rule, which no page can
// change. The keys a browser or a desktop keep for themselves have a
// button each.

const HELD = (e) => (e.buttons & 1) | (e.buttons & 2) | (e.buttons & 4)

export default function VmScreen({ vm, on }) {
  const canvas = useRef(null)
  const frame = useRef(null)
  const socket = useRef(null)
  const down = useRef(new Set())
  const [size, setSize] = useState(null)     // { width, height } once the node has said
  const [state, setState] = useState('opening') // opening | live | blank | closed
  const [note, setNote] = useState('')
  const [held, setHeld] = useState(false)    // the screen has the pointer
  const [large, setLarge] = useState(false)
  const [again, setAgain] = useState(0)

  const say = (words) => { const ws = socket.current; if (ws && ws.readyState === 1) ws.send(words) }
  const press = (...codes) => { for (const c of codes) say(`+${c}`); for (const c of [...codes].reverse()) say(`-${c}`) }
  const release = () => { for (const code of down.current) say(`-${code}`); down.current.clear(); say('b0') }

  useEffect(() => {
    const cluster = getActiveCluster()
    setSize(null); setNote(''); setState('opening')
    if (!on) { setState('closed'); setNote('This virtual machine is stopped.'); return }
    if (!cluster || isLinked(cluster)) { setState('closed'); setNote('Through a link between clusters the screen is not shown. Sign in to the cluster that runs the machine.'); return }
    let ws
    // Pieces are decoded apart and must be drawn in the order they came.
    let drawing = Promise.resolve()
    const number = (view, at) => view.getUint16(at, true)
    try {
      ws = new WebSocket(`${cluster.url.replace(/^http/, 'ws')}/api/vms/${vm.id}/console/screen/ws?token=${encodeURIComponent(cluster.token || '')}`)
    } catch { setState('closed'); setNote('The screen could not be opened.'); return }
    ws.binaryType = 'arraybuffer'
    ws.onmessage = (e) => {
      if (typeof e.data === 'string') { setState('closed'); setNote(e.data.replace(/^\[screen\]\s*/, '').replace(/^./, c => c.toUpperCase())); return }
      const view = new DataView(e.data)
      const kind = view.getUint8(0)
      if (kind === 0) { drawing = drawing.then(() => { setState('blank') }); return }
      if (kind === 1) {
        const width = number(view, 1), height = number(view, 3)
        drawing = drawing.then(() => {
          const c = canvas.current
          if (c) { c.width = width; c.height = height }
          setSize({ width, height }); setState('live'); setNote('')
        })
        return
      }
      if (kind === 2) {
        const x = number(view, 1), y = number(view, 3)
        const decoded = createImageBitmap(new Blob([new Uint8Array(e.data, 9)], { type: 'image/png' }))
        drawing = drawing.then(() => decoded).then(piece => { canvas.current?.getContext('2d').drawImage(piece, x, y); piece.close?.() }).catch(() => {})
      }
    }
    ws.onclose = () => { socket.current = null; loose.current = false; setFree(false); setHeld(false); setState('closed') }
    socket.current = ws
    return () => { socket.current = null; ws.onclose = null; ws.close(); down.current.clear() }
  }, [vm.id, on, again])

  // The pointer taken and given back, and the keys let go when it is.
  useEffect(() => {
    const changed = () => {
      const mine = document.pointerLockElement === canvas.current
      if (loose.current) return
      setHeld(mine)
      if (!mine) release()
    }
    document.addEventListener('pointerlockchange', changed)
    return () => document.removeEventListener('pointerlockchange', changed)
  }, [])

  // A browser may refuse to hand the pointer over (one inside another
  // application does). The screen is then held without it: the keyboard
  // while the screen has the focus, the mouse while it is over the screen.
  const loose = useRef(false)
  const [free, setFree] = useState(false)
  const hold = () => {
    const el = canvas.current
    if (!el) return
    el.focus()
    const without = () => { if (document.pointerLockElement === el) return; loose.current = true; setFree(true); setHeld(true) }
    try {
      const asked = el.requestPointerLock ? el.requestPointerLock() : null
      if (!el.requestPointerLock) without()
      else if (asked && asked.catch) asked.catch(without)
    } catch { without() }
  }
  const letGo = () => { if (!loose.current) return; loose.current = false; setFree(false); setHeld(false); release() }

  // The mouse: what it moved since the last frame drawn, in one message.
  const moved = useRef({ x: 0, y: 0, asked: false })
  const move = (e) => {
    if (!held) return
    const m = moved.current
    m.x += e.movementX; m.y += e.movementY
    if (m.asked) return
    m.asked = true
    requestAnimationFrame(() => {
      m.asked = false
      const x = Math.max(-2000, Math.min(2000, Math.round(m.x))), y = Math.max(-2000, Math.min(2000, Math.round(m.y)))
      m.x = 0; m.y = 0
      if (x || y) say(`m${x},${y}`)
    })
  }
  const button = (e) => {
    e.preventDefault()
    if (!held) { if (state === 'live') hold(); return }
    say(`b${HELD(e)}`)
  }
  const wheel = (e) => { if (held && e.deltaY) say(`w${e.deltaY > 0 ? 1 : -1}`) }
  const key = (e) => {
    if (!held) return
    e.preventDefault()
    if (loose.current && e.code === 'Escape') { if (e.type === 'keydown') letGo(); return }
    if (!e.code) return
    if (e.type === 'keydown') { down.current.add(e.code); say(`+${e.code}`) }
    else { down.current.delete(e.code); say(`-${e.code}`) }
  }

  const live = state === 'live'
  const words = note || (state === 'opening' ? 'Asking the node for the screen.'
    : state === 'blank' ? 'The machine has its screen turned off: its system has not started drawing, or has stopped.'
    : state === 'closed' ? 'The screen is closed.' : '')

  return (
    <div className={`vs${large ? ' vs-large' : ''}`} ref={frame}>
      <div className="vs-bar">
        <span className={`vs-state${live ? ' on' : ''}`}>{live ? 'Live' : state === 'opening' ? 'Opening' : state === 'blank' ? 'Screen off' : 'Closed'}</span>
        {size && <span className="vs-size">{size.width} × {size.height}</span>}
        <span className="vs-gap" />
        <button className="vm-btn" disabled={!live} onClick={() => press('ControlLeft', 'AltLeft', 'Delete')} title="Press Ctrl, Alt and Delete on the machine's keyboard">Ctrl+Alt+Del</button>
        <button className="vm-btn" disabled={!live} onClick={() => press('MetaLeft')} title="Press the Windows key on the machine's keyboard">Win</button>
        <button className="vm-btn" disabled={!live} onClick={() => press('Escape')} title="Press Escape on the machine's keyboard: on yours it gives the pointer back">Esc</button>
        <button className="vm-btn" disabled={!live} onClick={() => press('AltLeft', 'Tab')} title="Press Alt and Tab on the machine's keyboard">Alt+Tab</button>
        <button className="vm-btn" onClick={() => setLarge(l => !l)} aria-pressed={large}>{large ? 'Back to the panel' : 'Large'}</button>
        {state === 'closed' && on && <button className="vm-btn strong" onClick={() => setAgain(n => n + 1)}>Open again</button>}
      </div>
      <div className="vs-stage">
        <canvas ref={canvas} tabIndex={0} hidden={!size || state === 'blank'} className={held ? 'held' : ''}
          aria-label={`Screen of ${vm.name}`} width={1280} height={800}
          onMouseMove={move} onMouseDown={button} onMouseUp={button} onWheel={wheel} onContextMenu={e => e.preventDefault()}
          onKeyDown={key} onKeyUp={key} onBlur={letGo} />
        {words && <p className="vs-words">{words}</p>}
      </div>
      <p className="vs-foot">
        {held && free ? <><b>The screen has your keyboard, and your mouse while it is over it.</b> This browser does not hand the pointer over. Press Escape to take them back.</>
          : held ? <><b>The screen has your keyboard and mouse.</b> Press Escape to take them back.</>
          : live ? 'Click the screen to use its keyboard and mouse.'
          : 'The keyboard and the mouse work while the screen is live.'}
      </p>
    </div>
  )
}

export const SCREEN_CSS = `
.vs { flex: 1; display: flex; flex-direction: column; min-height: 0; background: var(--panel); }
.vs-large { position: fixed; inset: 0; z-index: 180; }
.vs-bar { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; padding: 8px 12px 8px 18px; border-bottom: 1px solid var(--line); }
.vs-bar .vm-btn { height: 26px; padding: 0 9px; font-size: 12.5px; }
.vs-gap { flex: 1; }
.vs-state { display: inline-flex; align-items: center; gap: 6px; font-size: 12.5px; font-weight: 600; color: var(--dim); }
.vs-state::before { content: ''; width: 8px; height: 8px; border-radius: 50%; background: var(--dim); }
.vs-state.on { color: var(--text); } .vs-state.on::before { background: var(--green); }
.vs-size { font-size: 12.5px; color: var(--dim); font-variant-numeric: tabular-nums; }
.vs-stage { flex: 1; min-height: 0; display: flex; align-items: center; justify-content: center; background: #05080c; position: relative; overflow: hidden; }
.vs-stage canvas { max-width: 100%; max-height: 100%; object-fit: contain; outline: none; cursor: pointer; image-rendering: auto; }
.vs-stage canvas:focus-visible { box-shadow: 0 0 0 2px var(--green); }
.vs-stage canvas.held { cursor: none; }
.vs-words { position: absolute; left: 18px; right: 18px; text-align: center; color: #9aa7b4; font-size: 13px; }
.vs-stage canvas:not([hidden]) + .vs-words { top: 12px; background: rgba(5,8,12,.82); padding: 6px 10px; border-radius: 6px; width: fit-content; margin: 0 auto; }
.vs-foot { padding: 7px 16px 7px 18px; font-size: 12.5px; color: var(--dim); border-top: 1px solid var(--line); }
.vs-foot b { color: var(--text); font-weight: 600; }
`
