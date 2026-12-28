//! Activity, health and panics (D0010).

use common::CrawlerActivity;

use super::*;
use crate::crawl::robots::Robots;

async fn health(base: &str) -> (u16, CrawlerActivity) {
    let response = reqwest::get(format!("{base}/health")).await.unwrap();
    let status = response.status().as_u16();
    let health: common::Health = response.json().await.unwrap();
    (status, health.crawler.expect("set by the crawler"))
}

const POLL: Duration = Duration::from_millis(250);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_activity_stays_below_5_s_while_a_server_sends_one_byte_per_second() {
    let (index_url, posts) = spawn_index().await;
    // 21 bytes span 20 s.
    let addr = spawn_dripping_site(21);
    let crawler = crawler(&index_url);
    let base = spawn_crawler_server(&crawler).await;
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{addr}/"))];
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(seeds, Scope::Private));
    let mut max_in_flight = 0;
    while !crawl.is_finished() {
        let (status, activity) = health(&base).await;
        assert_eq!(status, 200, "{activity:?}");
        assert!(
            activity.last_activity_secs.is_none_or(|secs| secs < 5),
            "{activity:?}"
        );
        max_in_flight = max_in_flight.max(activity.in_flight);
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(crawl.await.unwrap(), 1);
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_secs(20), "{elapsed:?}");
    assert_eq!(max_in_flight, 1);
    assert_eq!(posts.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_turns_503_after_31_s_on_a_hung_index_and_200_once_it_answers() {
    let answer = Arc::new(tokio::sync::Notify::new());
    let index = Router::new()
        .route(
            "/private/documents",
            post(
                |State(answer): State<Arc<tokio::sync::Notify>>| async move {
                    answer.notified().await;
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(Arc::clone(&answer));
    let index_url = format!("http://{}", serve(index).await);
    let (site, _) = spawn_site(vec![("/", html("page"))]).await;
    let config = Config {
        server_timeout: Duration::from_secs(1),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{site}/"))];
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(seeds, Scope::Private));
    // Threshold: server time limit 1 s plus 30 s.
    let stuck = loop {
        let (status, activity) = health(&base).await;
        if status == 503 {
            break activity;
        }
        assert_eq!(status, 200, "{activity:?}");
        assert!(
            activity.last_activity_secs.is_none_or(|secs| secs <= 31),
            "{activity:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(40), "{activity:?}");
        tokio::time::sleep(POLL).await;
    };
    assert_eq!(stuck.in_flight, 1, "{stuck:?}");
    assert!(stuck.last_activity_secs >= Some(31), "{stuck:?}");
    assert!(!crawl.is_finished());

    answer.notify_one();
    let deadline = Instant::now() + Duration::from_secs(5);
    while health(&base).await.0 != 200 {
        assert!(Instant::now() < deadline, "503 after the index answered");
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(crawl.await.unwrap(), 1);
    let (status, activity) = health(&base).await;
    assert_eq!(status, 200);
    assert_eq!(activity.in_flight, 0);
    assert_eq!(activity.last_activity_secs, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ingest_that_the_index_never_answers_times_out_and_the_page_is_dropped() {
    let index = Router::new().route(
        "/private/documents",
        post(|| async { std::future::pending::<StatusCode>().await }),
    );
    let index_url = format!("http://{}", serve(index).await);
    let (site, _) = spawn_site(vec![("/", html("page"))]).await;
    let mut crawler = Crawler::new(&index_url, test_config());
    crawler.index = crate::crawl::index_client(Duration::from_millis(300));
    let crawler = Arc::new(crawler);
    let seeds = vec![url(&format!("http://{site}/"))];
    let crawl = Arc::clone(&crawler).crawl(seeds, Scope::Private);
    let ingested = tokio::time::timeout(Duration::from_secs(10), crawl)
        .await
        .expect("the crawl ended instead of waiting for the index");
    assert_eq!(ingested, 0);
    assert_eq!(crawler.activity().0.in_flight, 0);
}

#[tokio::test]
async fn idle_and_finished_crawls_answer_200() {
    let (index_url, _) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", html("page"))]).await;
    let config = Config {
        server_timeout: Duration::from_secs(1),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    assert_eq!(health(&base).await, (200, CrawlerActivity::default()));

    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 1);
    let (status, activity) = health(&base).await;
    assert_eq!(status, 200);
    assert_eq!(activity.in_flight, 0);
    assert!(activity.last_activity_secs.is_some());

    // Past the 31 s threshold, only a task in flight makes it 503.
    let long_ago = Instant::now().checked_sub(Duration::from_secs(40));
    *crawler.activity.last.lock().unwrap() = long_ago;
    let quiet = CrawlerActivity {
        last_activity_secs: Some(40),
        ..CrawlerActivity::default()
    };
    assert_eq!(health(&base).await, (200, quiet));
    crawler.activity.in_flight.fetch_add(1, Ordering::Relaxed);
    assert_eq!(health(&base).await.0, 503);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_stays_200_while_a_redirect_waits_40_s_in_the_host_interval() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        ("/", Reply::Redirect("/final".into())),
        ("/final", html("final")),
    ])
    .await;
    let config = Config {
        server_timeout: Duration::from_secs(1),
        host_interval: Duration::from_secs(40),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    // robots.txt counts as cached, so the redirect hop's wait is the only one.
    let robots = crawler
        .robots
        .lock()
        .unwrap()
        .cell(Scope::Private, &format!("http://{site}"));
    robots.set((Instant::now(), Robots::AllowAll)).unwrap();
    let base = spawn_crawler_server(&crawler).await;
    let seeds = vec![url(&format!("http://{site}/"))];
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(seeds, Scope::Private));
    let mut longest_quiet = 0;
    while !crawl.is_finished() {
        let (status, activity) = health(&base).await;
        assert_eq!(status, 200, "{activity:?}");
        let quiet = activity.last_activity_secs.unwrap_or(0);
        if quiet > 1 {
            assert_eq!(activity.in_flight, 0, "{activity:?}");
        }
        longest_quiet = longest_quiet.max(quiet);
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(crawl.await.unwrap(), 1);
    // The 31 s threshold passed during the wait.
    assert!(longest_quiet > 31, "{longest_quiet}");
    assert_eq!(paths(&hits), ["/", "/final"]);
    let times: Vec<Instant> = hits.lock().unwrap().iter().map(|(_, t)| *t).collect();
    assert!(times[1] - times[0] >= Duration::from_secs(39), "{times:?}");
    assert_eq!(posted(&posts), [("private", "/final".into())]);
}

#[tokio::test]
async fn a_panicking_fetch_task_is_logged_with_its_url_and_counted_and_the_crawl_goes_on() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        (
            "/",
            html("<a href=\"/a\">a</a><a href=\"/boom\">x</a><a href=\"/b\">b</a>"),
        ),
        ("/a", html("<a href=\"/c\">c</a>")),
        ("/b", html("b")),
        ("/c", html("c")),
        ("/boom", html("<a href=\"/after-boom\">n</a>")),
    ])
    .await;
    let boom = format!("http://{site}/boom");
    test_seam::panic_on(&boom);
    let errors = Captured::up_to(tracing::Level::ERROR);
    // The test runtime runs every task on this thread, so the default subscriber sees them.
    let _capture = tracing::subscriber::set_default(errors.clone());
    let crawler = crawler(&index_url);
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 4);
    assert_eq!(
        paths(&hits),
        ["/", "/a", "/b", "/boom", "/c", "/robots.txt"]
    );
    assert_eq!(
        posted(&posts),
        [
            ("private", "/".into()),
            ("private", "/a".into()),
            ("private", "/b".into()),
            ("private", "/c".into())
        ]
    );
    let (activity, stuck) = crawler.activity();
    assert_eq!(activity.panicked, 1);
    assert_eq!(activity.in_flight, 0, "the panicked task left the count");
    assert!(!stuck);
    let errors = errors.lines();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(&format!(" url={boom}")), "{errors:?}");
    assert!(errors[0].contains("panicked"), "{errors:?}");
    // Not the panic message, which can quote anything.
    assert!(!errors[0].contains("test seam panic"), "{errors:?}");
}

#[tokio::test]
async fn a_panic_in_the_frontier_loop_ends_the_crawler() {
    let (index_url, _) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", html("page"))]).await;
    let seeds = vec![url(&format!("http://{site}/"))];

    // `main` keeps serving while crawls finish normally.
    let finishing = crawler(&index_url);
    let mut crawls = JoinSet::new();
    let finishing_seeds = seeds.clone();
    crawls.spawn(async move {
        finishing.crawl(finishing_seeds, Scope::Private).await;
    });
    let wait = tokio::time::timeout(Duration::from_secs(2), crate::crawl_failure(crawls));
    assert!(wait.await.is_err(), "a finished crawl is no failure");

    // A poisoned lock makes the frontier loop panic at its first statement.
    let failing = crawler(&index_url);
    let poison = Arc::clone(&failing);
    let _ = std::thread::spawn(move || {
        let _counts = poison.counts.lock().unwrap();
        panic!("poisons the counts");
    })
    .join();
    let mut crawls = JoinSet::new();
    crawls.spawn(async move {
        failing.crawl(seeds, Scope::Private).await;
    });
    let err = tokio::time::timeout(Duration::from_secs(5), crate::crawl_failure(crawls))
        .await
        .expect("the panic ends the wait");
    // `main` returns this error, so the process exits with status 1.
    assert!(err.to_string().contains("panicked"), "{err}");
    // Not the panic message, which can quote anything.
    assert!(!err.to_string().contains("PoisonError"), "{err}");
}

#[tokio::test]
async fn a_panicking_verify_is_answered_500_counted_and_logged_without_its_url() {
    let (index_url, _) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/boom", html("zebra")), ("/fine", html("zebra"))]).await;
    let base = public_base("verify-panic.test", site);
    let boom = format!("{base}/boom");
    // The seam's panic message names the URL, as a panic message may.
    test_seam::panic_on(&boom);
    let events = Captured::up_to(tracing::Level::TRACE);
    let capture = tracing::subscriber::set_default(events.clone());
    tracing::trace!("capture works");
    let crawler = crawler(&index_url);
    let api = spawn_crawler_server(&crawler).await;
    let verify = |url: String| async {
        let request = common::VerifyRequest {
            url,
            terms: "zebra".into(),
            or_fallback: false,
            exists: false,
        };
        let response = reqwest::Client::new()
            .post(format!("{api}/verify"))
            .json(&request)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    };
    assert_eq!(verify(boom.clone()).await.0, 500);
    // The crawler goes on answering.
    assert_eq!(
        verify(format!("{base}/fine")).await,
        (200, "\"pass\"".into())
    );
    assert_eq!(crawler.activity().0.panicked, 1);
    drop(capture);
    let lines = events.lines();
    assert!(lines.iter().any(|line| line.contains("capture works")));
    let panics: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("verify task"))
        .collect();
    assert_eq!(panics.len(), 1, "{panics:?}");
    assert!(panics[0].contains("panicked"), "{panics:?}");
    // No crawler line names the page or its host; the HTTP client's connection pool names the
    // host at TRACE.
    for line in lines
        .iter()
        .filter(|line| line.starts_with(" target=crawler"))
    {
        assert!(!line.contains("/boom"), "{line}");
        assert!(!line.contains("verify-panic"), "{line}");
    }
}
