const $ = (id) => document.getElementById(id);
$('token').value = sessionStorage.getItem('rl_token') || '';
$('op').value = sessionStorage.getItem('rl_op') || '';
$('save').onclick = () => { sessionStorage.setItem('rl_token', $('token').value); sessionStorage.setItem('rl_op', $('op').value); refresh(); };

async function api(path, method = 'GET', body) {
  const headers = { Authorization: 'Bearer ' + $('token').value, 'X-Operator': $('op').value };
  if (body) headers['Content-Type'] = 'application/json';
  const r = await fetch(path, { method, headers, body: body ? JSON.stringify(body) : undefined });
  const text = await r.text();
  let data; try { data = JSON.parse(text); } catch { data = { error: text }; }
  return { ok: r.ok, status: r.status, data };
}
function el(tag, text, cls) { const e = document.createElement(tag); if (text !== undefined) e.textContent = text; if (cls) e.className = cls; return e; }

async function refresh() {
  const s = await api('/api/status');
  $('auth').textContent = s.ok ? 'authenticated' : 'rejected (' + s.status + ')';
  $('auth').className = s.ok ? 'ok' : 'err';
  if (!s.ok) return;
  const d = s.data;
  $('banner').textContent = 'Backend: ' + d.backend + ' — no real radio and no RF transmission. Antenna: ' + d.antenna_mode + ' · Bridge: ' + d.bridge_mode + ' · Interlock: ' + (d.interlock && d.interlock.mode ? d.interlock.mode : JSON.stringify(d.interlock));
  const tb = $('radios'); tb.replaceChildren();
  for (const r of d.radios) {
    const tr = el('tr');
    for (const v of [r.id, r.name, r.band, r.model, r.compat_status, r.audio_ready ? 'ready' : 'missing', r.ptt]) tr.append(el('td', String(v)));
    const td = el('td');
    const tx = el('button', 'TX'); tx.onclick = () => act('/api/tx/request', { radio: r.id });
    const rel = el('button', 'Release'); rel.onclick = () => act('/api/tx/release', { radio: r.id });
    td.append(tx, ' ', rel); tr.append(td); tb.append(tr);
  }
  const c = await api('/api/config');
  $('cfg').textContent = c.ok ? JSON.stringify(c.data) : 'Admin only (' + c.status + ')';
  const a = await api('/api/audit');
  const box = $('audit'); box.replaceChildren();
  if (a.ok) for (const e of a.data.slice(-30).reverse()) box.append(el('div', '+' + e.t_ms + ' ms · radio ' + e.radio + ' · ' + e.event));
}
async function act(path, body) {
  const r = await api(path, 'POST', body);
  if (!r.ok) alert((r.data && r.data.error) || ('failed ' + r.status));
  refresh();
}
$('estop').onclick = () => act('/api/tx/emergency-release', {});
refresh(); setInterval(refresh, 2000);
