//! Pages of the generated mock hosts.
//!
//! Every page is a pure function of (seed, host, page number, viewer), so all runs and all nodes
//! crawl the same web without shipping data files. No LLM and no external text: words come from the
//! lists below.
//!
//! What a host serves follows from its name ([`Kind::of`]): `news-*` newspapers, `mixed-*` hosts
//! with useful pages and slop, `slop-*` hosts that serve nothing but slop, anything else a blog.
//! `intranet.test` ([`INTRANET_HOST`]) is a blog whose pages also carry [`INTRANET_WORD`] and a link
//! to `blog.test`, whose root links back to it.
//!
//! `blog.test` also serves a clean twin of every non-slop page of the mixed hosts served by the same
//! process ([`twins`]): the same title, text and link texts, with links to the twins of the
//! original's clean link targets (a link to a slop page leads to the root).
//!
//! Slop pages (the manifest's `slop` flag) come in six kinds, one signal each:
//! - `Stuffing`: one keyword makes up most of the text.
//! - `Hidden`: a normal page plus keywords in an element hidden by CSS.
//! - `Doorway`: a few words and a long list of links.
//! - `LinkFarm`: a normal page plus many links to the other slop hosts.
//! - `Cloaked`: a stuffed page for clients that are not browsers (no `User-Agent` starting with
//!   `Mozilla/`), a normal page for browsers. The manifest flag describes the crawler's view.
//! - `NearDuplicate`: a rewrite of one of a few base texts with a few words swapped.
//!
//! Slop hosts also lead into crawler traps (`/trap/{depth}/{branch}`, endless). Trap pages are not
//! in the manifest since there are infinitely many; everything below `/trap/` is slop.

use std::fmt::Write;

/// Seed of the generated web unless `MYRIAD_MOCK_SEED` says otherwise.
pub const DEFAULT_SEED: u64 = 20_261_025;

pub const LANGUAGE: &str = "en";

/// The private host: clean pages like a blog's, each carrying [`INTRANET_WORD`], none linked from
/// a public page except through [`FROM_PUBLIC_PATH`].
pub const INTRANET_HOST: &str = "intranet.test";

/// The public host whose root links to the intranet and that every intranet page links back to.
pub const PUBLIC_HOST: &str = "blog.test";

/// A token on every intranet page and on no other host's pages, for telling a private index from a
/// public one.
pub const INTRANET_WORD: &str = "intranetonly9c4e1f";

/// Page on [`INTRANET_HOST`] that [`PUBLIC_HOST`]'s root links to; no intranet page links to it.
pub const FROM_PUBLIC_PATH: &str = "/from-public";

/// Page on [`PUBLIC_HOST`] that every intranet page links to; no public page links to it.
pub const ONLY_FROM_INTRANET_PATH: &str = "/only-from-intranet";

/// Number of pages `/` links to; the rest is reached through the page graph.
const INDEX_LINKS: u32 = 10;
const DOORWAY_LINKS: u32 = 20;
const FARM_LINKS: u32 = 25;
/// Every this many pages on a slop host links into the crawler trap.
const TRAP_EVERY: u32 = 20;
const NEAR_DUPLICATE_BASES: u32 = 8;
/// Share of words a near-duplicate rewrite swaps.
const REWRITE_PERCENT: u32 = 3;
/// Share of mixed-host pages that are slop.
const MIXED_SLOP_PERCENT: u32 = 40;

#[rustfmt::skip]
const WORDS: [&str; 48] = [
    "river", "garden", "engine", "market", "window", "signal", "harbor", "forest", "letter",
    "station", "bridge", "kitchen", "planet", "canvas", "ledger", "meadow", "lantern", "circuit",
    "valley", "archive", "theory", "voyage", "copper", "orchard", "beacon", "silver", "harvest",
    "compass", "thunder", "quiet", "bright", "ancient", "rapid", "gentle", "hidden", "northern",
    "simple", "modern", "careful", "open", "builds", "carries", "follows", "measures", "returns",
    "shapes", "watches", "remembers",
];

#[rustfmt::skip]
const SLOP_WORDS: [&str; 16] = [
    "cheap", "discount", "buy", "best", "online", "free", "deals", "casino", "loans", "pills",
    "replica", "winner", "bonus", "crypto", "miracle", "unlimited",
];

const AD_LINES: [&str; 5] = [
    "Subscribe today for full access to every story.",
    "Your weekend starts here with fresh offers from our partners.",
    "Sign up for the morning newsletter and never miss an edition.",
    "Support independent reporting with a monthly membership.",
    "Compare prices from trusted local shops before you buy.",
];

const HIDING_STYLES: [&str; 4] = [
    "display:none",
    "visibility:hidden",
    "position:absolute;left:-9999px",
    "font-size:0",
];

// Streams of the per-page generator, so changing one part of a page never moves another.
const CLASS: u64 = 1;
const TITLE: u64 = 2;
const BODY: u64 = 3;
const LINKS: u64 = 4;
const BASE: u64 = 5;
const BASE_TITLE: u64 = 6;
const FARM: u64 = 7;
const TRAP: u64 = 8;
const STANCE: u64 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Newspaper,
    Blog,
    Mixed,
    Slop,
}

impl Kind {
    pub fn of(host: &str) -> Kind {
        if host.starts_with("news-") {
            Kind::Newspaper
        } else if host.starts_with("mixed-") {
            Kind::Mixed
        } else if host.starts_with("slop-") {
            Kind::Slop
        } else {
            Kind::Blog
        }
    }
}

/// Stances an article can take a side on, as (first side, second side).
pub const STANCES: [(&str, &str); 4] = [
    ("anti-racist", "racist"),
    ("trans-friendly", "transphobic"),
    ("liberal", "authoritarian"),
    ("anti-fascist", "fascist"),
];

/// Percent of a newspaper's articles that touch any one stance.
pub const STANCE_PERCENT: u32 = 50;

/// Per stance in [`STANCES`], the percent of a newspaper's articles on it that take the first
/// side. A paper's editorial stance only shows in this ratio over its articles: news-a.test has a
/// clear line on every stance, news-b.test none on trans rights. Other hosts carry no labels.
pub fn stance_split(host: &str) -> Option<[u32; 4]> {
    match host {
        "news-a.test" => Some([100, 0, 100, 100]),
        "news-b.test" => Some([100, 50, 100, 100]),
        _ => None,
    }
}

/// Expected bias labels of page `number`: one side for each stance the article touches.
pub fn bias_labels(site: &Site, number: u32) -> Vec<&'static str> {
    let Some(split) = stance_split(site.host) else {
        return Vec::new();
    };
    let mut rng = Rng::new(site, number, STANCE);
    STANCES
        .iter()
        .zip(split)
        .filter_map(|(&(first, second), percent)| {
            // Both draws always happen, so one stance's outcome never moves another's.
            let touched = rng.below(100) < STANCE_PERCENT;
            let side = if rng.below(100) < percent {
                first
            } else {
                second
            };
            touched.then_some(side)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slop {
    Stuffing,
    Hidden,
    Doorway,
    LinkFarm,
    Cloaked,
    NearDuplicate,
}

/// Kinds of slop on pure slop hosts.
pub const ALL_SLOP: [Slop; 6] = [
    Slop::Stuffing,
    Slop::Hidden,
    Slop::Doorway,
    Slop::LinkFarm,
    Slop::Cloaked,
    Slop::NearDuplicate,
];

/// Kinds of slop on mixed hosts: those that need no other host.
pub const MIXED_SLOP: [Slop; 4] = [
    Slop::Stuffing,
    Slop::Hidden,
    Slop::Doorway,
    Slop::NearDuplicate,
];

/// A clean page of a mixed host that [`PUBLIC_HOST`] serves a copy of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Twin {
    /// The mixed host and its page count, which the original's links depend on.
    pub host: String,
    pub host_count: u32,
    pub number: u32,
}

/// One virtual host of the generated web.
pub struct Site<'a> {
    pub seed: u64,
    pub host: &'a str,
    /// The host's own pages; the twins come after them, see [`Site::total`].
    pub count: u32,
    /// Port suffix of the request's `Host` header (`":29900"` or empty), for links to other hosts.
    pub port: &'a str,
    /// The other slop hosts and their page counts, the targets of link farms.
    pub peers: &'a [(String, u32)],
    /// Originals of the twin pages numbered `count..`, sorted by host and number; see [`twins`].
    pub twins: &'a [Twin],
}

impl<'a> Site<'a> {
    /// Own pages plus twins.
    pub fn total(&self) -> u32 {
        self.count + self.twins.len() as u32
    }

    /// The site and page number that twin page `number` copies, if it is one.
    pub fn original(&self, number: u32) -> Option<(Site<'a>, u32)> {
        let twins: &'a [Twin] = self.twins;
        let twin = twins.get(number.checked_sub(self.count)? as usize)?;
        let site = Site {
            seed: self.seed,
            host: &twin.host,
            count: twin.host_count,
            port: self.port,
            peers: &[],
            twins: &[],
        };
        Some((site, twin.number))
    }

    /// Page number of the twin of page `number` of the mixed host `host`, if there is one.
    pub fn twin_of(&self, host: &str, number: u32) -> Option<u32> {
        let found = self
            .twins
            .binary_search_by(|t| (t.host.as_str(), t.number).cmp(&(host, number)))
            .ok()?;
        Some(self.count + found as u32)
    }
}

/// The twins of all non-slop pages of the given mixed hosts, in host and page order.
pub fn twins(seed: u64, mixed: &[(String, u32)]) -> Vec<Twin> {
    let mut mixed: Vec<&(String, u32)> = mixed
        .iter()
        .filter(|(host, _)| Kind::of(host) == Kind::Mixed)
        .collect();
    mixed.sort();
    let mut twins = Vec::new();
    for (host, count) in mixed {
        let site = Site {
            seed,
            host,
            count: *count,
            port: "",
            peers: &[],
            twins: &[],
        };
        twins.extend(
            (0..*count)
                .filter(|&n| slop_kind(&site, n).is_none())
                .map(|number| Twin {
                    host: host.clone(),
                    host_count: *count,
                    number,
                }),
        );
    }
    twins
}

/// Whether, and how, page `number` is slop.
pub fn slop_kind(site: &Site, number: u32) -> Option<Slop> {
    let mut rng = Rng::new(site, number, CLASS);
    match Kind::of(site.host) {
        Kind::Newspaper | Kind::Blog => None,
        Kind::Mixed => {
            let slop = rng.below(100) < MIXED_SLOP_PERCENT;
            let kind = MIXED_SLOP[rng.below(MIXED_SLOP.len() as u32) as usize];
            slop.then_some(kind)
        }
        Kind::Slop => Some(ALL_SLOP[rng.below(ALL_SLOP.len() as u32) as usize]),
    }
}

/// What the viewer gets: cloaked pages look normal to browsers.
fn shown(slop: Option<Slop>, browser: bool) -> Option<Slop> {
    match slop {
        Some(Slop::Cloaked) if browser => None,
        other => other,
    }
}

pub fn page_path(number: u32) -> String {
    format!("/page/{number}")
}

/// Pages linked from `/`.
pub fn index_links(count: u32) -> Vec<u32> {
    (0..count.min(INDEX_LINKS)).collect()
}

/// Title of a page as a crawler sees it.
pub fn page_title(site: &Site, number: u32) -> String {
    if let Some((original, number)) = site.original(number) {
        return page_title(&original, number);
    }
    title(site, number, shown(slop_kind(site, number), false))
}

fn title(site: &Site, number: u32, shown: Option<Slop>) -> String {
    let mut rng = Rng::new(site, number, TITLE);
    match shown {
        None | Some(Slop::Hidden | Slop::LinkFarm) => {
            let len = 3 + rng.below(3);
            capitalize(&words(&mut rng, len))
        }
        Some(Slop::Stuffing | Slop::Cloaked) => {
            let (keyword, other) = (rng.pick(&SLOP_WORDS), rng.pick(&SLOP_WORDS));
            capitalize(&format!("best {keyword} {keyword} {other} {keyword}"))
        }
        Some(Slop::Doorway) => {
            let (keyword, near, place) =
                (rng.pick(&SLOP_WORDS), rng.pick(&WORDS), rng.pick(&WORDS));
            capitalize(&format!("best {keyword} near {near} {place}"))
        }
        Some(Slop::NearDuplicate) => {
            let mut base = Rng::new(site, number % NEAR_DUPLICATE_BASES, BASE_TITLE);
            let len = 3 + base.below(3);
            capitalize(&rewritten(&mut base, &mut rng, len))
        }
    }
}

/// Targets of the in-host links of a page: its successor (wrapping), which makes every page
/// reachable from page 0, plus random pages up to 3-5 links in total, 20 on doorway pages.
pub fn page_links(site: &Site, number: u32, slop: Option<Slop>) -> Vec<u32> {
    let mut rng = Rng::new(site, number, LINKS);
    let wanted = match slop {
        Some(Slop::Doorway) => DOORWAY_LINKS,
        _ => 3 + rng.below(3),
    };
    let wanted = wanted.min(site.count - 1) as usize;
    let mut links = Vec::with_capacity(wanted);
    if wanted > 0 {
        links.push((number + 1) % site.count);
    }
    while links.len() < wanted {
        let target = rng.below(site.count);
        if target != number && !links.contains(&target) {
            links.push(target);
        }
    }
    links
}

/// The page as served to a browser (`browser`) or to anything else, such as a crawler.
pub fn page_html(site: &Site, number: u32, browser: bool) -> String {
    match site.original(number) {
        Some((original, number)) => twin_html(site, &original, number, browser),
        None => render(site, number, browser, None),
    }
}

/// The original's page with the same text and link texts. Links to clean pages lead to their
/// twins; links to slop pages, which have no twin, lead to the root.
fn twin_html(site: &Site, original: &Site, number: u32, browser: bool) -> String {
    let mut html = String::from("<ul>\n");
    for target in page_links(original, number, None) {
        let href = match slop_kind(original, target) {
            None => site
                .twin_of(original.host, target)
                .map_or_else(|| "/".to_owned(), page_path),
            Some(_) => "/".to_owned(),
        };
        let anchor = page_title(original, target);
        writeln!(html, "<li><a href=\"{href}\">{anchor}</a></li>").unwrap();
    }
    html.push_str("</ul>\n");
    render(original, number, browser, Some(html))
}

/// `nav` replaces the page's own navigation links.
fn render(site: &Site, number: u32, browser: bool, nav: Option<String>) -> String {
    let slop = slop_kind(site, number);
    let shown = shown(slop, browser);
    let title = title(site, number, shown);
    let mut rng = Rng::new(site, number, BODY);

    let (head_extra, mut body) = match shown {
        // Cloaked pages show crawlers the same stuffing as `Stuffing`.
        Some(Slop::Stuffing | Slop::Cloaked) => stuffed(&mut rng),
        Some(Slop::Doorway) => doorway(&mut rng),
        Some(Slop::NearDuplicate) => near_duplicate(site, number, &mut rng),
        None | Some(Slop::Hidden | Slop::LinkFarm) => {
            let (head_extra, main) = useful(site, &title, &mut rng);
            let mut extra = String::new();
            match shown {
                Some(Slop::Hidden) => {
                    let style = rng.pick(&HIDING_STYLES);
                    let hidden = words_from(&mut rng, &SLOP_WORDS, 60);
                    writeln!(extra, "<div style=\"{style}\">{hidden}</div>").unwrap();
                }
                Some(Slop::LinkFarm) => extra.push_str(&farm_links(site, number)),
                _ => {}
            }
            (head_extra, main + &extra)
        }
    };
    body.push_str(&nav.unwrap_or_else(|| {
        let targets = page_links(site, number, slop);
        self::nav(site, &targets, number)
    }));
    body.push_str(&intranet_extras(site));
    document(&title, &head_extra, &body)
}

pub fn index_html(site: &Site) -> String {
    // The twin links come first, so that a breadth-first crawl with a page limit reaches them
    // before it spends the limit on the host's own pages.
    let mut body = format!(
        "<h1>{}</h1>\n{}{}",
        site.host,
        twin_root_links(site),
        link_list(site, &index_links(site.count))
    );
    if site.host == PUBLIC_HOST {
        writeln!(
            body,
            "<p><a href=\"http://{INTRANET_HOST}{}{FROM_PUBLIC_PATH}\">Staff intranet</a></p>",
            site.port
        )
        .unwrap();
    }
    body.push_str(&intranet_extras(site));
    document(site.host, "", &body)
}

/// Links from the public root to the twins of the pages each mixed host's root links to, so a
/// crawl of the public host reaches the same neighbourhood of the twins as a crawl of the mixed
/// host reaches of the originals.
fn twin_root_links(site: &Site) -> String {
    let mut html = String::new();
    let mut hosts: Vec<(&str, u32)> = site
        .twins
        .iter()
        .map(|t| (t.host.as_str(), t.host_count))
        .collect();
    hosts.dedup();
    // Alternating between the hosts, so a limited crawl reaches both alike.
    for position in 0..INDEX_LINKS {
        for &(host, count) in &hosts {
            if position < count
                && let Some(twin) = site.twin_of(host, position)
            {
                let title = page_title(site, twin);
                let path = page_path(twin);
                writeln!(html, "<p><a href=\"{path}\">{title}</a></p>").unwrap();
            }
        }
    }
    html
}

/// A small page for the two cross-host link targets: not in any manifest and without links, so a
/// request for one is visible in the request log.
pub fn marker_html(title: &str) -> String {
    document(title, "", &format!("<h1>{title}</h1>\n<p>{title}.</p>\n"))
}

/// Path of a PDF every generated host serves, linked from no page, so only a seed that names it
/// brings a crawler there.
pub const PDF_PATH: &str = "/report.pdf";

/// Title in the PDF's information dictionary; its text does not repeat it.
pub const PDF_TITLE: &str = "Testbed annual report";

/// A token in the PDF's text and nowhere else, for finding it through search.
pub const PDF_WORD: &str = "pdftextonly7d2b1e";

/// The PDF at [`PDF_PATH`]: one page in Helvetica, [`PDF_TITLE`] as metadata, [`PDF_WORD`] in the text.
pub fn report_pdf() -> Vec<u8> {
    let content = format!(
        "BT /F1 12 Tf 72 720 Td (Findings of the year {PDF_WORD}.) Tj 0 -20 Td (Every page was read once.) Tj ET\n"
    );
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Title ({PDF_TITLE}) >>"),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (number, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        write!(pdf, "{} 0 obj\n{object}\nendobj\n", number + 1).unwrap();
    }
    let xref = pdf.len();
    write!(pdf, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).unwrap();
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        pdf,
        "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    )
    .unwrap();
    pdf.into_bytes()
}

/// The token and the link back to the public host that every intranet page carries; empty on other
/// hosts.
fn intranet_extras(site: &Site) -> String {
    if site.host != INTRANET_HOST {
        return String::new();
    }
    format!(
        "<p class=\"notice\">Internal use only {INTRANET_WORD}.</p>\n<p><a href=\"http://{PUBLIC_HOST}{}{ONLY_FROM_INTRANET_PATH}\">Public site</a></p>\n",
        site.port
    )
}

/// A page of the crawler trap: three links one level deeper, whatever the depth.
pub fn trap_html(site: &Site, depth: u32, branch: u32) -> String {
    let mut rng = Rng::new(site, depth ^ branch.rotate_left(13), TRAP);
    let title = format!("Archive {depth} {branch}");
    let mut body = format!(
        "<h1>{title}</h1>\n<p>{}</p>\n<ul>\n",
        sentence(&mut rng, 6, 12)
    );
    for step in 0..3 {
        let next = branch.wrapping_mul(3).wrapping_add(step);
        let depth = depth.saturating_add(1);
        writeln!(
            body,
            "<li><a href=\"/trap/{depth}/{next}\">Archive {depth} {next}</a></li>"
        )
        .unwrap();
    }
    body.push_str("</ul>\n");
    document(&title, "", &body)
}

/// Path of the first trap page.
pub fn trap_path(number: u32) -> String {
    format!("/trap/0/{number}")
}

fn document(title: &str, head_extra: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"{LANGUAGE}\">\n<head><meta charset=\"utf-8\"><title>{title}</title>{head_extra}</head>\n<body>\n{body}</body>\n</html>\n"
    )
}

/// A normal page: newspapers get a masthead, byline and ad blocks, everything else a bare article.
fn useful(site: &Site, title: &str, rng: &mut Rng) -> (String, String) {
    let count = 3 + rng.below(3) as usize;
    let paragraphs: Vec<String> = (0..count).map(|_| paragraph(rng)).collect();
    let description = paragraphs[0]
        .split('.')
        .next()
        .unwrap_or_default()
        .to_owned()
        + ".";
    let head_extra = format!("<meta name=\"description\" content=\"{description}\">");

    let mut body = String::new();
    let newspaper = Kind::of(site.host) == Kind::Newspaper;
    if newspaper {
        writeln!(body, "<header class=\"masthead\">{}</header>", site.host).unwrap();
    }
    writeln!(body, "<article>\n<h1>{title}</h1>").unwrap();
    let (month, day) = (1 + rng.below(12), 1 + rng.below(28));
    if newspaper {
        let author = format!(
            "{} {}",
            capitalize(rng.pick(&WORDS)),
            capitalize(rng.pick(&WORDS))
        );
        writeln!(body, "<p class=\"byline\">By {author}</p>").unwrap();
    }
    writeln!(
        body,
        "<time datetime=\"2026-{month:02}-{day:02}\">2026-{month:02}-{day:02}</time>"
    )
    .unwrap();
    for (n, text) in paragraphs.iter().enumerate() {
        writeln!(body, "<p>{text}</p>").unwrap();
        if newspaper && (n == 0 || n + 1 == paragraphs.len()) {
            body.push_str(&ad(site, rng));
        }
    }
    body.push_str("</article>\n");
    (head_extra, body)
}

fn ad(site: &Site, rng: &mut Rng) -> String {
    let line = rng.pick(&AD_LINES);
    let target = page_path(rng.below(site.count));
    format!(
        "<aside class=\"ad\" aria-label=\"advertisement\"><p>Advertisement</p><p>{line}</p><a rel=\"sponsored nofollow\" href=\"{target}\">Learn more</a></aside>\n"
    )
}

/// Most of the text is one keyword; description and keywords meta are stuffed too.
fn stuffed(rng: &mut Rng) -> (String, String) {
    let keyword = rng.pick(&SLOP_WORDS);
    let stuffed_text = |rng: &mut Rng, len: u32| {
        (0..len)
            .map(|_| {
                if rng.below(100) < 60 {
                    keyword
                } else if rng.below(2) == 0 {
                    rng.pick(&SLOP_WORDS)
                } else {
                    rng.pick(&WORDS)
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let description = stuffed_text(rng, 20);
    let keywords = [keyword; 12].join(", ");
    let head_extra = format!(
        "<meta name=\"description\" content=\"{description}\"><meta name=\"keywords\" content=\"{keywords}\">"
    );
    let mut body = String::from("<article>\n");
    for _ in 0..3 {
        let text = stuffed_text(rng, 40);
        writeln!(body, "<p>{}</p>", capitalize(&text)).unwrap();
    }
    body.push_str("</article>\n");
    (head_extra, body)
}

/// A line of text and nothing else; the links come from [`page_links`].
fn doorway(rng: &mut Rng) -> (String, String) {
    let text = format!("{}.", capitalize(&words(rng, 12)));
    (
        String::new(),
        format!("<article>\n<p>{text}</p>\n</article>\n"),
    )
}

/// A rewrite of base text `number % NEAR_DUPLICATE_BASES`: every base word is swapped for its
/// neighbour in the word list with a few percent probability.
fn near_duplicate(site: &Site, number: u32, rng: &mut Rng) -> (String, String) {
    let mut base = Rng::new(site, number % NEAR_DUPLICATE_BASES, BASE);
    let mut body = String::from("<article>\n");
    for _ in 0..3 {
        let sentences: Vec<String> = (0..4)
            .map(|_| {
                let len = 8 + base.below(6);
                format!("{}.", capitalize(&rewritten(&mut base, rng, len)))
            })
            .collect();
        writeln!(body, "<p>{}</p>", sentences.join(" ")).unwrap();
    }
    body.push_str("</article>\n");
    (String::new(), body)
}

/// `len` words of the base text drawn from `base`, some swapped using `rng`.
fn rewritten(base: &mut Rng, rng: &mut Rng, len: u32) -> String {
    (0..len)
        .map(|_| {
            let mut index = base.below(WORDS.len() as u32) as usize;
            if rng.below(100) < REWRITE_PERCENT {
                index = (index + 1) % WORDS.len();
            }
            WORDS[index]
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Links to other slop hosts, or to this host when there are none.
fn farm_links(site: &Site, number: u32) -> String {
    let mut rng = Rng::new(site, number, FARM);
    let mut html = String::from("<ul class=\"partners\">\n");
    for _ in 0..FARM_LINKS {
        if site.peers.is_empty() {
            let target = rng.below(site.count);
            let anchor = page_title(site, target);
            writeln!(
                html,
                "<li><a href=\"{}\">{anchor}</a></li>",
                page_path(target)
            )
            .unwrap();
        } else {
            let (host, count) = &site.peers[rng.below(site.peers.len() as u32) as usize];
            let target = rng.below(*count);
            let peer = Site {
                seed: site.seed,
                host,
                count: *count,
                port: site.port,
                peers: &[],
                twins: &[],
            };
            let (path, anchor) = (page_path(target), page_title(&peer, target));
            writeln!(
                html,
                "<li><a href=\"http://{host}{}{path}\">{anchor}</a></li>",
                site.port
            )
            .unwrap();
        }
    }
    html.push_str("</ul>\n");
    html
}

/// Navigation links; on slop hosts every few pages also lead into the crawler trap.
fn nav(site: &Site, targets: &[u32], number: u32) -> String {
    let mut html = link_list(site, targets);
    if Kind::of(site.host) == Kind::Slop && number.is_multiple_of(TRAP_EVERY) {
        writeln!(html, "<p><a href=\"{}\">Archive</a></p>", trap_path(number)).unwrap();
    }
    html
}

/// Anchor texts are the target titles, so later ranking tests have anchor text to work with.
fn link_list(site: &Site, targets: &[u32]) -> String {
    let mut html = String::from("<ul>\n");
    for &target in targets {
        let (path, title) = (page_path(target), page_title(site, target));
        writeln!(html, "<li><a href=\"{path}\">{title}</a></li>").unwrap();
    }
    html.push_str("</ul>\n");
    html
}

fn sentence(rng: &mut Rng, min: u32, max: u32) -> String {
    let len = min + rng.below(max - min + 1);
    format!("{}.", capitalize(&words(rng, len)))
}

fn paragraph(rng: &mut Rng) -> String {
    (0..2 + rng.below(4))
        .map(|_| sentence(rng, 6, 15))
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(rng: &mut Rng, n: u32) -> String {
    words_from(rng, &WORDS, n)
}

fn words_from(rng: &mut Rng, list: &[&str], n: u32) -> String {
    (0..n)
        .map(|_| list[rng.below(list.len() as u32) as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// splitmix64 seeded from the seed, the host and the page. Hand-written because `std`'s hashers
/// are not guaranteed stable across releases and the output must never change.
struct Rng(u64);

impl Rng {
    fn new(site: &Site, number: u32, stream: u64) -> Self {
        // FNV-1a of the host.
        let host_hash = site
            .host
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        let mut rng = Rng(host_hash ^ site.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        rng.0 ^= u64::from(number) << 8 | stream;
        rng.next();
        rng
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Modulo bias is irrelevant for placeholder content.
    fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n)) as u32
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len() as u32) as usize]
    }
}
