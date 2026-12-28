use super::*;

/// Every `(url, id)` pair; `None` means the extension has no id.
fn check(cases: &[(&str, Option<&str>)]) {
    for (url, id) in cases {
        assert_eq!(identifier(url).as_deref(), *id, "{url}");
    }
}

#[test]
fn ordinary_sites_are_their_host_without_www_and_lowercase() {
    check(&[
        ("https://WWW.Example.org/Some/Page?x=1", Some("example.org")),
        ("http://blog.example.org:8080/a", Some("blog.example.org")),
    ]);
}

#[test]
fn only_http_and_https_urls_have_an_id() {
    check(&[
        ("ftp://example.org/", None),
        ("mailto:a@example.org", None),
        ("not a url", None),
    ]);
}

#[test]
fn twitter_and_x_share_one_profile_id_and_the_root_has_none() {
    check(&[
        (
            "https://x.com/SomeOne/status/1",
            Some("twitter.com/someone"),
        ),
        ("https://mobile.twitter.com/Foo", Some("twitter.com/foo")),
        ("https://twitter.com/", None),
    ]);
}

#[test]
fn reddit_ids_are_users_and_subreddits_but_not_posts() {
    check(&[
        ("https://old.reddit.com/u/Foo/", Some("reddit.com/user/foo")),
        ("https://www.reddit.com/r/Sub/", Some("reddit.com/r/sub")),
        ("https://www.reddit.com/r/Sub/comments/abc/t", None),
        ("https://www.reddit.com/wiki/index", None),
    ]);
}

#[test]
fn youtube_channels_take_two_segments_and_handles_one() {
    check(&[
        (
            "https://www.youtube.com/channel/UC123/videos",
            Some("youtube.com/channel/uc123"),
        ),
        ("https://youtube.com/@Name", Some("youtube.com/@name")),
        ("https://youtube.com/", None),
    ]);
}

#[test]
fn youtube_redirects_unwrap_their_target() {
    check(&[(
        "https://www.youtube.com/redirect?q=example.org%2Ffoo&event=x",
        Some("example.org"),
    )]);
}

#[test]
fn facebook_ids_are_the_numeric_id_the_first_segment_or_the_group() {
    check(&[
        (
            "https://www.facebook.com/SomePage/posts/1",
            Some("facebook.com/somepage"),
        ),
        (
            "https://www.facebook.com/profile.php?id=123",
            Some("facebook.com/123"),
        ),
        (
            "https://www.facebook.com/groups/abc/posts/1",
            Some("facebook.com/groups/abc"),
        ),
        (
            "https://www.facebook.com/pg/Page/about",
            Some("facebook.com/page"),
        ),
        ("https://www.facebook.com/x?story_fbid=5", None),
        ("https://www.facebook.com/", None),
    ]);
}

#[test]
fn medium_subdomains_are_blogs_and_the_main_site_takes_the_author() {
    check(&[
        ("https://alice.medium.com/post-1", Some("alice.medium.com")),
        ("https://medium.com/@Bob/post", Some("medium.com/@bob")),
    ]);
}

#[test]
fn tumblr_blogs_are_their_host_and_reserved_paths_have_none() {
    check(&[
        ("https://alice.tumblr.com/post/1", Some("alice.tumblr.com")),
        (
            "https://www.tumblr.com/blog/alice",
            Some("alice.tumblr.com"),
        ),
        ("https://www.tumblr.com/@alice", Some("alice.tumblr.com")),
        (
            "https://www.tumblr.com/register/follow/alice",
            Some("alice.tumblr.com"),
        ),
        ("https://www.tumblr.com/dashboard", None),
        ("https://alice.tumblr.com/tagged/cats", None),
        ("https://assets.tumblr.com/x.png", None),
    ]);
}

#[test]
fn blogspot_blogs_collapse_to_the_com_host() {
    check(&[(
        "https://foo-bar.blogspot.co.uk/2020/x.html",
        Some("foo-bar.blogspot.com"),
    )]);
}

#[test]
fn mastodon_paths_become_server_slash_at_name() {
    check(&[
        (
            "https://social.example/@Alice",
            Some("social.example/@alice"),
        ),
        (
            "https://social.example/@alice@other.example",
            Some("other.example/@alice"),
        ),
        (
            "https://social.example/users/bob",
            Some("social.example/@bob"),
        ),
        ("https://m.example.org/@a", Some("example.org/@a")),
        ("https://tiktok.com/@someone", Some("tiktok.com")),
    ]);
}

#[test]
fn bluesky_profiles_get_the_bsky_social_suffix_unless_a_domain() {
    check(&[
        (
            "https://bsky.app/profile/alice.bsky.social",
            Some("alice.bsky.social"),
        ),
        ("https://bsky.app/profile/@bob", Some("bob.bsky.social")),
        (
            "https://bsky.app/profile/carol.example/post/1",
            Some("carol.example"),
        ),
        ("https://bsky.app/profile/x/lists/1", None),
        ("https://bsky.app/profile/x/feed/1", None),
    ]);
}

#[test]
fn bridge_hosts_unwrap_to_the_bridged_account() {
    check(&[
        (
            "https://bsky.brid.gy/@alice.bsky.social",
            Some("alice.bsky.social"),
        ),
        (
            "https://alice.example.social.ap.brid.gy/",
            Some("example.social/@alice"),
        ),
        ("https://example.org.web.brid.gy/", Some("example.org")),
    ]);
}

#[test]
fn cohost_and_disqus_take_profile_paths() {
    check(&[
        (
            "https://cohost.org/Someone/post/1",
            Some("cohost.org/someone"),
        ),
        ("https://disqus.com/by/Name/", Some("disqus.com/by/name")),
        ("https://disqus.com/home/", Some("disqus.com")),
    ]);
}

#[test]
fn wikipedia_articles_drop_the_language_and_decode_the_title() {
    check(&[
        (
            "https://de.wikipedia.org/wiki/M%C3%BCnchen",
            Some("wikipedia.org/wiki/m\u{fc}nchen"),
        ),
        (
            "https://en.wikipedia.org/wiki/River_(disambiguation)",
            Some("wikipedia.org/wiki/river_(disambiguation)"),
        ),
        // The colon check runs on the encoded path, so an encoded colon passes.
        (
            "https://en.wikipedia.org/wiki/Help%3AContents",
            Some("wikipedia.org/wiki/help:contents"),
        ),
        (
            "https://en.wikipedia.org/wiki/AC%2FDC",
            Some("wikipedia.org/wiki/ac/dc"),
        ),
        // Only the first two path segments count, so a sub-page has its parent's id.
        (
            "https://en.wikipedia.org/wiki/AC/DC",
            Some("wikipedia.org/wiki/ac"),
        ),
    ]);
}

#[test]
fn wikipedia_namespaces_subpages_anchors_and_bad_encodings_have_no_id() {
    check(&[
        ("https://en.wikipedia.org/wiki/Help:Contents", None),
        ("https://en.wikipedia.org/wiki/Wow%21", None),
        ("https://en.wikipedia.org/wiki/Garden#History", None),
        ("https://en.wikipedia.org/wiki/", None),
        ("https://en.wikipedia.org/w/index.php?title=Garden", None),
        ("https://en.wikipedia.org/wiki/Bad%FF", None),
    ]);
}

#[test]
fn wikipedia_user_pages_and_contributions_map_to_the_user_id() {
    check(&[
        (
            "https://en.wikipedia.org/wiki/User:Foo",
            Some("wikipedia.org/wiki/user:foo"),
        ),
        (
            "https://en.wikipedia.org/wiki/User_talk:Foo",
            Some("wikipedia.org/wiki/user:foo"),
        ),
        (
            "https://en.wikipedia.org/wiki/Special:Contributions/Foo",
            Some("wikipedia.org/wiki/user:foo"),
        ),
        (
            "https://en.wikipedia.org/w/index.php?title=User:Foo&action=edit",
            Some("wikipedia.org/wiki/user:foo"),
        ),
        ("https://en.wikipedia.org/wiki/User:Foo/sandbox", None),
    ]);
}

#[test]
fn rationalwiki_articles_share_the_wikipedia_id() {
    check(&[(
        "https://rationalwiki.org/wiki/Garden",
        Some("wikipedia.org/wiki/garden"),
    )]);
}

#[test]
fn google_search_with_stick_maps_the_query_to_a_wikipedia_id() {
    check(&[
        (
            "https://www.google.com/search?q=Garden+Party&stick=abc",
            Some("wikipedia.org/wiki/garden_party"),
        ),
        ("https://www.google.com/search?q=x", None),
        ("https://www.google.com/search?q=x&stick=a&tbm=isch", None),
    ]);
}

#[test]
fn nested_urls_in_query_values_or_after_the_first_http_win() {
    check(&[
        (
            "https://l.facebook.com/l.php?u=https%3A%2F%2Fexample.org%2Fx",
            Some("example.org"),
        ),
        (
            "https://redirect.example/go/https://other.example/y",
            Some("other.example"),
        ),
        // Later `ref_url` pieces are skipped (the first keeps its `?` and is not); a host
        // merely containing `http` is not nested.
        (
            "https://www.facebook.com/Page?a=1&ref_url=https%3A%2F%2Fx.example%2F",
            Some("facebook.com/page"),
        ),
        (
            "https://www.facebook.com/Page?ref_url=https%3A%2F%2Fx.example%2F",
            Some("x.example"),
        ),
        ("https://httpbin.org/get", Some("httpbin.org")),
    ]);
}

#[test]
fn web_archive_urls_resolve_to_the_archived_page() {
    check(&[
        (
            "https://web.archive.org/web/20200101000000/https://example.org/a",
            Some("example.org"),
        ),
        (
            "https://web.archive.org/web/2020/example.org/a",
            Some("example.org"),
        ),
        ("https://web.archive.org/", None),
    ]);
}

#[test]
fn ids_with_a_bang_are_dropped() {
    check(&[("https://www.facebook.com/groups/", None)]);
}

#[test]
fn partial_paths_need_exactly_the_requested_segments() {
    assert_eq!(partial_path("/a/b/c", 2), "/a/b");
    assert_eq!(partial_path("/a/", 1), "/a");
    assert_eq!(partial_path("/a", 2), "!!");
    assert_eq!(partial_path("/", 1), "!!");
}

#[test]
fn domain_is_matches_the_domain_and_its_subdomains_only() {
    assert!(domain_is("twitter.com", "twitter.com"));
    assert!(domain_is("mobile.twitter.com", "twitter.com"));
    assert!(!domain_is("nottwitter.com", "twitter.com"));
}
