//! Users' web sessions (D0078): opened by a login, named to the engine, kept across a restart,
//! ended by a logout or a password change, and bounded in number and age.

use serde_json::{Value, json};

use crate::support::{
    COOKIE, FormBody, PAGE, account_post, account_token, browser_with, fake_engine, fetch,
    logged_in, post_forms, set_cookie, spawn, start, tag_form_for, text, visitor_id,
};

/// A web over the fake engine whose sessions live in `data_dir`.
async fn web_with_data(url: &str, crawler: &str, data_dir: &std::path::Path) -> String {
    let config = web::Config {
        data_dir: Some(data_dir.to_str().unwrap().to_owned()),
        ..web::Config::new(url, crawler)
    };
    let web = web::app(&config, None).unwrap();
    spawn(web).await
}

/// The file at `path` once it contains `needle`, waiting up to 5 s for a write off the request.
async fn file_with(path: &std::path::Path, needle: &str) -> String {
    for _ in 0..100 {
        if let Ok(Some(bytes)) = common::store::read(path)
            && let Ok(text) = String::from_utf8(bytes)
            && text.contains(needle)
        {
            return text;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{} never held {needle}", path.display());
}

#[tokio::test]
async fn a_login_opens_a_session_that_names_the_user_survives_a_restart_and_ends_at_logout() {
    let dir = std::env::temp_dir().join(format!("myriad-web-sessions-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (url, crawler, engine) = fake_engine().await;
    let web = web_with_data(&url, &crawler, &dir).await;

    let token = account_token(&web).await;
    let login = json!({ "user": " alice ", "login": "A".repeat(43) });
    let response = account_post(&web, "login", Some(&token), &login).await;
    assert_eq!(response.status(), 200);
    let cookie = set_cookie(&response, "myriad-session").unwrap().to_owned();
    assert!(cookie.contains("; Path=/;"), "{cookie}");
    assert!(cookie.contains("; HttpOnly; SameSite=Lax"), "{cookie}");
    assert!(cookie.contains("Max-Age=2592000"), "{cookie}");
    let session = cookie.split(';').next().unwrap().to_owned();
    let id = session.split_once('=').unwrap().1.to_owned();
    // The file holds no usable cookie (written off the request, so it may lag a moment).
    let stored = file_with(&dir.join("sessions.json"), "\"alice\"").await;
    assert!(!stored.contains(&id), "{stored}");
    // A refused login opens none.
    let refused = json!({ "user": "taken", "login": "A".repeat(43) });
    let response = account_post(&web, "login", Some(&token), &refused).await;
    assert!(set_cookie(&response, "myriad-session").is_none());

    let user = browser_with(Some(&format!("{COOKIE}; {session}")));
    let home = text(user.get(format!("{web}/")).send().await.unwrap()).await;
    assert!(
        home.contains(r#"<span class="account-name">alice</span>"#),
        "{home}"
    );
    // The engine is told the user, not the visitor: searches, tags and the queue.
    let page = text(
        user.get(format!("{web}/search?q=story"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        engine
            .searches
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .ends_with("&user=alice")
    );
    let fields = tag_form_for(&post_forms(&page), PAGE, "slop").fields(Some(("action", "belongs")));
    let tagged = user
        .post(format!("{web}/tag"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(tagged.status(), 303);
    text(user.get(format!("{web}/tags/queue")).send().await.unwrap()).await;
    let callers = engine.callers.lock().unwrap().clone();
    assert_eq!(callers[callers.len() - 2..], ["user:alice", "user:alice"]);

    // A new web over the same data directory keeps the session.
    let restarted = web_with_data(&url, &crawler, &dir).await;
    let home = text(user.get(format!("{restarted}/")).send().await.unwrap()).await;
    assert!(
        home.contains(r#"<span class="account-name">alice</span>"#),
        "{home}"
    );

    // Logout ends it, here and after another restart.
    let token = account_token(&restarted).await;
    let response = user
        .post(format!("{restarted}/account/logout"))
        .header("x-csrf-token", &token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    assert!(
        set_cookie(&response, "myriad-session")
            .unwrap()
            .contains("Max-Age=0")
    );
    let home = text(user.get(format!("{restarted}/")).send().await.unwrap()).await;
    assert!(
        home.contains(r#"<span class="account-name">Account</span>"#),
        "{home}"
    );
    // The logout's write runs off the request; wait for it before the next start reads it.
    for _ in 0..100 {
        let bytes = common::store::read(&dir.join("sessions.json"))
            .unwrap()
            .unwrap();
        if !String::from_utf8(bytes).unwrap().contains("\"alice\"") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let again = web_with_data(&url, &crawler, &dir).await;
    let home = text(user.get(format!("{again}/")).send().await.unwrap()).await;
    assert!(
        home.contains(r#"<span class="account-name">Account</span>"#),
        "{home}"
    );
    // Without a session the visitor is the caller again.
    text(
        user.get(format!("{again}/tags/queue"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        engine.callers.lock().unwrap().last().unwrap(),
        &visitor_id(COOKIE)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_logout_needs_its_token_only_from_another_site() {
    let (web, _) = start().await;
    let token = account_token(&web).await;
    let response = account_post(
        &web,
        "register",
        Some(&token),
        &json!({
            "user": "bob", "login": "A".repeat(43), "code": "INVITE", "tagger_key": "KEY",
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let session = set_cookie(&response, "myriad-session")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let user = browser_with(Some(&format!("{COOKIE}; {session}")));
    // Another site's POST without the token is refused; the session holds.
    let response = user
        .post(format!("{web}/account/logout"))
        .header("sec-fetch-site", "cross-site")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    let home = text(user.get(format!("{web}/")).send().await.unwrap()).await;
    assert!(
        home.contains(r#"<span class="account-name">bob</span>"#),
        "{home}"
    );
    // The page's own logout works after its token expired (here: a wrong one).
    let response = user
        .post(format!("{web}/account/logout"))
        .header("sec-fetch-site", "same-origin")
        .header("x-csrf-token", "expired")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    let home = text(user.get(format!("{web}/")).send().await.unwrap()).await;
    assert!(
        home.contains(r#"<span class="account-name">Account</span>"#),
        "{home}"
    );
}

#[tokio::test]
async fn a_logged_in_user_sees_the_peers_addresses_and_a_visitor_their_number() {
    let (web, _) = start().await;
    let anonymous = fetch(format!("{web}/peers")).await;
    assert!(!anonymous.contains("peer-node"), "{anonymous}");
    assert!(anonymous.contains("1 peer, 0 answering"), "{anonymous}");
    let data = fetch(format!("{web}/display/data")).await;
    assert!(!data.contains("peer-node"), "{data}");

    let user = logged_in(&web).await;
    let response = user.get(format!("{web}/peers")).send().await.unwrap();
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let page = text(response).await;
    assert!(
        page.contains(r#"<h3 class="url">http://peer-node:29174</h3>"#),
        "{page}"
    );
    // The last search's filters in counts (D0062); the engine sends no names to show.
    assert!(
        page.contains(
            r#"<span class="peer-filters-report">applied 1 of 2 filters (1 rate limit)</span>"#
        ),
        "{page}"
    );
    let response = user
        .get(format!("{web}/display/data"))
        .send()
        .await
        .unwrap();
    let data: Value = response.json().await.unwrap();
    assert_eq!(data["peers"][0]["url"], "http://peer-node:29174");
    let page = text(user.get(format!("{web}/display")).send().await.unwrap()).await;
    assert!(page.contains("http://peer-node:29174"), "{page}");
}

#[tokio::test]
async fn the_results_page_names_the_peers_to_a_logged_in_user_and_counts_them_for_a_visitor() {
    let (web, _) = start().await;
    let anonymous = fetch(format!("{web}/search?q=story")).await;
    assert!(!anonymous.contains("peer-node"), "{anonymous}");
    assert!(!anonymous.contains("high trust"), "{anonymous}");
    assert!(anonymous.contains("1 peer, 1 answering"), "{anonymous}");

    let user = logged_in(&web).await;
    let page = text(
        user.get(format!("{web}/search?q=story"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        page.contains(r#"<span class="url">http://peer-node:29174</span>"#),
        "{page}"
    );
    assert!(
        page.contains(
            r#", <span class="peer-filters-report">applied 1 of 2 filters (1 rate limit)</span>"#
        ),
        "{page}"
    );
    assert!(!page.contains("1 peer, 1 answering"), "{page}");
    assert!(!anonymous.contains("applied 1 of 2"), "{anonymous}");
}

#[tokio::test]
async fn the_session_lifetime_and_the_sessions_per_user_are_settings() {
    let (url, crawler, _) = fake_engine().await;
    let config = web::Config {
        session_days: 2,
        sessions_per_user: 2,
        ..web::Config::new(&url, &crawler)
    };
    let web = spawn(web::app(&config, None).unwrap()).await;
    let token = account_token(&web).await;
    let login = json!({ "user": "alice", "login": "A".repeat(43) });
    let mut sessions = Vec::new();
    for _ in 0..3 {
        let response = account_post(&web, "login", Some(&token), &login).await;
        let cookie = set_cookie(&response, "myriad-session").unwrap().to_owned();
        assert!(cookie.contains("Max-Age=172800"), "{cookie}");
        let session = cookie.split(';').next().unwrap().to_owned();
        sessions.push(browser_with(Some(&format!("{COOKIE}; {session}"))));
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }
    let named = async |client: &reqwest::Client| {
        let home = text(client.get(format!("{web}/")).send().await.unwrap()).await;
        home.contains(r#"<span class="account-name">alice</span>"#)
    };
    assert!(!named(&sessions[0]).await, "the oldest of three went");
    assert!(named(&sessions[1]).await);
    assert!(named(&sessions[2]).await);
}

#[tokio::test]
async fn sessions_end_on_other_devices_at_a_password_change_and_everywhere_and_stay_bounded() {
    let (web, _) = start().await;
    let token = account_token(&web).await;
    let login = json!({ "user": "alice", "login": "A".repeat(43) });
    let mut sessions = Vec::new();
    for _ in 0..11 {
        let response = account_post(&web, "login", Some(&token), &login).await;
        let session = set_cookie(&response, "myriad-session")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        sessions.push(browser_with(Some(&format!("{COOKIE}; {session}"))));
        // `created` counts seconds; equal ones are dropped in no particular order.
        if sessions.len() == 1 {
            tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        }
    }
    let name = async |client: &reqwest::Client| {
        let home = text(client.get(format!("{web}/")).send().await.unwrap()).await;
        home.contains(r#"<span class="account-name">alice</span>"#)
    };
    // At most ten per user: the oldest went.
    assert!(!name(&sessions[0]).await);
    for session in &sessions[1..] {
        assert!(name(session).await);
    }

    // A password change from one device ends the others.
    let change = json!({ "user": "alice", "login": "A".repeat(43), "new_login": "B".repeat(43) });
    let response = sessions[1]
        .post(format!("{web}/account/password"))
        .header("x-csrf-token", &token)
        .json(&change)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(name(&sessions[1]).await);
    for session in &sessions[2..] {
        assert!(!name(session).await);
    }

    // "Log out everywhere" ends all, the requesting one too.
    let response = account_post(&web, "login", Some(&token), &login).await;
    let other = set_cookie(&response, "myriad-session")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let other = browser_with(Some(&format!("{COOKIE}; {other}")));
    assert!(name(&other).await);
    let response = sessions[1]
        .post(format!("{web}/account/logout"))
        .header("x-csrf-token", &token)
        .json(&json!({ "everywhere": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    assert!(!name(&sessions[1]).await);
    assert!(!name(&other).await);
}
