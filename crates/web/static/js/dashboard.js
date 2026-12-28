// Progressive enhancement of the maintainer dashboard, which reloads itself every 10 s: what
// the maintainer opened stays open across the reload. Without this script every host row shows
// and the events toggle starts closed.

const store = window.localStorage;
const EVENTS_KEY = 'myriad-dashboard-events';
const HOSTS_KEY = 'myriad-dashboard-hosts';
// Host rows come in pages of ten; the button under the table shows the next ten.
const STEP = 10;

function keepEventsToggle() {
  const events = document.querySelector('details.events');
  if (!events) {
    return;
  }
  events.open = store.getItem(EVENTS_KEY) === 'open';
  events.addEventListener('toggle', () => {
    store.setItem(EVENTS_KEY, events.open ? 'open' : 'closed');
  });
}

function pageHostRows() {
  const rows = [...document.querySelectorAll('.crawl-table tbody tr[data-row]')];
  const more = document.querySelector('.more-hosts-button');
  if (rows.length <= STEP || !more) {
    return;
  }
  const show = (count) => {
    for (const row of rows) {
      row.hidden = Number(row.dataset.row) >= count;
    }
    const hidden = rows.length - Math.min(count, rows.length);
    more.hidden = hidden === 0;
    more.querySelector('.more-count').textContent = `${Math.min(STEP, hidden)} more of ${rows.length}`;
    store.setItem(HOSTS_KEY, String(count));
  };
  let shown = Number(store.getItem(HOSTS_KEY)) || STEP;
  show(shown);
  more.addEventListener('click', () => {
    shown += STEP;
    show(shown);
  });
}

keepEventsToggle();
pageHostRows();
