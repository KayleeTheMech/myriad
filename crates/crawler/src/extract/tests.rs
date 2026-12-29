use std::collections::HashMap;

use proptest::prelude::*;

use super::*;

/// Samples whatlang detects reliably; the crawl tests use them too.
pub(crate) const EN: &str = "The quick brown fox jumps over the lazy dog while the farmer \
    watches from the window of his house and wonders whether the weather will hold until the \
    evening.";
pub(crate) const DE: &str = "Der schnelle braune Fuchs springt über den faulen Hund, während \
    der Bauer aus dem Fenster seines Hauses schaut und sich fragt, ob das Wetter bis zum Abend \
    hält.";
pub(crate) const FR: &str = "Le renard brun rapide saute par-dessus le chien paresseux \
    pendant que le fermier regarde par la fenêtre de sa maison et se demande si le temps \
    tiendra jusqu'au soir.";

fn page(html: &str) -> Page {
    extract(
        html,
        &"https://example.org/dir/page".parse().unwrap(),
        &[],
        512,
    )
    .0
}

/// Elements on the longest path down from the document, `html` counted.
fn depth(document: &Html) -> usize {
    let mut deepest = 0;
    let mut stack = vec![(document.tree.root(), 0)];
    while let Some((node, depth)) = stack.pop() {
        let depth = depth + usize::from(node.value().is_element());
        deepest = deepest.max(depth);
        stack.extend(node.children().map(|child| (child, depth)));
    }
    deepest
}

fn directives(lists: &[&str]) -> Directives {
    let mut d = Directives::default();
    for list in lists {
        d.apply(list);
    }
    d
}

#[test]
fn title_text_and_block_separation() {
    let p = page(
        "<html><head><title> My  Page </title><style>p{}</style></head><body>\
         <h1>Head</h1><p>one</p><p>t<b>w</b>o</p><script>var x;</script>\
         <noscript>enable js</noscript><ul><li>a</li><li>b</li></ul>last<br>line</body></html>",
    );
    assert_eq!(p.title, "My Page");
    assert_eq!(p.text, "Head one two a b last line");
    assert_eq!(p.snippet_text, p.text);
}

#[test]
fn title_falls_back_to_h1_then_empty() {
    assert_eq!(page("<body><h1> Heading </h1></body>").title, "Heading");
    assert_eq!(page("<body><p>x</p></body>").title, "");
}

#[test]
fn svg_and_math_titles_are_not_the_page_title() {
    let icon = "<svg><title>Icon</title></svg><math><title>Formula</title></math>";
    assert_eq!(
        page(&format!("<body>{icon}<h1>Heading</h1></body>")).title,
        "Heading"
    );
    let late = format!("<head></head><body>{icon}<title>Late</title></body>");
    assert_eq!(page(&late).title, "Late");
    let head = format!("<head><title>Head</title></head><body>{icon}</body>");
    assert_eq!(page(&head).title, "Head");
}

#[test]
fn data_nosnippet_text_is_searchable_but_not_snippet_text() {
    let p = page(
        "<body><p>visible</p><div data-nosnippet><p>hidden <b>deep</b></p></div>\
         <span data-nosnippet=\"true\">also</span><p>after</p></body>",
    );
    assert_eq!(p.text, "visible hidden deep also after");
    assert_eq!(p.snippet_text, "visible after");
}

#[test]
fn description_prefers_meta_description_over_og() {
    let both = "<head><meta property=\"og:description\" content=\"og\">\
                <meta name=\"Description\" content=\" meta  desc \"></head>";
    assert_eq!(page(both).description.as_deref(), Some("meta desc"));
    let og = "<head><meta name=\"description\" content=\"  \">\
              <meta property=\"og:description\" content=\"og text\"></head>";
    assert_eq!(page(og).description.as_deref(), Some("og text"));
    assert_eq!(page("<p>x</p>").description, None);
}

#[test]
fn robots_meta_and_header_directives() {
    let p = page("<head><meta name=\"robots\" content=\"noindex, max-snippet:50\"></head>");
    assert!(p.directives.noindex);
    assert!(!p.directives.nofollow);
    assert_eq!(p.directives.max_snippet_chars, Some(50));

    let own = format!("<head><meta name=\"{ROBOTS_TOKEN}\" content=\"nosnippet\"></head>");
    assert_eq!(page(&own).directives.max_snippet_chars, Some(0));
    let other = "<head><meta name=\"googlebot\" content=\"nosnippet\"></head>";
    assert_eq!(page(other).directives.max_snippet_chars, None);

    let header = extract(
        "<head><meta name=\"robots\" content=\"max-snippet:80\"></head>",
        &"https://example.org/".parse().unwrap(),
        &["max-snippet:30".into()],
        512,
    )
    .0;
    assert_eq!(header.directives.max_snippet_chars, Some(30));
}

#[test]
fn directive_parsing() {
    assert_eq!(directives(&["nosnippet"]).max_snippet_chars, Some(0));
    assert_eq!(directives(&["max-snippet:0"]).max_snippet_chars, Some(0));
    assert_eq!(
        directives(&["max-snippet:120"]).max_snippet_chars,
        Some(120)
    );
    assert_eq!(directives(&["max-snippet:-1"]).max_snippet_chars, None);
    assert_eq!(directives(&["MAX-SNIPPET : 7"]).max_snippet_chars, Some(7));
    assert_eq!(directives(&["max-snippet:abc"]).max_snippet_chars, None);
    assert_eq!(
        directives(&["max-snippet:99999999999"]).max_snippet_chars,
        Some(u32::MAX)
    );
    // Smallest wins, in any order and across lists; -1 never raises a stated cap.
    assert_eq!(
        directives(&["max-snippet:100, max-snippet:40", "max-snippet:-1"]).max_snippet_chars,
        Some(40)
    );
    assert_eq!(
        directives(&["max-snippet:40", "nosnippet"]).max_snippet_chars,
        Some(0)
    );
    let none = directives(&["NONE"]);
    assert!(none.noindex && none.nofollow);
    assert_eq!(none.max_snippet_chars, None);
    assert_eq!(
        directives(&["index, follow, noarchive"]),
        Directives::default()
    );
}

#[test]
fn x_robots_tag_agent_prefix() {
    let header = |values: &[&str]| {
        let mut d = Directives::default();
        for v in values {
            d.apply_header(v);
        }
        d
    };
    assert_eq!(header(&["googlebot: nosnippet"]).max_snippet_chars, None);
    assert_eq!(
        header(&[&format!("{ROBOTS_TOKEN}: nosnippet, noindex")]),
        Directives {
            noindex: true,
            nofollow: false,
            max_snippet_chars: Some(0)
        }
    );
    assert_eq!(header(&["max-snippet:20"]).max_snippet_chars, Some(20));
    assert_eq!(
        header(&["noindex, max-snippet:20"]).max_snippet_chars,
        Some(20)
    );
}

#[test]
fn language_detection_maps_en_de_fr_and_falls_back_to_none() {
    assert_eq!(page(&format!("<p>{EN}</p>")).language, Some(Language::En));
    assert_eq!(page(&format!("<p>{DE}</p>")).language, Some(Language::De));
    assert_eq!(page(&format!("<p>{FR}</p>")).language, Some(Language::Fr));
    let es = "El rápido zorro marrón salta sobre el perro perezoso mientras el granjero \
              mira por la ventana de su casa y se pregunta si el tiempo aguantará.";
    assert_eq!(page(&format!("<p>{es}</p>")).language, None);
    assert_eq!(page("<p></p>").language, None);
}

#[test]
fn followed_links_to_other_pages_carry_their_text_or_image_alt() {
    let long = "word ".repeat(100);
    let p = page(&format!(
        "<body><a href=\"other\">  Water\n cycle </a><a href=\"#top\">Top</a>\
         <a href=\"page#x\">Self</a><a href=\"https://b.example/\" rel=\"nofollow\">No</a>\
         <a href=\"/img\"><img src=\"x.png\" alt=\"A river\"></a><a href=\"/empty\"></a>\
         <a href=\"/long\">{long}</a></body>"
    ));
    let out: Vec<(&str, &str)> = p
        .out_links
        .iter()
        .map(|link| (link.url.as_str(), link.text.as_str()))
        .collect();
    assert_eq!(
        out[..3],
        [
            ("https://example.org/dir/other", "Water cycle"),
            ("https://example.org/img", "A river"),
            ("https://example.org/empty", ""),
        ]
    );
    assert_eq!(out[3].0, "https://example.org/long");
    assert_eq!(out[3].1.chars().count(), MAX_ANCHOR_CHARS);
    // Links to the page itself are followed (they are seen already) but say nothing about it.
    assert_eq!(p.links.len(), 6);
    let many: String = (0..MAX_OUT_LINKS + 10)
        .map(|i| format!("<a href=\"/p{i}\">p</a>"))
        .collect();
    let p = page(&many);
    assert_eq!(p.links.len(), MAX_OUT_LINKS + 10);
    assert_eq!(p.out_links.len(), MAX_OUT_LINKS);
}

#[test]
fn links_are_absolute_without_fragment_and_nofollow() {
    let p = page(
        "<body><a href=\"other#x\">1</a><a href=\"/root\">2</a>\
         <a href=\"https://b.example/\" rel=\"external NoFollow\">3</a>\
         <a href=\"mailto:a@example.org\">4</a><a href=\"javascript:void(0)\">5</a>\
         <a href=\"http://c.example/q?a=1\">6</a><area href=\"area\"></body>",
    );
    let links: Vec<&str> = p.links.iter().map(Url::as_str).collect();
    assert_eq!(
        links,
        [
            "https://example.org/dir/other",
            "https://example.org/root",
            "http://c.example/q?a=1",
            "https://example.org/dir/area",
        ]
    );
}

#[test]
fn a_dereferrer_link_leads_to_its_target() {
    let p = page(
        "<a href=\"/hub/dereferrer/aa18?url=https://a.example/:9JShXmQDOsR2t_vAnURW1uq64QpMUIIiE6cvM_yr8gw\">1</a>\
         <a href=\"/dereferrer/1?url=https%3A%2F%2Fb.example%3A8080\">2</a>\
         <a href=\"/dereferrer/2?url=javascript:alert(1)\">3</a>\
         <a href=\"/login?url=https://c.example/\">4</a>\
         <a href=\"https://www.google.com/url?q=https://d.example/x\">5</a>\
         <a href=\"https://l.facebook.com/l.php?u=https%3A%2F%2Fe.example%2F\">6</a>",
    );
    let links: Vec<&str> = p.links.iter().map(Url::as_str).collect();
    assert_eq!(
        links,
        [
            "https://a.example/",
            "https://b.example:8080/",
            "https://example.org/dereferrer/2?url=javascript:alert(1)",
            "https://example.org/login?url=https://c.example/",
            "https://d.example/x",
            "https://e.example/",
        ]
    );
}

#[test]
fn base_href_resolves_links() {
    let p = page("<head><base href=\"https://cdn.example/x/\"></head><a href=\"y\">y</a>");
    assert_eq!(p.links[0].as_str(), "https://cdn.example/x/y");
}

#[test]
fn deep_nesting_does_not_overflow() {
    // Deep enough for a recursive walk to overflow a 2 MiB test thread stack in debug builds;
    // html5ever itself is quadratic in depth, so much deeper makes the test slow.
    let html = format!("{}deep{}", "<div>".repeat(5_000), "</div>".repeat(5_000));
    let url = "https://example.org/".parse().unwrap();
    let (page, cut) = extract(&html, &url, &[], 10_000);
    assert_eq!((page.text.as_str(), cut), ("deep", false));
}

#[test]
fn elements_deeper_than_the_bound_are_left_out_and_the_rest_unread() {
    // `html`, `body` and three divs fit a bound of 5; the page ends before the fourth div.
    let html = "<div>1<div>2<div>3<div>4<b>5</b></div></div></div></div>after";
    let (document, cut) = parse(html, 5);
    assert!(cut);
    assert_eq!(depth(&document), 5);
    assert_eq!(visible_text(&document).0, "1 2 3");
    let flat = "<div><div><div>3</div></div></div><div><div><div>3</div></div></div>";
    let (document, cut) = parse(flat, 5);
    assert_eq!((depth(&document), cut), (5, false));
    // Parsing stops after the piece in which the bound was passed.
    let late = format!(
        "<div><div><div><div>deep</div></div></div></div>{}<p>later",
        " ".repeat(2 * PIECE_BYTES)
    );
    let (document, cut) = parse(&late, 5);
    assert!(cut);
    assert_eq!(visible_text(&document).0, "");
    // Elements html5ever closes by itself, raw text, comments and attribute values do not
    // nest.
    for html in [
        "<p>a<p>b<p>c<p>d<p>e<li>f<li>g<li>h<li>i<li>j<dd>k<dt>l<dd>m",
        "<a href=x>1<a href=y>2<a>3<a>4<a>5<a>6",
        "<br><br><img src=x><hr><meta charset=utf-8><input><br/><br/>",
        "<script>if (a<b) { s = '<div><div><div><div><div>'; }</script>",
        "<style>a>b{}</style><title><div><div><div><div><div></title>",
        "<!-- <div><div><div><div><div> --><!DOCTYPE html><?xml x?>",
        "<span title='<div><div><div><div><div>' data-x=\"a>b\">x</span>",
        "<svg><g><path/><path/><path/></g></svg>",
    ] {
        assert!(!parse(html, 5).1, "{html}");
    }
    // Outside svg and math, `/>` on an ordinary element opens it.
    assert!(parse("<div/><div/><div/><div/>", 5).1);
}

#[test]
fn a_deep_page_is_cut_and_extracted_fast() {
    let html = format!(
        "<title>Deep</title><p>shallow</p>{}deepword{}",
        "<div>".repeat(50_000),
        "</div>".repeat(50_000)
    );
    let start = std::time::Instant::now();
    let url = "https://example.org/".parse().unwrap();
    let (page, cut) = extract(&html, &url, &[], 512);
    // About 90 s in a debug build without the bound.
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert!(cut);
    assert_eq!(
        (page.title.as_str(), page.text.as_str()),
        ("Deep", "shallow")
    );
}

/// Parses `html` with the bound 512 and checks that it was cut, that the tree kept the bound,
/// and that it took well under the seconds the whole page takes in a release build.
fn cut_at_the_bound_and_fast(html: &str) {
    let start = std::time::Instant::now();
    let (document, cut) = parse(html, 512);
    let elapsed = start.elapsed();
    assert!(cut, "{}", &html[..40]);
    assert!(
        depth(&document) <= 512,
        "{}: {}",
        &html[..40],
        depth(&document)
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "{}: {elapsed:?}",
        &html[..40]
    );
}

#[test]
fn raw_text_elements_inside_svg_and_math_hold_markup_that_counts() {
    // html5ever parses the content of these as markup inside svg and math, and an HTML tag
    // there ends the foreign content and nests; 2.5 s in a release build without the bound.
    for prefix in [
        "<svg><style>",
        "<svg><title>",
        "<svg><script>",
        "<math><style>",
    ] {
        cut_at_the_bound_and_fast(&format!("{prefix}{}", "<div>".repeat(50_000)));
    }
    // Outside them, and in an integration point, the content stays text.
    for html in [
        format!("<style>{}</style><p>x", "<div>".repeat(1_000)),
        format!(
            "<svg><desc><style>{}</style></desc></svg>",
            "<div>".repeat(1_000)
        ),
    ] {
        assert!(!parse(&html, 512).1);
    }
}

#[test]
fn hostile_nesting_is_cut_whatever_rule_nests_it() {
    // Release-build times without the bound in the comments.
    let n = 50_000;
    for html in [
        // The end tag of an ordinary element stops at a special one; 5 s.
        "<span><div></span>".repeat(n),
        // `</form>` removes only the form; 7.5 s.
        "<form><div></form>".repeat(n),
        // A formatting element's end tag does not close past a special one; 3 s.
        "<b><div></b>".repeat(n),
        // `div` ended the svg, so `</svg>` closes nothing; 2.6 s.
        "<svg><div></svg>".repeat(n),
        // After the svg ended `/>` opens; `font` with `color` ends it as well.
        format!("<svg><div></div>{}", "<x/>".repeat(n)),
        format!("<svg><font color=red></font>{}", "<x/>".repeat(n)),
        // Elements with optional end tags that nest outside `ruby` and `select`.
        "<rb>".repeat(n),
        "<option><optgroup>".repeat(n),
        "<span><dd></span><span><li></span>".repeat(n / 2),
    ] {
        cut_at_the_bound_and_fast(&html);
    }
    // Formatting elements closed by another element's end tag are opened again, all of
    // them at once, so elements created grow quadratically (3 s for 5,000).
    let reopened: String = (0..5_000)
        .map(|i| format!("<div><b id={i}>x</div>"))
        .collect();
    cut_at_the_bound_and_fast(&reopened);
}

#[test]
fn ordinary_svg_math_and_lists_stay_within_a_small_bound() {
    for html in [
        "<svg><g><path/><circle/></g><a href=x><text>t</text></a></svg>".repeat(1_000),
        "<math><mrow><mi>x</mi><mo>+</mo><mn>1</mn></mrow></math>".repeat(1_000),
        format!("<select>{}</select>", "<option>x".repeat(1_000)),
        format!("<ul>{}</ul>", "<li>x".repeat(1_000)),
        format!("<table>{}</table>", "<tr><td><font face=x>x".repeat(1_000)),
    ] {
        assert!(!parse(&html, 16).1, "{}", &html[..40]);
    }
}

/// Word counts of `text`, lowercase, split like the index's tokenizer.
fn word_counts(text: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        if !word.is_empty() {
            *counts.entry(word.to_lowercase()).or_default() += 1;
        }
    }
    counts
}

/// Words of `a` also in `b`, counted with multiplicity.
fn shared(a: &HashMap<String, usize>, b: &HashMap<String, usize>) -> usize {
    a.iter()
        .map(|(w, n)| (*n).min(b.get(w).copied().unwrap_or(0)))
        .sum()
}

/// Plan 2.2 baseline on the Wikipedia testbed pages, for comparing extraction methods: of the
/// words of the article sections (`.mw-parser-output > section`, the ground truth), how many
/// the page text keeps, and how much of the text lies outside them (title, footers).
/// Run with `cargo test -p crawler --release -- --ignored wikipedia_testbed --nocapture`.
#[test]
#[ignore = "needs testbed-data/wikipedia (make testbed-data)"]
fn extraction_on_the_wikipedia_testbed() {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testbed-data/wikipedia");
    let section = Selector::parse(".mw-parser-output > section").unwrap();
    for language in ["en", "de", "fr"] {
        let mut files: Vec<_> = std::fs::read_dir(root.join(language).join("pages"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort();
        let (mut truth, mut text, mut hit) = (0, 0, 0);
        for file in &files {
            let html = std::fs::read_to_string(file).unwrap();
            let document = Html::parse_document(&html);
            let body: Vec<String> = document
                .select(&section)
                .map(|element| visible_text(&Html::parse_fragment(&element.html())).0)
                .collect();
            let body = word_counts(&body.join(" "));
            let extracted = word_counts(&visible_text(&document).0);
            truth += body.values().sum::<usize>();
            text += extracted.values().sum::<usize>();
            hit += shared(&body, &extracted);
        }
        let pct = |a: usize, b: usize| 100.0 * a as f64 / b.max(1) as f64;
        eprintln!(
            "{language}: {} pages, {truth} article words; recall {:.2} %, outside the \
             article {:.2} % of the text",
            files.len(),
            pct(hit, truth),
            pct(text - hit, text),
        );
        assert!(hit == truth, "the page text lost article words");
    }
}

#[test]
fn meta_charset_follows_the_prescan() {
    let charset = |html: &str| meta_charset(html.as_bytes());
    assert_eq!(
        charset("<meta charset=\"ISO-8859-1\">").as_deref(),
        Some("iso-8859-1")
    );
    assert_eq!(
        charset("<META CharSet=windows-1252>").as_deref(),
        Some("windows-1252")
    );
    assert_eq!(
        charset("<meta http-equiv=\"Content-Type\" content=\"text/html; charset=iso-8859-15\">")
            .as_deref(),
        Some("iso-8859-15")
    );
    assert_eq!(
        charset("<meta content='text/html;charset=\"koi8-r\"' http-equiv=content-type>").as_deref(),
        Some("koi8-r")
    );
    // A content charset needs the pragma; UTF-16 means UTF-8 here.
    assert_eq!(
        charset("<meta content=\"text/html; charset=koi8-r\">"),
        None
    );
    assert_eq!(charset("<meta charset=utf-16le>").as_deref(), Some("utf-8"));
    // Comments, other tags' attributes and anything after 1024 bytes are not read.
    assert_eq!(charset("<!-- <meta charset=koi8-r> --><p>"), None);
    assert_eq!(charset("<div data-x='<meta charset=koi8-r>'></div>"), None);
    let late = format!("<p>{}</p><meta charset=koi8-r>", "x".repeat(1024));
    assert_eq!(charset(&late), None);
    assert_eq!(charset("<p>no declaration</p>"), None);
}

// Fetched content never causes a panic (D0010).

/// One piece of shallow, often malformed HTML: elements and attributes the extraction reads,
/// text, entities and stray markup.
fn html_token() -> impl Strategy<Value = String> {
    let name = prop::sample::select(vec![
        "a", "area", "base", "meta", "title", "h1", "p", "div", "br", "b", "li", "td", "head",
        "body", "html", "script", "style", "svg", "template", "noscript",
    ]);
    let attr = prop::sample::select(vec![
        "href",
        "rel",
        "name",
        "content",
        "property",
        "data-nosnippet",
    ]);
    let value = prop_oneof!["\\PC{0,24}", directive_list()];
    let stray = prop::sample::select(vec![
        "<",
        ">",
        "</",
        "<!--",
        "-->",
        "<![CDATA[",
        "]]>",
        "&amp;",
        "&#0;",
        "&#x110000;",
        "&",
        "\"",
        "'",
        "<!DOCTYPE html>",
        "\0",
        "\u{feff}",
    ]);
    prop_oneof![
        (name.clone(), prop::collection::vec((attr, value), 0..3)).prop_map(|(name, attrs)| {
            let attrs: String = attrs
                .iter()
                .map(|(attr, value)| format!(" {attr}=\"{value}\""))
                .collect();
            format!("<{name}{attrs}>")
        }),
        name.prop_map(|name| format!("</{name}>")),
        "\\PC{0,40}",
        stray.prop_map(str::to_owned),
    ]
}

/// Tags whose nesting follows html5ever's less obvious rules: foreign content, formatting
/// elements, optional end tags, tables, forms.
fn nesting_token() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "<div>",
        "</div>",
        "<span>",
        "</span>",
        "<b>",
        "</b>",
        "<b id=1>",
        "<i>",
        "</i>",
        "<a>",
        "</a>",
        "<nobr>",
        "<font color=r>",
        "<form>",
        "</form>",
        "<svg>",
        "</svg>",
        "<math>",
        "</math>",
        "<g>",
        "</g>",
        "<x/>",
        "<desc>",
        "<foreignObject>",
        "<mi>",
        "<annotation-xml>",
        "<style>",
        "</style>",
        "<title>",
        "</title>",
        "<script>",
        "</script>",
        "<textarea>",
        "<p>",
        "</p>",
        "<br/>",
        "</br>",
        "<li>",
        "<dd>",
        "<ul>",
        "</ul>",
        "<h1>",
        "</h2>",
        "<table>",
        "</table>",
        "<tr>",
        "<td>",
        "<caption>",
        "<select>",
        "</select>",
        "<option>",
        "<optgroup>",
        "<ruby>",
        "</ruby>",
        "<rb>",
        "<template>",
        "</template>",
        "<object>",
        "</object>",
        "<button>",
        "x",
    ])
}

/// Robots directive lists as in meta tags and `X-Robots-Tag`, valid or not.
fn directive_list() -> impl Strategy<Value = String> {
    prop_oneof![
        "((noindex|nofollow|none|nosnippet|max-snippet: ?-?[0-9]{0,24}|MyriadNode: ?|[a-z_-]{0,12}:)[ ,]{0,2}){0,4}",
        "\\PC{0,40}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn extraction_of_random_bytes_never_panics(
        bytes in prop::collection::vec(any::<u8>(), 0..4096),
        header in directive_list(),
    ) {
        let html = String::from_utf8_lossy(&bytes);
        extract(&html, &"https://example.org/dir/page".parse().unwrap(), &[header], 3);
    }

    #[test]
    fn extraction_of_shallow_html_never_panics(
        tokens in prop::collection::vec(html_token(), 0..48),
        headers in prop::collection::vec(directive_list(), 0..3),
    ) {
        let url = "https://example.org/dir/page".parse().unwrap();
        let (page, _) = extract(&tokens.concat(), &url, &headers, 512);
        for link in &page.links {
            prop_assert!(matches!(link.scheme(), "http" | "https"), "{link}");
            prop_assert!(link.fragment().is_none(), "{link}");
        }
    }

    #[test]
    fn charset_prescan_never_panics(
        bytes in prop::collection::vec(any::<u8>(), 0..2048),
        tokens in prop::collection::vec(html_token(), 0..48),
    ) {
        meta_charset(&bytes);
        meta_charset(tokens.concat().as_bytes());
    }

    #[test]
    fn the_bound_holds_for_any_markup(tokens in prop::collection::vec(nesting_token(), 0..80)) {
        let html = tokens.concat();
        let (document, cut) = parse(&html, 6);
        prop_assert!(depth(&document) <= 6, "{html}");
        // Only an uncut page is compared with the whole parse: html5ever's finished tree can
        // be shallower than its stack was when the guard cut, as the adoption agency moves
        // nodes up.
        if !cut {
            let whole = Html::parse_document(&html);
            prop_assert!(depth(&whole) <= 6, "{html}");
            prop_assert_eq!(document.html(), whole.html(), "{}", html);
        }
    }

    #[test]
    fn language_detection_of_any_text_never_panics(text in "\\PC{0,600}") {
        detect_language(&text);
    }
}
