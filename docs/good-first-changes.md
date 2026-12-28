DRAFT for the maintainer: she decides which of these stay, and whether the guide points newcomers here.

# Good first changes

Four evening-sized changes (2 to 4 hours each) for someone new to the code, easiest first. Each is a gap that exists in
the code (checked again on 2026-10-31, after the rename of "list" to "filter": paths, names and labels below exist
as described), needs no decision about policy, runs without containers, and stays within one or two crates.
Before starting, ask whoever recruited you that nobody else has it in flight, and read "Contributing" in
`ONBOARDING.md`; what is decided is in `docs/decisions.md`, what is open in `docs/policy-questions.md`. Run the
narrow test first, then `make check`.

## 1. Numbers that round up to the next unit: `1000.0K`

- **Why:** the stand's display shows page counts through `compact`, and a count of 999,950 or more reads "1000.0K"
  instead of "1.0M"; `bytes_text`, which the dashboard uses for disk space, has the same rounding error at 1,048,575
  bytes ("1024.0 KiB").
- **Start:** `crates/web/src/format.rs`: `compact` (the `10_000..1_000_000` arm) and `bytes_text` (each `{:.1}`
  arm). The tests at the bottom of that file cover `span`, `ago`, `until`, the dates and `bytes_text`, but `compact`
  has none.
- **Test:** `cargo test -p web format`. Add a test for `compact` at 0, 999, 1,284, 9,999, 10,000, 12,900, 999,949,
  999,950, 999,999, 1,000,000 and 4,200,000, and extend the `bytes_text` one with the same step at each unit edge.
- **Done:** no output reads `1000.0K`, `1024.0 KiB` or `1024.0 MiB`; the new tests fail on the old code; the rest of
  `cargo test -p web` is unchanged.

## 2. A test that `display.js` and the display template agree

- **Why:** the display page is made twice, by the template for the first paint and by `display.js` for every update
  after it, and nothing fails when the two drift apart, so a kiosk left running would show different words after its
  first five seconds.
- **Start:** `crates/web/templates/display/display.html` (the crawl figures' labels "pages fetched", "pages added by
  this crawl" and "queued", and the `data-block` names) and `crates/web/static/js/display.js` (`show`, `figure`). In
  `crates/web/tests/display.rs`, `the_script_is_served_as_javascript` only checks that the script is served.
- **Test:** `cargo test -p web --test display`. The project has no JavaScript engine, so the check reads both
  texts, as the tagger fragment test does: every `data-block` name in the template appears in the script, and every
  label the script passes to `figure` appears in the template.
- **Done:** renaming a label in only one of the two files fails the test with a message naming the label; the
  existing display tests still pass.

## 3. Check the guide on a clean clone, and write down what you found

- **Why:** the newcomer trial of 2026-10-30 could not tell whether
  `make check` is expected to pass on a fresh checkout, and the guide is the first thing a congress visitor reads.
- **Start:** `ONBOARDING.md`, "First hour". Clone the repository into a new directory with `git clone`, follow the
  guide as written, and keep a timed list of every step where you stopped.
- **Test:** `cargo test -p testbed --test operator_docs` after each edit to the guide (it checks the paths, `make`
  targets and `MYRIAD_*` variables the guide names).
- **Done:** a patch to `ONBOARDING.md` that states which targets pass on a clean checkout (`make check` needs no
  containers), corrects every step that was wrong or missing, and gives the time each step took you.

## 4. The kiosk page: say when the figures are stale

- **Why:** when the web service cannot answer, `display.js` keeps the last figures and says nothing (the `catch` in
  `poll` only logs), so the stand's monitor can show hours-old numbers as if live. The page already reloads itself
  after 6 hours (`RELOAD_MS`, only after an answer), so
  that part is done.
- **Start:** `crates/web/static/js/display.js`: `poll` and `show`;
  `crates/web/templates/display/display.html` for a hidden "last update" mark; `crates/web/static/css/style.css`. Do
  change 2 first, so the script and the template stay in step.
- **Test:** `cargo test -p web --test display`. Without a JavaScript engine the test checks the template for the mark;
  the behaviour itself is checked by loading `/display` in a browser with the web service stopped (a manual step, say
  so in the patch).
- **Done:** after three failed polls in a row the page shows a marker and removes it on the next good poll, the page
  without JavaScript is unchanged, the 6-hour reload still works, and the Content-Security-Policy in
  `crates/web/src/assets.rs` needs no change.

## Not in this list

Anything open in `docs/policy-questions.md` (it needs a decision first), the open problems in
`docs/open-problems.md` (weeks, not evenings), and the display page's wording and language (the maintainer's choice).
