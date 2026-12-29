// Master password, lock screen and idle auto-lock. Loaded BEFORE ui.js so renderVault() exists
// when the first state arrives. Only function bodies use ui.js helpers (`el`, `run`, `$`,
// `current`), so nothing here touches them at load time.

// Plain-language security wording, shared by the Security panel and the help panel.
const SEC_KEYCHAIN = "Your logins are encrypted, and the key is held by your system keychain. That protects against copied or shared files and other users on this PC. It does not protect against a program running as you: it can ask the keychain for the key. A master password closes that gap.";
const SEC_PASSWORD = "Your logins are encrypted with a key made from your master password, and that key isn't stored anywhere. While MultiJag is locked, someone who steals your data can't read it without guessing the password.";
const SEC_LIMITS = [
  'Malware that is already running on your PC, such as a keylogger, can capture the password as you type it.',
  'Anything unlocked is exposed: while MultiJag is unlocked, or a game is open, a program running as you can read the login session.',
  "A short or common password can be guessed offline from a stolen copy of your data. The encryption slows guessing down, it doesn't prevent it. A phrase of several words is much stronger than a short, complicated password.",
];

let lockSig = '';
let secSig = '';
let weakSig = '';
let lastActive = Date.now();
let busy = 0; // requests in flight (e.g. the sign-in popup): never auto-lock mid-task

for (const ev of ['pointerdown', 'pointermove', 'keydown', 'wheel']) {
  addEventListener(ev, () => { lastActive = Date.now(); }, { passive: true });
}
setInterval(() => {
  const v = current && current.vault;
  if (!v || v.mode !== 'password' || v.status !== 'ready' || !v.autolockMinutes || busy) return;
  if (Date.now() - lastActive > v.autolockMinutes * 60000) api.lock().catch(() => {});
}, 10000);

// A small modal asking for one or more passwords. Resolves with {key: value} or null if cancelled.
// `validate(values)` returns an error string to keep the dialog open, or null to accept.
function passwordDialog({ title, note, fields, okLabel, validate }) {
  return new Promise((resolve) => {
    const dlg = el('dialog', { class: 'pwdlg' });
    const err = el('div', { class: 'note', style: 'color:var(--red);min-height:16px;margin:6px 0' });
    const inputs = fields.map((f) =>
      el('input', {
        class: 'args',
        type: f.type || 'password',
        placeholder: f.label,
        'aria-label': f.label,
        autocomplete: f.type === 'text' ? 'off' : f.current ? 'current-password' : 'new-password',
        ...(f.max ? { maxlength: String(f.max) } : {}),
      }));
    fields.forEach((f, i) => { if (f.value) inputs[i].value = f.value; });
    const cancel = el('button', { type: 'button' }, 'Cancel');
    const ok = el('button', { type: 'submit', class: 'primary' }, okLabel);
    const form = el('form', {},
      el('h3', { style: 'margin:0 0 8px;color:var(--gold)' }, title),
      note ? el('div', { class: 'note', style: 'margin:0 0 10px' }, note) : '',
      ...inputs.map((i) => el('div', { style: 'margin-bottom:8px;display:flex' }, i)),
      err,
      el('div', { class: 'dlg-actions' }, cancel, ok));
    let done = false;
    const finish = (v) => {
      if (done) return;
      done = true;
      dlg.close();
      dlg.remove();
      resolve(v);
    };
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const values = Object.fromEntries(fields.map((f, i) => [f.key, inputs[i].value]));
      const problem = validate ? validate(values) : null;
      if (problem) { err.textContent = problem; return; }
      finish(values);
    });
    cancel.addEventListener('click', () => finish(null));
    dlg.addEventListener('cancel', (e) => { e.preventDefault(); finish(null); });
    dlg.append(form);
    document.body.append(dlg);
    dlg.showModal();
    inputs[0].focus();
    if (fields[0].type === 'text') inputs[0].select();
  });
}

// Asks for a nickname (blank clears it). Resolves with the new text, or null if cancelled.
async function nicknameDialog(title, current, realName) {
  const r = await passwordDialog({
    title,
    note: realName ? `Shown instead of "${realName}" in the list. Leave it blank to go back to the original name.` : 'Leave it blank to remove the nickname.',
    fields: [{ key: 'nick', label: 'Nickname', type: 'text', value: current || '', max: 40 }],
    okLabel: 'Save',
  });
  return r ? r.nick : null;
}

const PW_RULES = (v) => (v.pw.length < 8 ? 'Use at least 8 characters' : v.pw !== v.pw2 ? "The passwords don't match" : null);

async function setPasswordFlow(changing) {
  const fields = [
    ...(changing ? [{ key: 'cur', label: 'Current password', current: true }] : []),
    { key: 'pw', label: 'New password (8+ characters, longer is better)' },
    { key: 'pw2', label: 'Repeat new password' },
  ];
  const r = await passwordDialog({
    title: changing ? 'Change master password' : 'Set a master password',
    note: 'A master password protects your saved logins if someone copies your files or a program steals them. It does not protect against malware already running on your PC (such as a keylogger), or anything while MultiJag is unlocked or a game is open. Longer is better: a phrase of several words beats a short complicated password. If you forget it, it cannot be recovered and you will have to sign in to your accounts again.',
    fields,
    okLabel: 'Save',
    validate: PW_RULES,
  });
  if (r) await run('Encrypting your accounts…', () => api.setMasterPassword(changing ? r.cur : null, r.pw));
}

async function removePasswordFlow() {
  const r = await passwordDialog({
    title: 'Remove master password',
    note: 'Your logins go back to being protected by the system keychain only. Any program running as you can read that key.',
    fields: [{ key: 'cur', label: 'Current password', current: true }],
    okLabel: 'Remove password',
  });
  if (r) await run('Re-encrypting…', () => api.removeMasterPassword(r.cur));
}

// Two-step button: the first click arms it, the second (within 4s) does the thing.
function armedButton(label, armedLabel, action) {
  const b = el('button', { class: 'danger' }, label);
  let t = null;
  b.addEventListener('click', () => {
    if (t) { clearTimeout(t); t = null; action(b); return; }
    b.textContent = armedLabel;
    t = setTimeout(() => { t = null; b.textContent = label; }, 4000);
  });
  return b;
}

function renderLock(state) {
  const v = state.vault;
  const ov = $('#lock');
  if (v.status === 'ready') { ov.hidden = true; lockSig = ''; return; }
  ov.hidden = false;
  const sig = [v.status, v.mode, v.error, v.hasSecrets].join('|');
  if (sig === lockSig) return; // keep what the user is typing
  lockSig = sig;
  ov.replaceChildren();

  if (v.status === 'locked') {
    const pw = el('input', { class: 'args', type: 'password', placeholder: 'Master password', autocomplete: 'current-password', 'aria-label': 'Master password' });
    const msg = el('div', { class: 'note', style: 'color:var(--red);min-height:16px;margin:0' });
    const go = el('button', { class: 'primary' }, 'Unlock');
    const submit = async () => {
      go.disabled = true;
      msg.textContent = '';
      try { await api.unlock(pw.value); } catch (e) { msg.textContent = e.message; pw.select(); } finally { go.disabled = false; }
    };
    go.addEventListener('click', submit);
    pw.addEventListener('keydown', (e) => { if (e.key === 'Enter') submit(); });
    ov.append(el('div', { class: 'lockbox' }, el('h2', {}, '🔒 MultiJag is locked'), el('div', { class: 'muted' }, 'Enter your master password to continue.'), pw, msg, go));
    setTimeout(() => pw.focus(), 0);
    return;
  }

  // status === 'problem': the key for the saved accounts can't be obtained.
  const retry = el('button', { class: 'primary' }, 'Retry');
  retry.addEventListener('click', () => run('Checking the keychain…', () => api.retryVault(), retry));
  const box = el('div', { class: 'lockbox' },
    el('h2', {}, "Can't unlock your saved accounts"),
    el('div', {}, v.error || 'The encryption key is unavailable.'),
    el('div', { class: 'muted small' }, 'If you can fix the cause (for example by using the original Windows profile), press Retry. Nothing has been changed or deleted.'),
    retry);
  if (!v.hasSecrets) {
    const usePw = el('button', {}, 'Use a master password instead');
    usePw.addEventListener('click', () => setPasswordFlow(false));
    box.append(usePw);
  } else {
    box.append(el('div', { class: 'muted small' }, 'Last resort: if the key is gone for good you can erase the saved accounts here and sign in again.'),
      armedButton('Erase saved accounts…', 'Click again to erase everything', (b) => run('Erasing…', () => api.resetCredentials(), b)));
  }
  ov.append(box);
}

function moreLink() {
  const b = el('button', { type: 'button' }, 'How this works…');
  b.addEventListener('click', () => openHelp('help-security'));
  return b;
}

function renderSecurity(state) {
  const v = state.vault;
  const sig = [v.status, v.mode, v.autolockMinutes].join('|');
  if (sig === secSig) return;
  secSig = sig;
  const box = $('#sec-body');
  box.replaceChildren();
  if (v.status !== 'ready') return;
  if (v.mode === 'password') {
    const sel = el('select', { 'aria-label': 'Auto-lock' });
    for (const [m, label] of [[0, 'Never'], [5, '5 minutes'], [15, '15 minutes'], [30, '30 minutes'], [60, '1 hour']]) {
      const o = el('option', { value: String(m) }, label);
      if (m === v.autolockMinutes) o.selected = true;
      sel.append(o);
    }
    sel.addEventListener('change', () => run('', () => api.setAutolock(Number(sel.value))));
    const change = el('button', {}, 'Change password…');
    change.addEventListener('click', () => setPasswordFlow(true));
    const remove = el('button', { class: 'danger' }, 'Remove password…');
    remove.addEventListener('click', removePasswordFlow);
    box.append(
      el('div', { class: 'note', style: 'margin:8px 0' }, SEC_PASSWORD),
      el('div', { class: 'note', style: 'margin:0 0 8px' }, "It can't protect you from malware that is already running on your PC, or while MultiJag is unlocked or a game is open. Longer passwords are much safer."),
      el('div', { class: 'row' }, 'Auto-lock after idle', sel),
      el('div', { class: 'row' }, change, remove, moreLink()));
  } else {
    const set = el('button', {}, 'Set a master password…');
    set.addEventListener('click', () => setPasswordFlow(false));
    box.append(
      el('div', { class: 'note', style: 'margin:8px 0' }, SEC_KEYCHAIN),
      el('div', { class: 'row' }, set, moreLink()));
  }
}

function renderWeak(state) {
  const v = state.vault;
  const show = v.status === 'ready' && v.weak;
  const sig = String(show);
  if (sig === weakSig) return;
  weakSig = sig;
  const b = $('#weak');
  b.hidden = !show;
  b.replaceChildren();
  if (!show) return;
  const fix = el('button', { class: 'primary' }, 'Set master password');
  fix.addEventListener('click', () => setPasswordFlow(false));
  b.append(el('span', {}, "Your encryption key is stored in a plain file because the system keychain couldn't be used. Set a master password to protect it."), fix);
}

// The "?" panel: a short tutorial plus how logins are protected (and what that doesn't cover).
function openHelp(scrollTo) {
  if (document.querySelector('dialog.helpdlg')) return;
  const sec = (id, title, ...kids) => el('section', { id }, el('h4', {}, title), ...kids);
  const ol = (...items) => el('ol', {}, ...items.map((t) => (typeof t === 'string' ? el('li', {}, t) : el('li', {}, ...t))));
  const ul = (...items) => el('ul', {}, ...items.map((t) => el('li', {}, t)));
  const b = (t) => el('strong', {}, t);

  const dlg = el('dialog', { class: 'helpdlg' });
  const close = el('button', { class: 'primary' }, 'Close');
  const finish = () => { dlg.close(); dlg.remove(); };
  close.addEventListener('click', finish);
  dlg.addEventListener('cancel', (e) => { e.preventDefault(); finish(); });

  dlg.append(
    el('h3', {}, 'Help'),
    sec('help-start', 'Getting started',
      ol(
        [b('Add an account. '), '"+ Add Jagex account" opens Jagex\'s own sign-in window. Each account is kept separate, so adding another does not sign the first one out.'],
        [b('Or import credentials. '), 'If you already have RuneLite credentials.properties files, "Import credentials" adds them (they appear under "Imported credentials") and offers to delete the plain-text originals. An imported session cannot be renewed: when it expires, import a fresh file.'],
        [b('Choose a client '), 'with the dropdown at the top (RuneLite, the official client, or RuneScape 3, which is experimental). Paths live under "Client paths".'],
        [b('Press Play '), 'on a character. You can run several at once.'],
        [b('Organise. '), '\u2606 favourites a character and pins it to \u2605 Favourites at the top (it also stays in its account). The eye hides it, and the \u2630 handle drags to reorder. The \u270E button gives an account or character a nickname, shown instead of its real name (clear it to go back).'],
        [b('Launch groups. '), '"+ New group" makes a launch group (as many as you like, shown at the top): pick its members, their order, options and window positions under Edit, then \u25B6 Launch starts them all, one after another. In the group, a member\'s options win, then the group\'s, then the character\'s own, then the global ones. The Play button ignores the group. "Launch all" in Favourites starts every favourite. If one fails to start, the rest still go and you get an alert. Window positions are applied on Windows only.'],
        [b('Launch options. '), 'Under "Client paths", Options applies to every character (for example --debug). The \u2699 button on a character sets its own, which replace the global ones for that character. Leave it blank to use the global ones.'],
      )),
    sec('help-security', 'How your logins are protected',
      el('p', {}, SEC_KEYCHAIN),
      el('p', {}, SEC_PASSWORD + ' Set one under Security (it can be removed again).'),
      el('p', {}, b('What a master password does not cover')),
      ul(...SEC_LIMITS),
      el('p', {}, "If the key can't be reached, MultiJag tells you and leaves your data alone. It never creates a replacement key or writes one to a plain file.")),
    sec('help-habits', 'Good habits',
      ul(
        'Delete plain-text credentials.properties files once they are imported.',
        'Never share accounts.json or the MultiJag data folder.',
        "If you think your PC was compromised, treat every account on it as exposed: change your Jagex password and turn on two-factor authentication.",
        'Only install MultiJag from a source you trust.')),
    el('div', { class: 'dlg-actions' }, close));
  document.body.append(dlg);
  dlg.showModal(); // focuses the first control (Close, at the bottom), which scrolls the panel down
  dlg.scrollTop = 0;
  if (scrollTo) dlg.querySelector('#' + scrollTo)?.scrollIntoView({ block: 'start' });
}

document.getElementById('help-btn').addEventListener('click', () => openHelp());

function renderVault(state) {
  const v = state.vault;
  renderLock(state);
  renderSecurity(state);
  renderWeak(state);
  $('#lock-now').hidden = !(v.mode === 'password' && v.status === 'ready');
}

document.getElementById('lock-now').addEventListener('click', (e) => run('', () => api.lock(), e.currentTarget));
