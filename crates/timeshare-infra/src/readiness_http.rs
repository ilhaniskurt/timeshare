use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;
use timeshare_app::ports::readiness::{ProbeOnce, ReadinessProbe};
use timeshare_app::runtime::ReadyCheck;
use ureq::tls::TlsConfig;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use ureq::{Agent, Error};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// IPv4 first. A dev server may bind only one family.
const LOOPBACKS: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
];

/// Readiness probe over loopback TCP and plain or TLS HTTP.
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpReadiness;

impl ReadinessProbe for HttpReadiness {
    fn probe(&self, port: u16, scheme: &str, check: &ReadyCheck) -> ProbeOnce {
        if !tcp_connects(port) {
            return ProbeOnce::Nothing;
        }
        match check {
            ReadyCheck::Tcp => ProbeOnce::Answered,
            ReadyCheck::Http { path, insecure_tls } => {
                match http_status(port, scheme, path, *insecure_tls) {
                    Some(status) if status < 500 => ProbeOnce::Answered,
                    _ => ProbeOnce::Listening,
                }
            }
        }
    }
}

/// Resolves any host to both loopback addresses, so the URL keeps the name
/// `localhost` (Host header, SNI, certificate check) while a server bound to
/// only one family is still reached. Plain `localhost` lookup can miss `::1`.
#[derive(Debug)]
struct LoopbackResolver;

impl Resolver for LoopbackResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        let port = uri.port_u16().ok_or(Error::HostNotFound)?;
        let mut addrs = self.empty();
        for ip in LOOPBACKS {
            addrs.push(SocketAddr::new(ip, port));
        }
        Ok(addrs)
    }
}

fn tcp_connects(port: u16) -> bool {
    LOOPBACKS
        .iter()
        .any(|ip| TcpStream::connect_timeout(&SocketAddr::new(*ip, port), CONNECT_TIMEOUT).is_ok())
}

/// The status of a GET to localhost, or `None` when the exchange fails.
fn http_status(port: u16, scheme: &str, path: &str, insecure_tls: bool) -> Option<u16> {
    let config = Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(REQUEST_TIMEOUT))
        .tls_config(
            TlsConfig::builder()
                .disable_verification(insecure_tls)
                .build(),
        )
        .build();
    let agent = Agent::with_parts(config, DefaultConnector::default(), LoopbackResolver);
    let response = agent
        .get(format!("{scheme}://localhost:{port}{path}"))
        .call()
        .ok()?;
    Some(response.status().as_u16())
}
