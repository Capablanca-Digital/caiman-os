//! Members that know each other by their keys.
//!
//! Each node makes a key of its own the first time it starts; the key never
//! leaves the node. What the cluster keeps, in its record, is the
//! fingerprint of each member's certificate. A connection between members
//! is TLS 1.3 with a certificate on both sides, and it is accepted only if
//! the other side's fingerprint is one the cluster has: there is no
//! authority that signs certificates, so there is no authority's key to
//! steal, and a member is put out by removing its fingerprint.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};

/// The SHA-256 of a certificate, in hex: what the cluster knows a member by.
pub fn fingerprint(certificate: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, certificate).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The fingerprints this node accepts, shared with the connections that
/// check against it. Kept up to date from the cluster's record.
#[derive(Clone, Default)]
pub struct Trusted(Arc<RwLock<BTreeSet<String>>>);

impl Trusted {
    pub fn set(&self, fingerprints: BTreeSet<String>) {
        *self.0.write().unwrap() = fingerprints;
    }

    pub fn has(&self, fingerprint: &str) -> bool {
        self.0.read().unwrap().contains(fingerprint)
    }

    pub fn all(&self) -> BTreeSet<String> {
        self.0.read().unwrap().clone()
    }
}

/// This node's key and certificate.
pub struct Identity {
    certificate: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    /// The one kept under `dir`, made the first time.
    pub fn open(dir: &Path) -> Result<Self> {
        let (cert_path, key_path) = (dir.join("member.crt"), dir.join("member.key"));
        if let (Ok(certificate), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            return Ok(Identity { certificate, key });
        }
        let made = rcgen::generate_simple_self_signed(vec!["caiman-member".to_string()]).context("making this node's key")?;
        let certificate = made.cert.der().to_vec();
        let key = made.key_pair.serialize_der();
        std::fs::create_dir_all(dir)?;
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            // The key first, and private from the first byte.
            let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&key_path)?;
            file.write_all(&key)?;
            file.sync_all()?;
        }
        std::fs::write(&cert_path, &certificate).with_context(|| format!("writing {}", cert_path.display()))?;
        Ok(Identity { certificate, key })
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.certificate)
    }

    fn chain(&self) -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(self.certificate.clone())]
    }

    fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }

    /// For calling other members: shows this node's certificate, accepts
    /// only a certificate the cluster knows.
    pub fn client(&self, trusted: &Trusted) -> Result<rustls::ClientConfig> {
        let provider = provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS 1.3")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Known { trusted: trusted.clone(), provider, anyone: false }))
            .with_client_auth_cert(self.chain(), self.private_key())
            .context("this node's certificate")?;
        Ok(config)
    }

    /// For calling a node whose key is not known yet. Any certificate is
    /// taken, so nothing the node says is believed for that alone: the
    /// caller reads which certificate it showed and judges it by what the
    /// node goes on to prove.
    pub fn client_to_anyone(&self) -> Result<rustls::ClientConfig> {
        let provider = provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS 1.3")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Known { trusted: Trusted::default(), provider, anyone: true }))
            .with_client_auth_cert(self.chain(), self.private_key())
            .context("this node's certificate")?;
        Ok(config)
    }

    /// For calling one node known by its fingerprint and no other: how a
    /// node that is not a member yet makes sure of who it is asking.
    pub fn client_to(&self, fingerprint: &str) -> Result<rustls::ClientConfig> {
        let only = Trusted::default();
        only.set([fingerprint.to_string()].into());
        self.client(&only)
    }

    /// For being called by members and by nodes asking to join: anyone
    /// who shows a certificate and proves it holds its key gets through
    /// the handshake. Who it is, by [`fingerprint`], and what it may ask,
    /// is for the caller to decide at each request.
    pub fn server_for_anyone_with_a_key(&self) -> Result<rustls::ServerConfig> {
        let provider = provider();
        let config = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS 1.3")?
            .with_client_cert_verifier(Arc::new(Known { trusted: Trusted::default(), provider, anyone: true }))
            .with_single_cert(self.chain(), self.private_key())
            .context("this node's certificate")?;
        Ok(config)
    }

    /// For being called by other members: the same, the other way round.
    pub fn server(&self, trusted: &Trusted) -> Result<rustls::ServerConfig> {
        let provider = provider();
        let config = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .context("TLS 1.3")?
            .with_client_cert_verifier(Arc::new(Known { trusted: trusted.clone(), provider, anyone: false }))
            .with_single_cert(self.chain(), self.private_key())
            .context("this node's certificate")?;
        Ok(config)
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts a certificate whose fingerprint the cluster has, and nothing
/// else. The name in it, its dates and who signed it are not looked at:
/// the fingerprint is the whole identity. The handshake still has to prove
/// that the other side holds the key that goes with the certificate.
#[derive(Debug)]
struct Known {
    trusted: Trusted,
    provider: Arc<CryptoProvider>,
    /// Let any certificate through; its holder still has to prove the key.
    anyone: bool,
}

impl std::fmt::Debug for Trusted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Trusted({} members)", self.0.read().unwrap().len())
    }
}

impl Known {
    fn check(&self, certificate: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        if self.anyone || self.trusted.has(&fingerprint(certificate.as_ref())) {
            Ok(())
        } else {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure))
        }
    }

    fn refuse_tls12() -> rustls::Error {
        rustls::Error::General("members speak TLS 1.3 only".into())
    }
}

impl ServerCertVerifier for Known {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check(end_entity).map(|_| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(Self::refuse_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for Known {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.check(end_entity).map(|_| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(Self::refuse_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn shake(client: rustls::ClientConfig, server: rustls::ServerConfig) -> Result<Vec<u8>, String> {
        let mut c = rustls::ClientConnection::new(Arc::new(client), ServerName::try_from("10.0.0.2").unwrap().to_owned()).unwrap();
        let mut s = rustls::ServerConnection::new(Arc::new(server)).unwrap();
        c.writer().write_all(b"hello").unwrap();
        let mut wire = Vec::new();
        for _ in 0..12 {
            while c.wants_write() {
                let mut buf = Vec::new();
                c.write_tls(&mut buf).unwrap();
                wire.extend_from_slice(&buf);
                s.read_tls(&mut &buf[..]).unwrap();
                s.process_new_packets().map_err(|e| format!("server: {e}"))?;
            }
            while s.wants_write() {
                let mut buf = Vec::new();
                s.write_tls(&mut buf).unwrap();
                c.read_tls(&mut &buf[..]).unwrap();
                c.process_new_packets().map_err(|e| format!("client: {e}"))?;
            }
        }
        let mut got = [0u8; 5];
        s.reader().read_exact(&mut got).map_err(|e| format!("nothing arrived: {e}"))?;
        assert_eq!(&got, b"hello");
        Ok(wire)
    }

    fn node(name: &str) -> (Identity, Trusted) {
        let dir = std::env::temp_dir().join(format!("caiman-tls-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Identity::open(&dir).unwrap(), Trusted::default())
    }

    #[test]
    fn two_members_that_know_each_other_talk_and_nothing_readable_is_on_the_wire() {
        let ((a, a_trusts), (b, b_trusts)) = (node("a1"), node("b1"));
        a_trusts.set([b.fingerprint()].into());
        b_trusts.set([a.fingerprint()].into());
        let wire = shake(a.client(&a_trusts).unwrap(), b.server(&b_trusts).unwrap()).unwrap();
        assert!(!wire.windows(5).any(|w| w == b"hello"));
    }

    #[test]
    fn a_stranger_is_refused_from_either_side() {
        let ((a, a_trusts), (b, b_trusts), (stranger, stranger_trusts)) = (node("a2"), node("b2"), node("s2"));
        a_trusts.set([b.fingerprint()].into());
        b_trusts.set([a.fingerprint()].into());
        // The stranger trusts everyone it has heard of; nobody trusts it.
        stranger_trusts.set([a.fingerprint(), b.fingerprint()].into());
        assert!(shake(stranger.client(&stranger_trusts).unwrap(), b.server(&b_trusts).unwrap()).is_err(), "calling a member");
        assert!(shake(a.client(&a_trusts).unwrap(), stranger.server(&stranger_trusts).unwrap()).is_err(), "posing as a member");
    }

    #[test]
    fn a_member_put_out_is_refused_at_once() {
        let ((a, a_trusts), (b, b_trusts)) = (node("a3"), node("b3"));
        a_trusts.set([b.fingerprint()].into());
        b_trusts.set([a.fingerprint()].into());
        let server = b.server(&b_trusts).unwrap();
        assert!(shake(a.client(&a_trusts).unwrap(), server.clone()).is_ok());
        // The same listener, already built: the list is looked at each time.
        b_trusts.set(BTreeSet::new());
        assert!(shake(a.client(&a_trusts).unwrap(), server).is_err());
    }

    #[test]
    fn a_copied_certificate_without_its_key_is_no_use() {
        let ((a, a_trusts), (b, b_trusts), (thief, _)) = (node("a4"), node("b4"), node("t4"));
        a_trusts.set([b.fingerprint()].into());
        b_trusts.set([a.fingerprint()].into());
        // The thief shows A's certificate, which is public, with its own key.
        let forged = Identity { certificate: a.certificate.clone(), key: thief.key.clone() };
        let result = forged.client(&a_trusts).map_err(|e| e.to_string()).and_then(|client| shake(client, b.server(&b_trusts).unwrap()));
        assert!(result.is_err());
    }

    #[test]
    fn a_node_asking_to_join_gets_through_only_with_its_own_key_and_only_to_the_node_it_was_told_of() {
        let ((member, _), (other_member, _), (asker, _), (thief, _)) = (node("m5"), node("o5"), node("q5"), node("t5"));
        // The asker knows one member by its fingerprint, from the token.
        let to_member = asker.client_to(&member.fingerprint()).unwrap();
        assert!(shake(to_member.clone(), member.server_for_anyone_with_a_key().unwrap()).is_ok());
        // Something else answering at that address is not talked to.
        assert!(shake(to_member, other_member.server_for_anyone_with_a_key().unwrap()).is_err());
        // Showing a certificate is not enough without its key.
        let forged = Identity { certificate: asker.certificate.clone(), key: thief.key.clone() };
        let result = forged
            .client_to(&member.fingerprint())
            .map_err(|e| e.to_string())
            .and_then(|client| shake(client, member.server_for_anyone_with_a_key().unwrap()));
        assert!(result.is_err());
    }

    #[test]
    fn the_key_is_kept_and_kept_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("caiman-tls-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = Identity::open(&dir).unwrap().fingerprint();
        assert_eq!(Identity::open(&dir).unwrap().fingerprint(), first, "the same node the second time");
        assert_eq!(first.len(), 64);
        assert_eq!(std::fs::metadata(dir.join("member.key")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
