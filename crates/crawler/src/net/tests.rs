use super::*;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn user_agent_names_the_contact_only_when_one_is_set() {
    for unset in [None, Some(""), Some("  ")] {
        assert_eq!(user_agent(unset).unwrap(), "MyriadNode/0.1");
    }
    assert_eq!(
        user_agent(Some(" https://example.org/crawler ")).unwrap(),
        "MyriadNode/0.1 (+https://example.org/crawler)"
    );
    assert_eq!(
        user_agent(Some("mailto:crawl@example.org")).unwrap(),
        "MyriadNode/0.1 (+mailto:crawl@example.org)"
    );
}

#[test]
fn user_agent_rejects_a_contact_that_is_no_valid_header() {
    for contact in [
        "https://example.org/\r\nX-Injected: 1",
        "a\nb",
        "tab\there",
        "nul\0",
        "del\u{7f}",
        "c\u{85}1 control",
        "ümlaut.example",
        "https://example.org/(x)",
        "unbalanced)",
    ] {
        let err = user_agent(Some(contact)).unwrap_err();
        assert!(err.contains("MYRIAD_CRAWLER_CONTACT"), "{contact:?}: {err}");
    }
}

/// Every accepted contact gives a user agent the client builder takes, so the startup
/// check is what stands between a bad value and the builder's panic.
#[test]
fn every_accepted_user_agent_builds_a_client() {
    let printable: String = (' '..='~').filter(|c| !matches!(c, '(' | ')')).collect();
    let agent = user_agent(Some(&printable)).unwrap();
    reqwest::header::HeaderValue::from_str(&agent).unwrap();
    client(
        Scope::Public,
        &Ranges::default(),
        Arc::default(),
        &agent,
        false,
    );
}

/// `super::admits` with only local ranges, as a yes or no.
fn admits(scope: Scope, ip: IpAddr, local: &[Cidr]) -> bool {
    let ranges = Ranges {
        local: local.to_vec(),
        ..Ranges::default()
    };
    super::admits(scope, ip, &ranges).is_ok()
}

/// `super::check_url` with only local ranges.
fn check_url(
    url: &Url,
    scope: Scope,
    ip_allowlist: &[IpAddr],
    local: &[Cidr],
) -> Result<(), Refused> {
    let ranges = Ranges {
        local: local.to_vec(),
        ..Ranges::default()
    };
    super::check_url(url, scope, ip_allowlist, &ranges, &RefusalCounts::default())
}

#[test]
fn private_ranges_match_adr_0002() {
    for private in [
        "127.0.0.1",
        "127.255.255.255",
        "10.1.2.3",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "::1",
        "fc00::1",
        "fdff::1",
        "fe80::1",
        "febf::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.0.1",
    ] {
        assert!(is_private(ip(private), &[]), "{private}");
    }
    for public in [
        "8.8.8.8",
        "172.15.255.255",
        "172.32.0.0",
        "192.169.0.1",
        "11.0.0.1",
        "100.64.0.1",
        "2001:db8::1",
        "fec0::1",
        "::ffff:8.8.8.8",
    ] {
        assert!(!is_private(ip(public), &[]), "{public}");
    }
}

#[test]
fn scopes_admit_disjoint_addresses_and_neither_admits_unroutable() {
    assert!(admits(Scope::Public, ip("8.8.8.8"), &[]));
    assert!(!admits(Scope::Private, ip("8.8.8.8"), &[]));
    assert!(admits(Scope::Private, ip("10.0.0.1"), &[]));
    assert!(!admits(Scope::Public, ip("10.0.0.1"), &[]));
    for unroutable in ["0.0.0.0", "::", "224.0.0.1", "255.255.255.255", "ff02::1"] {
        assert!(!admits(Scope::Public, ip(unroutable), &[]), "{unroutable}");
        assert!(!admits(Scope::Private, ip(unroutable), &[]), "{unroutable}");
    }
}

#[test]
fn ipv6_forms_embedding_ipv4_are_judged_by_the_ipv4_address_and_never_crawled_privately() {
    let testbed = [range("10.99.0.0/24")];
    // NAT64, 6to4 and Teredo (server 8.8.8.8 or 10.0.0.1, client inverted in the last 32 bits).
    // Private inside, but reached through a public relay: neither scope.
    for private in [
        "64:ff9b::10.0.0.1",
        "64:ff9b::127.0.0.1",
        "64:ff9b::a9fe:a9fe",
        "2002:c0a8:0101::1",
        "2002:7f00:1::",
        // Server 10.0.0.1, client 10.0.0.2.
        "2001:0:a00:1::f5ff:fffd",
    ] {
        assert!(is_private(ip(private), &[]), "{private}");
        assert!(!admits(Scope::Public, ip(private), &[]), "{private}");
        assert!(!admits(Scope::Private, ip(private), &[]), "{private}");
    }
    // The plain private address stays crawlable privately.
    assert!(admits(Scope::Private, ip("10.0.0.1"), &[]));
    // Teredo with one public and one private address: neither scope.
    for mixed in ["2001:0:a00:1::f7ff:fffe", "2001:0:808:808::f5ff:fffe"] {
        assert!(is_private(ip(mixed), &[]), "{mixed}");
        assert!(!admits(Scope::Public, ip(mixed), &[]), "{mixed}");
        assert!(!admits(Scope::Private, ip(mixed), &[]), "{mixed}");
    }
    for public in [
        "64:ff9b::8.8.8.8",
        "2002:808:808::1",
        // Server 8.8.8.8, client 1.2.3.4.
        "2001:0:808:808::fefd:fcfb",
    ] {
        assert!(!is_private(ip(public), &[]), "{public}");
        assert!(admits(Scope::Public, ip(public), &[]), "{public}");
        assert!(!admits(Scope::Private, ip(public), &[]), "{public}");
    }
    // The testbed exception reaches through the embedding as through the plain address.
    assert!(admits(Scope::Public, ip("64:ff9b::10.99.0.2"), &testbed));
    // Embedded unroutable addresses, and forms without a clear route, are refused by both.
    for refused in [
        "64:ff9b::0.0.0.0",
        "2002:e000:1::",
        "2002:ffff:ffff::",
        "::10.0.0.1",
        "::8.8.8.8",
        "::ffff:0:808:808",
        "64:ff9b:1::808:808",
    ] {
        assert!(!admits(Scope::Public, ip(refused), &[]), "{refused}");
        assert!(!admits(Scope::Private, ip(refused), &[]), "{refused}");
    }
    let url: Url = "http://[64:ff9b::a00:1]/".parse().unwrap();
    assert!(check_url(&url, Scope::Public, &[ip("64:ff9b::a00:1")], &[]).is_err());
}

fn range(s: &str) -> Cidr {
    Cidr::parse_local(s).unwrap()
}

#[test]
fn testbed_range_is_public_to_both_scopes_and_its_neighbours_stay_private() {
    let testbed = [range("10.99.0.0/24")];
    for inside in ["10.99.0.0", "10.99.0.2", "10.99.0.255", "::ffff:10.99.0.2"] {
        assert!(admits(Scope::Public, ip(inside), &testbed), "{inside}");
        assert!(!admits(Scope::Private, ip(inside), &testbed), "{inside}");
    }
    // Same private /16, outside the range.
    for outside in ["10.99.1.2", "10.99.255.1", "10.98.0.2"] {
        assert!(!admits(Scope::Public, ip(outside), &testbed), "{outside}");
        assert!(admits(Scope::Private, ip(outside), &testbed), "{outside}");
    }
    // Without the variable, D0002 applies unchanged.
    assert!(!admits(Scope::Public, ip("10.99.0.2"), &[]));
    assert!(admits(Scope::Private, ip("10.99.0.2"), &[]));
}

#[test]
fn testbed_ip_literal_still_needs_the_allowlist() {
    let testbed = [range("10.99.0.0/24")];
    let url: Url = "http://10.99.0.2:7100/".parse().unwrap();
    assert!(check_url(&url, Scope::Public, &[], &testbed).is_err());
    assert!(check_url(&url, Scope::Public, &[ip("10.99.0.2")], &testbed).is_ok());
    assert!(check_url(&url, Scope::Private, &[], &testbed).is_err());
    assert!(check_url(&url, Scope::Private, &[], &[]).is_ok());
}

#[test]
fn local_ranges_outside_the_private_blocks_or_too_wide_are_refused() {
    for valid in [
        "10.99.0.0/24",
        "10.0.0.0/16",
        "172.16.0.0/16",
        "172.31.255.0/24",
        "192.168.0.0/16",
        "192.168.1.7/32",
        "fd00:99::/48",
        "fc00::/48",
        "fdff:ffff:ffff:ffff::/64",
        "fd12:3456:789a::1/128",
    ] {
        assert_eq!(range(valid).to_string(), valid);
    }
    for invalid in [
        "fd00::/47",
        "fe80::/64",
        "fec0::/48",
        "::1/128",
        "2001:db8::/48",
        "fd00:99::1/48",
    ] {
        assert!(Cidr::parse_local(invalid).is_err(), "{invalid:?}");
    }
    for invalid in [
        "127.0.0.0/8",
        "127.0.0.0/16",
        "127.0.0.1/32",
        "169.254.0.0/16",
        "169.254.169.254/32",
        "8.8.8.0/24",
        "172.32.0.0/16",
        "172.15.0.0/16",
        "100.64.0.0/16",
        "0.0.0.0/16",
        "10.0.0.0/8",
        "10.0.0.0/15",
        "172.16.0.0/12",
        "192.168.0.0/15",
        "0.0.0.0/0",
        "10.99.0.0/33",
        "10.99.0.1/24",
        "10.99.0.0",
        "10.99.0.0/",
        "10.99.0/24",
        "fd00::/8",
        "::ffff:10.99.0.0/120",
        "",
    ] {
        assert!(Cidr::parse_local(invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn check_url_refuses_private_and_unlisted_ip_literals_in_public_scope() {
    let check =
        |url: &str, allow: &[IpAddr]| check_url(&url.parse().unwrap(), Scope::Public, allow, &[]);
    assert!(check("http://127.0.0.1/", &[]).is_err());
    assert!(check("http://[::1]:8080/", &[]).is_err());
    assert!(check("http://[::ffff:7f00:1]/", &[]).is_err());
    // WHATWG parsing turns these spellings into 127.0.0.1 before the check sees them.
    assert!(check("http://2130706433/", &[]).is_err());
    assert!(check("http://0x7f.1/", &[]).is_err());
    assert!(check("http://127.0.0.1/", &[ip("127.0.0.1")]).is_err());
    assert!(check("http://8.8.8.8/", &[]).is_err());
    assert!(check("http://8.8.8.8/", &[ip("8.8.8.8")]).is_ok());
    assert!(check("https://example.org/", &[]).is_ok());
    assert!(check("ftp://example.org/", &[]).is_err());
}

#[test]
fn check_url_in_private_scope_admits_private_literals_only() {
    let check = |url: &str| check_url(&url.parse().unwrap(), Scope::Private, &[], &[]);
    assert!(check("http://127.0.0.1:8080/").is_ok());
    assert!(check("http://192.168.1.1/").is_ok());
    assert!(check("http://8.8.8.8/").is_err());
    assert!(check("http://0.0.0.0/").is_err());
}

fn ranges(local: &[&str], allow: &[&str], deny: &[&str]) -> Ranges {
    let parse = |list: &[&str]| list.iter().map(|s| Cidr::parse(s).unwrap()).collect();
    Ranges {
        local: local.iter().map(|s| range(s)).collect(),
        allow: parse(allow),
        deny: parse(deny),
        allow_hosts: Vec::new(),
        scan: Vec::new(),
    }
}

#[test]
fn allowed_host_names_lift_the_allow_ranges_and_nothing_else() {
    let ranges = Ranges {
        allow_hosts: vec!["outside.example".into(), ".congress.example".into()],
        ..ranges(&["10.99.0.0/24"], &["151.216.0.0/16"], &["203.0.113.0/24"])
    };
    let public = |host: &str, s: &str| admits_host(Scope::Public, host, ip(s), &ranges);
    // Inside the allow ranges, any name.
    assert_eq!(public("anything.test", "151.216.1.1"), Ok(()));
    // Outside them, only the names.
    assert_eq!(public("outside.example", "198.51.100.7"), Ok(()));
    assert_eq!(public("congress.example", "198.51.100.7"), Ok(()));
    assert_eq!(public("www.congress.example", "198.51.100.7"), Ok(()));
    assert_eq!(public("a.b.congress.example", "2001:db8::1"), Ok(()));
    for host in [
        "www.outside.example",
        "notcongress.example",
        "congress.example.evil.test",
        "outside.example.evil.test",
        "other.test",
    ] {
        assert_eq!(
            public(host, "198.51.100.7"),
            Err(Refusal::NotAllowed),
            "{host}"
        );
    }
    // Deny ranges and the scope still win over a name.
    assert_eq!(
        public("outside.example", "203.0.113.5"),
        Err(Refusal::Denied)
    );
    assert_eq!(
        public("outside.example", "64:ff9b::203.0.113.5"),
        Err(Refusal::Denied)
    );
    assert_eq!(
        public("outside.example", "192.168.1.1"),
        Err(Refusal::Scope)
    );
    assert_eq!(public("outside.example", "127.0.0.1"), Err(Refusal::Scope));
    // The private crawl is not touched by the names.
    assert_eq!(
        admits_host(
            Scope::Private,
            "outside.example",
            ip("198.51.100.7"),
            &ranges
        ),
        Err(Refusal::Scope)
    );
}

#[test]
fn allowed_host_entries_are_lowercase_names_with_an_optional_leading_dot() {
    for entry in [
        "example.org",
        ".example.org",
        "nas",
        "xn--bcher-kva.example",
    ] {
        assert_eq!(Ranges::parse_host(entry).as_deref(), Ok(entry));
    }
    for entry in [
        "Example.org",
        "example.org.",
        "example.org:443",
        "*.example.org",
        "http://example.org/",
        "151.216.0.1",
        "[2001:db8::1]",
        ".",
        "",
        "bücher.example",
    ] {
        assert!(Ranges::parse_host(entry).is_err(), "{entry:?}");
    }
}

#[test]
fn a_local_ipv6_range_is_public_and_the_rest_of_fc00_stays_private() {
    let local = [range("fd00:99::/48")];
    assert!(admits(Scope::Public, ip("fd00:99::7"), &local));
    assert!(!admits(Scope::Private, ip("fd00:99::7"), &local));
    assert!(!admits(Scope::Public, ip("fd00:98::7"), &local));
    assert!(admits(Scope::Private, ip("fd00:98::7"), &local));
    assert!(!admits(Scope::Public, ip("fe80::1"), &local));
}

#[test]
fn allow_ranges_bind_the_public_crawl_only_local_ranges_included() {
    use Refusal::NotAllowed;
    let ranges = ranges(&["10.99.0.0/24"], &["151.216.0.0/16", "10.99.0.0/25"], &[]);
    let public = |s: &str| super::admits(Scope::Public, ip(s), &ranges);
    assert_eq!(public("151.216.3.4"), Ok(()));
    assert_eq!(public("8.8.8.8"), Err(NotAllowed));
    assert_eq!(public("2001:db8::1"), Err(NotAllowed));
    // A local address must be allowed too.
    assert_eq!(public("10.99.0.7"), Ok(()));
    assert_eq!(public("10.99.0.200"), Err(NotAllowed));
    // A private address stays refused for its scope first.
    assert_eq!(public("10.1.0.1"), Err(Refusal::Scope));
    // The private crawl ignores the allow ranges.
    assert_eq!(
        super::admits(Scope::Private, ip("10.1.0.1"), &ranges),
        Ok(())
    );
}

#[test]
fn deny_ranges_win_over_allow_and_local_ranges_and_bind_both_crawls() {
    use Refusal::Denied;
    let ranges = ranges(
        &["10.99.0.0/24"],
        &["198.51.100.0/24", "10.99.0.0/24"],
        &[
            "198.51.100.0/26",
            "10.99.0.8/29",
            "192.168.7.0/24",
            "2001:db8:bad::/48",
        ],
    );
    let public = |s: &str| super::admits(Scope::Public, ip(s), &ranges);
    let private = |s: &str| super::admits(Scope::Private, ip(s), &ranges);
    assert_eq!(public("198.51.100.7"), Err(Denied));
    assert_eq!(public("198.51.100.70"), Ok(()));
    assert_eq!(public("10.99.0.9"), Err(Denied));
    assert_eq!(public("10.99.0.2"), Ok(()));
    assert_eq!(private("192.168.7.1"), Err(Denied));
    assert_eq!(private("192.168.8.1"), Ok(()));
    assert_eq!(public("2001:db8:bad::1"), Err(Denied));
    // Deny wins over the scope too, so the count names the operator's range.
    assert_eq!(public("192.168.7.1"), Err(Denied));
}

#[test]
fn embedded_ipv4_addresses_meet_the_deny_and_allow_ranges() {
    use Refusal::{Denied, NotAllowed};
    let deny = ranges(&[], &[], &["198.51.100.0/24"]);
    let allow = ranges(&[], &["198.51.100.0/24"], &[]);
    for embedded in [
        "::ffff:198.51.100.7",
        "64:ff9b::198.51.100.7",
        "2002:c633:6407::1",
        // Teredo with server 198.51.100.7, client 8.8.8.8.
        "2001:0:c633:6407::f7f7:f7f7",
    ] {
        let addr = ip(embedded);
        assert_eq!(
            super::admits(Scope::Public, addr, &deny),
            Err(Denied),
            "{embedded}"
        );
        assert_eq!(
            super::admits(Scope::Private, addr, &deny),
            Err(Denied),
            "{embedded}"
        );
    }
    for embedded in [
        "::ffff:198.51.100.7",
        "64:ff9b::198.51.100.7",
        "2002:c633:6407::1",
    ] {
        assert_eq!(
            super::admits(Scope::Public, ip(embedded), &allow),
            Ok(()),
            "{embedded}"
        );
    }
    // Every embedded address must be allowed; NAT64 of another address is not.
    assert_eq!(
        super::admits(Scope::Public, ip("2001:0:c633:6407::f7f7:f7f7"), &allow),
        Err(NotAllowed)
    );
    assert_eq!(
        super::admits(Scope::Public, ip("64:ff9b::203.0.113.7"), &allow),
        Err(NotAllowed)
    );
}

#[test]
fn ranges_parse_both_families_and_refuse_host_bits_and_mapped_ranges() {
    for valid in [
        "0.0.0.0/0",
        "198.51.100.0/24",
        "2001:db8::/32",
        "::/0",
        "8.8.8.8/32",
    ] {
        assert_eq!(Cidr::parse(valid).unwrap().to_string(), valid);
    }
    for invalid in [
        "198.51.100.1/24",
        "2001:db8::1/32",
        "198.51.100.0/33",
        "2001:db8::/129",
        "::ffff:198.51.100.0/120",
        "198.51.100.0",
        "example.org/24",
        "",
    ] {
        assert!(Cidr::parse(invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn a_scan_range_yields_its_host_addresses_and_ranges_cover_and_overlap_by_prefix() {
    let cidr = |s: &str| Cidr::parse(s).unwrap();
    let hosts = |s: &str| cidr(s).hosts().map(|ip| ip.to_string()).collect::<Vec<_>>();
    assert_eq!(hosts("100.64.0.0/30"), ["100.64.0.1", "100.64.0.2"]);
    assert_eq!(hosts("100.64.0.4/31"), ["100.64.0.4", "100.64.0.5"]);
    assert_eq!(hosts("100.64.0.9/32"), ["100.64.0.9"]);
    assert_eq!(cidr("100.64.0.0/24").hosts().count(), 254);
    assert_eq!(cidr("100.0.0.0/8").hosts().count(), (1 << 24) - 2);
    assert_eq!(cidr("2001:db8::/126").hosts().count(), 0);
    let wide = cidr("151.216.0.0/16");
    assert!(wide.covers(&cidr("151.216.4.0/24")) && wide.covers(&wide));
    assert!(!cidr("151.216.4.0/24").covers(&wide));
    assert!(!wide.covers(&cidr("151.217.0.0/24")));
    assert!(!wide.covers(&cidr("2001:db8::/32")));
    assert!(wide.overlaps(&cidr("151.216.4.7/32")));
    assert!(cidr("151.216.4.7/32").overlaps(&wide));
    assert!(!wide.overlaps(&cidr("151.217.0.0/16")));
}

#[test]
fn ip_literals_inside_the_scan_ranges_need_no_allowlist_entry() {
    let ranges = Ranges {
        scan: vec![Cidr::parse("151.216.4.0/24").unwrap()],
        ..ranges(&[], &["151.216.0.0/16"], &[])
    };
    let check = |s: &str| {
        super::check_url(
            &Url::parse(s).unwrap(),
            Scope::Public,
            &[],
            &ranges,
            &RefusalCounts::default(),
        )
    };
    assert!(check("http://151.216.4.7:8080/").is_ok());
    let err = check("http://151.216.5.7/").unwrap_err();
    assert!(err.message.contains("MYRIAD_IP_ALLOWLIST"), "{err}");
}

#[test]
fn refused_ip_literals_are_counted_by_reason_and_need_the_allowlist_still() {
    let ranges = ranges(&[], &["198.51.100.0/24"], &["198.51.100.0/26"]);
    let counts = RefusalCounts::default();
    let check = |url: &str, allowlist: &[IpAddr]| {
        super::check_url(
            &url.parse().unwrap(),
            Scope::Public,
            allowlist,
            &ranges,
            &counts,
        )
        .map_err(|refused| refused.reason)
    };
    assert_eq!(
        check("http://198.51.100.7/", &[]),
        Err(Some(Refusal::Denied))
    );
    assert_eq!(
        check("http://203.0.113.7/", &[]),
        Err(Some(Refusal::NotAllowed))
    );
    assert_eq!(check("http://127.0.0.1/", &[]), Err(Some(Refusal::Scope)));
    // Allowed by range, but an IP literal still needs MYRIAD_IP_ALLOWLIST (rule 4).
    assert_eq!(check("http://198.51.100.70/", &[]), Err(None));
    assert_eq!(
        check("http://198.51.100.70/", &[ip("198.51.100.70")]),
        Ok(())
    );
    assert_eq!(check("http://allowed.example/", &[]), Ok(()));
    assert_eq!(
        counts.get(),
        Refusals {
            private: 1,
            not_allowed: 1,
            denied: 1
        }
    );
}
