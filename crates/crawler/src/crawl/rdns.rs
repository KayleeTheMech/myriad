//! Reverse DNS for the seed scan: one PTR query over UDP to the system's first name
//! server, without a resolver library. The scan accepts a name only once it resolves forward to
//! the same address (`Crawler::host_name`), so a forged or stale answer costs nothing but the
//! name.

use std::hash::{BuildHasher, RandomState};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;

/// A name server that does not answer within this leaves the host by its address.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
/// RFC 1035's limit of a name.
const MAX_NAME_BYTES: usize = 255;
/// Compression pointers followed in one name; a loop of pointers ends here.
const MAX_POINTERS: usize = 16;
const TYPE_PTR: u16 = 12;
const CLASS_IN: u16 = 1;

/// The PTR names of `ip`, lowercase without the trailing dot; empty when there are none or no
/// name server answered. Tests use the resolver seam's names instead.
#[cfg_attr(test, allow(dead_code))]
pub async fn ptr_names(ip: Ipv4Addr) -> Vec<String> {
    let Some(server) =
        name_server(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default())
    else {
        return Vec::new();
    };
    query(server, ip).await.unwrap_or_default()
}

/// The first `nameserver` of a resolv.conf, on port 53.
fn name_server(resolv_conf: &str) -> Option<SocketAddr> {
    resolv_conf.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some("nameserver"))
            .then(|| words.next()?.parse::<IpAddr>().ok())
            .flatten()
            .map(|ip| SocketAddr::new(ip, 53))
    })
}

/// Asks `server` for the PTR records of `ip`. `None` on a timeout, an error or an answer to
/// another question.
pub(super) async fn query(server: SocketAddr, ip: Ipv4Addr) -> Option<Vec<String>> {
    let local: SocketAddr = if server.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let socket = UdpSocket::bind(local).await.ok()?;
    // Connected, so datagrams from other addresses are dropped by the kernel.
    socket.connect(server).await.ok()?;
    let id = RandomState::new().hash_one(ip) as u16;
    socket.send(&ptr_query(id, ip)).await.ok()?;
    let mut buffer = [0u8; 1500];
    tokio::time::timeout(QUERY_TIMEOUT, async {
        loop {
            let n = socket.recv(&mut buffer).await.ok()?;
            // A late answer to an earlier question is skipped.
            if let Some(names) = ptr_answer(&buffer[..n], id) {
                return Some(names);
            }
        }
    })
    .await
    .ok()?
}

/// A recursive query for `d.c.b.a.in-addr.arpa` PTR.
pub(super) fn ptr_query(id: u16, ip: Ipv4Addr) -> Vec<u8> {
    let mut packet = Vec::with_capacity(48);
    packet.extend_from_slice(&id.to_be_bytes());
    // Recursion desired; one question.
    packet.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    let [a, b, c, d] = ip.octets();
    for label in [d, c, b, a]
        .iter()
        .map(u8::to_string)
        .chain(["in-addr".into(), "arpa".into()])
    {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.push(0);
    packet.extend_from_slice(&TYPE_PTR.to_be_bytes());
    packet.extend_from_slice(&CLASS_IN.to_be_bytes());
    packet
}

/// The PTR names of a response to query `id`: empty for "no such name"; `None` for a response
/// to another query or one that cannot be read.
pub(super) fn ptr_answer(packet: &[u8], id: u16) -> Option<Vec<String>> {
    let u16_at = |at: usize| Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]));
    let flags = u16_at(2)?;
    if u16_at(0)? != id || flags & 0x8000 == 0 {
        return None;
    }
    if flags & 0x000f != 0 {
        return Some(Vec::new());
    }
    let (questions, answers) = (u16_at(4)?, u16_at(6)?);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(packet, at)? + 4;
    }
    let mut names = Vec::new();
    for _ in 0..answers {
        at = skip_name(packet, at)?;
        let (kind, class, length) = (u16_at(at)?, u16_at(at + 2)?, usize::from(u16_at(at + 8)?));
        let data = at + 10;
        if kind == TYPE_PTR
            && class == CLASS_IN
            && let Some(name) = read_name(packet, data).filter(|name| host_name(name))
        {
            names.push(name);
        }
        at = data + length;
    }
    Some(names)
}

/// The offset after the name at `at`.
fn skip_name(packet: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let length = *packet.get(at)?;
        match length {
            0 => return Some(at + 1),
            // A pointer ends the name in place.
            l if l & 0xc0 == 0xc0 => return Some(at + 2),
            l => at += 1 + usize::from(l),
        }
    }
}

/// The name at `at`, following compression pointers, lowercase without the trailing dot.
fn read_name(packet: &[u8], mut at: usize) -> Option<String> {
    let mut name = String::new();
    let mut pointers = 0;
    loop {
        let length = *packet.get(at)?;
        if length == 0 {
            break;
        }
        if length & 0xc0 == 0xc0 {
            pointers += 1;
            if pointers > MAX_POINTERS {
                return None;
            }
            at = usize::from(u16::from_be_bytes([length & 0x3f, *packet.get(at + 1)?]));
            continue;
        }
        let label = packet.get(at + 1..at + 1 + usize::from(length))?;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(std::str::from_utf8(label).ok()?);
        if name.len() > MAX_NAME_BYTES {
            return None;
        }
        at += 1 + usize::from(length);
    }
    Some(name.to_ascii_lowercase())
}

/// Letters, digits and hyphens in dot-separated labels: a name a URL can carry as its host.
fn host_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response to `query` with the given rcode and PTR names, the first name written out
    /// and later ones ending in a pointer to its domain, as servers compress them.
    fn response(query: &[u8], rcode: u8, names: &[&str]) -> Vec<u8> {
        let mut packet = query.to_vec();
        packet[2] = 0x81;
        packet[3] = 0x80 | rcode;
        packet[6..8].copy_from_slice(&(names.len() as u16).to_be_bytes());
        let mut domain_at = None;
        for name in names {
            // The question's name, by pointer.
            packet.extend_from_slice(&[0xc0, 12]);
            packet.extend_from_slice(&TYPE_PTR.to_be_bytes());
            packet.extend_from_slice(&CLASS_IN.to_be_bytes());
            packet.extend_from_slice(&3600u32.to_be_bytes());
            let mut data = Vec::new();
            let (host, domain) = name.split_once('.').unwrap();
            data.push(host.len() as u8);
            data.extend_from_slice(host.as_bytes());
            match domain_at {
                Some(offset) => data.extend_from_slice(&[0xc0, offset]),
                None => {
                    domain_at = Some((packet.len() + 2 + data.len()) as u8);
                    for label in domain.split('.') {
                        data.push(label.len() as u8);
                        data.extend_from_slice(label.as_bytes());
                    }
                    data.push(0);
                }
            }
            packet.extend_from_slice(&(data.len() as u16).to_be_bytes());
            packet.extend_from_slice(&data);
        }
        packet
    }

    /// A name server on 127.0.0.1 answering each query with `answer(query)`.
    async fn server(answer: fn(&[u8]) -> Vec<Vec<u8>>) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0u8; 512];
            while let Ok((n, from)) = socket.recv_from(&mut buffer).await {
                for reply in answer(&buffer[..n]) {
                    socket.send_to(&reply, from).await.unwrap();
                }
            }
        });
        address
    }

    #[test]
    fn the_query_asks_for_the_reversed_address_in_in_addr_arpa() {
        let packet = ptr_query(0x1234, Ipv4Addr::new(151, 216, 3, 4));
        assert_eq!(&packet[..12], [0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        let name: Vec<u8> = [
            &[1u8, b'4', 1, b'3', 3][..],
            b"216",
            &[3],
            b"151",
            &[7],
            b"in-addr",
            &[4],
            b"arpa",
            &[0, 0, 12, 0, 1],
        ]
        .concat();
        assert_eq!(&packet[12..], name);
    }

    #[tokio::test]
    async fn names_come_back_lowercase_and_a_late_answer_to_another_query_is_skipped() {
        let address = server(|query| {
            let mut stale = response(query, 0, &["old.example.test"]);
            stale[0] ^= 0xff;
            vec![
                stale,
                response(
                    query,
                    0,
                    &["Stage.Congress.Example", "noc.congress.example"],
                ),
            ]
        })
        .await;
        let names = query(address, Ipv4Addr::new(151, 216, 3, 4)).await.unwrap();
        assert_eq!(names, ["stage.congress.example", "noc.congress.example"]);
    }

    #[tokio::test]
    async fn no_such_name_is_no_name_and_unusable_names_are_dropped() {
        let nxdomain = server(|query| vec![response(query, 3, &[])]).await;
        assert_eq!(
            query(nxdomain, Ipv4Addr::new(10, 0, 0, 1)).await,
            Some(Vec::new())
        );
        let odd =
            server(|query| vec![response(query, 0, &["under_score.example", "-x.example"])]).await;
        assert_eq!(
            query(odd, Ipv4Addr::new(10, 0, 0, 1)).await,
            Some(Vec::new())
        );
    }

    #[test]
    fn a_pointer_loop_or_a_cut_packet_reads_as_nothing() {
        let query = ptr_query(7, Ipv4Addr::new(10, 0, 0, 1));
        let mut looped = response(&query, 0, &["a.example.test"]);
        // The answer's data starts with a pointer to itself.
        let data = looped.len() - "a.example.test".len() - 2;
        looped[data] = 0xc0;
        looped[data + 1] = data as u8;
        assert_eq!(ptr_answer(&looped, 7), Some(Vec::new()));
        let whole = response(&query, 0, &["a.example.test"]);
        assert_eq!(ptr_answer(&whole[..whole.len() - 3], 7), Some(Vec::new()));
        assert_eq!(ptr_answer(&whole[..5], 7), None);
    }

    #[test]
    fn the_first_name_server_of_resolv_conf_is_asked() {
        let conf = "# comment\nsearch lan\nnameserver 10.89.0.1\nnameserver 8.8.8.8\n";
        assert_eq!(name_server(conf), Some("10.89.0.1:53".parse().unwrap()));
        assert_eq!(
            name_server("nameserver fd00::1"),
            Some("[fd00::1]:53".parse().unwrap())
        );
        assert_eq!(name_server("nameserver bogus\n"), None);
        assert_eq!(name_server(""), None);
    }
}
