//! Startup warnings about the configured settings.

use crate::crawl::{Config, KIB, MAX_PAGE_BYTES};
use crate::net::Cidr;

/// Startup warnings of D0009, D0019 and D0097: the configured address ranges, a fetch time too
/// short for a full page at one worker's share of the bandwidth, and unverified certificates.
pub(crate) fn warn_about(config: &Config) {
    if config.accept_unverified_tls {
        tracing::warn!(
            "MYRIAD_ACCEPT_UNVERIFIED_TLS is on: server certificates are not verified, so anyone on \
             the network path can answer in a host's name; pages are indexed all the same"
        );
    }
    let ranges = &config.ranges;
    for (name, list, effect) in [
        (
            "MYRIAD_LOCAL_CIDRS",
            &ranges.local,
            "treated as public by both crawls",
        ),
        (
            "MYRIAD_ALLOW_CIDRS",
            &ranges.allow,
            "the only addresses the public crawl connects to",
        ),
        (
            "MYRIAD_DENY_CIDRS and MYRIAD_DENY_CIDRS_FILE",
            &ranges.deny,
            "never connected to by either crawl",
        ),
    ] {
        if !list.is_empty() {
            tracing::warn!("{name}: {} {effect}", listed(list));
        }
    }
    if !ranges.scan.is_empty() {
        let ports: Vec<String> = config.scan_ports.iter().map(u16::to_string).collect();
        tracing::warn!(
            "MYRIAD_SCAN_CIDRS: {} probed on ports {} at {} connections per second, every {} s; \
             switch the scan on only with the network operators' consent",
            listed(&ranges.scan),
            ports.join(","),
            config.scan_rate,
            config.scan_interval.as_secs()
        );
    }
    if !ranges.allow_hosts.is_empty() {
        if ranges.allow.is_empty() {
            tracing::warn!(
                "MYRIAD_ALLOW_HOSTS has no effect without MYRIAD_ALLOW_CIDRS: the public crawl \
                 connects to every public address already"
            );
        } else {
            tracing::warn!(
                "MYRIAD_ALLOW_HOSTS: {} also connected to by the public crawl, outside \
                 MYRIAD_ALLOW_CIDRS",
                ranges.allow_hosts.join(", ")
            );
        }
    }
    let workers = config.public_workers.get() + config.private_workers.get();
    let share = f64::from(config.bandwidth_kib_per_sec.get()) / workers as f64;
    let needed = (MAX_PAGE_BYTES / KIB) as f64 / share;
    if needed > config.fetch_timeout.as_secs_f64() {
        tracing::warn!(
            "a {} MiB page needs about {needed:.0} s at one of {workers} workers' share of {} KiB/s, \
             longer than MYRIAD_FETCH_TIMEOUT_SECS={}; such pages will be cut off",
            MAX_PAGE_BYTES / KIB / KIB,
            config.bandwidth_kib_per_sec,
            config.fetch_timeout.as_secs()
        );
    }
}

/// The first ranges of `list`, and how many more there are, as a deny feed can hold thousands.
fn listed(list: &[Cidr]) -> String {
    const SHOWN: usize = 10;
    let shown: Vec<String> = list.iter().take(SHOWN).map(ToString::to_string).collect();
    match list.len().saturating_sub(SHOWN) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::config_from;

    /// Collects the fields of every event as debug text.
    struct Lines(std::sync::Mutex<Vec<String>>);

    impl tracing::field::Visit for &Lines {
        fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.lock().unwrap().push(format!("{value:?}"));
        }
    }

    impl tracing::Subscriber for &'static Lines {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(&mut &**self);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn unverified_tls_is_0_1_true_or_false_and_warned_about_at_startup() {
        let warnings = |config: &Config| {
            let lines: &'static Lines = Box::leak(Box::new(Lines(Default::default())));
            tracing::subscriber::with_default(lines, || warn_about(config));
            lines.0.lock().unwrap().clone()
        };
        for value in ["", "  ", "0", " false"] {
            let config = config_from(&[("MYRIAD_ACCEPT_UNVERIFIED_TLS", value)]).unwrap();
            assert!(!config.accept_unverified_tls, "{value:?}");
            assert_eq!(warnings(&config), Vec::<String>::new(), "{value:?}");
        }
        for value in [" 1 ", "true"] {
            let config = config_from(&[("MYRIAD_ACCEPT_UNVERIFIED_TLS", value)]).unwrap();
            assert!(config.accept_unverified_tls);
            let lines = warnings(&config);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines[0].starts_with(
                    "MYRIAD_ACCEPT_UNVERIFIED_TLS is on: server certificates are not verified"
                ),
                "{lines:?}"
            );
        }
        for value in ["yes", "on", "11", "TRUE"] {
            let err = config_from(&[("MYRIAD_ACCEPT_UNVERIFIED_TLS", value)]).unwrap_err();
            assert!(err.contains("MYRIAD_ACCEPT_UNVERIFIED_TLS"), "{err}");
        }
    }

    #[test]
    fn allowed_host_names_are_read_and_warned_about_without_allow_ranges() {
        let warnings = |config: &Config| {
            let lines: &'static Lines = Box::leak(Box::new(Lines(Default::default())));
            tracing::subscriber::with_default(lines, || warn_about(config));
            lines.0.lock().unwrap().clone()
        };
        let alone =
            config_from(&[("MYRIAD_ALLOW_HOSTS", " outside.example, .congress.example ")]).unwrap();
        assert_eq!(
            alone.ranges.allow_hosts,
            ["outside.example", ".congress.example"]
        );
        let lines = warnings(&alone);
        assert!(
            lines.iter().any(|line| line
                .starts_with("MYRIAD_ALLOW_HOSTS has no effect without MYRIAD_ALLOW_CIDRS")),
            "{lines:?}"
        );
        let with_ranges = config_from(&[
            ("MYRIAD_ALLOW_HOSTS", "outside.example"),
            ("MYRIAD_ALLOW_CIDRS", "151.216.0.0/16"),
        ])
        .unwrap();
        let lines = warnings(&with_ranges);
        assert!(
            lines
                .iter()
                .any(|line| line
                    .starts_with("MYRIAD_ALLOW_HOSTS: outside.example also connected to")),
            "{lines:?}"
        );
        assert!(
            config_from(&[("MYRIAD_ALLOW_HOSTS", " ")])
                .unwrap()
                .ranges
                .allow_hosts
                .is_empty()
        );
        for value in [
            ",",
            "Outside.example",
            "*.example.org",
            "10.0.0.1",
            "a.test:80",
        ] {
            let err = config_from(&[("MYRIAD_ALLOW_HOSTS", value)]).unwrap_err();
            assert!(err.contains("MYRIAD_ALLOW_HOSTS"), "{err}");
        }
    }

    #[test]
    fn a_long_range_list_is_logged_shortened() {
        let ranges: Vec<Cidr> = (0..25)
            .map(|n| Cidr::parse(&format!("203.0.{n}.0/24")).unwrap())
            .collect();
        let line = listed(&ranges);
        assert!(line.starts_with("203.0.0.0/24, 203.0.1.0/24"), "{line}");
        assert!(line.ends_with("203.0.9.0/24 and 15 more"), "{line}");
        assert_eq!(listed(&ranges[..2]), "203.0.0.0/24, 203.0.1.0/24");
    }
}
