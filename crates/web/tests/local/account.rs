//! The account page and the browser's calls to the engine's user routes (D0076, D0077).

use std::sync::{Arc, Mutex, atomic::Ordering};

use axum::{
    Json, Router,
    routing::{get, post},
};
use serde_json::json;
use tokio::net::TcpListener;

use crate::support::{
    FormBody, MAINTAINER, OTHER_COOKIE, PEPPER, account_post, account_token,
    assert_scripts_are_files_under_static, browser, browser_with, certificate, element_attrs,
    fetch, forms_to, pending_group, post_forms, posts, spawn, start, submit_form, text,
};

/// The opening tag of every form of `static/js/tagger.js` in `page`.
fn form_tags(page: &str) -> Vec<&str> {
    page.split("<form ")
        .skip(1)
        .map(|segment| segment.split('>').next().unwrap())
        .filter(|form| form.contains("data-account="))
        .collect()
}

/// A web behind `trusted_proxies`, served with the peer address as `common::serve` gives it,
/// and the `X-Forwarded-For` of every request its engine received.
async fn web_forwarding(trusted: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = |seen: Arc<Mutex<Vec<String>>>, headers: &axum::http::HeaderMap| {
        let value = headers
            .get("x-forwarded-for")
            .map_or("none", |value| value.to_str().unwrap());
        seen.lock().unwrap().push(value.to_owned());
    };
    let (on_get, on_post) = (seen.clone(), seen.clone());
    let engine = Router::new()
        .route(
            "/users",
            get(move |headers: axum::http::HeaderMap| async move {
                record(on_get, &headers);
                Json(json!({ "issuer_key": "ISSUERKEY", "key_storage": false }))
            }),
        )
        .route(
            "/users/{action}",
            post(move |headers: axum::http::HeaderMap| async move {
                record(on_post, &headers);
                Json(json!({ "certificate": certificate(), "storage_pepper": PEPPER }))
            }),
        );
    let engine = spawn(engine).await;
    let trusted = common::limits::parse_trusted_proxies(trusted).unwrap();
    let config = web::Config {
        trusted_proxies: trusted,
        ..web::Config::new(&engine, "http://127.0.0.1:1")
    };
    let router = web::app(&config, None).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap()
    });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn the_account_page_hides_every_form_without_script_and_names_no_password_field() {
    let (web, engine) = start().await;
    engine.key_storage.store(true, Ordering::SeqCst);
    let page = fetch(format!("{web}/account")).await;
    assert_scripts_are_files_under_static(&page);
    assert!(page.contains(r#"<script type="module" src="/static/js/tagger.js"></script>"#));
    // Without the script: why a key needs it, and what happens without; no form shows.
    assert!(
        page.contains("Voting needs a browser with JavaScript"),
        "{page}"
    );
    assert!(page.contains("they count as anonymous reports."), "{page}");
    assert_eq!(
        element_attrs(&page, "div", "data-issuer-key"),
        ["ISSUERKEY"]
    );
    assert_eq!(element_attrs(&page, "div", "data-key-storage"), ["on"]);

    let forms = form_tags(&page);
    assert_eq!(forms.len(), 7, "{page}");
    for form in &forms {
        assert!(form.contains("is-hidden"), "{form}");
        assert!(form.contains("data-when="), "{form}");
    }
    assert!(
        page.contains(r#"<details class="box keys is-hidden" data-when="in out foreign">"#),
        "{page}"
    );
    // Logging out forgets the browser's key, the script's alone.
    assert!(
        page.contains(r#"<form class="is-hidden logout" data-account="logout" data-when="in foreign" method="post" action="/account">"#),
        "{page}"
    );
    let passwords: Vec<&str> = page
        .split("<input ")
        .skip(1)
        .map(|input| input.split('>').next().unwrap())
        .filter(|input| input.contains(r#"type="password""#))
        .collect();
    assert_eq!(passwords.len(), 9, "{page}");
    for input in passwords {
        assert!(!input.contains("name="), "{input}");
    }
    assert!(!page.contains("/certificates"), "{page}");
    assert!(
        page.contains("A backup file downloaded earlier still opens with the old password only."),
        "{page}"
    );

    // Sent anyway without the script, a form carries no token header and reaches no engine.
    let post = post_forms(&page);
    let register = forms_to(&post, "/account/register")[0];
    assert_eq!(register.inputs, ["user", "code", "stored"]);
    // Current, new and repeated password carry no name, so only the user name could be posted.
    assert_eq!(forms_to(&post, "/account/password")[0].inputs, ["user"]);
    for (action, fields) in [
        (
            "register",
            &[("user", "alice"), ("code", "INVITE"), ("stored", "on")][..],
        ),
        ("password", &[("user", "alice")][..]),
    ] {
        let response = browser()
            .post(format!("{web}/account/{action}"))
            .form(fields)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_client_error(), "{}", response.status());
    }
    // Logout and backup post nothing to /account, which takes no POST.
    let local = forms_to(&post, "/account");
    assert_eq!(local.len(), 2, "{local:?}");
    assert!(local[0].inputs.is_empty() && local[0].fields(None).is_empty());
    let response = browser()
        .post(format!("{web}/account"))
        .form(&local[0].fields(None))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error(), "{}", response.status());
    assert_eq!(posts(&engine), []);
}

#[tokio::test]
async fn the_storage_choice_shows_only_when_the_node_offers_it() {
    let (web, engine) = start().await;
    let off = fetch(format!("{web}/account")).await;
    assert_eq!(element_attrs(&off, "div", "data-key-storage"), ["off"]);
    assert!(!off.contains(r#"name="stored""#), "{off}");
    assert!(!off.contains(r#"data-account="storage""#), "{off}");

    engine.key_storage.store(true, Ordering::SeqCst);
    let on = fetch(format!("{web}/account")).await;
    assert_eq!(element_attrs(&on, "div", "data-key-storage"), ["on"]);
    // At registration and with a new certificate, and the form that switches it later.
    assert_eq!(on.matches(r#"name="stored""#).count(), 2, "{on}");
    assert!(on.contains(r#"data-account="storage""#), "{on}");
}

/// An invite card's QR opens `/account#invite=<code>`: the page has the field the script fills,
/// the script reads only the fragment (never the query string, never a request) and clears it.
#[tokio::test]
async fn the_account_script_fills_the_invite_code_from_the_fragment() {
    let (web, _) = start().await;
    let page = fetch(format!("{web}/account")).await;
    assert!(page.contains(r#"id="register-code""#), "{page}");
    assert!(page.contains("<noscript>"), "{page}");
    let script = fetch(format!("{web}/static/js/tagger.js")).await;
    let hook = script
        .split("function fillInviteFromFragment")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("fillInviteFromFragment in tagger.js");
    assert!(hook.contains("location.hash"), "{hook}");
    assert!(hook.contains(".get('invite')"), "{hook}");
    assert!(hook.contains("#register-code"), "{hook}");
    assert!(hook.contains("history.replaceState"), "{hook}");
    for leak in ["location.search.", "fetch(", "console."] {
        assert!(!hook.contains(leak), "{leak}: {hook}");
    }
    assert!(
        script.contains("  fillInviteFromFragment();"),
        "called at setup"
    );
}

#[tokio::test]
async fn the_account_page_reads_like_a_login_and_keeps_the_keys_behind_a_closed_toggle() {
    let (web, _) = start().await;
    let page = fetch(format!("{web}/account")).await;
    // Login and registration come first; the key forms sit in a closed `<details>` after them.
    let at = |needle: &str| {
        page.find(needle)
            .unwrap_or_else(|| panic!("{needle} in {page}"))
    };
    assert!(at(r#"data-account="login""#) < at(r#"data-account="register""#));
    assert!(at(r#"data-account="register""#) < at("<summary>Keys and backups</summary>"));
    for key_form in ["backup", "password", "recertify"] {
        assert!(
            at("<summary>Keys and backups</summary>")
                < at(&format!(r#"data-account="{key_form}""#)),
            "{key_form}"
        );
    }
    assert!(!page.contains("<details open"), "{page}");
    let login = page.split(r#"data-account="login""#).nth(1).unwrap();
    let login = login.split("</form>").next().unwrap();
    assert!(login.contains("Forgot your password?"), "{login}");
    assert!(login.contains("a new invite"), "{login}");
    // Registration asks name, invite and the password twice.
    let register = page.split(r#"data-account="register""#).nth(1).unwrap();
    let register = register.split("</form>").next().unwrap();
    for field in [
        "register-user",
        "register-code",
        "register-password",
        "register-repeat",
    ] {
        assert!(register.contains(&format!(r#"id="{field}""#)), "{field}");
    }
    // Forms for a logged-in user carry their user name field for the script to fill and hide.
    assert_eq!(page.matches("data-user-field").count(), 2, "{page}");

    // The header link on every page: "Account" with the user icon; the user's name with a
    // session (tested with the session).
    for path in ["/", "/account", "/filters"] {
        let page = fetch(format!("{web}{path}")).await;
        assert!(
            page.contains(r##"<a class="button is-text" href="/account"><svg class="lucide" aria-hidden="true"><use href="/static/lucide.svg#user"/></svg><span class="account-name">Account</span></a>"##),
            "{path}: {page}"
        );
    }
    let sprite = fetch(format!("{web}/static/lucide.svg")).await;
    assert!(sprite.contains(r#"<symbol id="user""#), "{sprite}");
}

#[tokio::test]
async fn the_old_certificates_path_leads_to_the_account_page() {
    let (web, _) = start().await;
    let response = browser()
        .get(format!("{web}/certificates"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 308);
    assert_eq!(response.headers()["location"], "/account");
}

#[tokio::test]
async fn account_actions_forward_the_fields_and_answer_the_engines_status_and_json() {
    let (web, engine) = start().await;
    let token = account_token(&web).await;
    let login = "A".repeat(43);
    // Each action's fields, and what the engine answers, its `storage_pepper` included;
    // `password` and a `storage_pepper` from the browser are never forwarded.
    let cases = [
        (
            "register",
            json!({ "user": "alice", "login": login, "code": "INVITE", "tagger_key": "KEY",
                    "stored_key": "v2.IV.SEALED" }),
            200,
            json!({ "certificate": certificate(), "storage_pepper": PEPPER }).to_string(),
        ),
        (
            "login",
            json!({ "user": "alice", "login": login }),
            200,
            json!({ "certificate": certificate(), "stored_key": "v2.IV.SEALED",
                    "storage_pepper": PEPPER })
            .to_string(),
        ),
        (
            "storage",
            json!({ "user": "alice", "login": login, "stored_key": null }),
            204,
            String::new(),
        ),
        // A copy goes with the key it holds, which the engine checks against the active one.
        (
            "storage",
            json!({ "user": "alice", "login": login, "tagger_key": "KEY",
                    "stored_key": "v2.IV.SEALED" }),
            204,
            String::new(),
        ),
        (
            "recertify",
            json!({ "user": "alice", "login": login, "tagger_key": "KEY2" }),
            200,
            json!({ "certificate": certificate(), "storage_pepper": PEPPER }).to_string(),
        ),
        (
            "password",
            json!({ "user": "alice", "login": login, "new_login": "B".repeat(43),
                    "tagger_key": "KEY", "stored_key": "v2.IV.SEALED" }),
            200,
            json!({ "storage_pepper": PEPPER }).to_string(),
        ),
        // Without a copy: the engine deletes the stored one, so nothing may add a field.
        (
            "password",
            json!({ "user": "alice", "login": login, "new_login": "B".repeat(43) }),
            200,
            json!({ "storage_pepper": PEPPER }).to_string(),
        ),
    ];
    for (action, fields, status, answer) in cases {
        let mut sent = fields.clone();
        sent["password"] = json!("never-sent");
        sent["storage_pepper"] = json!("from-the-browser");
        let response = account_post(&web, action, Some(&token), &sent).await;
        assert_eq!(response.status(), status, "{action}");
        if status == 200 {
            assert_eq!(response.headers()["content-type"], "application/json");
        }
        assert_eq!(text(response).await, answer, "{action}");
        assert_eq!(
            posts(&engine).pop().unwrap(),
            (format!("/users/{action}"), fields),
            "{action}"
        );
    }

    // A refusal keeps its status and text; an engine failure is a 502 with its text.
    for (user, status, answer) in [("taken", 409, "user name taken"), ("broken", 502, "boom")] {
        let body = json!({ "user": user, "login": login });
        let response = account_post(&web, "login", Some(&token), &body).await;
        assert_eq!(response.status(), status, "{user}");
        assert_eq!(
            response.headers()["content-type"],
            "text/plain; charset=utf-8"
        );
        assert_eq!(text(response).await, answer);
    }

    // `tagger_key` reaches only the actions that take it.
    let login_only = json!({ "user": "alice", "login": login });
    let mut sent = login_only.clone();
    sent["tagger_key"] = json!("KEY");
    sent["new_login"] = json!("B".repeat(43));
    account_post(&web, "login", Some(&token), &sent).await;
    assert_eq!(
        posts(&engine).pop().unwrap(),
        ("/users/login".to_owned(), login_only)
    );

    // No other action, and no body that is not an object, reaches the engine.
    let before = posts(&engine).len();
    let body = json!({ "user": "alice", "login": login });
    let response = account_post(&web, "delete", Some(&token), &body).await;
    assert_eq!(response.status(), 404);
    let response = account_post(&web, "login", Some(&token), &json!(["alice"])).await;
    assert_eq!(response.status(), 400);
    assert_eq!(posts(&engine).len(), before);
}

#[tokio::test]
async fn account_actions_without_the_header_token_reach_no_engine() {
    let (web, engine) = start().await;
    let token = account_token(&web).await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let submit_token = submit_form(&web, MAINTAINER).await.hidden("csrf");
    let body = json!({ "user": "alice", "login": "A".repeat(43) });

    for header in [
        None,
        Some(""),
        Some("not-a-token"),
        Some(submit_token.as_str()),
    ] {
        let response = account_post(&web, "login", header, &body).await;
        assert_eq!(response.status(), 403, "{header:?}");
    }
    let mut change = body.clone();
    change["new_login"] = json!("B".repeat(43));
    for header in [None, Some("not-a-token")] {
        let response = account_post(&web, "password", header, &change).await;
        assert_eq!(response.status(), 403, "{header:?}");
    }
    // The token in the body does not count.
    let mut in_body = body.clone();
    in_body["csrf"] = json!(token);
    let response = account_post(&web, "login", None, &in_body).await;
    assert_eq!(response.status(), 403);
    // Nor does the right token from another visitor.
    let response = browser_with(Some(OTHER_COOKIE))
        .post(format!("{web}/account/login"))
        .header("x-csrf-token", &token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(posts(&engine), []);

    let response = account_post(&web, "login", Some(&token), &body).await;
    assert_eq!(response.status(), 200);
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn the_account_page_holds_the_expiry_notice_hidden_and_the_form_it_leads_to() {
    let (web, _) = start().await;
    let page = fetch(format!("{web}/account")).await;
    assert!(
        page.contains(r##"<p class="notification is-warning is-hidden" data-expiry><span data-expiry-text></span> <a class="button is-small is-warning is-light" href="#recertify" data-renew>New certificate</a></p>"##),
        "{page}"
    );
    assert!(
        page.contains(r#"<form id="recertify" data-account="recertify""#),
        "{page}"
    );
}

#[tokio::test]
async fn the_engine_gets_the_client_address_from_the_socket_or_a_trusted_proxys_header() {
    let login = json!({ "user": "alice", "login": "A".repeat(43) });
    for (trusted, claimed, expected) in [
        // Without a trusted proxy a client cannot name its own address.
        ("", Some("203.0.113.9"), "127.0.0.1"),
        ("", None, "127.0.0.1"),
        // Behind the TLS proxy its header names the client.
        ("127.0.0.1", Some("203.0.113.9"), "203.0.113.9"),
        (
            "127.0.0.1",
            Some("198.51.100.1, 203.0.113.9"),
            "203.0.113.9",
        ),
        ("127.0.0.1", None, "127.0.0.1"),
    ] {
        let (web, seen) = web_forwarding(trusted).await;
        let token = account_token(&web).await;
        let mut request = browser()
            .post(format!("{web}/account/login"))
            .header("x-csrf-token", &token)
            .json(&login);
        let mut page = browser().get(format!("{web}/account"));
        if let Some(claimed) = claimed {
            request = request.header("x-forwarded-for", claimed);
            page = page.header("x-forwarded-for", claimed);
        }
        assert_eq!(request.send().await.unwrap().status(), 200);
        assert_eq!(page.send().await.unwrap().status(), 200);
        // `account_token`'s page load came without a header, so from the socket's address.
        assert_eq!(
            *seen.lock().unwrap(),
            ["127.0.0.1", expected, expected],
            "{trusted:?} {claimed:?}"
        );
    }
}
