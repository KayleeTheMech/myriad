// Local results first: a search from the form asks for the local results alone, and the full page,
// with the peers' and plugins' results, is fetched and swapped in. A visitor who has used the
// results meanwhile gets a button instead. Without this script one page waits for the peers.

const TIMEOUT_MS = 20_000;

const form = document.querySelector('form[action="/search"]');
const marker = Object.assign(document.createElement('input'), { type: 'hidden', name: 'first', value: 'local' });

form?.addEventListener('submit', () => form.append(marker));
// A page restored by the back button keeps the marker.
window.addEventListener('pageshow', () => marker.remove());

// Copied links and reloads are plain searches.
const url = new URL(location.href);
if (url.searchParams.has('first')) {
  url.searchParams.delete('first');
  history.replaceState(history.state, '', url);
}

const waiting = document.querySelector('[data-search-waiting]');
if (waiting) {
  follow();
}

async function follow() {
  let results = document.querySelector('[data-search-results]');
  let used = false;
  // A tag or allowlist form sent since the full page was asked for, which that page cannot show.
  let sent = false;
  const markUsed = () => { used = true; };
  window.addEventListener('scroll', markUsed, { passive: true });
  for (const name of ['pointerdown', 'keydown', 'input', 'focusin']) {
    results.addEventListener(name, markUsed);
  }
  document.addEventListener('submit', (event) => { sent ||= results.contains(event.target); }, true);

  const fetchFull = async () => {
    const full = new URL(url);
    full.searchParams.set('first', 'peers');
    const response = await fetch(full, { signal: AbortSignal.timeout(TIMEOUT_MS) });
    if (!response.ok) {
      throw new Error(`the full search answered ${response.status}`);
    }
    const page = new DOMParser().parseFromString(await response.text(), 'text/html');
    return document.adoptNode(page.querySelector('[data-search-results]'));
  };

  const swap = (full) => {
    results.replaceWith(full);
    results = full;
    waiting.remove();
    // For static/js/tagging.js, whose queued votes point at the results.
    document.dispatchEvent(new Event('results-swapped'));
  };

  const failed = () => {
    const retry = Object.assign(document.createElement('a'), { href: url.href, textContent: 'Try again' });
    waiting.replaceChildren('Peers and plugins could not be asked. ', retry);
  };

  try {
    let full = await fetchFull();
    const selection = window.getSelection();
    const selected = !selection.isCollapsed && results.contains(selection.anchorNode);
    if (!used && !selected && window.scrollY === 0) {
      swap(full);
      return;
    }
    const button = Object.assign(document.createElement('button'), {
      type: 'button', className: 'button is-small', textContent: 'Show results from peers',
    });
    button.addEventListener('click', async () => {
      button.disabled = true;
      try {
        if (sent) {
          full = await fetchFull();
        }
        swap(full);
        results.querySelector('.result a')?.focus();
      } catch (error) {
        console.error('search: the full page could not be fetched', error);
        failed();
      }
    });
    waiting.replaceChildren(button);
  } catch (error) {
    console.error('search: the full page could not be fetched', error);
    failed();
  }
}
