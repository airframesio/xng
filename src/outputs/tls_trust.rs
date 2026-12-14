//! TLS certificate trust for the QUIC/TLS feed uplinks (the Airframes feed
//! gateway and the ATC feed).
//!
//! Certificate verification is ON by default (system roots). A self-hosted
//! or dev gateway with a self-signed certificate is pinned with a CA file;
//! the insecure mode disables verification entirely and exists for
//! throwaway lab setups only.

use std::path::PathBuf;
use std::sync::Arc;

/// How the client validates the ingest's certificate.
#[derive(Clone)]
pub enum TrustMode {
    /// System/webpki roots (public ingests, e.g. feed.airframes.io).
    SystemRoots,
    /// Trust exactly the certificate(s) in this PEM file (self-signed
    /// ingest pinning).
    CaFile(PathBuf),
    /// No verification. Lab use only.
    Insecure,
}

/// rustls verifier that accepts any server certificate. Only reachable
/// via an explicit `--…-insecure` flag.
#[derive(Debug)]
struct AcceptAnyCert(rustls::crypto::CryptoProvider);

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// rustls client config for `trust`, offering `alpn`. `what` names the
/// output in log lines and errors.
pub(crate) fn client_crypto(trust: &TrustMode, alpn: &[u8], what: &str) -> anyhow::Result<rustls::ClientConfig> {
    let provider = rustls::crypto::ring::default_provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(provider.clone()))
        .with_safe_default_protocol_versions()?;

    let mut crypto = match trust {
        TrustMode::SystemRoots => {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        TrustMode::CaFile(path) => {
            let pem = std::fs::read(path)
                .map_err(|e| anyhow::anyhow!("{what}: cannot read CA file {}: {e}", path.display()))?;
            let mut roots = rustls::RootCertStore::empty();
            let mut added = 0;
            for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
                roots.add(cert?)?;
                added += 1;
            }
            anyhow::ensure!(added > 0, "no certificates found in {}", path.display());
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        TrustMode::Insecure => {
            tracing::warn!(
                "{what}: TLS certificate verification is DISABLED. Feeds can be \
                 intercepted or spoofed; pin the server certificate instead."
            );
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
                .with_no_client_auth()
        }
    };
    crypto.alpn_protocols = vec![alpn.to_vec()];
    Ok(crypto)
}
