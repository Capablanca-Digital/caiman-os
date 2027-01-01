import pkg from '../../package.json'
import { useState } from 'react'
import { addCluster, setActiveCluster } from '../components/clusters/ClusterStore.js'

// The public demo has its API on a separate host. Anywhere else the
// dashboard is served by the node itself, next to its API.
const API_URL = window.location.hostname.endsWith('caimanos.com')
  ? 'https://api.caimanos.com'
  : window.location.origin

export default function Login({ onLogin, notice = '' }) {
  const [username, setUsername] = useState('admin')
  const [password, setPassword] = useState('')
  const [error, setError]       = useState('')
  const [loading, setLoading]   = useState(false)

  const handleLogin = async (e) => {
    e.preventDefault()
    setLoading(true)
    setError('')
    try {
      const res = await fetch(`${API_URL}/auth/token`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username, password }),
      })
      const data = await res.json()
      if (!res.ok) throw new Error(data.error || 'Login failed')
      const cluster = addCluster({
        name:  window.location.hostname,
        url:   API_URL,
        token: data.token,
        color: 'var(--green)',
      })
      setActiveCluster(cluster.id)
      onLogin()
    } catch (err) {
      setError(err.message)
    } finally {
      setLoading(false)
    }
  }

  const field = { width: '100%', height: 40, background: 'var(--panel)', border: '1px solid var(--line2)', borderRadius: 6,
    padding: '0 12px', color: 'var(--text)', font: 'inherit', fontSize: 14, boxSizing: 'border-box' }
  const label = { color: 'var(--dim)', fontSize: 13, fontWeight: 500, display: 'block', marginBottom: 6 }
  return (
    <div style={{ minHeight: '100vh', display: 'flex', alignItems: 'center', justifyContent: 'center', padding: 16,
      background: 'var(--bg)', color: 'var(--text)', fontFamily: 'Inter, system-ui, sans-serif' }}>
      <div style={{ background: 'var(--panel)', border: '1px solid var(--line)', borderRadius: 6, padding: '32px 32px 24px',
        width: 380, maxWidth: '100%', boxShadow: 'var(--shadow)' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 28 }}>
          <span aria-hidden="true" style={{ width: 40, height: 40, borderRadius: 10, background: 'var(--mark)', color: 'var(--on-mark)', display: 'grid', placeItems: 'center', flex: 'none' }}>
            <svg viewBox="0 0 32 24" width="28" height="21"><path d="M1 16c2.6 0 3.9-2.9 6-5.4 2-2.4 5.9-2.9 8.3-.8 1.4 1.2 2.3 2.3 4.6 2.5l5 .3c1.1 0 1.6-1.4 3-1.400 1.500 0 2.300 1.100 2.900 2.200.6 1.100 1.200 2.600 1.200 2.600z" fill="currentColor"/></svg>
          </span>
          <div>
            <div style={{ fontSize: 20, fontWeight: 700, letterSpacing: '-0.01em', lineHeight: 1.2 }}>Caimanos</div>
            <div style={{ color: 'var(--dim)', fontSize: 11, fontWeight: 600, letterSpacing: '0.16em' }}>HAVANA</div>
          </div>
        </div>
        <form onSubmit={handleLogin}>
          <div style={{ marginBottom: 14 }}>
            <label htmlFor="login-user" style={label}>Username</label>
            <input id="login-user" value={username} onChange={e => setUsername(e.target.value)} style={field} autoFocus autoComplete="username" />
          </div>
          <div style={{ marginBottom: 20 }}>
            <label htmlFor="login-pass" style={label}>Password</label>
            <input id="login-pass" type="password" value={password} onChange={e => setPassword(e.target.value)} style={field} autoComplete="current-password" />
          </div>
          {notice && !error && (
            <div role="status" style={{ border: '1px solid var(--line2)', borderRadius: 6, padding: '10px 12px', color: 'var(--text)',
              fontSize: 13, marginBottom: 16 }}>{notice}</div>
          )}
          {error && (
            <div role="alert" style={{ background: 'color-mix(in srgb, var(--red) 10%, transparent)', border: '1px solid color-mix(in srgb, var(--red) 45%, transparent)',
              borderRadius: 6, padding: '10px 12px', color: 'var(--red)', fontSize: 13, marginBottom: 16 }}>{error}</div>
          )}
          <button type="submit" disabled={loading}
            style={{ width: '100%', height: 40, background: 'var(--green2)', color: 'var(--on-green)', border: 'none', borderRadius: 6,
              font: 'inherit', fontSize: 14, fontWeight: 600, cursor: loading ? 'wait' : 'pointer', opacity: loading ? 0.7 : 1 }}>
            {loading ? 'Authenticating...' : 'Sign In'}
          </button>
        </form>
        <div style={{ textAlign: 'center', marginTop: 20, color: 'var(--faint)', fontSize: 12 }}>
          Caimanos v{pkg.version} · Capablanca Digital
        </div>
      </div>
    </div>
  )
}
