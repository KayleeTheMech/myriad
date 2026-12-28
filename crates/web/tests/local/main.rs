//! The web against a fake engine on 127.0.0.1:0 (gate 9 of D0013 and what followed): badges,
//! tag forms, the CSRF check, the consent page, the browser key's account actions (D0076), the
//! allowlist, sessions, filters and subscriptions. The forms are read out of the pages and submitted
//! the way a browser would, with the visitor cookie the tokens are bound to, so the tests hold
//! only while the pages work without JavaScript; what `static/js/tagger.js` sends is replayed by
//! hand.
//!
//! One module per area: `search` (front and results page), `tagging` (tag and allowlist forms),
//! `pending` (the queue, consent and submission), `account`, `sessions`, `filters`, `subscribe`
//! and `pages` (rules every page keeps). `support` holds the fake engine and the test browser.

mod account;
mod filters;
mod pages;
mod pending;
mod search;
mod sessions;
mod subscribe;
mod support;
mod tagging;
