// The browser's tagger key (D0076). Made in this browser and kept in IndexedDB as a
// non-extractable WebCrypto Ed25519 key with its certificate; the node sees the public key and,
// only if the user chooses, a copy encrypted with a key derived from the password and the node's
// storage pepper. Signs the
// tags the consent page and dialog submit. Without this script or without a key this node
// certified, every submission is an anonymous report.
//
// Layout: constants and state, the exports other scripts use, signing on the consent page, the
// account page, key material, IndexedDB storage, and the wiring at the end.

// ---- Constants and state ----

const encoder = new TextEncoder();

// The account page's root; `null` on every other page.
const page = document.querySelector('#tagger');

// The consent content's note about the signing key, on the consent page.
const signedNote = document.querySelector('[data-signed]');

// Forms being signed, so a second click does not submit twice.
const signing = new WeakSet();

// Whether this browser can hold a tagger key; asked once.
let supported;

// A new key the node certified but this browser could not keep, offered as a backup until the
// next action succeeds.
let rescued = null;

// A message for the user, shown instead of a stack trace; `status` is the node's refusal, if any.
class Failure extends Error {
  constructor(message, status) {
    super(message);
    this.status = status;
  }
}

// ---- Exports: what the other scripts use ----

// Why this browser cannot hold a tagger key here, or null when it can.
export function unsupported() {
  supported ??= (async () => {
    // WebCrypto exists only in a secure context: HTTPS, or http://localhost.
    if (!window.isSecureContext || !crypto.subtle) {
      return 'This page is not served over HTTPS or from localhost, so the browser offers no WebCrypto here.';
    }
    if (!window.indexedDB) {
      return 'This browser offers no IndexedDB here, so it cannot keep a tagger key.';
    }
    try {
      await crypto.subtle.generateKey({ name: 'Ed25519' }, false, ['sign', 'verify']);
    } catch {
      return 'This browser has no Ed25519 in WebCrypto (Firefox 129, Safari 17, Chrome 137 or newer have it).';
    }
    return null;
  })();
  return supported;
}

// Must equal `Tag::signed_bytes` in crates/common/src/lib.rs, key order included;
// /static/js/vectors.html checks it against the vectors the Rust side checks too.
export function signedBytes({ id, filter, direction, day }) {
  return utf8('myriad tag v1\n' + JSON.stringify({ id, filter, direction, day }));
}

export async function signTag(privateKey, tag) {
  return b64url(await crypto.subtle.sign('Ed25519', privateKey, signedBytes(tag)));
}

// The key record to sign a tag with on a page of the node with `issuerKey`: one this node
// certified, else null (anonymous).
export async function keyFor(issuerKey) {
  try {
    const record = await currentRecord();
    return issuerKey && record?.issuer_key === issuerKey ? record : null;
  } catch {
    return null;
  }
}

// Signs one tag on `id` at today's UTC day: the fields `POST /tag` forwards to the engine.
export async function signedTag(record, { id, filter, direction }) {
  const day = today();
  const signature = await signTag(record.private_key, { id, filter, direction, day });
  return { day: String(day), certificate: JSON.stringify(record.certificate), signature };
}

// Fills a submit form's `certificate` and `signed` with signatures of the unsigned tags listed
// next to it (`li[data-id]`; tags signed when tagged carry no such fields). Without a key this
// node certified, both stay empty and the submission is anonymous. Also the results page's
// consent dialog uses it (`static/js/tagging.js`).
export async function signForm(form) {
  let record = null;
  try {
    record = await signingRecord(form);
  } catch {
    // No readable store means no key: the submission stays anonymous, as without the script.
  }
  if (!record) {
    return;
  }
  const day = today();
  const signed = [];
  for (const item of form.parentElement.querySelectorAll('li[data-id]')) {
    const tag = { id: item.dataset.id, filter: item.dataset.filter, direction: item.dataset.direction, day };
    // Signed over the host's name of the filter, sent under the node's.
    const host = { ...tag, filter: item.dataset.hostFilter || tag.filter };
    signed.push({ ...tag, signature: await signTag(record.private_key, host) });
  }
  form.elements.certificate.value = JSON.stringify(record.certificate);
  form.elements.signed.value = JSON.stringify(signed);
}

// The consent content (a page, or the results page's dialog) names what goes with the tags: the
// browser's certificate, or none.
export async function showConsent(note) {
  const content = note.parentElement;
  const record = await signingRecord(content.querySelector('form[data-issuer-key]'));
  if (!record) {
    return;
  }
  note.querySelector('[data-tagger-key]').textContent = record.certificate.tagger_key;
  note.querySelector('[data-certified-by]').textContent = record.certificate.issuer_key;
  note.querySelector('[data-issue-day]').textContent = record.certificate.day ?? '';
  content.querySelector('[data-anonymous]')?.classList.add('is-hidden');
  note.classList.remove('is-hidden');
}

export function b64url(bytes) {
  const binary = String.fromCharCode(...new Uint8Array(bytes));
  return btoa(binary).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}

export function fromB64url(text) {
  const binary = atob(text.replaceAll('-', '+').replaceAll('_', '/'));
  return Uint8Array.from(binary, (char) => char.charCodeAt(0));
}

// ---- Signing on the consent page ----

// The key this browser signs `form` with: only one this node certified, as the node refuses any
// other certificate and the whole submission with it. A form without `data-issuer-key` (the
// engine did not answer) is not sent at all; the server renders its button disabled.
async function signingRecord(form) {
  const record = await currentRecord();
  const issuerKey = form?.dataset.issuerKey;
  return issuerKey && record?.issuer_key === issuerKey ? record : null;
}

async function signOnSubmit(event) {
  const form = event.target;
  if (!form.matches('form[data-sign]')) {
    return;
  }
  event.preventDefault();
  // Unknown issuer: sending would go out anonymous without the tagger seeing it (D0079).
  if (signing.has(form) || !form.dataset.issuerKey) {
    return;
  }
  signing.add(form);
  try {
    await signForm(form);
    // `submit()` fires no submit event, so this handler does not run again.
    form.submit();
  } catch (error) {
    signing.delete(form);
    const message = document.createElement('p');
    message.className = 'notification is-danger';
    message.textContent = `Signing failed, nothing was sent: ${error.message || error}`;
    form.before(message);
  }
}

// The record, or null when there is none or the browser cannot hold one.
async function currentRecord() {
  if (await unsupported()) {
    return null;
  }
  return (await loadRecord()) ?? null;
}

// Days since the Unix epoch, as the engine counts them; it accepts today and yesterday.
function today() {
  return Math.floor(Date.now() / 86_400_000);
}

// ---- The account page ----

// An invite card's QR opens /account#invite=<code>: the code goes into the register box and the
// fragment leaves the address bar and history entry. A fragment is never sent to the server.
function fillInviteFromFragment() {
  const code = new URLSearchParams(location.hash.slice(1)).get('invite');
  const field = document.querySelector('#register-code');
  if (code === null || !field) {
    return;
  }
  field.value = code.trim();
  history.replaceState(null, '', location.pathname + location.search);
}

async function setUpAccount() {
  fillInviteFromFragment();
  const problem = await unsupported();
  if (problem) {
    show(page.querySelector('[data-status]'),
      `${problem} Tags you send count as anonymous reports.`, 'is-warning');
    return;
  }
  // Also shows the forms of the browser's state.
  await showStatus();
  for (const form of page.querySelectorAll('form[data-account]')) {
    form.addEventListener('submit', (event) => {
      event.preventDefault();
      run(form, () => actions[form.dataset.account](form, event.submitter));
    });
  }
  const button = page.querySelector('[data-download]');
  button?.addEventListener('click', () => run(button.form, download));
  // "New certificate" in the expiry notice opens the form behind "Keys and backups".
  page.querySelector('[data-renew]')?.addEventListener('click', (event) => {
    const form = page.querySelector('#recertify');
    if (form) {
      event.preventDefault();
      form.closest('details').open = true;
      form.scrollIntoView({ block: 'center' });
      form.querySelector('input[type="password"]')?.focus();
    }
  });
}

// Runs one action with its form's buttons disabled; the outcome replaces the message line.
async function run(form, work) {
  const message = page.querySelector('[data-message]');
  const buttons = form.querySelectorAll('button');
  buttons.forEach((button) => { button.disabled = true; });
  show(message, 'Working…', 'is-info');
  try {
    const outcome = await work();
    if (work !== download) {
      rescued = null;
    }
    show(message, outcome, 'is-success');
    form.querySelectorAll('[data-password], [data-new], [data-repeat]').forEach((input) => { input.value = ''; });
  } catch (error) {
    const text = error instanceof Failure ? error.message : `Failed: ${error.message || error}`;
    show(message, text, 'is-danger');
  } finally {
    buttons.forEach((button) => { button.disabled = false; });
    await showStatus().catch(() => {});
    // A certified key this browser could not keep: its download shows whatever the state.
    const downloadField = page.querySelector('[data-download]')?.closest('[data-when]');
    if (rescued && downloadField) {
      downloadField.classList.remove('is-hidden');
      downloadField.closest('details').open = true;
    }
  }
}

const actions = {
  async register(form) {
    const password = form.querySelector('[data-password]').value;
    if (password !== form.querySelector('[data-repeat]').value) {
      throw new Failure('The two passwords differ.');
    }
    if (!(await mayReplace(null))) {
      return 'Nothing changed.';
    }
    return certifyNewKey(form, 'register', { code: form.elements.code.value.trim() });
  },

  async recertify(form) {
    const question = 'The previous certificate stops counting on every device. Make a new one?';
    if (!window.confirm(question)) {
      return 'Nothing changed.';
    }
    return certifyNewKey(form, 'recertify', {});
  },

  async login(form) {
    const { user, password } = credentials(form);
    const issuerKey = page.dataset.issuerKey;
    const keys = await derive(password, issuerKey, user);
    const reply = await account('login', { user, login: keys.login });
    const record = await loadRecord();
    if (record?.public_key === reply.certificate.tagger_key) {
      if (await opens(keys.encryption, record.blob)) {
        await saveRecord({ ...record, certificate: reply.certificate });
        return 'Logged in. This browser already holds your key.';
      }
      // The password changed on another device: the node's copy follows it, this browser's not yet.
      if (reply.stored_key) {
        const pkcs8 = await unseal(await storageKey(keys.hkdf, reply.storage_pepper), reply.stored_key, 'v2');
        try {
          const blob = await seal(keys.encryption, pkcs8, 'v1');
          await saveRecord(await keyRecord(pkcs8, { user, issuerKey, certificate: reply.certificate, blob }));
        } finally {
          wipe(pkcs8);
        }
        return 'Logged in. This browser\'s copy of your key now opens with this password; backup files ' +
          'downloaded before still open with the old one only.';
      }
      await saveRecord({ ...record, certificate: reply.certificate });
      throw new Failure('Logged in, but this browser\'s copy of your key is still under an older password, so ' +
        '"Store my key", "Change password" and new backup files fail here. Log in on a device that holds the ' +
        'key under the current password and use "Store my key" there, then log in here again; or upload a ' +
        'backup file made after the password change.');
    }
    if (!reply.stored_key) {
      return 'Logged in, but this node holds no copy of your key: upload your backup file here.';
    }
    if (!(await mayReplace(reply.certificate.tagger_key))) {
      return 'Nothing changed.';
    }
    const pkcs8 = await unseal(await storageKey(keys.hkdf, reply.storage_pepper), reply.stored_key, 'v2');
    try {
      // The browser keeps the password-only copy, so its backup file opens without the node.
      const blob = await seal(keys.encryption, pkcs8, 'v1');
      await saveRecord(await keyRecord(pkcs8, { user, issuerKey, certificate: reply.certificate, blob }));
    } finally {
      wipe(pkcs8);
    }
    return 'Logged in. This browser now holds your key.';
  },

  async storage(form, submitter) {
    const { user, password } = credentials(form);
    const keys = await derive(password, page.dataset.issuerKey, user);
    if (submitter?.value !== 'on') {
      await account('storage', { user, login: keys.login, stored_key: null });
      return 'This node no longer holds a copy of your key.';
    }
    const record = await loadRecord();
    if (!record || record.user !== user || record.issuer_key !== page.dataset.issuerKey) {
      throw new Failure(`This browser holds no key of ${user} from this node.`);
    }
    const pkcs8 = await unseal(keys.encryption, record.blob, 'v1');
    try {
      const reply = await account('login', { user, login: keys.login });
      if (reply.certificate.tagger_key !== record.public_key) {
        throw new Failure('This node has certified another key of yours since. Log in to fetch it, or ' +
          'make a new certificate.');
      }
      const copy = await storedCopy(keys, reply.storage_pepper, pkcs8);
      await sendCopy('storage', { user, login: keys.login, tagger_key: record.public_key, stored_key: copy });
    } finally {
      wipe(pkcs8);
    }
    return 'This node now holds your key, encrypted with your password and a secret of this node.';
  },

  // The key comes from this browser's copy, so the stored copy and the browser's copy are
  // re-encrypted from the same key; the node never sees either password.
  async password(form) {
    const { user, password } = credentials(form);
    const fresh = form.querySelector('[data-new]').value;
    if (!fresh || fresh !== form.querySelector('[data-repeat]').value) {
      throw new Failure('Enter the new password twice, the same both times.');
    }
    const issuerKey = page.dataset.issuerKey;
    const record = await loadRecord();
    if (!record || record.user !== user || record.issuer_key !== issuerKey) {
      throw new Failure(`This browser holds no key of ${user} from this node. Log in or upload your backup ` +
        'file first.');
    }
    const keys = await derive(password, issuerKey, user);
    const pkcs8 = await unseal(keys.encryption, record.blob, 'v1');
    try {
      const next = await derive(fresh, issuerKey, user);
      if (next.login === keys.login) {
        throw new Failure('The new password is the same as the current one.');
      }
      const reply = await account('login', { user, login: keys.login });
      if (reply.certificate.tagger_key !== record.public_key) {
        throw new Failure('This node has certified another key of yours since. Log in to fetch it, or ' +
          'make a new certificate.');
      }
      // Without a copy sent, the node deletes the one it holds, which the new password could not open.
      const stored = storageOffered() && reply.stored_key;
      const storedKey = stored ? await storedCopy(next, reply.storage_pepper, pkcs8) : undefined;
      const blob = await seal(next.encryption, pkcs8, 'v1');
      await sendCopy('password', {
        user, login: keys.login, new_login: next.login,
        tagger_key: stored ? record.public_key : undefined, stored_key: storedKey,
      });
      try {
        await saveRecord({ ...record, certificate: reply.certificate, blob });
      } catch (error) {
        throw new Failure('The password changed at this node, but this browser could not save its copy ' +
          `under the new one (${error.message}): its copy and backup file still open with the old password.`);
      }
      return stored
        ? 'Password changed. This browser and this node hold your key under the new password.'
        : 'Password changed. This browser holds your key under the new password.';
    } finally {
      wipe(pkcs8);
    }
  },

  async backup(form) {
    const file = form.elements.backup.files[0];
    if (!file) {
      throw new Failure('Choose a backup file.');
    }
    let backup;
    try {
      backup = JSON.parse(await file.text());
    } catch {
      throw new Failure('That file is no backup file.');
    }
    if (backup?.format !== 'myriad tagger backup v1') {
      throw new Failure('That file is no backup file.');
    }
    if (backup.issuer_key !== page.dataset.issuerKey) {
      throw new Failure('That backup was certified by another node, which this node does not accept.');
    }
    const password = form.querySelector('[data-password]').value;
    // The name exactly as in the file: it is part of the salt the file was encrypted with.
    const keys = await derive(password, backup.issuer_key, backup.user);
    const { encryption } = keys;
    // Asked before the check below, whose login replaces the web session of the key held now.
    if (!(await mayReplace(backup.certificate?.tagger_key))) {
      return 'Nothing changed.';
    }
    // The node knows which key it certifies now; a backup of a replaced key is refused before it is
    // stored. A password changed since the backup cannot log in, so that one is left unchecked.
    let unchecked = false;
    try {
      const current = await account('login', { user: backup.user, login: keys.login });
      if (current.certificate.tagger_key !== backup.certificate?.tagger_key) {
        // The check's login opened a web session; with no key stored for that user the refusal
        // ends it again, so the header and the status line agree on "not logged in".
        const held = await loadRecord();
        const other = held && held.user !== backup.user;
        if (held?.user !== backup.user) {
          await account('logout', { everywhere: false }).catch(() => {});
          const name = document.querySelector('.account-name');
          if (name) {
            name.textContent = 'Account';
          }
        }
        // The login also replaced the held user's web session, which the logout ended.
        throw new Failure('That backup holds a key this node no longer certifies: a newer certificate replaced ' +
          'it. Log in to fetch the current key, or upload a backup made after the new certificate.' +
          (other ? ` The web session of ${held.user} ended: log in again.` : ''));
      }
    } catch (error) {
      if (!(error instanceof Failure) || error.status !== 403) {
        throw error;
      }
      unchecked = true;
    }
    const pkcs8 = await unseal(encryption, backup.key, 'v1');
    try {
      await saveRecord(await keyRecord(pkcs8, {
        user: backup.user, issuerKey: backup.issuer_key, certificate: backup.certificate, blob: backup.key,
      }));
    } finally {
      wipe(pkcs8);
    }
    return unchecked
      ? 'Uploaded, but this node could not check the certificate against this password: if votes are refused, ' +
        'log in or make a new certificate.'
      : 'Uploaded. This browser now holds your key.';
  },

  // Ends the web session (D0078) and forgets the key in this browser; the certificate stays
  // active at the node.
  // "Log out everywhere" also ends the user's sessions on other devices.
  async logout(form, submitter) {
    const everywhere = submitter?.value === 'yes';
    const record = await loadRecord();
    if (record && !window.confirm(`Log out ${record.user}? This browser forgets the key. Logging in again ` +
      'fetches it only if it is stored at its node; otherwise you need the backup file. Download the backup ' +
      'file first.')) {
      return 'Nothing changed.';
    }
    await account('logout', { everywhere });
    if (record) {
      await forgetRecord();
    }
    // The header names the session's user, which is gone now.
    window.location.reload();
    return 'Logged out. Tags you send count as anonymous reports until you log in again.';
  },
};

async function download() {
  const record = rescued ?? await loadRecord();
  if (!record) {
    throw new Failure('This browser holds no key to back up.');
  }
  const backup = {
    format: 'myriad tagger backup v1',
    user: record.user,
    issuer_key: record.issuer_key,
    certificate: record.certificate,
    key: record.blob,
  };
  const url = URL.createObjectURL(new Blob([JSON.stringify(backup, null, 2)], { type: 'application/json' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = `myriad-tagger-${record.user.replace(/[^\w.-]/g, '_')}.json`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
  return 'Downloaded. The file opens only with your password.';
}

// Registers a new key (with an invite) or replaces the user's key (without one); both answer
// with the certificate for the new key.
async function certifyNewKey(form, action, extra) {
  const { user, password } = credentials(form);
  const issuerKey = page.dataset.issuerKey;
  const keys = await derive(password, issuerKey, user);
  const store = storageOffered() && form.elements.stored?.checked;
  // A new certificate replaces the stored copy in the same request, so it needs the pepper from a
  // login first; a registration has no pepper yet and stores its copy afterwards.
  const early = store && action === 'recertify';
  const pepper = early ? (await account('login', { user, login: keys.login })).storage_pepper : null;
  const { pkcs8, publicKey } = await newKey();
  try {
    const blob = await seal(keys.encryption, pkcs8, 'v1');
    const storedKey = early ? await storedCopy(keys, pepper, pkcs8) : undefined;
    // The node revokes the previous key (or uses the invite) on success, so everything that can
    // fail in this browser is tried first.
    const prepared = await keyRecord(pkcs8, { user, issuerKey, certificate: { tagger_key: publicKey }, blob });
    await checkWritable();
    const reply = await account(action, {
      user, login: keys.login, ...extra, tagger_key: publicKey, stored_key: storedKey,
    });
    try {
      if (reply?.certificate?.tagger_key !== publicKey) {
        throw new Failure('the certificate names another key');
      }
      await saveRecord({ ...prepared, certificate: reply.certificate });
    } catch (error) {
      rescued = { user, issuer_key: issuerKey, certificate: reply?.certificate, blob };
      throw new Failure(`This node certified the new key, but this browser could not keep it (${error.message}). ` +
        'Download the backup file now, before leaving this page, and upload it here or in another browser.');
    }
    if (!store) {
      return 'Done. The key is in this browser only: download the backup file to keep a copy.';
    }
    if (reply.storage_pepper !== pepper) {
      try {
        const copy = await storedCopy(keys, reply.storage_pepper, pkcs8);
        await sendCopy('storage', { user, login: keys.login, tagger_key: publicKey, stored_key: copy });
      } catch (error) {
        throw new Failure(`The key is in this browser, but this node stored no copy (${error.message}). ` +
          'Download the backup file, or use "Store my key".');
      }
    }
    return 'Done. The key is in this browser and, encrypted, at this node.';
  } finally {
    wipe(pkcs8);
  }
}

async function showStatus() {
  const status = page.querySelector('[data-status]');
  page.querySelector('[data-expiry]')?.classList.add('is-hidden');
  const record = await loadRecord();
  if (!record) {
    showState('out');
    show(status, 'Not logged in. Tags you send count as anonymous reports until you log in or register.',
      'is-info');
    return;
  }
  const issued = record.certificate.day === undefined ? '' : ` on ${dayText(record.certificate.day)}`;
  if (record.issuer_key !== page.dataset.issuerKey) {
    showState('foreign');
    show(status, `This browser holds the key of ${record.user}, certified by another node${issued}. This node ` +
      'does not accept it, so tags you send count as anonymous reports. Log out, or log in with an account ' +
      'of this node.', 'is-warning');
    return;
  }
  showState('in', record.user);
  // Tagger certificates hold 90 days, `expires` being the last valid day; one from before
  // expiry dates has none and is never valid (D0072).
  const expires = record.certificate.expires || 0;
  const left = expires - today();
  const expired = left < 0;
  const until = expires ? `, valid until ${dayText(expires)}` : '';
  show(status, `Logged in as ${record.user}, voting with a key certified by this node${issued}${until}.`,
    expired ? 'is-warning' : 'is-success');
  const notice = page.querySelector('[data-expiry]');
  if (notice) {
    let text = '';
    if (expired) {
      text = 'Your certificate is no longer valid, so this node refuses your signed votes. Make a new one:';
    } else if (left < 14) {
      text = `Your certificate expires in ${left === 0 ? 'less than a day' : `${left} days`}. Make a new one:`;
    }
    notice.querySelector('[data-expiry-text]').textContent = text;
    notice.classList.toggle('is-hidden', !text);
  }
}

// Shows the elements whose `data-when` names `state`: `in` (a key this node certified), `out` (no
// key) or `foreign` (another node's key); the user name of `in` forms is the logged-in one.
function showState(state, user) {
  for (const element of page.querySelectorAll('[data-when]')) {
    element.classList.toggle('is-hidden', !element.dataset.when.split(' ').includes(state));
  }
  for (const field of page.querySelectorAll('[data-user-field]')) {
    field.classList.toggle('is-hidden', state === 'in');
    if (state === 'in') {
      field.querySelector('input').value = user;
    }
  }
}

function show(element, text, tone) {
  element.textContent = text;
  element.classList.remove('is-hidden', 'is-success', 'is-danger', 'is-warning', 'is-info');
  if (tone) {
    element.classList.add(tone);
  }
}

function credentials(form) {
  // NFC, so a name typed composed or decomposed gives the same salt and the same user.
  const user = form.elements.user.value.trim().normalize('NFC');
  const password = form.querySelector('[data-password]').value;
  if (!user || !password) {
    throw new Failure('Enter your user name and password.');
  }
  return { user, password };
}

// Replacing the key this browser holds loses it unless it is backed up or stored at the node.
async function mayReplace(publicKey) {
  const record = await loadRecord();
  return !record || record.public_key === publicKey || window.confirm(
    `This browser holds the tagger key of ${record.user}. Replace it? Without a backup file or a ` +
    'copy stored at its node, it is lost.');
}

function storageOffered() {
  return page.dataset.keyStorage === 'on';
}

// A certificate's day (days since the Unix epoch) as YYYY-MM-DD.
function dayText(day) {
  return new Date(day * 86_400_000).toISOString().slice(0, 10);
}

// POSTs to the web's `/account/{action}`, which forwards it to the engine.
async function account(action, body) {
  const response = await fetch(`/account/${action}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': page.dataset.token },
    body: JSON.stringify(body),
  });
  const text = await response.text();
  if (response.ok) {
    // The web opened a session for the user (D0078); the header names it from the next page on.
    const name = document.querySelector('.account-name');
    if (name && (action === 'login' || action === 'register')) {
      name.textContent = body.user;
    }
    return text ? JSON.parse(text) : null;
  }
  // The engine's refusals are plain text; the web's own (an expired page) are HTML pages.
  if (response.headers.get('Content-Type')?.startsWith('text/plain') && text.trim()) {
    throw new Failure(`Refused (${response.status}): ${text.trim().slice(0, 300)}`, response.status);
  }
  if (response.status === 403) {
    throw new Failure('This page has expired. Reload it and try again.');
  }
  throw new Failure(`Refused (${response.status}).`, response.status);
}

// Sends a key copy with `tagger_key`; the node refuses it with 409 when it certifies another key
// of the user, as after a new certificate made on another device.
async function sendCopy(action, body) {
  try {
    return await account(action, body);
  } catch (error) {
    if (error.status === 409) {
      throw new Failure('Nothing changed: this node has certified another key of yours since. Log in to ' +
        'fetch it, or make a new certificate.');
    }
    throw error;
  }
}

// ---- Key material: derivation, encryption and the key record ----

function utf8(text) {
  return encoder.encode(text);
}

// The salt names issuer and user, so one password gives different secrets per node and user.
async function derive(password, issuerKey, user) {
  const salt = utf8(`myriad login v1\n${issuerKey}\n${user}`);
  const base = await crypto.subtle.importKey(
    'raw', utf8(password.normalize('NFC')), 'PBKDF2', false, ['deriveBits']);
  const stretched = await crypto.subtle.deriveBits(
    { name: 'PBKDF2', hash: 'SHA-256', salt, iterations: 600_000 }, base, 256);
  const hkdf = await crypto.subtle.importKey('raw', stretched, 'HKDF', false, ['deriveKey', 'deriveBits']);
  const info = (label) => ({ name: 'HKDF', hash: 'SHA-256', salt: new Uint8Array(), info: utf8(label) });
  const encryption = await crypto.subtle.deriveKey(
    info('myriad key encryption v1'), hkdf, { name: 'AES-GCM', length: 256 }, false,
    ['encrypt', 'decrypt']);
  const login = b64url(await crypto.subtle.deriveBits(info('myriad login v1'), hkdf, 256));
  return { encryption, login, hkdf };
}

// The copy stored at the node also needs the pepper the node answers only after a login, so the
// stored copy alone allows no offline password guessing (D0076).
async function storageKey(hkdf, pepper) {
  let salt = null;
  try {
    salt = fromB64url(pepper);
  } catch {
    // Missing or not base64url: refused below.
  }
  if (salt?.length !== 32) {
    throw new Failure('This node sent no storage pepper, so no key copy can be stored at or fetched from it.');
  }
  return crypto.subtle.deriveKey(
    { name: 'HKDF', hash: 'SHA-256', salt, info: utf8('myriad stored key v1') }, hkdf,
    { name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
}

// Formats: `v1` under the password-only key (IndexedDB, backup file, opens without the node);
// `v2` under the pepper key (stored at the node). The format is in the AAD, so neither passes
// for the other.
function aad(format) {
  return utf8(`myriad tagger key ${format}`);
}

async function seal(key, pkcs8, format) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const sealed = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: aad(format) }, key, pkcs8);
  return `${format}.${b64url(iv)}.${b64url(sealed)}`;
}

async function unseal(key, blob, format) {
  const [prefix, iv, sealed] = String(blob).split('.');
  if (prefix !== format) {
    throw new Failure(`This key copy is not in format ${format}. Store the key at this node again from a ` +
      'browser that holds it, or upload the backup file.');
  }
  try {
    return await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: fromB64url(iv), additionalData: aad(format) }, key, fromB64url(sealed));
  } catch {
    throw new Failure('The key could not be decrypted: wrong password or user name, or a damaged copy.');
  }
}

// The copy for the node, under the pepper of its latest answer.
async function storedCopy(keys, pepper, pkcs8) {
  return seal(await storageKey(keys.hkdf, pepper), pkcs8, 'v2');
}

function wipe(buffer) {
  return new Uint8Array(buffer).fill(0);
}

// Whether `blob` opens with this password-only key.
async function opens(encryption, blob) {
  try {
    wipe(await unseal(encryption, blob, 'v1'));
    return true;
  } catch {
    return false;
  }
}

// A fresh key pair; the private key leaves as PKCS8 once, to be encrypted and re-imported.
async function newKey() {
  const pair = await crypto.subtle.generateKey({ name: 'Ed25519' }, true, ['sign', 'verify']);
  return {
    pkcs8: await crypto.subtle.exportKey('pkcs8', pair.privateKey),
    publicKey: b64url(await crypto.subtle.exportKey('raw', pair.publicKey)),
  };
}

// The record to keep: `pkcs8` imported non-extractable, after checking it is the certified key
// and signs what its public key verifies.
async function keyRecord(pkcs8, { user, issuerKey, certificate, blob }) {
  const extractable = await crypto.subtle.importKey('pkcs8', pkcs8, 'Ed25519', true, ['sign']);
  const publicKey = (await crypto.subtle.exportKey('jwk', extractable)).x;
  if (certificate.tagger_key !== publicKey) {
    throw new Failure('The key does not match its certificate.');
  }
  const privateKey = await crypto.subtle.importKey('pkcs8', pkcs8, 'Ed25519', false, ['sign']);
  const verifier = await crypto.subtle.importKey('raw', fromB64url(publicKey), 'Ed25519', false, ['verify']);
  const probe = utf8('myriad tagger key check');
  const signature = await crypto.subtle.sign('Ed25519', privateKey, probe);
  if (!(await crypto.subtle.verify('Ed25519', verifier, signature, probe))) {
    throw new Failure('The key does not sign correctly in this browser.');
  }
  return { user, issuer_key: issuerKey, public_key: publicKey, private_key: privateKey, certificate, blob };
}

// ---- IndexedDB: database `myriad`, store `tagger`, one record under `current` ----

function openDb() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open('myriad', 1);
    request.onupgradeneeded = () => request.result.createObjectStore('tagger');
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function withStore(mode, use) {
  const db = await openDb();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction('tagger', mode);
      const request = use(transaction.objectStore('tagger'));
      transaction.oncomplete = () => resolve(request.result);
      transaction.onerror = () => reject(transaction.error);
      transaction.onabort = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

function loadRecord() {
  return withStore('readonly', (store) => store.get('current'));
}

function saveRecord(record) {
  return withStore('readwrite', (store) => store.put(record, 'current'));
}

function forgetRecord() {
  return withStore('readwrite', (store) => store.delete('current'));
}

// Fails when this browser cannot write the store (private mode, quota), leaving the record as it was.
function checkWritable() {
  return withStore('readwrite', (store) => {
    store.put(true, 'probe');
    return store.delete('probe');
  });
}

// ---- Wiring ----

if (page) {
  setUpAccount().catch((error) => {
    show(page.querySelector('[data-status]'), `The tagger key could not be read: ${error.message || error}`,
      'is-danger');
  });
}

if (signedNote) {
  showConsent(signedNote).catch(() => {});
}

document.addEventListener('submit', signOnSubmit);
