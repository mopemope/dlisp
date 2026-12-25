//! TLS configuration is loaded once per listener, before binding the port.
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::Write;
use std::net::TcpStream;
use std::sync::Arc;

pub(crate) fn config(cert_file: &str, key_file: &str) -> Result<Arc<ServerConfig>, String> {
    let certificates = CertificateDer::pem_file_iter(cert_file)
        .map_err(|_| "cannot open certificate file")?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "invalid certificate chain")?;
    let key = PrivateKeyDer::from_pem_file(key_file).map_err(|_| "cannot read PEM private key")?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_no_client_auth()
    .with_single_cert(certificates, key)
    .map_err(|_| "invalid certificate or mismatched private key")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub(crate) struct Tls(pub StreamOwned<ServerConnection, TcpStream>);

impl Drop for Tls {
    fn drop(&mut self) {
        // Closing an unused handle must not initiate a handshake.
        if !self.0.conn.is_handshaking() {
            self.0.conn.send_close_notify();
            let _ = self.0.flush();
        }
    }
}
