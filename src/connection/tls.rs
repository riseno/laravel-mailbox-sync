use std::sync::Arc;

use rustls::ClientConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use rustls_platform_verifier::Verifier;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::HANDSHAKE_TIMEOUT;
use crate::SyncError;

/// TLS 1.2 and 1.3 on aws-lc-rs, as laravel-rust's HTTP client uses, with the platform's
/// verifier and the `.trust`ed roots. There's no way to turn the checks off.
pub(super) fn config(roots: &[Vec<u8>]) -> Result<Arc<ClientConfig>, SyncError> {
    let not_pem = || SyncError::Config("A `.trust` certificate isn't a PEM certificate.".into());
    let mut extra = Vec::new();
    for pem in roots {
        let certificates = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| not_pem())?;
        if certificates.is_empty() {
            return Err(not_pem());
        }
        extra.extend(certificates);
    }

    // The platform's verifier, such as one without its root store: every mailbox's, not the user's.
    let tls_error = |error: rustls::Error| SyncError::Config(error.to_string());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = Verifier::new_with_extra_roots(extra, provider.clone()).map_err(tls_error)?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();

    Ok(Arc::new(config))
}

/// The handshake, checking the certificate against `name`.
pub(super) async fn handshake(
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
    tcp: TcpStream,
) -> Result<TlsStream<TcpStream>, SyncError> {
    let handshake = TlsConnector::from(config).connect(name, tcp);
    match timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Ok(Ok(stream)) => Ok(stream),
        // tokio-rustls wraps rustls's errors, such as a certificate that doesn't verify.
        Ok(Err(error)) => match error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        {
            Some(tls) => Err(SyncError::Tls(tls.to_string())),
            None => Err(SyncError::Unreachable(format!(
                "The TLS handshake failed: {error}"
            ))),
        },
        Err(_) => Err(SyncError::Unreachable(
            "The TLS handshake timed out.".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::config;
    use crate::SyncError;

    #[test]
    fn a_bad_trust_pem_is_the_apps_setup_and_doesnt_pause_the_mailbox() {
        let error = config(&[b"not a certificate".to_vec()]).unwrap_err();

        assert!(matches!(error, SyncError::Config(_)), "{error:?}");
        assert!(!error.is_permanent());
    }
}
