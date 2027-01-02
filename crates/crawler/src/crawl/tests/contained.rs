//! Contained seeds (`contained_seeds`): their hosts are crawled in full and lead to no other host.

use super::*;

/// Requested paths of a site, robots.txt left out.
fn fetched(hits: &Hits) -> Vec<String> {
    let mut paths = paths(hits);
    paths.retain(|path| path != "/robots.txt");
    paths
}

fn contained(seed: &str) -> Config {
    Config {
        contained_seeds: vec![url(seed)],
        ..test_config()
    }
}

#[tokio::test]
async fn a_contained_host_is_followed_and_no_link_or_redirect_leaves_it() {
    let (index_url, _) = spawn_index().await;
    let (sibling, sibling_hits) = spawn_site(vec![("/", html("sibling"))]).await;
    let (other, other_hits) = spawn_site(vec![("/", html("other"))]).await;
    let sibling = public_base("forum.held.test", sibling);
    let other = public_base("away.test", other);
    let leave = format!("{sibling}/");
    let (docs, docs_hits) = spawn_site(vec![
        ("/", html("<a href=\"/a\">in</a><a href=\"/out\">out</a>")),
        (
            "/a",
            html(&format!(
                "<a href=\"/b\">in</a><a href=\"{sibling}/\">s</a><a href=\"{other}/\">o</a>"
            )),
        ),
        ("/b", html("end")),
        ("/out", Reply::Redirect(leave)),
    ])
    .await;
    let seed = format!("{}/", public_base("docs.held.test", docs));

    crawler_with(&index_url, contained(&seed))
        .crawl(vec![url(&seed)], Scope::Public)
        .await;

    let mut read = fetched(&docs_hits);
    read.sort();
    assert_eq!(read, ["/", "/a", "/b", "/out"]);
    assert!(fetched(&sibling_hits).is_empty());
    assert!(fetched(&other_hits).is_empty());
}

#[tokio::test]
async fn a_moved_contained_seed_keeps_its_containment_on_the_new_host() {
    let (index_url, _) = spawn_index().await;
    let (other, other_hits) = spawn_site(vec![("/", html("other"))]).await;
    let other = public_base("away.test", other);
    let (new, new_hits) = spawn_site(vec![
        (
            "/",
            html(&format!("<a href=\"/a\">in</a><a href=\"{other}/\">o</a>")),
        ),
        ("/a", html("end")),
    ])
    .await;
    let target = format!("{}/", public_base("new.moved.test", new));
    let (old, _) = spawn_site(vec![("/", Reply::Redirect(target))]).await;
    let seed = format!("{}/", public_base("old.moved.test", old));
    let dir = tempfile::TempDir::new().unwrap();
    let config = Config {
        data_dir: Some(dir.path().to_owned()),
        ..contained(&seed)
    };

    let crawler = crawler_with(&index_url, config.clone());
    Arc::clone(&crawler)
        .crawl(vec![url(&seed)], Scope::Public)
        .await;
    crawler.flush_state().await;

    assert_eq!(fetched(&new_hits), ["/", "/a"]);
    assert!(fetched(&other_hits).is_empty());
    let saved = crawler_with(&index_url, config).saved(Scope::Public);
    assert_eq!(saved.moved, [(seed, "new.moved.test".to_owned())]);
}
