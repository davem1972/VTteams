//! The cryptography every TLS connection uses, and a note in the log when a connection does not get the hybrid
//! post-quantum key exchange.
//!
//! The provider is AWS-LC through `aws-lc-rs`, with X25519MLKEM768 offered first (`rustls`'s `prefer-post-quantum`).
//! `ring` has no ML-KEM. A server that does not know the hybrid group chooses another, and the connection goes on, so
//! most connections today are classical. The key-exchange groups are wrapped so that the first connection to a host
//! that ends up classical, for each group, is written to the log once. When a service starts accepting the hybrid group
//! its line stops appearing, and that is how to see it happened.
//!
//! A group sees the key exchange and not the server's name, so the host is carried to it on the thread: the resolver
//! of each agent ([`HostNoting`]) records the host it was asked about just before the connection is made, and the
//! Trouter dial records its own. A request makes its connection and its handshake on the thread that resolved the
//! host, one request at a time, so what is recorded is the host of the handshake that follows. A pooled connection
//! that is reused resolves nothing and does no handshake.

use rustls::NamedGroup;
use rustls::crypto::{
    ActiveKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup, aws_lc_rs,
};
use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

/// The provider for every TLS connection of the backends, passed to each explicitly and never installed as the
/// process's default.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    static GROUPS: OnceLock<Vec<&'static dyn SupportedKxGroup>> = OnceLock::new();
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = GROUPS
        .get_or_init(|| {
            provider
                .kx_groups
                .iter()
                // A handful of values for the life of the process: the provider is built for every agent.
                .map(|group| {
                    &*Box::leak(Box::new(Watched(*group))) as &'static dyn SupportedKxGroup
                })
                .collect()
        })
        .clone();
    Arc::new(provider)
}

/// The host and group pairs already written to the log as classical, so each is written once.
static REPORTED: Mutex<Vec<(String, NamedGroup)>> = Mutex::new(Vec::new());

/// How many pairs are remembered. Hosts come from the services' own answers, so the list is short; the bound keeps it so
/// whatever they say.
const MAX_REPORTED: usize = 256;

/// What a handshake that no resolver or dial named is reported against.
const UNNAMED: &str = "(host not known)";

thread_local! {
    /// The host the connection being made on this thread is for.
    static HOST: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Record the host of the connection about to be made on this thread.
pub(crate) fn note_host(host: &str) {
    HOST.with(|h| *h.borrow_mut() = Some(host.to_owned()));
}

/// Whether `host` and `group` are a pair not seen before, recording them if so. Once the list is full nothing is new.
fn first_sighting(seen: &Mutex<Vec<(String, NamedGroup)>>, host: &str, group: NamedGroup) -> bool {
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() >= MAX_REPORTED || seen.iter().any(|(h, g)| h == host && *g == group) {
        return false;
    }
    seen.push((host.to_owned(), group));
    true
}

/// A connection ended up with `group`, which has no post-quantum part. News, not a warning: every Microsoft host does
/// this today, so a warning would be one on each start with nothing for anyone to do.
fn classical(group: NamedGroup) {
    let host = HOST.with(|h| h.borrow().clone());
    let host = host.as_deref().unwrap_or(UNNAMED);
    if first_sighting(&REPORTED, host, group) {
        log::info!(
            "a TLS connection to {host} used the key exchange {group:?}, which is not post-quantum: the server did not choose the hybrid {:?} that was offered first",
            NamedGroup::X25519MLKEM768
        );
    }
}

/// The default resolver, which first records the host it is asked for (see the module's note).
#[derive(Debug, Default)]
pub(crate) struct HostNoting(DefaultResolver);

impl Resolver for HostNoting {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if let Some(host) = uri.host() {
            note_host(host);
        }
        self.0.resolve(uri, config, timeout)
    }
}

/// A key-exchange group of the provider, which says so when a connection ends up using it without a post-quantum part.
#[derive(Debug)]
struct Watched(&'static dyn SupportedKxGroup);

impl SupportedKxGroup for Watched {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        Ok(Box::new(WatchedExchange(self.0.start()?)))
    }

    fn start_and_complete(
        &self,
        peer_pub_key: &[u8],
    ) -> Result<rustls::crypto::CompletedKeyExchange, rustls::Error> {
        // The server's side of an exchange; vtteams makes no server connections outside its tests.
        self.0.start_and_complete(peer_pub_key)
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }

    fn name(&self) -> NamedGroup {
        self.0.name()
    }

    fn fips(&self) -> bool {
        self.0.fips()
    }

    fn usable_for_version(&self, version: rustls::ProtocolVersion) -> bool {
        self.0.usable_for_version(version)
    }
}

/// An exchange in progress. It completes with whatever it started, and says when that was classical.
struct WatchedExchange(Box<dyn ActiveKeyExchange>);

impl ActiveKeyExchange for WatchedExchange {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, rustls::Error> {
        // A hybrid exchange completed whole is the post-quantum case. One that is not hybrid has only its own group.
        if self.0.hybrid_component().is_none() {
            classical(self.0.group());
        }
        self.0.complete(peer_pub_key)
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        self.0.hybrid_component()
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, rustls::Error> {
        // The server chose the classical half of the hybrid share: the connection has no post-quantum part.
        if let Some((group, _)) = self.0.hybrid_component() {
            classical(group);
        }
        self.0.complete_hybrid_component(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        self.0.pub_key()
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }

    fn group(&self) -> NamedGroup {
        self.0.group()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_group_is_reported_once_however_often_connections_end_up_with_it() {
        let seen = Mutex::new(Vec::new());
        assert!(first_sighting(&seen, "a.example", NamedGroup::secp384r1));
        assert!(!first_sighting(&seen, "a.example", NamedGroup::secp384r1));
        assert!(first_sighting(&seen, "a.example", NamedGroup::X25519));
        // Another host is its own first time: it is the host that says when a service has moved.
        assert!(first_sighting(&seen, "b.example", NamedGroup::secp384r1));
    }

    #[test]
    fn the_list_of_what_was_reported_stops_growing_at_its_bound() {
        let seen = Mutex::new(Vec::new());
        for n in 0..MAX_REPORTED {
            assert!(first_sighting(
                &seen,
                &format!("{n}.example"),
                NamedGroup::X25519
            ));
        }
        assert!(!first_sighting(&seen, "one.too.many", NamedGroup::X25519));
        assert_eq!(seen.lock().unwrap().len(), MAX_REPORTED);
    }

    #[cfg(feature = "teams")]
    /// One handshake between two ends that use [`provider`] for the client and `server_groups` for the server, and
    /// the group the client ended up with.
    fn negotiated(server_groups: &[NamedGroup]) -> NamedGroup {
        use rustls::pki_types::ServerName;
        let mut server_provider = aws_lc_rs::default_provider();
        server_provider.kx_groups = aws_lc_rs::ALL_KX_GROUPS
            .iter()
            .copied()
            .filter(|g| server_groups.contains(&g.name()))
            .collect();
        let (cert, key) = crate::testserver::untrusted_identity();
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(server_provider))
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("a usable certificate");
        let client_provider = provider();
        let client = rustls::ClientConfig::builder_with_provider(client_provider.clone())
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(crate::testserver::AcceptAll(
                client_provider,
            )))
            .with_no_client_auth();
        let mut client = rustls::ClientConnection::new(
            Arc::new(client),
            ServerName::try_from("127.0.0.1").expect("an address"),
        )
        .expect("a client");
        let mut server = rustls::ServerConnection::new(Arc::new(server)).expect("a server");
        while client.is_handshaking() || server.is_handshaking() {
            let mut moved = false;
            let mut buf = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut buf).expect("client output");
                moved = true;
            }
            server.read_tls(&mut buf.as_slice()).expect("server input");
            server.process_new_packets().expect("the server accepts");
            let mut buf = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut buf).expect("server output");
                moved = true;
            }
            client.read_tls(&mut buf.as_slice()).expect("client input");
            client.process_new_packets().expect("the client accepts");
            assert!(moved, "the handshake stalled");
        }
        client
            .negotiated_key_exchange_group()
            .expect("a negotiated group")
            .name()
    }

    /// Whether `group` was reported against `host`.
    #[cfg(feature = "teams")]
    pub(crate) fn reported(host: &str, group: NamedGroup) -> bool {
        let seen = REPORTED.lock().unwrap_or_else(PoisonError::into_inner);
        seen.iter().any(|(h, g)| h == host && *g == group)
    }

    #[cfg(feature = "teams")]
    #[test]
    fn a_server_that_chooses_a_classical_group_is_reported_with_its_host() {
        note_host("p384.server.test");
        assert_eq!(negotiated(&[NamedGroup::secp384r1]), NamedGroup::secp384r1);
        assert!(reported("p384.server.test", NamedGroup::secp384r1));
    }

    #[cfg(feature = "teams")]
    #[test]
    fn a_server_that_takes_the_classical_half_of_the_hybrid_share_is_reported_too() {
        // X25519 alone: the client's hybrid share carries an X25519 part, and the server may use just that.
        note_host("x25519.server.test");
        assert_eq!(negotiated(&[NamedGroup::X25519]), NamedGroup::X25519);
        assert!(reported("x25519.server.test", NamedGroup::X25519));
    }

    #[cfg(feature = "teams")]
    #[test]
    fn the_hybrid_group_is_negotiated_and_not_called_classical() {
        note_host("hybrid.server.test");
        let all = [NamedGroup::X25519MLKEM768, NamedGroup::X25519];
        assert_eq!(negotiated(&all), NamedGroup::X25519MLKEM768);
        assert!(!reported("hybrid.server.test", NamedGroup::X25519MLKEM768));
        assert!(!reported("hybrid.server.test", NamedGroup::X25519));
    }

    #[cfg(feature = "teams")]
    #[test]
    fn a_handshake_that_nobody_named_is_reported_as_such() {
        HOST.with(|h| *h.borrow_mut() = None);
        negotiated(&[NamedGroup::secp384r1]);
        assert!(reported(UNNAMED, NamedGroup::secp384r1));
    }

    #[test]
    fn the_resolver_records_the_host_it_was_asked_about() {
        let uri: ureq::http::Uri = "https://127.0.0.1:9/x".parse().expect("a uri");
        let config = ureq::config::Config::default();
        HOST.with(|h| *h.borrow_mut() = None);
        let _ = HostNoting::default().resolve(&uri, &config, NextTimeout::default());
        assert_eq!(
            HOST.with(|h| h.borrow().clone()).as_deref(),
            Some("127.0.0.1")
        );
    }
}
