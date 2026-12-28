The stand material and the Raspberry Pi profile this note cites are not part of this repository.

DRAFT for the maintainer. Proposal only, no code written. Read on 2026-10-30 from the repository; nothing was run.

# The stand's display and the visitor's path

Sources: `crates/web/src/display.rs`, `templates/display/display.html`, `static/js/display.js`, `static/js/tagger.js`,
`templates/account/account.html`, `templates/about.html`, `docs/stand/*`, `docs/raspberry-pi.md`, D0097, PQ25.

## 1. What a passer-by understands in 10 seconds today

The screenshot (test data, headless 1920x1080) shows:

- Title "Collective of Myriads" and a "live" tag.
- Big numbers: "5 pages indexed", "0 filters".
- A crawl box: "1 host, 5 pages fetched, 5 pages added by this crawl, 0 queued".
- A list "Just indexed": page titles and hosts.

What a stranger concludes: something is counting web pages. That is all.

What is missing:

- **No sentence says what it is.** "Myriads", "filters", "peers", "queued" are insider words.
- **No call to action.** The "Try it on your phone" panel (QR, address, invite line) exists in the template, but it
  is absent from the screenshot. It renders only when `MYRIAD_PUBLIC_URL` or `MYRIAD_WEB_HOSTS` is set. The congress
  TLS overlay sets it; a plain-LAN setup relies on `MYRIAD_WEB_HOSTS`. Not verified for the congress commands.
- **No reason to care.** Numbers go up slowly. Nothing reacts to a person.
- **Type size.** Stat numbers are 3 rem, but "Just indexed" and the peers are 1.125 rem. Unreadable at 3 m.
- **Half the 1080p screen is empty** in the screenshot. Space is available for bigger type.
- **Page titles come from the crawled network.** Anyone on the congress network can host a page titled anything.
  It then appears on a public monitor. Only bidi controls are handled (`.recent-title`). This is a risk today.
- **The invite line** defaults to "Ask at the stand for an invite to vote." A visitor at an unattended stand has
  nobody to ask. Flyer and cards must carry this.

## 2. The path from "sees the screen" to "has voted"

| # | Step | Friction today |
|---|------|----------------|
| 1 | Looks at the monitor | No explanation (section 1). |
| 2 | Opens the node on the phone | QR exists if configured. Else typing an address like `http://151.217.3.4:8080/`. With `TLS_NAME`, a name. Phones on the congress network are assumed to reach the node (no firewall, from memory notes; not verified). |
| 3 | Searches | Works without JavaScript. Few results possible: the index covers the congress network only. |
| 4 | Wants to tag | The result's "Tag" menu works for anyone. Without an account the tag is local and becomes an anonymous report. Nothing says that voting needs an invite. |
| 5 | Gets an invite code | Printed card. `invite-card.md` says "ask at the stand" in the flyer. An unattended stand needs cards visible and takeable. Codes are single use, 50 planned. |
| 6 | Registers | Account page, "Register" box. Needs JavaScript and WebCrypto Ed25519 in IndexedDB: the key is made in the browser. Without JavaScript the page shows only a notice. Older phones and some privacy modes may fail (not tested). User name, code (hyphens and case ignored), password twice. Typing a 16-character code on a phone is error-prone. |
| 7 | Tags a result | Tag menu, then "Tags" (pending), then Submit, and on first use a consent page. Three screens for one vote. |
| 8 | Sees the effect | Tags change the voter's own results at once. For everyone else: nothing. |

Probation (PQ25): `MYRIAD_TAG_PROBATION_DAYS` is 7 and the congress is about 4 days. A registered voter's vote
counts only as a report, so no verdict forms, unless `PROBATION_DAYS` is lowered at setup. Without an answer to PQ25
the whole path ends in a vote that visibly does nothing.

What the display shows of the vote: nothing. The flyer says so ("Your tag is not shown there"). The stats strip has
"eligible voters" (an estimate, hidden at 0). No vote count, no verdict, no reaction.

## 3. Proposals

Each is small and buildable on its own. Hours are rough estimates, including a headless-Chromium screenshot check.
All keep CLAUDE.md's frontend rules: no dependency, no CDN, no build step, same-origin scripts, existing CSP.

### P-A. "What is this" line and three steps

- **Visitor sees:** under the title, one big sentence: "A search engine run by many small computers, not one
  company." Next to the QR panel: "1 Scan. 2 Search. 3 Label spam: ask for an invite card." No jargon.
- **Changes:** `templates/display/display.html` (static text), `static/css/style.css` (display block),
  `docs/stand/stand-sign.md` (same words). No script.
- **Cost:** 1.5 h.
- **Risks:** none for privacy or abuse. Wording is content, not code.
- **Decision:** yes, the exact words (and English only, or English plus German; German is a second text to keep).
- **Status:** built (run 2026-10-30, lane S2), words are a draft. **Needs the maintainer:** the wording and the language.
  Both texts are static in `templates/display/display.html` (the `display-about` line beside the title, the
  `display-steps` list under the QR panel); edit them there. Line: "An experiment: a search engine run by many small
  computers, not by one company." Steps: "1. Scan the code with your phone. 2. Search for anything. 3. Want to vote
  on pages? Get an invite card." English only; a German line is not built. `docs/stand/stand-sign.md` not changed (not
  this lane's file).
### P-B. Legibility for 3 m, and the QR panel always on

**Built (2026-10-30, lane S2).**

- **Visitor sees:** the QR panel first, larger (about 18 rem, white quiet zone, high contrast), the address in
  large type. "Just indexed" at about 1.75 rem, fewer rows, using the empty lower half. Crawl figures reduced to
  four.
- **Changes:** `style.css` (display block), `display.html` (panel order), `docs/stand/runbook.md` (check that
  `MYRIAD_PUBLIC_URL` is set; a runbook line that the panel is visible). Optionally a build-time check in
  `make config-check` that a congress role renders the panel.
- **Cost:** 2.5 h.
- **Risks:** the QR encoder covers versions 1 to 9 (180 bytes) only. Fine for a URL. A QR on a dark theme: the SVG
  must keep a light background and a 4-module quiet zone, else some phones fail. Test with a real phone scan: not
  possible in this lane.
- **Decision:** no.

### P-C. Monitor-safe "Just indexed"

**Built (2026-10-30, lane S2)** as option 1, hosts only, behind `MYRIAD_DISPLAY_TITLES` (`hosts` default, `titles` = today's behaviour). Option 2 not built. The maintainer still decides.

- **Visitor sees:** the same list, but titles cannot show abuse. Option 1: hosts only. Option 2: titles cut to
  60 characters and dropped if the host or page carries a label the node itself treats as blocked.
- **Changes:** `display.rs` (`Recent` built from `recent_rows`), `display.js` and the template stay the same shape.
- **Cost:** 1.5 h (option 1), 3 h (option 2).
- **Risks:** the screen is the one place a stand's visitors, and press, see unfiltered text from a network nobody
  vets. Option 1 removes it. The loss: titles are the readable part. Hosts like `fridge.example` are less vivid.
- **Decision:** yes. Choose option 1, option 2 or keep today's behaviour.

### P-D. Honest result message after tagging

- **Visitor sees:** after Submit, one clear line instead of "Submitted: 1 accepted, 0 rejected": "Your vote was
  signed and sent. It counts as a report for the first N days, then as a vote." With probation 0: "It counts now."
  For an anonymous tag: "Sent as an anonymous report. Register with an invite to vote."
- **Changes:** `crates/web/src/pending.rs` and `templates/tags/tags.html` (the outcome text), the filters
  probation value read where the web already reads filter info (`filter_info.rs`) or passed by config. Cheapest:
  `MYRIAD_DISPLAY_PROBATION_DAYS` in the web config, set by the congress overlay beside `PROBATION_DAYS`.
- **Cost:** 2 h (config route) to 4 h (read it from the filters service).
- **Risks:** a second place that must match `PROBATION_DAYS`; with the config route it can drift. No privacy cost.
- **Decision:** none for the text. It depends on PQ25: with option (a), the message is mostly "your vote does not
  count yet", which is true and deflating. PQ25 is the real decision here.
- **Status:** built (run 2026-10-30, lane S3), PQ25 undecided. The web setting is `MYRIAD_TAG_PROBATION_DAYS`
  (`tag_probation_days`, the filters variable's name), set to 7 in both congress web.toml files; unset, the message
  omits the day count. Shown on the pending page after Submit (`outcome_text` in `crates/web/src/pending.rs`) and in
  the script's toast (`sentText` in `static/js/tagging.js`, value from the `X-Tag-Probation-Days` header). The web
  value must be kept equal to the filters service's by hand; compose does not pass it to `web-1` yet.

### P-E. Invite card with a QR that prefills the code

- **Visitor sees:** the printed card has a QR code. Scanning opens `/account#invite=XXXX-XXXX-XXXX-XXXX` with the
  code already typed into the register box. They pick a name and a password. Done. No 16-character typing.
- **Changes:**
  - `static/js/tagger.js`: read the URL fragment on the account page, fill the code field, then clear the fragment
    with `history.replaceState`. A few lines.
  - The QR needs to be made when invites are printed. `qr.rs` is in `crates/web`; the engine's `invite` command is
    another crate, so the encoder moves to `common` (CLAUDE.md allows it: a second crate needs it).
    `engine invite --count N` writes one line per slip; extend to also write an SVG per slip, or the slip line gets
    the full URL and a script is not needed if the stand prints from a page. Simplest: `make invites` writes
    `target/invites.html`, a printable sheet with the QR per code. `docs/stand/invite-card.md` updated.
- **Cost:** 5 to 6 h.
- **Risks:**
  - The fragment is never sent to the server, but lands in browser history until replaced. The code is single use
    and short-lived by design. A photo of a card is a stolen code, as it already is.
  - The register box still needs JavaScript with WebCrypto. A phone without it fails after scanning. A noscript
    note ("Needs a current browser") on the account page helps.
  - Abuse: none new. A code still equals one issuer.
- **Decision:** yes, to move `qr.rs` into `common`, and to print on a sheet instead of per-slip files.
- **Built (2026-10-30, lane S2).** `qr.rs` is now `common::qr`; `tagger.js` fills `#register-code` from `#invite=` and
  clears the fragment; the account page has a noscript note; `engine invite-sheet <url>` (codes on stdin) renders the
  sheet and `make invites` writes `target/invites.html`. Not phone-tested, not printed.

### P-F. Anonymous vote counter on the display

- **Visitor sees:** a tile "12 votes cast at this stand", and the tile pulses for one second when the number rises.
  The voter sees their own phone say "sent", then sees the number tick up. That is the "your vote counted" moment
  on the big screen.
- **Changes:**
  - filters service: a public count of accepted tags (signed and anonymous kept separate). New counter in the store
    and a field on its public status.
  - `common/src/stats.rs` (`NodeStats` gains `votes`), engine `GET /stats` reads it, `web/src/stats.rs` adds the
    tile, `display.js` adds the pulse (a CSS class for one second).
- **Cost:** 6 to 8 h across three crates.
- **Risks:**
  - **Privacy:** it must show a total, never a name, a time per vote, a page or a direction. One visitor next to
    the screen can still see their own vote cause the change. Round the update to the display's 2 s cache; do not
    add per-vote timestamps.
  - **Abuse:** a visible counter invites ballot stuffing for the number's own sake. Count signed votes by issuers
    only, one per issuer and page (the filters service already bounds this by issuer). Do not count anonymous
    reports in the headline number, or show them separately.
  - A counter stuck at 0 on a dead stand reads as a failure. Hide it at 0 (the strip already hides zeros).
  - It counts votes that do nothing yet if PQ25 stays at 7. The label must say "votes cast", not "verdicts".
- **Decision:** yes. What the counter counts (signed only, or also reports), and PQ25.

## 4. Recommended order

1. **P-A and P-B together (4 h).** They fix the 10-second problem. No decision except the words.
2. **P-C (1.5 h).** Cheap, removes a risk on a public screen. Needs the option choice.
3. **P-D (2 h).** After PQ25 is answered, so the text is right.
4. **P-E (5 to 6 h).** The biggest friction cut in the path: typing the code. Only worth it if the cards are
   printed at the stand and not handed out by a person.
5. **P-F (6 to 8 h).** The payoff moment. Last, because it touches three crates and depends on PQ25. If time runs
   short at the end, skip it. The first four already make the stand usable.

Total, all six: about 18 to 22 h. Without P-F: about 12 to 14 h.

## 5. What would NOT be built

- **A "recent verdicts" panel.** A verdict needs two issuers past probation. At a four-day stand it will mostly be
  empty. It would also put a judgement about a named page on a public screen, decided by whoever holds a card.
  Abuse and defamation risk, little to show.
- **A federation animation with queries flowing between nodes.** The congress setup has two nodes. Real traffic is
  a handful of queries. An animation would show activity that is not there, or need a query feed that exposes what
  people search. A decorative one lies. Cost 8 h or more.
- **A live feed of anything visitors typed or submitted** (searches, user names, tag text). A screen anyone can
  write to is an abuse channel; never show who did what.
- **A guestbook, a poll, or any write path from the screen.** The display stays read-only, as D0097 decided.
- **A JavaScript QR library or a CDN font for the screen.** `qr.rs` already exists, server-side, no dependency.
- **A second language switch on the display.** One text per language doubles upkeep. Decide in P-A first.

## 6. Decisions needed from the maintainer

- P-A: the words (and the languages).
- P-C: hosts only, filtered titles, or today's behaviour.
- P-D and P-F: PQ25 (probation at the stand).
- P-E: move `qr.rs` to `common`; printable sheet.
- P-F: what the counter counts.

Not verified: how the QR panel renders with the congress commands, a phone scan of the QR, WebCrypto on common
phones, whether the congress network lets phones reach the Pi.
