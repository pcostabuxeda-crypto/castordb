//! Certificate checks shared by the server drivers.

use std::path::Path;
use std::sync::Arc;

use tokio_rustls::rustls::{
    self,
    pki_types::{pem::PemObject, CertificateDer, ServerName},
};
use tokio_rustls::TlsConnector;

use crate::config::SslMode;
use crate::error::DbError;

/// The PEM file to trust besides the system's certificates, when they are checked at all.
/// Read here so that all drivers explain a wrong file the same way.
pub(super) async fn ca_bundle(mode: SslMode, file: Option<&Path>) -> Result<Option<Vec<u8>>, DbError> {
    let Some(path) = file.filter(|_| mode == SslMode::VerifyFull) else {
        return Ok(None);
    };
    let pem = tokio::fs::read(path).await.map_err(|error| {
        DbError::InvalidConfig(format!(
            "Could not read the CA certificate {}: {error}",
            path.display()
        ))
    })?;
    let certificates: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&pem).collect();
    if !certificates.is_ok_and(|found| !found.is_empty()) {
        return Err(DbError::InvalidConfig(format!(
            "{} is not a certificate in PEM format. It should start with -----BEGIN CERTIFICATE-----.",
            path.display()
        )));
    }
    Ok(Some(pem))
}

/// For the drivers that start TLS themselves.
pub(super) async fn connector(mode: SslMode, ca_file: Option<&Path>) -> Result<TlsConnector, DbError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| DbError::Internal(error.to_string()))?;
    let config = if mode == SslMode::VerifyFull {
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if let Some(pem) = ca_bundle(mode, ca_file).await? {
            roots.add_parsable_certificates(CertificateDer::pem_slice_iter(&pem).flatten());
        }
        config.with_root_certificates(roots)
    } else {
        config
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
    };
    Ok(TlsConnector::from(Arc::new(config.with_no_client_auth())))
}

/// For `prefer` and `require`, like the other engines and libpq: encrypt, but
/// accept any certificate, since most installations have a self-signed one.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &ServerName<'_>,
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

/// Says what to do about a rejected certificate. Every driver wraps the error of
/// the same TLS library in its own type, so only the text is common to all.
pub(super) fn explain(error: DbError) -> DbError {
    let text = error.to_string();
    if !text.contains("invalid peer certificate") && !text.contains("certificate was rejected") {
        return error;
    }
    // `BadSignature` is a CA with the right name but another key, such as one since renewed.
    let reason = if text.contains("UnknownIssuer") || text.contains("BadSignature") {
        "it is signed by an authority this computer does not know. If you trust the server, choose \
         the file of its CA certificate"
    } else if text.contains("not valid for name") || text.contains("NotValidForName") {
        "it was issued for another host name. Use the name in the certificate as the host"
    } else if text.contains("expired") || text.contains("Expired") {
        "it has expired"
    } else if text.contains("CaUsedAsEndEntity") {
        "the server presents a CA certificate as its own. It needs a certificate signed by that CA"
    } else {
        return DbError::Certificate(format!("The server's certificate was rejected: {text}"));
    };
    DbError::Certificate(format!("The server's certificate was rejected: {reason}."))
}
