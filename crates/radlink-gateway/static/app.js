const $ = (id) => document.getElementById(id);
$('token').value = sessionStorage.getItem('rl_token') || '';
$('op').value = sessionStorage.getItem('rl_op') || '';
$('save').onclick = () => { sessionStorage.setItem('rl_token', $('token').value); sessionStorage.setItem('rl_op', $('op').value); refresh(); loadConfig(); };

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
  if (!$('token').value) { $('auth').textContent = 'enter a token'; return; }
  const s = await api('/api/status');
  $('auth').textContent = s.ok ? 'authenticated' : 'rejected (' + s.status + ')';
  $('auth').className = s.ok ? 'ok' : 'err';
  if (!s.ok) return;
  const d = s.data;
  const h = d.health;
  $('banner').textContent = 'Mode: ' + h.mode + (h.mode === 'SIMULATION' ? ' — no real radio and no RF transmission' : '') + '. Gateway: ' + d.gateway_id + ' v' + d.version + ' · Antenna: ' + d.antenna_mode + ' · Bridge: ' + d.bridge_mode + ' · Interlock: ' + (d.interlock && d.interlock.mode ? d.interlock.mode : JSON.stringify(d.interlock));
  const tb = $('radios'); tb.replaceChildren();
  for (const r of d.radios) {
    const tr = el('tr');
    for (const v of [r.id, r.name, r.band, r.model, r.compat_status, audioText(r.audio), r.ptt]) tr.append(el('td', String(v)));
    const td = el('td');
    const tx = el('button', 'TX'); tx.onclick = () => act('/api/tx/request', { radio: r.id });
    const rel = el('button', 'Release'); rel.onclick = () => act('/api/tx/release', { radio: r.id });
    td.append(tx, ' ', rel);
    if (r.ptt.startsWith('fault')) {
      const clr = el('button', 'Clear fault (admin)');
      clr.onclick = () => { if (confirm('Have you checked that radio ' + r.id + ' is not transmitting?')) act('/api/tx/clear-fault', { radio: r.id }); };
      td.append(' ', clr);
    }
    tr.append(td); tb.append(tr);
  }
  const hb = $('health'); hb.replaceChildren(el('div', h.ready ? 'Ready (' + h.mode + ')' : 'NOT ready', h.ready ? 'ok' : 'err'));
  for (const [k, c] of Object.entries(h.subsystems)) hb.append(el('div', k + ': ' + c.detail, c.ok ? 'ok' : 'err'));
  hb.append(el('div', 'hardware: ' + (h.hardware_ready ? 'verified and ready' : 'not verified'), 'muted'));
  events('incidents', await api('/api/incidents'));
  events('audit', await api('/api/audit'));
}
function events(id, r) {
  const box = $(id); box.replaceChildren();
  if (!r.ok) return;
  if (!r.data.length) box.append(el('div', 'none'));
  for (const e of r.data.slice(-30).reverse()) box.append(el('div', e.ts + ' · ' + (e.radio === null || e.event.startsWith('radio ') ? '' : 'radio ' + e.radio + ' · ') + e.event));
}
function audioText(a) {
  const c = a.capture;
  if (!c) return a.ready ? 'devices present, no stream' : 'in ' + a.input + ', out ' + a.output;
  let t = 'capture ' + c.state;
  if (c.state === 'active' && c.rms_dbfs !== null) {
    t += ' · ' + c.rms_dbfs.toFixed(0) + ' dBFS' + (c.silent ? ' · silent' : '');
    if (c.latency_ms !== null) t += ' · ' + c.latency_ms.toFixed(0) + ' ms';
  }
  if (c.clipped_blocks) t += ' · clipped ' + c.clipped_blocks;
  if (c.overruns) t += ' · overruns ' + c.overruns;
  if (c.reconnects) t += ' · reconnects ' + c.reconnects;
  if (c.state === 'failed') t += ' · ' + c.last_error;
  return t;
}
async function loadConfig() {
  if (!$('token').value) return;
  const c = await api('/api/config');
  $('cfg').textContent = c.ok ? JSON.stringify(c.data) : 'Admin only (' + c.status + ')';
}
async function act(path, body) {
  const r = await api(path, 'POST', body);
  if (!r.ok) alert((r.data && r.data.error) || ('failed ' + r.status));
  refresh();
}
$('estop').onclick = () => act('/api/tx/emergency-release', {});
refresh(); loadConfig(); setInterval(refresh, 2000);
