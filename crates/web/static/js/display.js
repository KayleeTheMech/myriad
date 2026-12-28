// The display page's live view (D0088, D0018's live-view case): every 5 s it asks
// /display/data and rebuilds each [data-block] list with the markup templates/display/display.html
// renders. Text goes in through textContent only, so a page title cannot inject markup.
// Without this script the page reloads itself every 30 s.

const SVG_NS = 'http://www.w3.org/2000/svg';
const POLL_MS = 5000;
// The page reloads itself after this long (after an answer, so a down web never leaves an error page):
// a kiosk runs for days and rebuilding the lists every poll makes the browser's memory creep up.
const RELOAD_MS = 6 * 60 * 60 * 1000;

let last = null;

async function poll() {
  try {
    const response = await fetch('/display/data', { cache: 'no-store' });
    if (response.ok) {
      const text = await response.text();
      // An unchanged answer leaves the DOM alone.
      if (text !== last) {
        show(JSON.parse(text));
        last = text;
      }
      if (performance.now() > RELOAD_MS) {
        location.reload();
      }
    }
  } catch (error) {
    // The web itself is down or restarting: keep the last figures and try again. A fault in
    // `show` lands here too, so it is logged.
    console.error('display: update failed', error);
  }
  setTimeout(poll, POLL_MS);
}

function show(data) {
  fill('stats', (data.stats ?? []).map((tile) => figure(tile.value, tile.label, tile.icon)));

  const crawl = data.crawl;
  const state = document.querySelector('[data-field="state"]');
  if (state) {
    state.textContent = crawl ? crawl.state : '';
  }
  const figures = [];
  if (crawl) {
    figures.push(
      figure(crawl.hosts, crawl.hosts_label),
      figure(crawl.fetched, 'pages fetched'),
      figure(crawl.ingested, 'pages added by this crawl'),
      figure(crawl.queued, 'queued'),
    );
  }
  fill('crawl', figures);

  fill('recent', data.recent.map((page) => {
    const item = document.createElement('li');
    // No title unless the node is set to show them (MYRIAD_DISPLAY_TITLES).
    if (page.title != null) {
      item.append(span('recent-title', page.title), span('sep', '·'));
    }
    item.append(span('url', page.host));
    return item;
  }));

  // Without addresses (no login, PQ14) only the counts come; a lone node has no peers box.
  if (data.peers == null && data.peer_summary != null) {
    const summary = document.createElement('li');
    summary.className = 'peer-summary';
    summary.textContent = data.peer_summary;
    fill('peers', [summary]);
    return;
  }
  fill('peers', (data.peers ?? []).map((peer) => {
    const item = document.createElement('li');
    const shield = peer.trust === 'high' ? 'shield-check' : 'shield-alert';
    item.append(
      icon(shield, `trust-${peer.trust}`), ' ',
      span('url', peer.url), ' ',
      span('trust', `${peer.trust} trust`), ': ',
      span('outcome', peer.state),
    );
    return item;
  }));
}

function fill(name, items) {
  document.querySelector(`[data-block="${name}"]`)?.replaceChildren(...items);
}

// One figure: <li><strong>value</strong> <span class="tile-label">[icon] label</span></li>.
function figure(value, label, iconName) {
  const item = document.createElement('li');
  const strong = document.createElement('strong');
  strong.textContent = value;
  const caption = span('tile-label', '');
  if (iconName) {
    caption.append(icon(iconName), ` ${label}`);
  } else {
    caption.textContent = label;
  }
  item.append(strong, ' ', caption);
  return item;
}

function icon(name, extraClass) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', extraClass ? `lucide ${extraClass}` : 'lucide');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS(SVG_NS, 'use');
  use.setAttribute('href', `/static/lucide.svg#${name}`);
  svg.append(use);
  return svg;
}

function span(className, text) {
  const element = document.createElement('span');
  element.className = className;
  element.textContent = text;
  return element;
}

setTimeout(poll, POLL_MS);
