//! Leaving a mailing list with one POST (RFC 8058) to an address a stranger's message names. The address is untrusted: it
//! must be https, on the public internet, and is asked once. A redirect is not followed, since it could lead anywhere,
//! this computer and the network around it included.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use ureq::Agent;
use ureq::config::{Config, ConfigBuilder};
use ureq::typestate::AgentScope;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// How long the list may take.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Asks the list at `address` to stop.
///
/// # Errors
///
/// In words for the person: the address may not be asked, could not be reached, or did not say yes.
pub fn unsubscribe(address: &str) -> Result<(), String> {
    post(&Agent::with_parts(once().https_only(true).build(), DefaultConnector::default(), PublicOnly::default()), address)
}

/// One request, whatever the answer.
fn once() -> ConfigBuilder<AgentScope> {
    Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).max_redirects(0)
}

fn post(agent: &Agent, address: &str) -> Result<(), String> {
    let response = agent.post(address).send_form([("List-Unsubscribe", "One-Click")]).map_err(|error| format!("The list could not be reached: {error}"))?;
    if response.status().is_success() { Ok(()) } else { Err(format!("The list answered HTTP {}", response.status().as_u16())) }
}

/// Finds a name's addresses and keeps the public ones. The check is on the addresses connected to, so a public name that
/// points at a private address gets nowhere either.
#[derive(Debug, Default)]
struct PublicOnly(DefaultResolver);

impl Resolver for PublicOnly {
    fn resolve(&self, uri: &ureq::http::Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.0.resolve(uri, config, timeout)?;
        let mut public = self.empty();
        for address in found.iter().filter(|address| is_public(address.ip())) {
            public.push(*address);
        }
        if public.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(public) }
    }
}

/// True for an address anyone on the internet can reach.
fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [first, second, third, _] = address.octets();
    let shared = first == 100 && (64..128).contains(&second);
    let benchmark = first == 198 && (second == 18 || second == 19);
    let assigned = first == 192 && second == 0 && third == 0;
    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_documentation()
        || address.is_multicast()
        || first == 0
        || first >= 240
        || shared
        || benchmark
        || assigned)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let parts = address.segments();
    let within = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        is_public_v4(Ipv4Addr::new(a, b, c, d))
    };
    match parts {
        // An IPv4 address written as IPv6, through a translator, or through 6to4: judged as the one inside.
        [0, 0, 0, 0, 0, 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] | [0x2002, high, low, ..] => within(high, low),
        // Everything else in use is under 2000::/3, bar the range set aside for documents.
        [0x2001, 0x0db8, ..] => false,
        [first, ..] => first & 0xe000 == 0x2000,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tiny_http::{Header, Response, Server};

    use super::*;

    /// A server that counts its visitors and answers each with `status`, pointing at `location` when given.
    fn server(status: u16, location: Option<String>) -> (String, Arc<AtomicUsize>) {
        let server = Server::http("127.0.0.1:0").unwrap_or_else(|error| unreachable!("listen: {error}"));
        let port = server.server_addr().to_ip().map_or(0, |address| address.port());
        let visits = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&visits);
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                count.fetch_add(1, Ordering::SeqCst);
                let mut response = Response::from_string("").with_status_code(status);
                if let Some(header) = location.as_ref().and_then(|to| Header::from_bytes("Location", to.as_str()).ok()) {
                    response.add_header(header);
                }
                let _ = request.respond(response);
            }
        });
        (format!("127.0.0.1:{port}"), visits)
    }

    #[test]
    fn never_reaches_this_computer_or_goes_without_https() {
        let (here, visits) = server(200, None);
        for address in [format!("http://{here}/u"), format!("https://{here}/u"), format!("https://localhost:{}/u", here.rsplit(':').next().unwrap_or_default())]
        {
            assert!(unsubscribe(&address).is_err(), "{address}");
        }
        assert_eq!(visits.load(Ordering::SeqCst), 0);
        let refused = unsubscribe(&format!("https://{here}/u"));
        assert!(refused.as_ref().is_err_and(|words| words.contains("host not found")), "refused before connecting: {refused:?}");
    }

    #[test]
    fn asks_once_and_follows_no_redirect() {
        let (inside, visits) = server(200, None);
        let (list, asked) = server(302, Some(format!("http://{inside}/admin")));
        // The same agent without the address checks, which would refuse a test's own server first.
        let agent = once().build().new_agent();
        assert_eq!(post(&agent, &format!("http://{list}/u")), Err("The list answered HTTP 302".to_owned()));
        assert_eq!((asked.load(Ordering::SeqCst), visits.load(Ordering::SeqCst)), (1, 0));
    }

    #[test]
    fn tells_public_addresses_from_the_rest() {
        let public = |text: &str| text.parse::<IpAddr>().is_ok_and(is_public);
        for address in ["1.1.1.1", "93.184.215.14", "2606:4700::1111", "::ffff:1.1.1.1"] {
            assert!(public(address), "{address}");
        }
        for address in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "198.18.0.1",
            "::1",
            "::",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "2002:7f00:1::",
            "2001:db8::1",
        ] {
            assert!(!public(address), "{address}");
        }
    }
}
