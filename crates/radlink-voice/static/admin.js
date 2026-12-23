const $ = (id) => document.getElementById(id);
$('token').value = sessionStorage.getItem('rl_voice') || '';
$('save').onclick = () => { sessionStorage.setItem('rl_voice', $('token').value); refresh(); };

async function api(method, path, body) {
  const headers = { Authorization: 'Bearer ' + $('token').value };
  if (body) headers['Content-Type'] = 'application/json';
  try {
    const r = await fetch(path, { method, headers, body: body ? JSON.stringify(body) : undefined });
    const text = await r.text();
    let data; try { data = JSON.parse(text); } catch { data = { error: text }; }
    return { ok: r.ok, status: r.status, data };
  } catch (e) { return { ok: false, status: 0, data: { error: e.message } }; }
}
function el(tag, text, cls) { const e = document.createElement(tag); if (text !== undefined) e.textContent = text; if (cls) e.className = cls; return e; }
function button(text, cls, act) { const b = el('button', text, cls); b.onclick = act; return b; }
function ago(s) { return s < 120 ? s + ' s ago' : s < 7200 ? Math.round(s / 60) + ' min ago' : s < 172800 ? Math.round(s / 3600) + ' h ago' : Math.round(s / 86400) + ' days ago'; }

/** Sends a change and shows the outcome. */
async function change(method, path, body, done) {
  const r = await api(method, path, body);
  $('result').textContent = r.ok ? done : r.data.error || 'failed ' + r.status;
  $('result').className = r.ok ? 'ok' : 'err';
  await refresh();
  return r;
}

let shown = '', gateways = [];
async function refresh() {
  if (!$('token').value) { $('auth').textContent = 'enter a token'; return; }
  const r = await api('GET', '/api/state');
  $('auth').textContent = r.ok ? 'authenticated' : r.data.error || 'failed ' + r.status;
  $('auth').className = r.ok ? 'ok' : 'err';
  // Old data must not look current.
  if (!r.ok) { shown = ''; for (const id of ['groups', 'dhead', 'devices', 'events']) $(id).replaceChildren(); return; }
  const s = r.data, problems = [];
  if (!s.voice_ok) problems.push('LiveKit does not work, so nobody can speak.');
  if (!s.audit_ok) problems.push('The audit log cannot be written.');
  $('problem').textContent = problems.join(' ');
  $('problem').hidden = !problems.length;
  // Redrawing unchanged tables would take the focus away from someone using them.
  const now = JSON.stringify([s.groups, s.devices.map((d) => ({ ...d, seen_secs_ago: Math.floor((d.seen_secs_ago || 0) / 60) }))]);
  if (now !== shown) { shown = now; draw(s); }
  const e = await api('GET', '/api/events');
  if (e.ok) $('events').replaceChildren(...e.data.slice(0, 50).map((x) => el('div', x.ts + ' \u00b7 ' + x.text)));
}

function draw(s) {
  const name = (id) => (s.devices.find((d) => d.id === id) || { name: id }).name;
  $('groups').replaceChildren(...s.groups.map((g) => {
    const tr = el('tr'), td = el('td');
    tr.append(el('td', g.name), el('td', g.online), el('td', g.speaker ? name(g.speaker) : '\u2013', g.speaker ? 'ok' : ''), td);
    if (g.speaker) td.append(button('End transmission', '', () => change('POST', '/api/groups/' + g.id + '/release', {}, 'Transmission ended.')), ' ');
    td.append(button('Remove', 'danger', () => confirm('Remove the group ' + g.name + '?') && change('DELETE', '/api/groups/' + g.id, undefined, g.name + ' was removed.')));
    return tr;
  }));
  if (!s.groups.length) $('groups').append(el('tr', 'No group yet.'));
  const head = el('tr');
  for (const t of ['Device', 'State', ...s.groups.map((g) => g.name), '']) head.append(el('th', t));
  $('dhead').replaceChildren(head);
  const start = $('wgroup').value;
  $('wgroup').replaceChildren(...s.groups.map((g) => { const o = el('option', g.name); o.value = g.id; return o; }));
  if (s.groups.some((g) => g.id === start)) $('wgroup').value = start;
  $('wadd').disabled = !s.groups.length;
  gateways = s.devices.map((d) => d.gateway).filter(Boolean);
  $('devices').replaceChildren(...s.devices.map((d) => {
    const tr = el('tr'), group = s.groups.find((g) => g.id === d.group);
    const state = d.online ? 'online' + (group ? ' in ' + group.name : '') : !d.joined ? 'has not joined yet' : d.seen_secs_ago === null ? 'offline' : 'offline, seen ' + ago(d.seen_secs_ago);
    tr.append(el('td', d.name), el('td', state, d.online ? 'ok' : 'muted'));
    for (const g of s.groups) {
      const m = d.members[g.id], pick = el('select'), td = el('td');
      pick.setAttribute('aria-label', d.name + ' in ' + g.name);
      for (const [v, t] of [['', 'no'], ['listen', 'listens'], ['speak', 'speaks']]) { const o = el('option', t); o.value = v; pick.append(o); }
      pick.value = !m ? '' : m.may_speak ? 'speak' : 'listen';
      const path = '/api/groups/' + g.id + '/members/' + d.id;
      pick.onchange = () => pick.value ? change('PUT', path, { may_speak: pick.value === 'speak' }, 'Saved.') : change('DELETE', path, undefined, 'Saved.');
      td.append(pick); tr.append(td);
    }
    const td = el('td');
    td.append(button('Join code', '', () => d.gateway ? gateway(d.gateway, d.group || Object.keys(d.members)[0] || $('wgroup').value) : code(d)), ' ',
      button('Remove', 'danger', () => confirm('Remove ' + d.name + '? It can no longer connect.') && change('DELETE', '/api/devices/' + d.id, undefined, d.name + ' was removed.')));
    tr.append(td);
    return tr;
  }));
  if (!s.devices.length) $('devices').append(el('tr', 'No device yet.'));
}

function showCode(title, how, r) {
  $('jtitle').textContent = title;
  $('jhow').textContent = how;
  $('code').textContent = r.data.code.slice(0, 4) + '-' + r.data.code.slice(4);
  $('server').textContent = new URL(r.data.link).searchParams.get('server');
  $('qr').hidden = !r.data.qr;
  $('jlink').hidden = !!r.data.qr;
  $('link').value = r.data.qr ? '' : r.data.link;
  $('copy').textContent = 'Copy';
  $('join').hidden = false;
  $('join').scrollIntoView({ block: 'nearest' });
}
/** One code for all radios of a gateway; also to join again, or after a radio was added to it. */
async function gateway(name, group) {
  const r = await change('POST', '/api/gateways/code', { name, group }, 'A new code was made for the gateway ' + name.trim() + '.');
  if (r.ok) showCode('Join code for the gateway ' + name.trim(), 'Open the dashboard of the gateway, and paste the link under Voice group, or type the server and the code:', r);
  return r;
}
async function code(d) {
  const r = await change('POST', '/api/devices/' + d.id + '/code', {}, 'A new code was made for ' + d.name + '.');
  if (!r.ok) return;
  showCode('Join code for ' + d.name, 'Open RADLINK on the device and scan this, or type the server and the code:', r);
  // Four light modules around the code, as the standard asks for.
  const n = r.data.qr.length, size = 5, c = $('qr'), x = c.getContext('2d');
  c.width = c.height = (n + 8) * size;
  x.fillStyle = '#fff'; x.fillRect(0, 0, c.width, c.height); x.fillStyle = '#000';
  r.data.qr.forEach((row, y) => [...row].forEach((v, i) => { if (v === '1') x.fillRect((i + 4) * size, (y + 4) * size, size, size); }));
}
$('jclose').onclick = () => { $('join').hidden = true; $('code').textContent = $('link').value = ''; };
$('copy').onclick = async () => {
  $('link').select();
  // Browsers offer the clipboard only over HTTPS and on this computer. The link is selected anyway.
  try { await navigator.clipboard.writeText($('link').value); $('copy').textContent = 'Copied'; } catch { $('copy').textContent = 'Press Ctrl+C'; }
};
$('wadd').onclick = async () => {
  const name = $('wname').value.trim(), known = gateways.find((g) => g.toLowerCase() === name.toLowerCase());
  // The code would move the radios of that gateway to whoever uses it.
  if (known && !confirm('There is a gateway ' + known + ' already. Is it the same one, joining again? Another gateway needs another name, or the radios of ' + known + ' are disconnected.')) return;
  if ((await gateway(name, $('wgroup').value)).ok) $('wname').value = '';
};
$('gadd').onclick = async () => { if ((await change('POST', '/api/groups', { name: $('gname').value }, 'The group was added.')).ok) $('gname').value = ''; };
$('dadd').onclick = async () => {
  // A new device starts in all groups if there is only one.
  const s = await api('GET', '/api/state');
  const groups = s.ok && s.data.groups.length === 1 ? [s.data.groups[0].id] : [];
  const r = await change('POST', '/api/devices', { name: $('dname').value, groups }, 'The device was added. Choose its groups, then make a join code.');
  if (r.ok) $('dname').value = '';
};
refresh();
setInterval(refresh, 2000);
