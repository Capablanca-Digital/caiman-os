const STORAGE_KEY = 'caiman_clusters';
const ACTIVE_KEY  = 'caiman_active_cluster';

export function loadClusters() {
  try { return JSON.parse(localStorage.getItem(STORAGE_KEY) || '[]'); }
  catch { return []; }
}
export function saveClusters(clusters) {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(clusters));
}
// crypto.randomUUID exists only on pages served over https or from
// localhost. A node reached at http://its-address has no such thing, and
// this id only tells apart the nodes one browser is signed in to.
function newId() {
  if (globalThis.crypto?.randomUUID) return crypto.randomUUID();
  const bytes = new Uint8Array(16);
  if (globalThis.crypto?.getRandomValues) crypto.getRandomValues(bytes);
  else for (let i = 0; i < 16; i++) bytes[i] = Math.floor(Math.random() * 256);
  return Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
}

export function addCluster({ name, url, token, color }) {
  const clusters = loadClusters();
  const id = newId();
  const entry = { id, name, url: url.replace(/\/$/, ''), token, color, addedAt: new Date().toISOString() };
  saveClusters([...clusters, entry]);
  return entry;
}
export function removeCluster(id) {
  saveClusters(loadClusters().filter(c => c.id !== id));
  if (getActiveClusterId() === id) setActiveCluster(null);
}
/// End the session on this browser: forget the node's token and tell the
/// app. `expired` is true when the node refused the token, false when the
/// person asked to leave.
export function signOut(expired = false) {
  const id = getActiveClusterId();
  if (!id) return;
  removeCluster(id);
  window.dispatchEvent(new CustomEvent('caiman:signed-out', { detail: { expired } }));
}
export function getActiveClusterId() { return localStorage.getItem(ACTIVE_KEY); }
export function setActiveCluster(id) {
  if (id) localStorage.setItem(ACTIVE_KEY, id);
  else localStorage.removeItem(ACTIVE_KEY);
}
export function getActiveCluster() {
  const id = getActiveClusterId();
  return loadClusters().find(c => c.id === id) || null;
}
export async function probeCluster({ url, token }) {
  const res = await fetch(`${url}/health`, {
    headers: { Authorization: `Bearer ${token}` },
    signal: AbortSignal.timeout(5000),
    mode: 'cors',
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}
export function decodeTokenInfo(token) {
  try {
    const raw = token.startsWith('caim_') ? token.slice(5) : token;
    const payload = JSON.parse(atob(raw.split('.')[1]));
    return {
      name: payload.sub, role: payload.role, cluster: payload.cluster,
      expiresAt: payload.exp ? new Date(payload.exp * 1000) : null,
      isExpired: payload.exp ? Date.now() > payload.exp * 1000 : false,
    };
  } catch { return null; }
}
