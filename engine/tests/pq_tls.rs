//! Post-quantum TLS to the relay (NOM-300). The engine's TLS must offer the hybrid `X25519MLKEM768` key
//! exchange FIRST, with a key share for it in the first `ClientHello`. Offered last, a server that prefers it
//! (Cloudflare does) answers with a `HelloRetryRequest` and every short-lived hook pays one extra round trip.
//!
//! reqwest does not expose the negotiated group, so the handshake runs on rustls directly, in memory, with
//! the crypto provider the engine's own client installs. The fixture CA and `relay.test` leaf (P-256,
//! valid until 2126) exist only for this test.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, HandshakeKind, NamedGroup, RootCertStore, ServerConfig,
    ServerConnection,
};

const CA: &[u8] = include_bytes!("fixtures/pq-tls/ca.der");
const LEAF: &[u8] = include_bytes!("fixtures/pq-tls/leaf.der");
const LEAF_KEY: &[u8] = include_bytes!("fixtures/pq-tls/leaf.key.der");

/// The provider every engine `reqwest::Client` uses: the process default that building the engine's
/// client installs (reqwest 0.12 without its ring feature reads exactly this, and panics without one).
fn engine_provider() -> Arc<CryptoProvider> {
    nomo::wire::relay::RelayClient::new().expect("the engine's client builds");
    Arc::clone(
        CryptoProvider::get_default().expect("building the engine's client installs a provider"),
    )
}

#[test]
fn the_engine_offers_x25519mlkem768_first() {
    let groups: Vec<NamedGroup> = engine_provider()
        .kx_groups
        .iter()
        .map(|g| g.name())
        .collect();
    assert_eq!(
        groups.first(),
        Some(&NamedGroup::X25519MLKEM768),
        "{groups:?}"
    );
    // The classical fallback for a server without ML-KEM: rustls sends its share too.
    assert_eq!(groups.get(1), Some(&NamedGroup::X25519), "{groups:?}");
}

/// Shuttle TLS records between the two ends until both finish the handshake.
fn handshake(client: &mut ClientConnection, server: &mut ServerConnection) {
    let mut buf = Vec::new();
    for _ in 0..16 {
        if !client.is_handshaking() && !server.is_handshaking() {
            return;
        }
        buf.clear();
        while client.wants_write() {
            client.write_tls(&mut buf).unwrap();
        }
        let mut rd = buf.as_slice();
        while !rd.is_empty() {
            server.read_tls(&mut rd).unwrap();
            server.process_new_packets().unwrap();
        }
        buf.clear();
        while server.wants_write() {
            server.write_tls(&mut buf).unwrap();
        }
        let mut rd = buf.as_slice();
        while !rd.is_empty() {
            client.read_tls(&mut rd).unwrap();
            client.process_new_packets().unwrap();
        }
    }
    panic!("the handshake did not finish");
}

#[test]
fn a_post_quantum_server_negotiates_x25519mlkem768_without_a_retry() {
    let provider = engine_provider();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(CA)).unwrap();
    let client_config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();

    // A server that takes only the hybrid group, so the group cannot be the deciding check: a client that
    // offers it but sent no key share for it still ends on X25519MLKEM768, after a HelloRetryRequest
    // (what Cloudflare's edge does to such a client). Only `handshake_kind` tells the two apart.
    let server_provider = CryptoProvider {
        kx_groups: vec![kx_group::X25519MLKEM768],
        ..aws_lc_rs::default_provider()
    };
    let server_config = ServerConfig::builder_with_provider(Arc::new(server_provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(LEAF)],
            PrivatePkcs8KeyDer::from(LEAF_KEY).into(),
        )
        .unwrap();

    let name = ServerName::try_from("relay.test").unwrap();
    let mut client = ClientConnection::new(Arc::new(client_config), name).unwrap();
    let mut server = ServerConnection::new(Arc::new(server_config)).unwrap();
    handshake(&mut client, &mut server);

    let group = client
        .negotiated_key_exchange_group()
        .map(rustls::crypto::SupportedKxGroup::name);
    assert_eq!(group, Some(NamedGroup::X25519MLKEM768));
    assert_eq!(client.handshake_kind(), Some(HandshakeKind::Full));
}

/// By hand, never in CI (live network): the relay's edge reports the key exchange the ENGINE's client
/// negotiated. `NOMO_PQ_TRACE_URL=https://<worker host>/cdn-cgi/trace cargo test --test pq_tls -- --ignored`
#[test]
#[ignore = "live network; set NOMO_PQ_TRACE_URL to a Cloudflare host's /cdn-cgi/trace"]
fn live_relay_edge_reports_x25519mlkem768() {
    use nomo::wire::relay::{Method, Request, send_blocking};
    let url = nomo::base::paths::process_env("NOMO_PQ_TRACE_URL").expect("NOMO_PQ_TRACE_URL");
    let response = send_blocking(&Request {
        method: Method::Get,
        url,
        headers: Vec::new(),
        body: None,
        timeout: std::time::Duration::from_secs(10),
    })
    .unwrap();
    let body = String::from_utf8_lossy(&response.body);
    assert_eq!(response.status, 200, "{body}");
    assert!(body.lines().any(|l| l == "kex=X25519MLKEM768"), "{body}");
}
