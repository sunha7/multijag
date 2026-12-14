// The saved launch group: a card at the top of the list (Launch group / Edit) and the editor
// dialog. Loaded after security.js and before ui.js; nothing here runs at load time, so it can
// use ui.js helpers (el, setStatus) later, when called.

const charName = (c) => c.nickname || c.displayName || c.accountId;

// Every character, with its account, for the "add" picker and label lookups.
function allChars(state) {
  return state.accounts.flatMap((a) => a.characters.map((c) => ({ a, c })));
}

// Starts a batch (group or favourites) and reports the outcome. Failures never stop the rest;
// they are listed here (and in a native dialog from the backend).
let batchStarting = false;
async function startBatch(fn, btn) {
  if (batchStarting) return;
  batchStarting = true;
  if (btn) btn.disabled = true;
  busy++;
  setStatus('Launching…');
  try {
    const r = await fn();
    const parts = [`Started ${r.launched}`];
    if (r.alreadyRunning) parts.push(`${r.alreadyRunning} already running`);
    if (r.failures.length) {
      setStatus(`${parts.join(', ')}. Failed: ${r.failures.join(' | ')}`, true);
    } else {
      setStatus(`${parts.join(', ')}.`);
      setTimeout(() => { if (statusEl.textContent.startsWith('Started')) setStatus(''); }, 6000);
    }
  } catch (e) {
    setStatus(e.message, true);
  } finally {
    busy--;
    batchStarting = false;
    if (btn) btn.disabled = false;
  }
}

function batchLine(state) {
  const b = state.batch;
  return b ? `Launching ${b.label}: ${b.done}/${b.total}${b.current ? ` — ${b.current}` : ''}` : '';
}

function launchFavouritesButton(state) {
  const n = state.accounts.reduce((k, a) => k + a.characters.filter((c) => c.favorite).length, 0);
  const btn = el('button', { class: 'primary', title: 'Start every favourite, one after another (their normal Play options, no window positions)' }, '▶ Launch all');
  btn.disabled = !!state.batch || !n;
  btn.addEventListener('click', () => startBatch(() => api.launchFavourites(), btn));
  return btn;
}

function renderGroupCard(state, g, i, n) {
  const byId = new Map(allChars(state).map(({ c }) => [c.accountId, c]));
  const names = g.members.map((m) => byId.get(m.characterId)).filter(Boolean).map(charName);
  const launch = el('button', { class: 'primary', title: 'Start every character in this group, in order' }, '\u25B6 Launch');
  launch.disabled = !!state.batch || !names.length;
  launch.addEventListener('click', () => startBatch(() => api.launchGroup(g.id), launch));
  const edit = el('button', { title: 'Members, order, options and window positions' }, 'Edit');
  edit.addEventListener('click', () => openGroupEditor(current, g));
  const move = (d) => {
    const ids = state.groups.map((x) => x.id);
    [ids[i], ids[i + d]] = [ids[i + d], ids[i]];
    run('', () => api.reorderGroups(ids));
  };
  const up = el('button', { title: 'Move group up', 'aria-label': 'Move group up' }, '\u2191');
  const down = el('button', { title: 'Move group down', 'aria-label': 'Move group down' }, '\u2193');
  up.disabled = i === 0;
  down.disabled = i === n - 1;
  up.addEventListener('click', () => move(-1));
  down.addEventListener('click', () => move(1));
  const b = state.batch && state.batch.label === g.name ? batchLine(state) : '';
  return el('div', { class: 'acct grp' },
    el('div', { class: 'acct-head grp-head' },
      el('span', { class: 'acct-name' }, `\u25B6 ${g.name}`),
      el('span', { class: 'muted count' }, names.length ? `${names.length} char${names.length === 1 ? '' : 's'}` : 'empty'),
      ...(n > 1 ? [up, down] : []), edit, launch),
    el('div', { class: 'grp-body muted' }, b || (names.length ? names.join(' \u00B7 ') : 'No members yet. Press Edit to add characters.')));
}

// All launch groups, then the button to make another.
function renderGroups(state) {
  const groups = state.groups || [];
  const add = el('button', { title: 'Create a launch group: several characters started with one click' }, '+ New group');
  add.addEventListener('click', () => openGroupEditor(current, null));
  const out = groups.map((g, i) => renderGroupCard(state, g, i, groups.length));
  out.push(groups.length
    ? el('div', { class: 'grp-add' }, add)
    : el('div', { class: 'acct grp' }, el('div', { class: 'grp-body muted grp-empty' }, el('span', {}, 'Launch groups start several characters with one click, in your order, with their own options and window positions.'), add)));
  return out;
}

// `existing` = the group being edited, or null to create a new one.
function openGroupEditor(state, existing) {
  if (document.querySelector('dialog.groupdlg')) return;
  const client = state.settings.client;
  const clientName = client === 'official' ? 'official client' : 'RuneLite';
  const chars = new Map(allChars(state).map(({ a, c }) => [c.accountId, { a, c }]));
  // Working copy: edited freely, sent only on Save.
  const draft = existing ? JSON.parse(JSON.stringify(existing)) : { id: '', name: 'New group', delaySecs: 3, args: {}, members: [] };
  const running = new Set(state.running.map((r) => r.characterId));

  const dlg = el('dialog', { class: 'groupdlg' });
  const err = el('div', { class: 'note', style: 'color:var(--red);min-height:16px;margin:6px 0' });
  const finish = () => { dlg.close(); dlg.remove(); };

  const nameIn = el('input', { class: 'args', maxlength: '40', value: draft.name, 'aria-label': 'Group name' });
  nameIn.addEventListener('input', () => { draft.name = nameIn.value; });
  const delayIn = el('input', { class: 'args num', type: 'number', min: '0', max: '120', value: String(draft.delaySecs), 'aria-label': 'Seconds between launches' });
  delayIn.addEventListener('input', () => { draft.delaySecs = Math.max(0, Math.min(120, parseInt(delayIn.value, 10) || 0)); });
  const gArgs = el('input', { class: 'args', spellcheck: 'false', value: (draft.args || {})[client] || '', placeholder: 'Applies to every member without options of its own below', 'aria-label': `Group options for ${clientName}` });
  gArgs.addEventListener('input', () => { draft.args = draft.args || {}; draft.args[client] = gArgs.value; });

  const list = el('div', { class: 'gm-list' });
  const picker = el('select', { 'aria-label': 'Add a character' });

  const num = (label, value, onInput) => {
    const i = el('input', { class: 'args num', type: 'number', placeholder: label, 'aria-label': label, value: value == null ? '' : String(value) });
    i.addEventListener('input', () => onInput(i.value === '' ? null : parseInt(i.value, 10)));
    return i;
  };

  function renderList() {
    list.replaceChildren();
    if (!draft.members.length) list.append(el('div', { class: 'note' }, 'No members yet. Add characters below.'));
    draft.members.forEach((m, i) => {
      const info = chars.get(m.characterId);
      const label = info ? charName(info.c) : m.characterId;
      const sub = info ? (info.a.nickname || info.a.name) : '';
      const move = (d) => { const j = i + d; if (j < 0 || j >= draft.members.length) return; [draft.members[i], draft.members[j]] = [draft.members[j], draft.members[i]]; renderList(); };
      const up = el('button', { title: 'Move up', 'aria-label': 'Move up' }, '↑');
      const down = el('button', { title: 'Move down', 'aria-label': 'Move down' }, '↓');
      up.disabled = i === 0;
      down.disabled = i === draft.members.length - 1;
      up.addEventListener('click', () => move(-1));
      down.addEventListener('click', () => move(1));
      const rm = el('button', { class: 'danger', title: 'Remove from group', 'aria-label': 'Remove from group' }, '✕');
      rm.addEventListener('click', () => { draft.members.splice(i, 1); renderList(); refreshPicker(); });

      const opts = el('input', { class: 'args', spellcheck: 'false', value: (m.args || {})[client] || '', placeholder: `Options for this member (${clientName}); blank = group options`, 'aria-label': `Options for ${label}` });
      opts.addEventListener('input', () => { m.args = m.args || {}; m.args[client] = opts.value; });

      m.pos = m.pos || null;
      const setPos = (k, v) => { m.pos = m.pos || { x: null, y: null, w: null, h: null }; m.pos[k] = v; };
      const px = num('X', m.pos && m.pos.x, (v) => setPos('x', v));
      const py = num('Y', m.pos && m.pos.y, (v) => setPos('y', v));
      const pw = num('Width', m.pos && m.pos.w, (v) => setPos('w', v));
      const ph = num('Height', m.pos && m.pos.h, (v) => setPos('h', v));
      const posRow = el('div', { class: 'gm-pos' }, el('span', { class: 'muted' }, 'Window'), px, py, pw, ph);
      if (state.positioning) {
        const cap = el('button', { title: running.has(m.characterId) ? 'Read where this running client’s window is now' : 'Launch this character, move its window, then capture' }, 'Capture');
        cap.disabled = !running.has(m.characterId);
        cap.addEventListener('click', async () => {
          try {
            const p = await api.captureWindowPos(m.characterId);
            m.pos = { x: p.x, y: p.y, w: p.w ?? null, h: p.h ?? null };
            err.textContent = '';
            renderList();
          } catch (e) { err.textContent = e.message; }
        });
        posRow.append(cap);
      } else {
        posRow.append(el('span', { class: 'muted' }, 'Window positions are only applied on Windows.'));
      }
      list.append(el('div', { class: 'gm' },
        el('div', { class: 'gm-top' }, el('span', { class: 'gm-n' }, String(i + 1)), el('strong', {}, label), el('span', { class: 'muted gm-sub' }, sub), up, down, rm),
        opts, posRow));
    });
  }

  function refreshPicker() {
    picker.replaceChildren(el('option', { value: '' }, 'Add a character…'));
    const inGroup = new Set(draft.members.map((m) => m.characterId));
    for (const a of state.accounts) {
      const rest = a.characters.filter((c) => !inGroup.has(c.accountId));
      if (!rest.length) continue;
      const og = el('optgroup', { label: a.nickname || a.name });
      for (const c of rest) og.append(el('option', { value: `${a.id}\u0000${c.accountId}` }, (c.favorite ? '★ ' : '') + charName(c)));
      picker.append(og);
    }
  }
  const addMember = (accountId, characterId) => {
    if (draft.members.length >= 50 || draft.members.some((m) => m.characterId === characterId)) return;
    draft.members.push({ accountId, characterId, args: {}, pos: null });
  };
  picker.addEventListener('change', () => {
    if (!picker.value) return;
    const [a, c] = picker.value.split('\u0000');
    addMember(a, c);
    renderList();
    refreshPicker();
  });
  const addFavs = el('button', { title: 'Add every favourite that isn’t in the group yet' }, '+ Favourites');
  addFavs.addEventListener('click', () => {
    for (const { a, c } of allChars(state)) if (c.favorite) addMember(a.id, c.accountId);
    renderList();
    refreshPicker();
  });

  const cancel = el('button', { type: 'button' }, 'Cancel');
  const save = el('button', { type: 'button', class: 'primary' }, 'Save group');
  cancel.addEventListener('click', finish);
  dlg.addEventListener('cancel', (e) => { e.preventDefault(); finish(); });
  const del = el('button', { type: 'button', class: 'danger', style: 'margin-right:auto' }, 'Delete group');
  let armed = null;
  del.addEventListener('click', async () => {
    if (!armed) {
      del.textContent = 'Sure?';
      armed = setTimeout(() => { armed = null; del.textContent = 'Delete group'; }, 3000);
      return;
    }
    clearTimeout(armed);
    try { await api.deleteGroup(existing.id); finish(); } catch (e) { err.textContent = e.message; }
  });
  save.addEventListener('click', async () => {
    // Positions need both X and Y; anything else means "leave the window where the client puts it".
    const out = JSON.parse(JSON.stringify(draft));
    for (const m of out.members) {
      const p = m.pos;
      m.pos = p && Number.isInteger(p.x) && Number.isInteger(p.y)
        ? { x: p.x, y: p.y, w: Number.isInteger(p.w) && p.w > 0 ? p.w : null, h: Number.isInteger(p.h) && p.h > 0 ? p.h : null }
        : null;
    }
    save.disabled = true;
    try {
      await api.saveGroup(out);
      finish();
    } catch (e) {
      err.textContent = e.message;
      save.disabled = false;
    }
  });

  dlg.append(
    el('h3', { style: 'margin:0 0 8px;color:var(--gold)' }, existing ? 'Edit launch group' : 'New launch group'),
    el('div', { class: 'note', style: 'margin:0 0 10px' },
      `Members start in this order, one after another. Options for a member launched here: its own below, else the group's, else the character’s own (⚙), else the global ones. The Play button on a character ignores all of this. Showing options for the ${clientName}; switch client at the top to edit the other.`),
    el('div', { class: 'gm-row' }, el('label', {}, 'Name'), nameIn),
    el('div', { class: 'gm-row' }, el('label', {}, 'Seconds between launches'), delayIn),
    el('div', { class: 'gm-row' }, el('label', {}, 'Group options'), gArgs),
    list,
    el('div', { class: 'gm-row' }, picker, addFavs),
    el('div', { class: 'note' }, 'Window X / Y / size are screen pixels. Leave X or Y blank to not move a window; leave size blank to keep the client’s own. To capture: launch the character, drag its window into place, then press Capture.'),
    err,
    el('div', { class: 'dlg-actions' }, ...(existing ? [del] : []), cancel, save));
  refreshPicker();
  renderList();
  document.body.append(dlg);
  dlg.showModal();
  dlg.scrollTop = 0;
}
