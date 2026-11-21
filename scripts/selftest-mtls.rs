//! A real mutual-TLS handshake against the `references/http.md` snippet, in memory: no
//! sockets, no files. `selftest.sh` copies this into the probe crate as an integration test.
//!
//! A client with a certificate signed by the internal CA completes the handshake. A client
//! with no certificate, and one whose certificate was signed by another CA, are refused.

use std::sync::Arc;

use probe::http_3::{client_config, server_config};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, ServerConnection};

struct Ca {
    der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
}

struct Leaf {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

fn ca(name: &str) -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    let cert = params.self_signed(&key).unwrap();
    Ca {
        der: cert.der().clone(),
        issuer: Issuer::new(params, key),
    }
}

fn leaf(ca: &Ca, name: &str) -> Leaf {
    let key = KeyPair::generate().unwrap();
    let params = CertificateParams::new(vec![name.to_owned()]).unwrap();
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    Leaf {
        chain: vec![cert.der().clone()],
        key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
    }
}

/// Runs the handshake by passing bytes between the two ends. `Ok` means both finished it.
fn handshake(client: &mut ClientConnection, server: &mut ServerConnection) -> Result<(), String> {
    for _ in 0..20 {
        let mut to_server = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut to_server).map_err(|e| e.to_string())?;
        }
        if !to_server.is_empty() {
            server
                .read_tls(&mut to_server.as_slice())
                .map_err(|e| e.to_string())?;
            server.process_new_packets().map_err(|e| e.to_string())?;
        }
        let mut to_client = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut to_client).map_err(|e| e.to_string())?;
        }
        if !to_client.is_empty() {
            client
                .read_tls(&mut to_client.as_slice())
                .map_err(|e| e.to_string())?;
            client.process_new_packets().map_err(|e| e.to_string())?;
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            return Ok(());
        }
    }
    Err("the handshake did not finish".to_owned())
}

fn server_for(ca_of_clients: &Ca, server_leaf: Leaf) -> Arc<rustls::ServerConfig> {
    server_config(server_leaf.chain, server_leaf.key, vec![ca_of_clients.der.clone()]).unwrap()
}

fn connect(client_config: Arc<ClientConfig>, server_config: Arc<rustls::ServerConfig>) -> Result<(), String> {
    let mut client = ClientConnection::new(client_config, ServerName::try_from("service.internal").unwrap())
        .map_err(|e| e.to_string())?;
    let mut server = ServerConnection::new(server_config).map_err(|e| e.to_string())?;
    handshake(&mut client, &mut server)
}

#[test]
fn a_client_with_a_certificate_from_the_internal_ca_is_accepted() {
    let internal = ca("internal");
    let server = server_for(&internal, leaf(&internal, "service.internal"));
    let client_leaf = leaf(&internal, "client.internal");
    let client = client_config(client_leaf.chain, client_leaf.key, vec![internal.der.clone()]).unwrap();
    assert_eq!(connect(client, server), Ok(()));
}

#[test]
fn a_client_with_no_certificate_is_refused() {
    let internal = ca("internal");
    let server = server_for(&internal, leaf(&internal, "service.internal"));
    let mut roots = rustls::RootCertStore::empty();
    roots.add(internal.der.clone()).unwrap();
    let anonymous = Arc::new(
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    assert!(connect(anonymous, server).is_err());
}

#[test]
fn a_client_certificate_from_another_ca_is_refused() {
    let internal = ca("internal");
    let stranger = ca("stranger");
    let server = server_for(&internal, leaf(&internal, "service.internal"));
    let foreign = leaf(&stranger, "client.internal");
    let client = client_config(foreign.chain, foreign.key, vec![internal.der.clone()]).unwrap();
    assert!(connect(client, server).is_err());
}

#[test]
fn a_server_certificate_from_another_ca_is_refused_by_the_client() {
    let internal = ca("internal");
    let stranger = ca("stranger");
    let server = server_for(&internal, leaf(&stranger, "service.internal"));
    let client_leaf = leaf(&internal, "client.internal");
    let client = client_config(client_leaf.chain, client_leaf.key, vec![internal.der.clone()]).unwrap();
    assert!(connect(client, server).is_err());
}
