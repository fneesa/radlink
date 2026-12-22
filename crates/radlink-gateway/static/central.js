const $ = (id) => document.getElementById(id);
$('token').value = sessionStorage.getItem('rl_central') || '';
$('save').onclick = () => { sessionStorage.setItem('rl_central', $('token').value); refresh(); };

async function api(path, body) {
  const headers = { Authorization: 'Bearer ' + $('token').value };
  if (body) headers['Content-Type'] = 'application/json';
  try {
    const r = await fetch(path, { method: body ? 'POST' : 'GET', headers, body: body ? JSON.stringify(body) : undefined });
    const text = await r.text();
    let data; try { data = JSON.parse(text); } catch { data = { error: text }; }
    return { ok: r.ok, status: r.status, data };
  } catch (e) { return { ok: false, status: 0, data: { error: e.message } }; }
}
function el(tag, text, cls) { const e = document.createElement(tag); if (text !== undefined) e.textContent = text; if (cls) e.className = cls; return e; }
function ago(s) { return s < 120 ? s + ' s ago' : s < 7200 ? Math.round(s / 60) + ' min ago' : s < 172800 ? Math.round(s / 3600) + ' h ago' : Math.round(s / 86400) + ' days ago'; }

async function refresh() {
  if (!$('token').value) { $('auth').textContent = 'enter a token'; return; }
  const r = await api('/api/gateways');
  $('auth').textContent = r.ok ? 'authenticated' : r.data.error || 'failed ' + r.status;
  $('auth').className = r.ok ? 'ok' : 'err';
  // Old data must not look current.
  if (!r.ok) { $('gateways').replaceChildren(); $('events').replaceChildren(); return; }
  $('gateways').replaceChildren(...(r.data.length ? r.data.map(row) : [el('tr', 'No gateway has reported yet.')]));
  const pick = $('filter');
  if (pick.options.length !== r.data.length + 1) {
    const chosen = pick.value;
    pick.replaceChildren(pick.options[0], ...r.data.map((g) => el('option', g.gateway)));
    pick.value = chosen;
  }
  loadEvents();
}
function row(g) {
  const tr = el('tr');
  const cell = (text, cls) => tr.append(el('td', text, cls));
  cell(g.gateway);
  // Written by the gateway, possibly by another version of it: one odd report must not hide the others.
  const s = g.status && g.status.health && Array.isArray(g.status.radios) ? g.status : null;
  cell(g.trouble || (s ? 'ready (' + s.health.mode + ')' : 'online, no details'), g.trouble ? 'err' : 'ok');
  cell(ago(g.seen_secs_ago), g.online ? '' : 'err');
  cell(g.version);
  // What an offline gateway said last may no longer be true.
  cell(!s ? '\u2013' : (g.online ? '' : 'last known: ') + s.radios.map((r) => r.name + ' ' + r.ptt).join(', '));
  const p = g.proposal;
  cell(p ? p.state + ' (' + p.author + ', ' + p.created + (p.note ? ': ' + p.note : '') + ')' : '\u2013');
  const td = el('td'), b = el('button', 'Configuration');
  b.onclick = () => edit(g.gateway); td.append(b); tr.append(td);
  return tr;
}
async function loadEvents() {
  const q = new URLSearchParams({ all: $('all').checked });
  if ($('filter').value) q.set('gateway', $('filter').value);
  const r = await api('/api/events?' + q);
  if (!r.ok) { $('events').replaceChildren(el('div', r.data.error, 'err')); return; }
  const line = (e) => el('div', e.ts + ' \u00b7 ' + e.gateway + ' \u00b7 ' + (e.radio === null || e.event.startsWith('radio ') ? '' : 'radio ' + e.radio + ' \u00b7 ') + e.event);
  $('events').replaceChildren(...(r.data.length ? r.data.map(line) : [el('div', 'none')]));
}
let editing;
async function edit(gateway) {
  const r = await api('/api/gateways/' + encodeURIComponent(gateway) + '/config');
  if (!r.ok) { alert(r.data.error); return; }
  editing = { gateway, base: r.data.sha256 };
  $('etitle').textContent = 'Configuration of ' + gateway;
  $('toml').value = r.data.toml;
  $('note').value = ''; $('eresult').textContent = '';
  $('history').textContent = r.data.history.map((h) => h.since).join(', ');
  $('editor').hidden = false;
  $('editor').scrollIntoView({ behavior: 'smooth' });
}
$('close').onclick = () => { $('editor').hidden = true; };
$('propose').onclick = async () => {
  const r = await api('/api/gateways/' + encodeURIComponent(editing.gateway) + '/proposal', { base_sha256: editing.base, toml: $('toml').value, note: $('note').value });
  $('eresult').textContent = r.ok ? 'Proposed. It is not applied yet.' : r.data.error || 'failed ' + r.status;
  $('eresult').className = r.ok ? 'ok' : 'err';
  if (r.ok) refresh();
};
$('filter').onchange = loadEvents;
$('all').onchange = loadEvents;
refresh(); setInterval(refresh, 10000);
