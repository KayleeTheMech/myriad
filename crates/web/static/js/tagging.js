// Progressive enhancement of the results page; every form also works without this script.
//
// Tag and allowlist forms are sent with fetch, the CSRF token moved into a header. The web
// answers with the result rendered by the full page's own template, which replaces the old one;
// 204 means the page no longer shows the result. Open menus close on Escape and on a click
// outside them.
//
// A vote (D0079, D0079) is signed at once with this browser's tagger key and handed to
// the engine with a 15 s hold; a toast offers Cancel during the hold, then Counter-vote. In batch
// mode (a toggle on the toast, kept in localStorage) votes wait in this browser's queue until
// Send. A maintainer without this browser's consent gets the consent dialog first.
//
// Layout: constants, form handling and votes, toasts, the consent dialog, batch mode, menus,
// and the wiring at the end.

import { keyFor, showConsent, signForm, signedTag } from '/static/js/tagger.js';

// ---- Constants and state ----

const HOLD_SECS = 15;
// After the hold: Counter-vote for 45 s; the toast goes 60 s after the vote.
const TOAST_MS = 60_000;
const SHOWN = 5;
const MODE_KEY = 'myriad-tagging-mode';

const ENHANCED_FORMS = '.result form[action="/tag"], .result form[action="/allowlist"]';
const OPEN_MENUS = 'details.tagging[open], details.label-menu[open]';

const WORDS = { belongs: 'belongs', does_not_belong: 'this label is wrong' };

const context = document.querySelector('[data-tagging]');
const issuerKey = context?.dataset.issuerKey;
const submitToken = context?.dataset.submitToken;

// Forms handed back to the browser after the script could not complete them.
const plain = new WeakSet();

const { stack, sendBar, sendButton, toasts, overflow } = buildToastStack();

// ---- Form handling ----

async function onSubmit(event) {
  const form = event.target;
  if (plain.has(form) || !form.matches(ENHANCED_FORMS)) {
    return;
  }
  event.preventDefault();
  const submitter = event.submitter;
  try {
    // The attribute, not `form.action`: the tag buttons are named "action" and shadow the property.
    if (form.getAttribute('action').endsWith('/tag') && ['belongs', 'does_not_belong'].includes(submitter?.value)) {
      if (await vote(form, submitter)) {
        return;
      }
    } else {
      const body = new URLSearchParams(new FormData(form, submitter));
      const token = body.get('csrf');
      body.delete('csrf');
      const response = await postTag(form.getAttribute('action'), token, body);
      if (response.status === 200 || response.status === 204) {
        const fresh = await placeResult(response, form.closest('.result'));
        fresh?.querySelector('summary, a')?.focus();
        return;
      }
      if (response.type === 'opaqueredirect') {
        location.assign(body.get('back'));
        return;
      }
    }
  } catch (error) {
    // Falls back to the plain submission below, which shows what the browser can tell; the
    // error stays in the console, as a script bug looks the same as a lost connection.
    console.error('tagging: enhanced submit failed', error);
  }
  // Refused or failed: the plain form shows the page the web answers it with.
  plain.add(form);
  form.requestSubmit(submitter);
}

async function vote(form, submitter) {
  const result = form.closest('.result');
  const body = new URLSearchParams(new FormData(form, submitter));
  const token = body.get('csrf');
  body.delete('csrf');
  const batch = batchMode();
  const id = result.dataset.pageId;
  const filter = body.get('filter');
  const direction = submitter.value;
  if (!batch) {
    body.set('hold_secs', String(HOLD_SECS));
  }
  // The host's name of the filter is what its signature covers; the engine gets the node's.
  const hostFilter = form.dataset.hostFilter || filter;
  const record = id ? await keyFor(issuerKey) : null;
  if (record) {
    for (const [name, value] of Object.entries(await signedTag(record, { id, filter: hostFilter, direction }))) {
      body.set(name, value);
    }
  }
  const response = await postTag(form.getAttribute('action'), token, body);
  const cast = {
    title: form.dataset.title, maintainer: form.dataset.maintainer,
    maintainerShown: form.dataset.maintainerShown, pageTitle: form.dataset.pageTitle, effect: form.dataset.effect, filter, hostFilter, direction, id,
    url: body.get('url'), back: body.get('back'), token, signed: Boolean(record),
    probation: response.headers.get('X-Tag-Probation-Days'),
  };
  if (response.headers.has('X-Engine-Refusal')) {
    await refusal(response, cast.signed, toast(cast));
    return true;
  }
  // The web's per-address limit on tag actions; nothing reached the engine.
  if (response.status === 429) {
    toast(cast).refused((await response.text()).trim());
    return true;
  }
  if (response.status !== 200 && response.status !== 204) {
    return false;
  }
  const consented = response.headers.get('X-Tag-Consented') !== 'false';
  const held = response.headers.has('X-Tag-Send-At');
  const fresh = await placeResult(response, result);
  fresh?.querySelector('summary, a')?.focus();
  const shown = toast(cast);
  if (!consented) {
    shown.waiting();
    if (!batch && await consent(form.dataset.maintainer)) {
      shown.sent();
    }
  } else if (held) {
    shown.held(HOLD_SECS);
  } else {
    shown.queued();
  }
  return true;
}

// Drops a vote within its hold (or from the queue): today's `untag`.
async function undo(vote) {
  const body = new URLSearchParams({ url: vote.url, filter: vote.filter, action: 'untag', back: vote.back });
  try {
    const response = await postTag('/tag', vote.token, body);
    if (response.status === 200 || response.status === 204) {
      await placeResult(response, resultFor(vote.id));
      return true;
    }
  } catch (error) {
    // Reported by the caller.
    console.error('tagging: undo failed', error);
  }
  return false;
}

async function counterVote(vote, shown) {
  const direction = vote.direction === 'belongs' ? 'does_not_belong' : 'belongs';
  const record = await keyFor(issuerKey);
  if (!record) {
    shown.say('No key to sign a counter-vote with.');
    return;
  }
  const body = new URLSearchParams({ url: vote.url, filter: vote.filter, action: direction, back: vote.back });
  body.set('hold_secs', '0');
  for (const [name, value] of Object.entries(await signedTag(record, { id: vote.id, filter: vote.hostFilter || vote.filter, direction }))) {
    body.set(name, value);
  }
  try {
    const response = await postTag('/tag', vote.token, body);
    if (response.status === 200 || response.status === 204) {
      await placeResult(response, resultFor(vote.id));
      shown.say('Counter-vote sent.');
      return;
    }
    if (response.headers.has('X-Engine-Refusal')) {
      await refusal(response, true, shown);
      return;
    }
    if (response.status === 429) {
      shown.say((await response.text()).trim());
      return;
    }
  } catch (error) {
    // Reported below.
    console.error('tagging: counter-vote failed', error);
  }
  shown.say('The counter-vote was not taken.');
}

function postTag(action, token, body) {
  return fetch(action, {
    method: 'POST',
    headers: { 'X-CSRF-Token': token },
    body,
    // A redirect means the action is done but the result could not be rendered alone.
    redirect: 'manual',
  });
}

// Puts the web's answer to a tag or allowlist action in place of the result.
async function placeResult(response, result) {
  if (response.status === 200) {
    const fragment = document.createElement('template');
    fragment.innerHTML = await response.text();
    const fresh = fragment.content.firstElementChild;
    result?.replaceWith(fresh);
    return fresh;
  }
  if (response.status === 204) {
    result?.remove();
  }
  return null;
}

function resultFor(id) {
  return [...document.querySelectorAll('.result[data-page-id]')]
    .find((result) => result.dataset.pageId === id);
}

// ---- Toasts ----

// One toast per vote. `vote`: { title, pageTitle, filter, direction, url, back, token, id, signed }.
function toast(vote) {
  const element = document.createElement('div');
  element.className = 'toast notification';
  const text = document.createElement('p');
  text.className = 'toast-text';
  // The title is the filter host's text: isolated, so a bidi control in it cannot reorder ours.
  const title = document.createElement('bdi');
  title.textContent = vote.title || vote.filter;
  text.append(title, `: ${WORDS[vote.direction] ?? vote.direction}`);
  const state = document.createElement('p');
  state.className = 'toast-state';
  const actions = document.createElement('div');
  actions.className = 'toast-actions';
  const toggle = document.createElement('label');
  toggle.className = 'checkbox';
  const box = document.createElement('input');
  box.type = 'checkbox';
  box.dataset.batch = '';
  box.checked = batchMode();
  box.addEventListener('change', () => setBatchMode(box.checked));
  toggle.append(box, ' Batch');
  actions.append(toggle);
  // The page voted on, on its own line above the vote: crawled text, so isolated like the title.
  if (vote.pageTitle) {
    const page = document.createElement('p');
    page.className = 'toast-page';
    const name = document.createElement('bdi');
    name.textContent = vote.pageTitle;
    page.append(name);
    element.append(page);
  }
  element.append(text);
  // What the tag does, as the page's form says it (`data-effect`); only for a "belongs".
  if (vote.effect && vote.direction === 'belongs') {
    const effect = document.createElement('p');
    effect.className = 'toast-effect';
    effect.textContent = vote.effect;
    element.append(effect);
  }
  element.append(state, actions);
  toasts.prepend(element);
  trimToasts();

  const remove = () => {
    element.remove();
    trimToasts();
  };
  const setActions = (...buttons) => actions.replaceChildren(toggle, ...buttons);
  const cancel = button('Cancel', async () => {
    if (await undo(vote)) {
      state.textContent = 'Cancelled.';
      setActions();
      setTimeout(remove, 3000);
    } else {
      state.textContent = 'Could not cancel. Reload the page and try again.';
    }
  });
  const anonymous = vote.signed ? '' : ' anonymously';
  return {
    element,
    queued() {
      state.textContent = 'In your queue: Send submits it.';
      // Without its result on this page there is no form to cancel with; Send submits it.
      setActions(...(vote.url ? [cancel] : []));
    },
    waiting() {
      state.textContent = `Waits for your consent to ${vote.maintainerShown || vote.maintainer}.`;
      const reopen = button('Consent', async () => {
        if (await consent(vote.maintainer)) {
          this.sent();
        }
      });
      setActions(reopen, cancel);
    },
    held(seconds) {
      const ends = Date.now() + seconds * 1000;
      setActions(cancel);
      const tick = () => {
        if (!element.isConnected || cancel.isConnected === false) {
          return;
        }
        const left = Math.ceil((ends - Date.now()) / 1000);
        if (left > 0) {
          state.textContent = `Sending${anonymous} in ${left} s.`;
          setTimeout(tick, 1000);
        } else {
          this.sent();
        }
      };
      tick();
      setTimeout(remove, TOAST_MS);
    },
    sent() {
      state.textContent = sentText(vote);
      // A counter-vote replaces a signed vote at the maintainer; an anonymous one would only be
      // a second report (D0079).
      setActions(...(vote.signed ? [button('Counter-vote', () => counterVote(vote, this))] : []));
      setTimeout(remove, TOAST_MS);
    },
    say(message) {
      state.textContent = message;
    },
    // The engine refused the vote; nothing was queued or sent.
    refused(message, ...links) {
      state.textContent = message;
      setActions(...links);
      setTimeout(remove, TOAST_MS);
    },
  };
}

// What a sent vote is: the same words as `outcome_text` in `src/tagging.rs`.
// `vote.probation` is the node's configured probation in days, unknown when null.
function sentText(vote) {
  if (!vote.signed) {
    return 'Sent as an anonymous report. Register with an invite to vote.';
  }
  const days = vote.probation == null ? null : Number(vote.probation);
  if (days === 0) {
    return 'Your vote was signed and sent. It counts as a vote now.';
  }
  if (days > 0) {
    return `Your vote was signed and sent. It counts as a report for the first ${days} day${days === 1 ? '' : 's'}, then as a vote.`;
  }
  return 'Your vote was signed and sent.';
}

// The toast's words for an engine refusal (`X-Engine-Refusal`): for a signed vote a 403 means
// this browser's certificate is no longer active (expired, replaced or revoked).
async function refusal(response, signed, shown) {
  const reason = (await response.text()).trim();
  if (response.status === 403 && signed) {
    shown.refused('Your certificate is no longer valid, so nothing was sent. Make a new one on the account page.',
      link('Account', '/account'));
  } else {
    shown.refused(`Not taken: ${reason || `the engine answered ${response.status}`}`);
  }
}

// At most five toasts show; the rest are counted.
function trimToasts() {
  const all = [...toasts.children];
  all.forEach((toast, index) => { toast.hidden = index >= SHOWN; });
  const hidden = all.length - Math.min(all.length, SHOWN);
  overflow.textContent = hidden > 0 ? `and ${hidden} more` : '';
  showSendBar();
}

function showSendBar() {
  sendBar.hidden = !batchMode() || toasts.children.length === 0;
}

function button(text, onClick, extra = '') {
  const element = document.createElement('button');
  element.type = 'button';
  element.className = `button is-small ${extra}`.trim();
  element.textContent = text;
  element.addEventListener('click', onClick);
  return element;
}

function link(text, href) {
  const element = document.createElement('a');
  element.className = 'button is-small is-text';
  element.href = href;
  element.textContent = text;
  return element;
}

// The container of the toasts: the Send bar for batch mode, the toasts, and the "and n more" line.
function buildToastStack() {
  const container = document.createElement('div');
  container.className = 'toast-stack';
  container.setAttribute('aria-live', 'polite');
  const bar = document.createElement('div');
  bar.className = 'toast-send';
  bar.hidden = true;
  const send = document.createElement('button');
  send.type = 'button';
  send.className = 'button is-primary is-small';
  send.textContent = 'Send';
  bar.append(send);
  const list = document.createElement('div');
  list.className = 'toast-list';
  const more = document.createElement('p');
  more.className = 'toast-more';
  container.append(bar, list, more);
  return { stack: container, sendBar: bar, sendButton: send, toasts: list, overflow: more };
}

// ---- Consent dialog (D0079): the server's consent content, what is shown is what is sent ----

async function consent(maintainer) {
  const url = new URL('/tags/consent', window.location.origin);
  url.searchParams.set('maintainer', maintainer);
  const response = await fetch(url);
  if (!response.ok) {
    return false;
  }
  const dialog = document.createElement('dialog');
  dialog.className = 'consent-dialog box';
  const fragment = document.createElement('template');
  fragment.innerHTML = await response.text();
  dialog.append(fragment.content);
  document.body.append(dialog);
  const form = dialog.querySelector('form');
  // This script sends it, not `tagger.js`'s page handler.
  form.removeAttribute('data-sign');
  const note = dialog.querySelector('[data-signed]');
  if (note) {
    await showConsent(note).catch(() => {});
  }
  return new Promise((resolve) => {
    const close = (outcome) => {
      dialog.close();
      dialog.remove();
      resolve(outcome);
    };
    dialog.addEventListener('cancel', () => close(false));
    dialog.querySelector('[data-cancel]')?.addEventListener('click', (event) => {
      event.preventDefault();
      close(false);
    });
    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      form.querySelectorAll('button').forEach((element) => { element.disabled = true; });
      try {
        await signForm(form);
        const sent = await fetch(form.getAttribute('action'), {
          method: 'POST', body: new URLSearchParams(new FormData(form)), headers: { Accept: 'text/plain' },
        });
        // The web answers a done submission with 200 and JSON, a refusal with plain text.
        close(sent.ok);
      } catch (error) {
        console.error('tagging: consent submit failed', error);
        close(false);
      }
    });
    dialog.showModal();
  });
}

// ---- Batch mode: the queue persists across pages; Send submits it per maintainer ----

function batchMode() {
  try {
    return window.localStorage.getItem(MODE_KEY) === 'batch';
  } catch {
    return false;
  }
}

function setBatchMode(on) {
  try {
    window.localStorage.setItem(MODE_KEY, on ? 'batch' : 'now');
  } catch {
    // Storage blocked: the mode lasts for this page only.
  }
  for (const box of document.querySelectorAll('.toast input[data-batch]')) {
    box.checked = on;
  }
  showSendBar();
}

async function queue() {
  const response = await fetch('/tags/queue');
  return response.ok ? response.json() : [];
}

async function showQueue() {
  const groups = await queue();
  // Cleared after the wait: of two overlapping calls the later one redraws alone.
  toasts.replaceChildren();
  for (const group of groups) {
    for (const tag of group.tags.filter((queued) => queued.send_at == null)) {
      const result = resultFor(tag.id);
      const form = result?.querySelector(`form[action="/tag"] input[name="filter"][value="${CSS.escape(tag.filter)}"]`)?.form;
      toast({
        title: tag.filter, maintainer: group.maintainer, maintainerShown: group.maintainer_shown,
        pageTitle: form?.dataset.pageTitle || tag.id,
        filter: tag.filter, hostFilter: tag.host_filter,
        direction: tag.direction, id: tag.id, url: form?.elements.url.value, back: form?.elements.back.value, token: form?.elements.csrf.value,
        signed: tag.signed,
      }).queued();
    }
  }
  trimToasts();
}

async function sendQueue() {
  sendButton.disabled = true;
  const refusals = [];
  const rejections = [];
  try {
    for (const group of await queue()) {
      if (group.tags.length === 0) {
        continue;
      }
      if (!group.consented) {
        await consent(group.maintainer);
        continue;
      }
      const form = document.createElement('form');
      form.action = '/tags/submit';
      form.innerHTML = '<input name="certificate"><input name="signed">';
      form.dataset.issuerKey = issuerKey ?? '';
      // The unsigned tags of the group, listed for `signForm` as the consent content lists them.
      const holder = document.createElement('div');
      for (const tag of group.tags.filter((queued) => !queued.signed)) {
        const item = document.createElement('li');
        Object.assign(item.dataset, {
          id: tag.id, filter: tag.filter, hostFilter: tag.host_filter ?? tag.filter, direction: tag.direction,
        });
        holder.append(item);
      }
      holder.append(form);
      await signForm(form);
      const body = new URLSearchParams({
        csrf: submitToken, maintainer: group.maintainer,
        certificate: form.elements.certificate.value, signed: form.elements.signed.value,
      });
      // `Accept: text/plain` makes the web answer an engine refusal as marked plain text.
      const response = await fetch('/tags/submit', { method: 'POST', body, headers: { Accept: 'text/plain' } });
      // The web answers 200 with `{accepted, rejected}` once the maintainer answered; anything else
      // is a refusal. Both are shown once the queue is redrawn.
      if (!response.ok) {
        refusals.push({ group, response });
      } else {
        const { rejected } = await response.json();
        if (rejected > 0) {
          rejections.push({ group, rejected });
        }
      }
    }
  } finally {
    sendButton.disabled = false;
    await showQueue().catch(() => {});
    for (const { group, rejected } of rejections) {
      toast({ title: group.maintainer_shown || group.maintainer, direction: 'queued tags' }).refused(
        `The maintainer rejected ${rejected} of ${group.tags.length}, for example for a replaced certificate. ` +
        'Those are not queued any more.', link('Account', '/account'));
    }
    for (const { group, response } of refusals) {
      const shown = toast({ title: group.maintainer_shown || group.maintainer, direction: 'queued tags' });
      if (response.headers.has('X-Engine-Refusal')) {
        await refusal(response, group.tags.some((tag) => tag.signed), shown);
      } else if (response.status === 429) {
        shown.refused((await response.text()).trim());
      } else {
        shown.refused(`Not sent: the node answered ${response.status}. The tags stay queued.`);
      }
    }
  }
}

// ---- Tag menus: closed on Escape and on a click outside ----

function closeMenusOnEscape(event) {
  if (event.key !== 'Escape') {
    return;
  }
  for (const menu of document.querySelectorAll(OPEN_MENUS)) {
    const focused = menu.contains(document.activeElement);
    menu.open = false;
    if (focused) {
      menu.querySelector('summary').focus();
    }
  }
}

function closeMenusOnClick(event) {
  for (const menu of document.querySelectorAll(OPEN_MENUS)) {
    if (!menu.contains(event.target)) {
      menu.open = false;
    }
  }
}

// ---- Wiring ----

document.body.append(stack);
sendButton.addEventListener('click', sendQueue);
if (batchMode()) {
  showQueue().catch(() => {});
}
document.addEventListener('results-swapped', () => {
  if (batchMode()) {
    showQueue().catch(() => {});
  }
});
document.addEventListener('submit', onSubmit);
document.addEventListener('keydown', closeMenusOnEscape);
document.addEventListener('click', closeMenusOnClick);
