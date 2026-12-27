//! TLS for PostgreSQL connections ([`crate::db`]): rustls with the ring
//! provider (the same TLS stack as Graphicle's HTTP client), the system's
//! certificate authorities or a PEM file of them, and the server's host
//! name checked against its certificate (libpq's `sslmode=verify-full`).

use postgres::Socket;
use postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Makes a TLS connector for each server host.
#[derive(Clone)]
pub struct MakeRustls {
    config: Arc<rustls::ClientConfig>,
}

impl MakeRustls {
    /// Trust the certificate authorities in the PEM file `root_cert`, or the
    /// system's when it is `None`.
    pub fn new(root_cert: Option<&Path>) -> crate::db::Result<Self> {
        let failed = |message: String| crate::db::Error::Connect(message);
        let mut roots = rustls::RootCertStore::empty();
        match root_cert {
            Some(path) => {
                use rustls::pki_types::pem::PemObject;
                let certificates =
                    rustls::pki_types::CertificateDer::pem_file_iter(path).map_err(|e| {
                        failed(format!(
                            "could not read the CA file {}: {e}",
                            path.display()
                        ))
                    })?;
                for certificate in certificates {
                    let certificate = certificate.map_err(|e| {
                        failed(format!(
                            "could not read the CA file {}: {e}",
                            path.display()
                        ))
                    })?;
                    roots.add(certificate).map_err(|e| {
                        failed(format!(
                            "a certificate in {} is not usable: {e}",
                            path.display()
                        ))
                    })?;
                }
            }
            None => {
                let found = rustls_native_certs::load_native_certs();
                for error in found.errors {
                    eprintln!("graphicle: skipped unreadable native CA certificate: {error}");
                }
                for certificate in found.certs {
                    // A system certificate rustls cannot use is skipped, as
                    // the HTTP client skips it.
                    let _ = roots.add(certificate);
                }
            }
        }
        if roots.is_empty() {
            return Err(failed(
                "no certificate authority to check the database server's certificate against"
                    .into(),
            ));
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| failed(format!("TLS setup failed: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
        })
    }
}

impl MakeTlsConnect<Socket> for MakeRustls {
    type Stream = RustlsStream;
    type TlsConnect = RustlsConnect;
    type Error = rustls::pki_types::InvalidDnsNameError;

    fn make_tls_connect(&mut self, domain: &str) -> Result<RustlsConnect, Self::Error> {
        let name = rustls::pki_types::ServerName::try_from(domain.to_string())?;
        Ok(RustlsConnect {
            config: self.config.clone(),
            name,
        })
    }
}

/// The TLS handshake with one host.
pub struct RustlsConnect {
    config: Arc<rustls::ClientConfig>,
    name: rustls::pki_types::ServerName<'static>,
}

impl TlsConnect<Socket> for RustlsConnect {
    type Stream = RustlsStream;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<RustlsStream>> + Send>>;

    fn connect(self, stream: Socket) -> Self::Future {
        Box::pin(async move {
            let connector = tokio_rustls::TlsConnector::from(self.config);
            let stream = connector.connect(self.name, stream).await?;
            Ok(RustlsStream(Box::new(stream)))
        })
    }
}

/// A TLS connection to the server.
pub struct RustlsStream(Box<tokio_rustls::client::TlsStream<Socket>>);

impl AsyncRead for RustlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for RustlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

impl TlsStream for RustlsStream {
    /// RFC 5929 `tls-server-end-point` channel binding hash of the server's
    /// leaf certificate for SCRAM-SHA-256-PLUS authentication.
    fn channel_binding(&self) -> ChannelBinding {
        let Some(leaf) = self
            .0
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
        else {
            return ChannelBinding::none();
        };
        ChannelBinding::tls_server_end_point(tls_server_end_point_hash(leaf.as_ref()))
    }
}

fn read_der_tlv(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = bytes.first()?;
    let &len_byte = bytes.get(1)?;
    let (len, header_len) = if len_byte & 0x80 == 0 {
        (usize::from(len_byte), 2usize)
    } else {
        let octets = usize::from(len_byte & 0x7f);
        if octets == 0 || octets > std::mem::size_of::<usize>() || bytes.len() < 2 + octets {
            return None;
        }
        let mut len = 0usize;
        for &b in &bytes[2..2 + octets] {
            len = (len << 8) | usize::from(b);
        }
        (len, 2 + octets)
    };
    let end = header_len.checked_add(len)?;
    let value = bytes.get(header_len..end)?;
    Some((tag, value, &bytes[end..]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndpointHash {
    Sha256,
    Sha384,
    Sha512,
}

fn certificate_endpoint_hash(der: &[u8]) -> EndpointHash {
    // Certificate ::= SEQUENCE { tbsCertificate SEQUENCE, signatureAlgorithm SEQUENCE, ... }
    let Some((0x30, cert_body, _)) = read_der_tlv(der) else {
        return EndpointHash::Sha256;
    };
    let Some((_, _, rest)) = read_der_tlv(cert_body) else {
        return EndpointHash::Sha256;
    };
    let Some((0x30, sig_alg_body, _)) = read_der_tlv(rest) else {
        return EndpointHash::Sha256;
    };
    let Some((0x06, oid, params)) = read_der_tlv(sig_alg_body) else {
        return EndpointHash::Sha256;
    };
    // sha384WithRSAEncryption (1.2.840.113549.1.1.12), ecdsa-with-SHA384 (1.2.840.10045.4.3.3)
    const RSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
    const ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
    // sha512WithRSAEncryption (1.2.840.113549.1.1.13), ecdsa-with-SHA512 (1.2.840.10045.4.3.4)
    const RSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
    const ECDSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
    // id-RSASSA-PSS (1.2.840.113549.1.1.10), NIST id-sha384 / id-sha512
    const RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
    const NIST_SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
    const NIST_SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];

    if oid == RSA_SHA384 || oid == ECDSA_SHA384 {
        return EndpointHash::Sha384;
    }
    if oid == RSA_SHA512 || oid == ECDSA_SHA512 {
        return EndpointHash::Sha512;
    }
    if oid == RSASSA_PSS
        && let Some((0x30, pss_params, _)) = read_der_tlv(params)
        && let Some((0xa0, hash_alg_seq, _)) = read_der_tlv(pss_params)
        && let Some((0x30, alg_id, _)) = read_der_tlv(hash_alg_seq)
        && let Some((0x06, hash_oid, _)) = read_der_tlv(alg_id)
    {
        if hash_oid == NIST_SHA384 {
            return EndpointHash::Sha384;
        }
        if hash_oid == NIST_SHA512 {
            return EndpointHash::Sha512;
        }
    }
    EndpointHash::Sha256
}

/// Public within crate for regression testing (`tls-server-end-point`).
pub(crate) fn tls_server_end_point_hash(der: &[u8]) -> Vec<u8> {
    match certificate_endpoint_hash(der) {
        EndpointHash::Sha256 => Sha256::digest(der).to_vec(),
        EndpointHash::Sha384 => Sha384::digest(der).to_vec(),
        EndpointHash::Sha512 => Sha512::digest(der).to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_ca_file_is_refused_with_its_name() {
        let error = MakeRustls::new(Some(Path::new("/nonexistent/ca.pem")))
            .err()
            .expect("refused");
        assert!(error.to_string().contains("/nonexistent/ca.pem"), "{error}");
    }

    #[test]
    fn a_host_name_becomes_a_server_name() {
        let roots = rustls::RootCertStore::empty();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut make = MakeRustls {
            config: Arc::new(config),
        };
        assert!(make.make_tls_connect("db.example.com").is_ok());
        assert!(make.make_tls_connect("10.0.0.5").is_ok());
        assert!(make.make_tls_connect("not a host").is_err());
    }

    #[test]
    fn channel_binding_matches_rfc5929_hash_algorithm() {
        let wrap_cert = |sig_oid: &[u8]| {
            let mut oid_tlv = vec![0x06, sig_oid.len() as u8];
            oid_tlv.extend_from_slice(sig_oid);
            oid_tlv.extend_from_slice(&[0x05, 0x00]); // NULL params
            let mut sig_alg = vec![0x30, oid_tlv.len() as u8];
            sig_alg.extend_from_slice(&oid_tlv);
            let mut body = vec![0x30, 0x00]; // empty tbsCertificate
            body.extend_from_slice(&sig_alg);
            body.extend_from_slice(&[0x03, 0x01, 0x00]); // empty BIT STRING
            let mut cert = vec![0x30, body.len() as u8];
            cert.extend_from_slice(&body);
            cert
        };
        // sha256WithRSAEncryption -> SHA-256 (32 bytes)
        let sha256_cert = wrap_cert(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]);
        assert_eq!(
            tls_server_end_point_hash(&sha256_cert),
            Sha256::digest(&sha256_cert).to_vec()
        );
        // sha1WithRSAEncryption -> RFC 5929 upgrades to SHA-256 (32 bytes)
        let sha1_cert = wrap_cert(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x05]);
        assert_eq!(
            tls_server_end_point_hash(&sha1_cert),
            Sha256::digest(&sha1_cert).to_vec()
        );
        // ecdsa-with-SHA384 -> SHA-384 (48 bytes)
        let sha384_cert = wrap_cert(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03]);
        assert_eq!(
            tls_server_end_point_hash(&sha384_cert),
            Sha384::digest(&sha384_cert).to_vec()
        );
        // sha512WithRSAEncryption -> SHA-512 (64 bytes)
        let sha512_cert = wrap_cert(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d]);
        assert_eq!(
            tls_server_end_point_hash(&sha512_cert),
            Sha512::digest(&sha512_cert).to_vec()
        );
    }
}
