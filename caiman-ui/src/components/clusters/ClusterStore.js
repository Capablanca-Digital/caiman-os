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

// A colour and a word a person gives a cluster, to tell production from
// tests at a glance. A cluster that knows who it is keeps its name, label
// and colour itself, the same for everyone (see `learn`); what an older
// cluster is shown by is kept in this browser alone.
export const TINTS = ['red', 'amber', 'green', 'teal', 'blue', 'purple'];
export const TINT_WORD = { red: 'Red', amber: 'Amber', green: 'Green', teal: 'Teal', blue: 'Blue', purple: 'Purple' };
export const LABELS = ['Production', 'Staging', 'Test', 'Lab'];
export const LABEL_LENGTH = 16;
// The colour of a cluster as a theme colour, or null when it was given none.
export function tintOf(cluster) { return TINTS.includes(cluster?.tint) ? `var(--${cluster.tint})` : null; }
export function labelOf(cluster) { return String(cluster?.label || '').trim().slice(0, LABEL_LENGTH); }
// Whether a cluster needs telling apart: it was given a colour or a
// label, or this browser is signed in to more than one.
export function isMarked(cluster) { return !!cluster && (!!tintOf(cluster) || !!labelOf(cluster) || loadClusters().length > 1); }
// " on production (Production)", for a question that cannot be undone;
// nothing when there is one cluster and it was given no colour or label.
export function whereWords(cluster = getActiveCluster()) {
  if (!isMarked(cluster)) return '';
  const label = labelOf(cluster);
  return ` on ${cluster.name}${label && label.toLowerCase() !== String(cluster.name).toLowerCase() ? ` (${label})` : ''}`;
}

export function addCluster({ name, url, token, color, tint, label }) {
  const clusters = loadClusters();
  const id = newId();
  const entry = { id, name, url: url.replace(/\/$/, ''), token, color, addedAt: new Date().toISOString() };
  if (TINTS.includes(tint)) entry.tint = tint;
  if (labelOf({ label })) entry.label = labelOf({ label });
  saveClusters([...clusters, entry]);
  return entry;
}
export function updateCluster(id, patch) {
  // A linked cluster is asked with the session of the one it is reached
  // through: a new token there is its token too.
  const through = 'token' in patch ? { token: patch.token } : null;
  saveClusters(loadClusters().map(c => c.id === id ? { ...c, ...patch } : through && c.via === id ? { ...c, ...through } : c));
}

// ---- clusters linked with one this browser is signed in to ---------------
// They need no session of their own: the cluster signed in to asks them on
// behalf of whoever is signed in, and each attends with the role its link
// grants. Here one is a cluster like the others, whose address is a path of
// the cluster it is reached through.
export function isLinked(cluster) { return !!cluster?.via; }
// The cluster a linked one is reached through; of any other, itself.
export function entryOf(cluster) { return cluster?.via ? loadClusters().find(c => c.id === cluster.via) || null : cluster; }
// Take in what a cluster says of those linked with it (`/api/everywhere/
// clusters`): they appear, change and go by themselves. One this browser
// is also signed in to directly is left as it is, once.
export function syncLinked(entryId, said) {
  const all = loadClusters();
  const entry = all.find(c => c.id === entryId && !c.via);
  if (!entry || !Array.isArray(said)) return false;
  const direct = new Set(all.filter(c => !c.via).map(c => c.own?.id).filter(Boolean));
  const wanted = said.filter(l => l && !l.own && l.id && l.role && l.role !== 'none' && l.state !== 'refused' && !direct.has(l.id));
  const others = all.filter(c => c.via !== entry.id);
  const mine = wanted.map(l => {
    const id = `${entry.id}~${l.id}`;
    const was = all.find(c => c.id === id) || { id, addedAt: new Date().toISOString() };
    const name = l.name || was.name || l.id;
    return { ...was, via: entry.id, at: l.id, name, url: `${entry.url}/api/at/${l.id}`, token: entry.token, role: l.role,
      label: labelOf(l), tint: TINTS.includes(l.tint) ? l.tint : '', own: { id: l.id, name: l.name || '', label: labelOf(l), tint: TINTS.includes(l.tint) ? l.tint : '' } };
  });
  // In the list right after the cluster they are reached through.
  const next = others.flatMap(c => c.id === entry.id ? [c, ...mine] : [c]);
  if (JSON.stringify(next) === JSON.stringify(all)) return false;
  saveClusters(next);
  const active = getActiveClusterId();
  if (active && !next.some(c => c.id === active)) { setActiveCluster(entry.id); window.dispatchEvent(new CustomEvent('caiman:cluster-changed')); }
  window.dispatchEvent(new CustomEvent('caiman:cluster-marked'));
  return true;
}
// What a cluster says of itself, taken into what this browser shows it
// by. What the cluster has set wins over what was typed here. What it
// had set and no longer has goes from here too, unless this browser was
// given something else meanwhile; a name is never taken away. A cluster
// that says nothing (an older version, or a node in none) changes
// nothing. Returns the cluster as it is kept now.
export function learn(id, said) {
  const kept = loadClusters().find(c => c.id === id);
  if (!kept || !said || !said.id) return kept;
  const own = { id: said.id, name: said.name || '', label: labelOf(said), tint: TINTS.includes(said.tint) ? said.tint : '' };
  const was = kept.own || {};
  const patch = {};
  for (const field of ['name', 'label', 'tint']) {
    if (own[field]) { if (kept[field] !== own[field]) patch[field] = own[field]; }
    else if (field !== 'name' && was[field] && kept[field] === was[field]) patch[field] = '';
  }
  if (['id', 'name', 'label', 'tint'].some(f => was[f] !== own[f])) patch.own = own;
  if (!Object.keys(patch).length) return kept;
  updateCluster(id, patch);
  window.dispatchEvent(new CustomEvent('caiman:cluster-marked'));
  return { ...kept, ...patch };
}
// Whether the cluster keeps its own name: it answered with an identifier.
export function knowsItself(cluster) { return !!cluster?.own?.id; }
// As the cluster takes a name: letters, digits, '.', '_' and '-'.
export const NAME_PATTERN = '[A-Za-z0-9][A-Za-z0-9._\\-]{0,39}';
// A cluster whose token is no longer taken stays in the list, marked:
// the others go on, and this one asks to sign in again.
export function markExpired(id) {
  const kept = loadClusters().find(c => c.id === id);
  // A linked cluster has no session to end: it is the one it is reached
  // through that asks to sign in again, and takes its linked ones with it.
  if (kept?.via) return;
  saveClusters(loadClusters().filter(c => c.via !== id));
  updateCluster(id, { token: '', expired: true });
}

// Sign in to a cluster as a person does: its address, a user and a
// password. What comes back is a token; the password is kept nowhere.
export async function signIn({ url, username, password }) {
  const at = url.trim().replace(/\/+$/, '');
  let res;
  try {
    res = await fetch(`${at}/auth/token`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username, password }), signal: AbortSignal.timeout(8000),
    });
  } catch {
    // A page opened over https may not talk to an address over http, and
    // the browser does not say that is why.
    const mixed = window.location.protocol === 'https:' && at.startsWith('http://');
    throw new Error(mixed
      ? 'This page was opened over https and that address is http: the browser will not let one talk to the other. Open the console over http, or give an https address.'
      : `Nothing answers at ${at}. Check the address and that this computer reaches it.`);
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(res.status === 401 || res.status === 403 ? 'That user and password are not taken there.' : (data.error || `It answered ${res.status}.`));
  if (!data.token) throw new Error('It answered, and gave no token: is that a Caimanos node?');
  return { url: at, token: data.token };
}

// One request to one cluster, whichever is the active one.
export async function fetchFrom(cluster, path, options = {}) {
  if (!cluster?.token) return { ok: false, status: 401, data: null };
  try {
    const res = await fetch(`${cluster.url}${path}`, {
      ...options,
      headers: { Authorization: `Bearer ${cluster.token}`, ...(options.body ? { 'Content-Type': 'application/json' } : {}), ...options.headers },
      signal: AbortSignal.timeout(8000),
    });
    const data = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, data };
  } catch { return { ok: false, status: 0, data: null }; }
}

// Whether the console shows one cluster or all of them at once.
const SCOPE_KEY = 'caiman_scope';
export function getScope() { return localStorage.getItem(SCOPE_KEY) === 'all' && loadClusters().length > 1 ? 'all' : 'one'; }
export function setScope(scope) {
  localStorage.setItem(SCOPE_KEY, scope);
  window.dispatchEvent(new CustomEvent('caiman:cluster-changed'));
}

export function removeCluster(id) {
  saveClusters(loadClusters().filter(c => c.id !== id && c.via !== id));
  if (getActiveClusterId() === id) setActiveCluster(null);
}
/// End the session on this browser: forget the node's token and tell the
/// app. `expired` is true when the node refused the token, false when the
/// person asked to leave.
export function signOut(expired = false) {
  const id = getActiveClusterId();
  if (!id) return;
  // With other clusters signed in to, one that stops taking its token
  // does not end the session: it is marked, and the rest are shown.
  const others = loadClusters().filter(c => c.id !== id && c.token);
  if (expired && others.length) {
    markExpired(id);
    setActiveCluster(others[0].id);
    setScope('all');
    return;
  }
  removeCluster(id);
  if (others.length) {
    setActiveCluster(others[0].id);
    window.dispatchEvent(new CustomEvent('caiman:cluster-changed'));
    return;
  }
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
// The role the session with a cluster carries: admin, operator or viewer.
// The API decides what a token may do; this only keeps the console from
// offering what it knows will be refused.
export function roleOf(cluster = getActiveCluster()) {
  // In a linked cluster: the lesser of the role at home and what it grants.
  if (cluster?.via) return cluster.role || 'viewer';
  return decodeTokenInfo(cluster?.token || '')?.role || 'viewer';
}
export const ROLE_WORD = { admin: 'Administrator', operator: 'Operator', viewer: 'Read-only' };
// An administrator changes anything.
export function isAdministrator(cluster = getActiveCluster()) { return roleOf(cluster) === 'admin'; }
// An operator runs the machines and their disks, as an administrator does.
export function mayOperate(cluster = getActiveCluster()) {
  const role = roleOf(cluster);
  return role === 'admin' || role === 'operator';
}
// A change of one's own password ends the session it was made with, and
// the answer brings another: kept in its place, so the console goes on.
export function keepSession(token) {
  const id = entryOf(getActiveCluster())?.id;
  if (!id || !token) return;
  updateCluster(id, { token });
  window.dispatchEvent(new CustomEvent('caiman:cluster-changed'));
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
      // The source someone signed in through, if not a user kept here.
      source: typeof payload.provider === 'string' && payload.provider.startsWith('source:') ? payload.provider.slice(7) : null,
      expiresAt: payload.exp ? new Date(payload.exp * 1000) : null,
      isExpired: payload.exp ? Date.now() > payload.exp * 1000 : false,
    };
  } catch { return null; }
}
