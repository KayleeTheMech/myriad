// "Subscribe from your node" on the filters page (D0059): the visitor's
// home node is remembered in this browser, and the form sends the browser to that node's
// /subscribe with the filter's URL and key, so this node never learns the subscription. Without
// this script (or with no home node given) the form opens /subscribe on this node. Also the
// locator's Copy button, which stays hidden without this script.

const HOME_KEY = 'myriad-home-node';

function wireCopyButtons() {
  for (const button of document.querySelectorAll('button[data-copy]')) {
    const source = document.getElementById(button.dataset.copy);
    if (!source) {
      continue;
    }
    button.classList.remove('is-hidden');
    button.addEventListener('click', async () => {
      button.textContent = (await copy(source)) ? 'Copied' : 'Selected: press Ctrl+C';
      setTimeout(() => {
        button.textContent = 'Copy';
      }, 3000);
    });
  }
}

function wireHomeSubscribe() {
  for (const form of document.querySelectorAll('form[data-home-subscribe]')) {
    const field = form.querySelector('[data-home]');
    field.classList.remove('is-hidden');
    field.value = remembered();
    field.addEventListener('input', () => field.setCustomValidity(''));
    form.addEventListener('submit', (event) => {
      const home = homeUrl(field.value);
      if (!home && field.value.trim()) {
        // Text that is no address: say so rather than opening this node's page unasked.
        event.preventDefault();
        field.setCustomValidity('Enter a host and port such as 192.168.1.20:8080, or a full http:// address.');
        field.reportValidity();
        return;
      }
      if (!home || home.origin === window.location.origin) {
        return;
      }
      event.preventDefault();
      remember(home.origin);
      const target = new URL('/subscribe', home);
      target.searchParams.set('filter', form.elements.filter.value);
      target.searchParams.set('key', form.elements.key.value);
      window.location.assign(target);
    });
  }
}

// The locator's Copy button. The clipboard API needs a secure context,
// which a node on plain HTTP is not; there the text is selected and copied the old way, and if
// even that fails it stays selected for Ctrl+C.
async function copy(element) {
  if (window.isSecureContext && navigator.clipboard) {
    try {
      await navigator.clipboard.writeText(element.textContent);
      return true;
    } catch {
      // Refused by the browser: fall through to the selection.
    }
  }
  select(element);
  try {
    return document.execCommand('copy');
  } catch {
    return false;
  }
}

function select(element) {
  const range = document.createRange();
  range.selectNodeContents(element);
  const selection = window.getSelection();
  selection.removeAllRanges();
  selection.addRange(range);
}

// `http://` is assumed when the visitor typed only a host and port.
function homeUrl(text) {
  const trimmed = text.trim();
  if (!trimmed) {
    return null;
  }
  try {
    return new URL(/^https?:\/\//i.test(trimmed) ? trimmed : `http://${trimmed}`);
  } catch {
    return null;
  }
}

function remembered() {
  try {
    return window.localStorage.getItem(HOME_KEY) ?? '';
  } catch {
    return '';
  }
}

function remember(home) {
  try {
    window.localStorage.setItem(HOME_KEY, home);
  } catch {
    // Storage blocked: the field just starts empty next time.
  }
}

wireCopyButtons();
wireHomeSubscribe();
