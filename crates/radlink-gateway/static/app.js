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
  $('banner').textContent = 'Mode: ' + h.mode + (h.mode === 'SIMULATION' ? ' — no real radio and no RF transmission' : ' — radios with a real PTT transmit') + '. Gateway: ' + d.gateway_id + ' v' + d.version + ' · Antenna: ' + d.antenna_mode + ' · Bridge: ' + d.bridge_mode + ' · Interlock: ' + (d.interlock && d.interlock.mode ? d.interlock.mode : JSON.stringify(d.interlock));
  const tb = $('radios'); tb.replaceChildren();
  for (const r of d.radios) {
    const tr = el('tr');
    for (const v of [r.id, r.name, r.band, r.model, r.compat_status, audioText(r.audio) + (r.audio.playback ? ' · playback ' + r.audio.playback : ''), r.ptt + (r.ptt_physical ? ' (real)' : ' (simulated)') + (r.ptt_problem ? ' · ' + r.ptt_problem : '')]) tr.append(el('td', String(v)));
    const td = el('td');
    const tx = el('button', 'TX'); tx.onclick = () => { if (!r.ptt_physical || confirm(r.name + ' will really transmit, without sound, until you press Release. Continue?')) act('/api/tx/request', { radio: r.id }); };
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
  if (d.archive) {
    const a = d.archive;
    const t = a.error ? 'not available, records are kept locally: ' + a.error : a.synced_secs_ago === null ? 'connecting' : 'up to date ' + a.synced_secs_ago + ' s ago';
    if (a.proposal) hb.append(el('div', 'proposed configuration: ' + a.proposal + (a.proposal.startsWith('waiting') ? ' with radlink-gateway --apply-proposal' : ''), 'err'));
    hb.append(el('div', 'central archive: ' + t + (a.gap ? ' · records are missing' : ''), a.ok ? 'ok' : 'err'));
  }
  hb.append(el('div', 'hardware: ' + (h.hardware_ready ? 'verified and ready' : 'not verified'), 'muted'));
  voice(d);
  slots(d.radios);
  tones(await api('/api/tone'));
  events('incidents', await api('/api/incidents'));
  events('audit', await api('/api/audit'));
}
let joined;
function voice({ radios, voice: g, capture_enabled }) {
  const members = radios.filter((r) => r.voice);
  $('vserver').replaceChildren(el('div', g.server
    ? 'What the radios receive goes to ' + g.server + (g.gateway ? ', where this gateway is called ' + g.gateway : '') + (g.from_file ? ' (set in gateway.toml)' : '') + '.'
    : 'The radios are in no voice group.'));
  if (g.allowed && !g.server) $('vserver').append(el('div', 'Only ' + g.allowed + ' can be joined (set in gateway.toml).'));
  if (g.problem) $('vserver').append(el('div', g.problem, 'err'));
  $('vjoin').hidden = g.from_file || !capture_enabled;
  $('vout').hidden = g.from_file || !g.server;
  $('vhow').textContent = g.server ? 'Join again, or another voice server' : 'Join a voice group';
  // Only when it changes: the page is refreshed while somebody types.
  if (joined !== g.server) { joined = g.server; $('vjoin').open = !g.server; }
  $('voice').replaceChildren(...members.flatMap(({ name, voice: v }) => {
    const t = [name, v.group, v.state, v.speaker && v.speaker + ' is speaking', !v.transmit && 'does not transmit the group'];
    const line = el('div', t.filter(Boolean).join(' · '), ['connected', 'speaking', 'transmitting'].includes(v.state) ? 'ok' : 'err');
    return v.problem ? [line, el('div', v.problem, 'muted')] : [line];
  }));
}
function tones(r) {
  if (!r.ok) return;
  const pick = $('tradio');
  if (pick.options.length !== r.data.length) pick.replaceChildren(...r.data.map((t) => { const o = el('option', t.name); o.value = t.radio; return o; }));
  $('tones').replaceChildren(...r.data.map((t) => {
    const tr = el('tr');
    const note = t.history.length ? t.history[0].note : '';
    for (const v of [t.name, t.status.replace('_', ' '), t.detected || '–', t.mapped || '–', t.applied || '–', note]) tr.append(el('td', v));
    return tr;
  }));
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
  return r.ok;
}
/** Takes a link apart that was pasted into the field for the address. */
function splitLink() {
  let link; try { link = new URL($('vaddr').value.trim()); } catch { return; }
  if (link.protocol !== 'radlink:') return;
  $('vaddr').value = link.searchParams.get('server') || '';
  $('vcode').value = link.searchParams.get('code') || '';
}
$('vaddr').oninput = splitLink;
$('vgo').onclick = async () => {
  const server = $('vaddr').value.trim(), code = $('vcode').value.trim();
  if (!server || !code) { alert('Paste the link from the voice server, or type its address and the code.'); return; }
  if (!confirm('From now on, everything that the radios of this gateway receive is sent to\n\n' + server + '\n\nDo you know this server, and may its groups hear these radios?')) return;
  $('vgo').disabled = true;
  try { if (await act('/api/voice/join', { server, code })) { $('vaddr').value = $('vcode').value = ''; $('vjoin').open = false; } } finally { $('vgo').disabled = false; }
};
$('vleave').onclick = () => { if (confirm('The radios leave their voice groups. To come back, you need a new code. Continue?')) act('/api/voice/leave', {}); };
const toneBody = () => ({ radio: Number($('tradio').value), tone: $('ttone').value });
$('tdetect').onclick = () => act('/api/tone/detect', { radio: toneBody().radio });
$('tselect').onclick = () => act('/api/tone/select', toneBody());
$('tconfirm').onclick = () => act('/api/tone/confirm', toneBody());
$('cardscan').onclick = async () => {
  const r = await api('/api/audio/devices');
  const box = $('cards');
  if (!r.ok) { box.replaceChildren(el('div', (r.data && r.data.error) || 'failed ' + r.status, 'err')); return; }
  const text = (s) => s.status === 'found' ? s.device : s.status === 'ambiguous' ? 'not certain: ' + [...new Set(s.candidates)].join(' or ') : 'not found';
  const kind = (d) => (d.input ? 'in' : '') + (d.input && d.output ? ' + ' : '') + (d.output ? 'out' : '');
  // ALSA lists every card many times; one line per card and socket is enough.
  const seen = new Set();
  const real = r.data.devices.filter((d) => d.bus !== 'unknown' || !d.id.startsWith('alsa:')).filter((d) => { const k = d.name + '|' + (d.path || d.id); return !seen.has(k) && seen.add(k); });
  box.replaceChildren(
    ...(real.length ? real.map((d) => el('div', d.name.replace('\n', ' ') + ' · ' + d.bus + (d.digital ? ', digital' : '') + ' · ' + kind(d) + (d.path ? ' · ' + d.path : ''))) : [el('div', 'none')]),
    ...r.data.radios.map((x) => el('div', x.name + ': in ' + text(x.audio_in) + ', out ' + text(x.audio_out), x.audio_in.status === 'found' && x.audio_out.status === 'found' ? 'ok' : 'err')));
};
function slots(radios) {
  const pick = $('pslot');
  if (pick.options.length === radios.length + 1) return;
  const free = [...Array(255).keys()].map((n) => n + 1).find((n) => !radios.some((r) => r.id === n));
  const add = el('option', 'a new radio with ID ' + free); add.value = 'new ' + free;
  pick.replaceChildren(...radios.map((r) => { const o = el('option', 'replacement for ' + r.name); o.value = 'old ' + r.id; return o; }), add);
}
$('pmerge').onclick = async () => {
  const out = $('presult'), file = $('pfile').files[0];
  if (!file || !$('pslot').value) { out.replaceChildren(el('div', 'Choose a profile file first and log in as admin.', 'err')); return; }
  const [kind, id] = $('pslot').value.split(' ');
  const r = await api('/api/config/merge-profile', 'POST', { profile: await file.text(), id: Number(id), replace: kind === 'old' });
  if (!r.ok || !r.data.valid) {
    const list = r.ok ? r.data.issues.map((i) => (i.path ? i.path + ': ' : '') + i.message) : [r.data.error];
    out.replaceChildren(...list.map((t) => el('div', t, 'err')));
    return;
  }
  const save = el('button', 'Save gateway.toml');
  save.onclick = () => {
    const a = el('a'); a.href = URL.createObjectURL(new Blob([r.data.candidate_toml])); a.download = 'gateway.toml'; a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  };
  const text = el('pre', r.data.candidate_toml); text.style.overflow = 'auto'; text.style.maxHeight = '240px';
  out.replaceChildren(el('div', 'Checked, not applied. A new radio may need radlink-gateway --setup-audio afterwards.', 'ok'), save, text);
};
$('estop').onclick = () => act('/api/tx/emergency-release', {});
refresh(); loadConfig(); setInterval(refresh, 2000);
