//! Certificate checks shared by the server drivers.

use std::path::Path;

use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer};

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
