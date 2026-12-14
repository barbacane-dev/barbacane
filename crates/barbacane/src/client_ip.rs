//! The client address a request is attributed to.
//!
//! The TCP peer, unless it is a trusted proxy (`--trusted-proxies`): then the
//! address the proxy chain reports in `X-Forwarded-For` or `Forwarded`
//! (`--client-ip-header`), read right to left past the trusted hops.
//!
//! The scheme and host the client used ([`resolve_forwarded`]) follow the same
//! trust: the listener's and the request's own, unless the peer is a trusted
//! proxy that reports them.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

use ipnet::IpNet;

/// The header a trusted proxy chain reports the client in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClientIpHeader {
    /// `X-Forwarded-For: client, proxy1, proxy2`.
    #[default]
    XForwardedFor,
    /// `Forwarded: for=client, for=proxy1` (RFC 7239).
    Forwarded,
}

impl ClientIpHeader {
    /// The header's name, lowercase.
    pub fn name(self) -> &'static str {
        match self {
            Self::XForwardedFor => "x-forwarded-for",
            Self::Forwarded => "forwarded",
        }
    }
}

impl FromStr for ClientIpHeader {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "x-forwarded-for" => Ok(Self::XForwardedFor),
            "forwarded" => Ok(Self::Forwarded),
            _ => Err("expected x-forwarded-for or forwarded".to_string()),
        }
    }
}

/// The networks whose connections may report a client address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedProxies {
    networks: Vec<IpNet>,
    header: ClientIpHeader,
}

impl TrustedProxies {
    /// No trusted proxy: every request is attributed to its TCP peer.
    pub fn none() -> Self {
        Self::default()
    }

    /// `networks`, comma-separated addresses or CIDR ranges, reporting the
    /// client in `header`. An empty list trusts nothing.
    pub fn parse(networks: &str, header: ClientIpHeader) -> Result<Self, String> {
        Ok(networks.parse::<Self>()?.with_header(header))
    }

    /// The same networks, reporting the client in `header`.
    pub fn with_header(self, header: ClientIpHeader) -> Self {
        Self { header, ..self }
    }

    /// The header the client is read from.
    pub fn header(&self) -> ClientIpHeader {
        self.header
    }

    /// The trusted networks, comma-separated.
    pub fn networks(&self) -> String {
        self.networks
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Whether any proxy is trusted.
    pub fn is_empty(&self) -> bool {
        self.networks.is_empty()
    }

    /// Whether a connection from `ip` may report the client.
    pub fn trusts(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.networks.iter().any(|net| net.contains(&ip))
    }

    /// [`Self::client_ip`] over the configured header's raw values. A hop
    /// holding a byte outside visible ASCII is unreadable; the hops to its
    /// right are still read, so a client's unreadable value ahead of the
    /// address a trusted proxy appends to the same line cannot hide that
    /// address.
    pub fn client_ip_of_values<'a>(
        &self,
        peer: IpAddr,
        values: impl Iterator<Item = &'a [u8]>,
    ) -> IpAddr {
        let decoded: Vec<String> = values
            .map(|value| {
                String::from_utf8_lossy(value)
                    .chars()
                    .map(|c| {
                        if c.is_ascii_graphic() || c == ' ' || c == '\t' {
                            c
                        } else {
                            '\u{fffd}'
                        }
                    })
                    .collect()
            })
            .collect();
        self.client_ip(peer, decoded.iter().map(String::as_str))
    }

    /// The client address of a request from `peer` carrying `reported`, the
    /// values of the configured header in the order received.
    ///
    /// `peer` unless it is trusted. Behind a trusted peer, the reported hops are
    /// read from the right: the first one that is not trusted is the client,
    /// and the left-most when all are. A hop that is not an address (`unknown`,
    /// an obfuscated identifier) ends the walk at the trusted hop to its right.
    pub fn client_ip<'a>(&self, peer: IpAddr, reported: impl Iterator<Item = &'a str>) -> IpAddr {
        let mut client = peer.to_canonical();
        if !self.trusts(client) {
            return client;
        }
        let hops: Vec<&str> = reported
            .flat_map(|value| split_hops(value, self.header))
            .collect();
        for hop in hops.into_iter().rev() {
            let Some(ip) = hop_address(hop, self.header) else {
                break;
            };
            client = ip;
            if !self.trusts(ip) {
                break;
            }
        }
        client
    }
}

/// How a request reached the gateway.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Arrival {
    /// The listener terminates TLS.
    pub tls: bool,
    /// The TCP peer is a trusted proxy that reports in `X-Forwarded-*`
    /// (`--client-ip-header x-forwarded-for`), so the scheme and host it
    /// reports are kept. A proxy reporting in `Forwarded` is not read here.
    pub via_trusted_proxy: bool,
    /// The trace a client's `traceparent` names is continued: its TCP peer is
    /// a trusted proxy, in any header mode, or the data plane runs with
    /// `--trust-client-trace-context`.
    pub trace_context_trusted: bool,
}

/// Sets `x-forwarded-proto` and `x-forwarded-host` in `headers` to the scheme
/// and host the client used, which is what plugins and upstreams see.
///
/// Behind a trusted proxy, the values it sent are kept: the left-most of a
/// comma-separated list, a scheme only when it is `http` or `https`, and a host
/// only when it is `host[:port]`.
/// Otherwise, and where the proxy sent none, the scheme is the listener's and
/// the host is the request target's `authority` (an absolute-form target, or
/// `:authority` on HTTP/2), which RFC 9112 §3.2.2 puts before `Host`, else the
/// `Host` header. Without a host, `x-forwarded-host` is removed.
pub fn resolve_forwarded(
    headers: &mut HashMap<String, String>,
    arrival: Arrival,
    authority: Option<&str>,
) {
    let reported = |name: &str| {
        headers
            .get(name)
            .filter(|_| arrival.via_trusted_proxy)
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let scheme = reported("x-forwarded-proto")
        .map(|scheme| scheme.to_ascii_lowercase())
        .filter(|scheme| scheme == "http" || scheme == "https")
        .unwrap_or_else(|| if arrival.tls { "https" } else { "http" }.to_string());
    let host = reported("x-forwarded-host")
        .filter(|host| is_host_and_port(host))
        .or_else(|| authority.map(str::to_string))
        .or_else(|| headers.get("host").cloned());

    headers.insert("x-forwarded-proto".to_string(), scheme);
    match host {
        Some(host) => headers.insert("x-forwarded-host".to_string(), host),
        None => headers.remove("x-forwarded-host"),
    };
}

/// Why the host a request names is refused, if it is (RFC 9112 §3.2, RFC 9113
/// §8.3.1): an HTTP/1.1 request without `Host`, any request with more than
/// one, a `Host` or target `authority` that is not `host[:port]`, and on
/// HTTP/2 a `host` header that names another host than `:authority`.
/// `requires_host` is true for HTTP/1.1, `http2` for HTTP/2.
pub fn host_refusal(
    requires_host: bool,
    http2: bool,
    authority: Option<&str>,
    hosts: &[&[u8]],
) -> Option<&'static str> {
    if hosts.len() > 1 {
        return Some("the request has more than one Host header");
    }
    let host = match hosts.first() {
        Some(value) => match std::str::from_utf8(value) {
            Ok(host) if is_host_and_port(host) => Some(host),
            _ => return Some("the Host header is not a host and port"),
        },
        None => None,
    };
    if let Some(authority) = authority {
        if !is_host_and_port(authority) {
            return Some("the request target's authority is not a host and port");
        }
        if http2 && host.is_some_and(|host| !host.eq_ignore_ascii_case(authority)) {
            return Some("the host header names another host than :authority");
        }
    } else if requires_host && host.is_none() {
        return Some("the request has no Host header");
    }
    None
}

/// Whether `value` is `host[:port]` (RFC 3986 §3.2.2): a bracketed IP literal,
/// or a name of letters, digits, `-`, `.`, `_` and `~` that is not only dots,
/// then an optional port of up to five digits. Userinfo, a path, spaces and
/// other characters are refused.
fn is_host_and_port(value: &str) -> bool {
    let (host_ok, rest) = match value.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((literal, rest)) => (
                !literal.is_empty()
                    && literal
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.'),
                rest,
            ),
            None => return false,
        },
        None => {
            let (host, rest) = value.rfind(':').map_or((value, ""), |i| value.split_at(i));
            (
                !host.is_empty()
                    && !host.bytes().all(|b| b == b'.')
                    && host.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
                    }),
                rest,
            )
        }
    };
    let port_ok = match rest.strip_prefix(':') {
        None => rest.is_empty(),
        Some(port) => {
            port.len() <= 5
                && port.bytes().all(|b| b.is_ascii_digit())
                && (port.is_empty() || port.parse::<u32>().is_ok_and(|p| p <= 65535))
        }
    };
    host_ok && port_ok
}

/// Comma-separated addresses or CIDR ranges, reporting the client in
/// `X-Forwarded-For`. An empty list trusts nothing.
impl FromStr for TrustedProxies {
    type Err = String;

    fn from_str(networks: &str) -> Result<Self, String> {
        let networks = networks
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(parse_network)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            networks,
            header: ClientIpHeader::default(),
        })
    }
}

/// An address (`10.0.0.7`, `::1`), or a CIDR range (`10.0.0.0/8`). An
/// IPv4-mapped range (`::ffff:10.0.0.0/104`) is the IPv4 range it maps, as
/// peers are compared in canonical form.
fn parse_network(entry: &str) -> Result<IpNet, String> {
    if let Ok(net) = entry.parse::<IpNet>() {
        return Ok(match net {
            IpNet::V6(v6) => match v6.addr().to_ipv4_mapped() {
                Some(v4) => {
                    let prefix = v6.prefix_len().checked_sub(96).ok_or_else(|| {
                        format!("{entry} is wider than the IPv4-mapped range ::ffff:0:0/96")
                    })?;
                    IpNet::new(IpAddr::V4(v4), prefix).map_err(|e| format!("{entry}: {e}"))?
                }
                None => net,
            },
            IpNet::V4(_) => net,
        }
        .trunc());
    }
    entry
        .parse::<IpAddr>()
        .map(|ip| IpNet::from(ip.to_canonical()))
        .map_err(|_| format!("{entry} is not an IP address or a CIDR range"))
}

/// The hops of one header value: comma-separated, and for `Forwarded`, the
/// elements' `for` parameters.
fn split_hops(value: &str, header: ClientIpHeader) -> Vec<&str> {
    match header {
        ClientIpHeader::XForwardedFor => value.split(',').map(str::trim).collect(),
        ClientIpHeader::Forwarded => value
            .split(',')
            .map(|element| {
                element
                    .split(';')
                    .filter_map(|pair| pair.split_once('='))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case("for"))
                    .map_or("", |(_, node)| node.trim())
            })
            .collect(),
    }
}

/// The address a hop names: `192.0.2.7`, `192.0.2.7:4711`, `2001:db8::1`,
/// `[2001:db8::1]:4711`, quoted in `Forwarded`.
fn hop_address(hop: &str, header: ClientIpHeader) -> Option<IpAddr> {
    let hop = match header {
        ClientIpHeader::Forwarded => hop.trim_matches('"'),
        ClientIpHeader::XForwardedFor => hop,
    };
    hop.parse::<IpAddr>()
        .or_else(|_| hop.parse::<SocketAddr>().map(|addr| addr.ip()))
        .or_else(|_| {
            hop.strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .ok_or(())
                .and_then(|inner| inner.parse::<IpAddr>().map_err(|_| ()))
        })
        .ok()
        .map(|ip| ip.to_canonical())
}

/// Whether a listener answers a request for `host` (the target's authority
/// or `Host`, with any port): an IP address, `localhost` or a name under it,
/// or a name `allowed` lists. A page whose name an attacker rebinds to the
/// listener's address is refused: its requests carry that name. A request
/// without one comes from no browser and is answered.
pub fn host_is_local_or_listed(host: Option<&str>, allowed: &[String]) -> bool {
    let Some(host) = host else {
        return true;
    };
    if host.starts_with('[') {
        return host
            .find(']')
            .is_some_and(|end| host[1..end].parse::<std::net::Ipv6Addr>().is_ok());
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let name = name.trim_end_matches('.');
    name.parse::<std::net::Ipv4Addr>().is_ok()
        || name.eq_ignore_ascii_case("localhost")
        || name.to_ascii_lowercase().ends_with(".localhost")
        || allowed.iter().any(|a| a.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_listener_answers_only_for_addresses_localhost_and_listed_names() {
        let listed = vec!["metrics.internal".to_string()];
        for host in [
            None,
            Some("127.0.0.1"),
            Some("127.0.0.1:8081"),
            Some("10.1.2.3:9000"),
            Some("[::1]:8081"),
            Some("localhost:8081"),
            Some("LocalHost"),
            Some("app.localhost:8080"),
            Some("metrics.internal:8081"),
            Some("Metrics.Internal."),
        ] {
            assert!(host_is_local_or_listed(host, &listed), "{host:?}");
        }
        for host in [
            "attacker.example",
            "attacker.example:8081",
            "127.0.0.1.nip.attacker.example",
            "localhost.attacker.example",
            "[::1",
            "2130706433",
        ] {
            assert!(!host_is_local_or_listed(Some(host), &listed), "{host}");
        }
    }

    use super::*;

    fn ip(value: &str) -> IpAddr {
        value.parse().unwrap()
    }

    fn xff(networks: &str) -> TrustedProxies {
        TrustedProxies::parse(networks, ClientIpHeader::XForwardedFor).unwrap()
    }

    fn resolve(proxies: &TrustedProxies, peer: &str, values: &[&str]) -> String {
        proxies
            .client_ip(ip(peer), values.iter().copied())
            .to_string()
    }

    #[test]
    fn an_unreadable_hop_does_not_hide_the_hops_to_its_right() {
        let proxies = xff("10.0.0.0/8");
        let client = |values: &[&[u8]]| {
            proxies
                .client_ip_of_values(ip("10.0.0.2"), values.iter().copied())
                .to_string()
        };
        // A trusted proxy appended the client to the client's own value.
        assert_eq!(client(&[b"\xff, 198.51.100.7"]), "198.51.100.7");
        assert_eq!(client(&[b"1.2.3.4\xff, 198.51.100.7"]), "198.51.100.7");
        assert_eq!(client(&[b"\x80, 8.8.8.8, 198.51.100.7"]), "198.51.100.7");
        assert_eq!(client(&[b"\xc3\xa9, 198.51.100.7"]), "198.51.100.7");
        // Reached through trusted hops only, an unreadable hop ends the walk.
        assert_eq!(client(&[b"\xff, 10.0.0.3"]), "10.0.0.3");
    }

    #[test]
    fn without_trusted_proxies_the_peer_is_the_client() {
        let none = TrustedProxies::none();
        assert!(none.is_empty());
        assert_eq!(resolve(&none, "10.0.0.1", &["198.51.100.7"]), "10.0.0.1");
        assert_eq!(resolve(&none, "::ffff:10.0.0.1", &[]), "10.0.0.1");
    }

    #[test]
    fn an_untrusted_peer_cannot_report_a_client() {
        let proxies = xff("10.0.0.0/8");
        assert_eq!(
            resolve(&proxies, "203.0.113.9", &["198.51.100.7"]),
            "203.0.113.9"
        );
    }

    #[test]
    fn behind_trusted_proxies_the_rightmost_untrusted_hop_is_the_client() {
        let proxies = xff("10.0.0.0/8, 192.168.1.7");
        // A client-written hop on the left is not believed.
        assert_eq!(
            resolve(
                &proxies,
                "10.1.2.3",
                &["1.1.1.1, 198.51.100.7, 192.168.1.7"]
            ),
            "198.51.100.7"
        );
        // Several header lines are one list, in order.
        assert_eq!(
            resolve(
                &proxies,
                "10.1.2.3",
                &["1.1.1.1, 198.51.100.7", "192.168.1.7"]
            ),
            "198.51.100.7"
        );
        // Every hop trusted: the left-most.
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["10.9.9.9, 192.168.1.7"]),
            "10.9.9.9"
        );
        // No header: the peer.
        assert_eq!(resolve(&proxies, "10.1.2.3", &[]), "10.1.2.3");
    }

    #[test]
    fn a_hop_that_is_not_an_address_ends_the_walk_at_the_trusted_hop() {
        let proxies = xff("10.0.0.0/8");
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["198.51.100.7, unknown, 10.4.4.4"]),
            "10.4.4.4"
        );
        assert_eq!(resolve(&proxies, "10.1.2.3", &["garbage"]), "10.1.2.3");
        assert_eq!(resolve(&proxies, "10.1.2.3", &[""]), "10.1.2.3");
    }

    #[test]
    fn hops_with_ports_brackets_and_mapped_addresses_are_read() {
        let proxies = xff("10.0.0.0/8, 2001:db8:ffff::/48");
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["198.51.100.7:4711"]),
            "198.51.100.7"
        );
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["[2001:db8::1]:4711"]),
            "2001:db8::1"
        );
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["[2001:db8::1]"]),
            "2001:db8::1"
        );
        assert_eq!(
            resolve(&proxies, "2001:db8:ffff::5", &["::ffff:198.51.100.7"]),
            "198.51.100.7"
        );
        // A mapped peer is matched against an IPv4 range.
        assert_eq!(
            resolve(&proxies, "::ffff:10.1.2.3", &["198.51.100.7"]),
            "198.51.100.7"
        );
    }

    #[test]
    fn forwarded_elements_report_their_for_parameter() {
        let proxies = TrustedProxies::parse("10.0.0.0/8", ClientIpHeader::Forwarded).unwrap();
        assert_eq!(
            resolve(
                &proxies,
                "10.1.2.3",
                &[
                    r#"for=1.1.1.1, For="[2001:db8:cafe::17]:4711";proto=https, for=10.2.2.2;by=10.0.0.1"#
                ]
            ),
            "2001:db8:cafe::17"
        );
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["for=198.51.100.7;proto=http"]),
            "198.51.100.7"
        );
        // An obfuscated or unknown node ends the walk.
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["for=198.51.100.7, for=_hidden"]),
            "10.1.2.3"
        );
        // An element without `for` ends it too.
        assert_eq!(
            resolve(&proxies, "10.1.2.3", &["for=198.51.100.7, proto=https"]),
            "10.1.2.3"
        );
        // X-Forwarded-For is not read when Forwarded is configured.
        let xff_only = xff("10.0.0.0/8");
        assert_eq!(
            resolve(&xff_only, "10.1.2.3", &["for=198.51.100.7"]),
            "10.1.2.3"
        );
    }

    #[test]
    fn networks_parse_as_addresses_or_ranges() {
        let proxies = xff(" 10.0.0.0/8 ,192.168.1.7,::1, 2001:db8::/32,, ::ffff:172.16.0.0/112");
        for trusted in [
            "10.255.0.1",
            "192.168.1.7",
            "::1",
            "2001:db8::42",
            "172.16.9.9",
        ] {
            assert!(proxies.trusts(ip(trusted)), "{trusted}");
        }
        for untrusted in [
            "11.0.0.1",
            "192.168.1.8",
            "::2",
            "2001:db9::1",
            "172.17.0.1",
        ] {
            assert!(!proxies.trusts(ip(untrusted)), "{untrusted}");
        }
        // Host bits are ignored.
        assert!(xff("10.1.2.3/8").trusts(ip("10.200.0.1")));
        assert!(xff("").is_empty());

        for invalid in [
            "10.0.0.0/33",
            "example.com",
            "10.0.0",
            "10.0.0.0/8/9",
            "::ffff:0.0.0.0/80",
        ] {
            assert!(
                TrustedProxies::parse(invalid, ClientIpHeader::XForwardedFor).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn the_header_is_named_either_way() {
        assert_eq!(
            "X-Forwarded-For".parse::<ClientIpHeader>(),
            Ok(ClientIpHeader::XForwardedFor)
        );
        assert_eq!(
            "forwarded".parse::<ClientIpHeader>(),
            Ok(ClientIpHeader::Forwarded)
        );
        assert!("x-real-ip".parse::<ClientIpHeader>().is_err());
    }

    const DIRECT: Arrival = Arrival {
        tls: false,
        via_trusted_proxy: false,
        trace_context_trusted: false,
    };

    /// The scheme and host `resolve_forwarded` leaves in a request with
    /// `headers`.
    fn forwarded(
        headers: &[(&str, &str)],
        arrival: Arrival,
        authority: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let mut map: HashMap<String, String> = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        resolve_forwarded(&mut map, arrival, authority);
        (
            map.get("x-forwarded-proto").cloned(),
            map.get("x-forwarded-host").cloned(),
        )
    }

    fn some(scheme: &str, host: &str) -> (Option<String>, Option<String>) {
        (Some(scheme.to_string()), Some(host.to_string()))
    }

    #[test]
    fn a_direct_client_cannot_choose_its_scheme_or_host() {
        let sent = [
            ("host", "api.example"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "public.example"),
        ];
        assert_eq!(forwarded(&sent, DIRECT, None), some("http", "api.example"));
        let tls = Arrival {
            tls: true,
            ..DIRECT
        };
        assert_eq!(forwarded(&sent, tls, None), some("https", "api.example"));
    }

    /// RFC 9112 §3.2.2: an absolute-form target's authority, like HTTP/2's
    /// `:authority`, is the host, whatever `Host` says.
    #[test]
    fn the_target_authority_is_the_host_before_the_host_header() {
        assert_eq!(
            forwarded(
                &[("host", "header.example")],
                DIRECT,
                Some("target.example")
            ),
            some("http", "target.example")
        );
    }

    #[test]
    fn a_host_is_refused_unless_it_is_one_valid_host_and_port() {
        let refused = |requires_host, http2, authority, hosts: &[&str]| {
            let hosts: Vec<&[u8]> = hosts.iter().map(|h| h.as_bytes()).collect();
            host_refusal(requires_host, http2, authority, &hosts)
        };
        for host in [
            "api.example",
            "api.example:8443",
            "localhost",
            "127.0.0.1:80",
            "[::1]:8080",
            "[2001:db8::1]",
            "api.example:",
            "xn--bcher-kva.example",
        ] {
            assert_eq!(refused(true, false, None, &[host]), None, "{host}");
        }
        for host in [
            "gateway@evil.example",
            "evil.example/x",
            "evil.example gateway",
            "..",
            ".",
            "",
            "evil.example:99999",
            "evil.example:80:80",
            "[::1",
            "[]",
            "a\\b",
        ] {
            assert!(refused(true, false, None, &[host]).is_some(), "{host:?}");
        }
        assert!(
            refused(true, false, None, &[]).is_some(),
            "no Host on HTTP/1.1"
        );
        assert_eq!(
            refused(false, false, None, &[]),
            None,
            "HTTP/1.0 needs no Host"
        );
        assert!(
            refused(true, false, None, &["a.example", "a.example"]).is_some(),
            "two Host headers"
        );
        assert!(
            refused(false, true, Some("user@public.example"), &[]).is_some(),
            "userinfo in :authority"
        );
        assert!(
            refused(false, true, Some(".."), &[]).is_some(),
            ":authority of dots"
        );
        assert!(
            refused(false, true, Some("gateway"), &["evil.example"]).is_some(),
            "host differs from :authority on HTTP/2"
        );
        assert_eq!(
            refused(false, true, Some("Gateway"), &["gateway"]),
            None,
            "the same host in another case"
        );
        assert_eq!(
            refused(true, false, Some("target.example"), &["header.example"]),
            None,
            "an HTTP/1.1 absolute-form target wins over Host, which is ignored"
        );
    }

    #[test]
    fn without_a_host_header_the_authority_is_the_host() {
        assert_eq!(
            forwarded(&[], DIRECT, Some("api.example:8443")),
            some("http", "api.example:8443")
        );
        assert_eq!(
            forwarded(&[("x-forwarded-host", "public.example")], DIRECT, None),
            (Some("http".to_string()), None),
            "with no host at all, the client's x-forwarded-host is removed"
        );
    }

    #[test]
    fn a_reported_host_that_is_not_a_host_is_not_kept() {
        let proxied = Arrival {
            tls: false,
            via_trusted_proxy: true,
            trace_context_trusted: false,
        };
        for reported in [
            "evil.example/reset",
            "user@evil.example",
            "evil example",
            "\"evil.example\"",
        ] {
            assert_eq!(
                forwarded(
                    &[("host", "internal.lb"), ("x-forwarded-host", reported)],
                    proxied,
                    None
                ),
                some("http", "internal.lb"),
                "{reported}"
            );
        }
    }

    #[test]
    fn a_trusted_proxy_reports_the_scheme_and_host() {
        let proxied = Arrival {
            tls: false,
            via_trusted_proxy: true,
            trace_context_trusted: false,
        };
        let host = ("host", "internal.lb");
        assert_eq!(
            forwarded(
                &[
                    host,
                    ("x-forwarded-proto", "HTTPS"),
                    ("x-forwarded-host", "public.example")
                ],
                proxied,
                None
            ),
            some("https", "public.example")
        );
        assert_eq!(
            forwarded(
                &[
                    host,
                    ("x-forwarded-proto", "https, http"),
                    ("x-forwarded-host", " public.example , internal.lb")
                ],
                proxied,
                None
            ),
            some("https", "public.example"),
            "the left-most value of a list"
        );
        assert_eq!(
            forwarded(
                &[
                    host,
                    ("x-forwarded-proto", "gopher"),
                    ("x-forwarded-host", "")
                ],
                proxied,
                None
            ),
            some("http", "internal.lb"),
            "an unknown scheme or an empty host falls back to the request's own"
        );
        assert_eq!(
            forwarded(&[host], proxied, None),
            some("http", "internal.lb")
        );
    }
}
