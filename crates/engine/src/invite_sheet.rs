//! `engine invite-sheet <public url>`: invite codes from stdin as a printable HTML sheet, one card
//! per code with a QR code that opens the account page with the code filled in
//! (`docs/design-stand-display.md` P-E).

use std::error::Error;
use std::io::Read;

use common::qr;

/// Cards per A4 page: two columns, four rows.
const PER_PAGE: usize = 8;

/// The address a card's QR opens: the account page with the code in the fragment, which a
/// browser never sends to the server.
fn card_url(public_url: &str, code: &str) -> String {
    format!("{}/account#invite={code}", public_url.trim_end_matches('/'))
}

/// The codes in `text`, one per line; a line must be letters, digits and hyphens.
fn parse_codes(text: &str) -> Result<Vec<String>, String> {
    let codes: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(bad) = codes
        .iter()
        .find(|code| !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    {
        return Err(format!("not an invite code: {bad:?}"));
    }
    if codes.is_empty() {
        return Err("no invite codes on stdin".to_owned());
    }
    Ok(codes)
}

/// One card. `code` is letters, digits and hyphens (`parse_codes`), so safe in HTML as it is.
fn card(url: &str, code: &str, public_url: &str) -> Result<String, String> {
    let qr_code = qr::encode(url.as_bytes()).ok_or("the address is too long for the QR code")?;
    let svg = qr::svg(&qr_code, "QR code: opens registration with this code");
    let address = escape(public_url);
    Ok(format!(
        r#"<div class="card">
<div class="head">{svg}<div><h1>Your invite to Collective of Myriads</h1><p class="code">{code}</p><p>Scan the square, or type the code.</p></div></div>
<p><b>What it does.</b> Lets you vote on pages: a tag, for example "spam", counts as your vote. Works once; keep it to yourself until then.</p>
<p><b>How.</b> Scan the square (browser with JavaScript on), choose a user name and password, press "Register". Or open <b>{address}</b>, "Account", "Register" and type the code.</p>
<p><b>Keep the password.</b> This node cannot reset it; a lost password needs a new invite.</p>
<p class="small">An experiment in search run by many small nodes instead of one company. Unfinished, made by volunteers.</p>
</div>
"#
    ))
}

/// The sheet for `codes`, cards of `public_url`.
fn sheet(public_url: &str, codes: &[String]) -> Result<String, String> {
    let mut html = String::from(HEAD);
    for page in codes.chunks(PER_PAGE) {
        html.push_str("<div class=\"page\">\n");
        for code in page {
            html.push_str(&card(&card_url(public_url, code), code, public_url)?);
        }
        html.push_str("</div>\n");
    }
    html.push_str("</body>\n</html>\n");
    Ok(html)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Reads the codes from stdin and prints the sheet.
pub fn run(public_url: &str) -> Result<(), Box<dyn Error>> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    print!("{}", sheet(public_url, &parse_codes(&text)?)?);
    Ok(())
}

const HEAD: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Invite cards</title>
<style>
@page { size: A4; margin: 8mm; }
* { box-sizing: border-box; }
body { margin: 0; font: 7.5pt/1.25 sans-serif; color: #000; background: #fff; }
.page { width: 194mm; height: 281mm; display: grid; grid-template-columns: 1fr 1fr; grid-template-rows: repeat(4, 1fr); break-after: page; }
.page:last-child { break-after: auto; }
.card { padding: 3.5mm; overflow: hidden; outline: 0.3mm dashed #000; }
.card p { margin: 0 0 1.2mm; }
.head { display: flex; gap: 3mm; align-items: center; margin-bottom: 2mm; }
.head .qr { width: 26mm; height: 26mm; flex: none; }
h1 { margin: 0 0 1mm; font-size: 9.5pt; line-height: 1.2; }
.code { font: bold 11pt monospace; letter-spacing: 0.3mm; }
.small { font-size: 6.5pt; }
</style>
</head>
<body>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(count: usize) -> Vec<String> {
        (0..count)
            .map(|n| format!("ABCD-EFGH-JKMN-{n:04}"))
            .collect()
    }

    #[test]
    fn n_codes_make_n_cards_and_pages_of_eight() {
        for (count, pages) in [(1, 1), (8, 1), (9, 2), (50, 7)] {
            let html = sheet("http://192.168.1.5:8080", &codes(count)).unwrap();
            assert_eq!(html.matches("<div class=\"card\">").count(), count);
            assert_eq!(html.matches("<div class=\"page\">").count(), pages);
        }
    }

    #[test]
    fn each_qr_encodes_the_account_page_with_the_code_in_the_fragment() {
        let codes = codes(3);
        let html = sheet("https://stand.example/", &codes).unwrap();
        for code in &codes {
            let url = format!("https://stand.example/account#invite={code}");
            assert_eq!(card_url("https://stand.example/", code), url);
            let expected = qr::svg(
                &qr::encode(url.as_bytes()).unwrap(),
                "QR code: opens registration with this code",
            );
            assert!(html.contains(&expected), "{code}");
            assert!(html.contains(&format!("<p class=\"code\">{code}</p>")));
        }
    }

    #[test]
    fn the_sheet_is_self_contained() {
        let html = sheet("http://10.0.0.1:8080", &codes(2)).unwrap();
        for external in ["src=", "href=", "url(", "@import", "<script", "<link"] {
            assert!(!html.contains(external), "{external}");
        }
    }

    #[test]
    fn codes_are_checked_and_empty_input_refused() {
        assert_eq!(
            parse_codes("AB-12\n\n CD-34 \n").unwrap(),
            ["AB-12", "CD-34"]
        );
        assert!(parse_codes("AB<script>").is_err());
        assert!(parse_codes("\n \n").is_err());
    }
}
