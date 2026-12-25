//! TLS configuration is loaded once per listener, before binding the port.
use crate::io::FileReader;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::Write;
use std::net::TcpStream;
use std::sync::Arc;

pub(crate) fn config(
    cert_file: &str,
    key_file: &str,
    client_ca: Option<&str>,
) -> Result<Arc<ServerConfig>, String> {
    let cert_file = cert_file.to_string();
    let key_file = key_file.to_string();
    let client_ca = client_ca.map(str::to_owned);
    crate::native::run(move || load_config(&cert_file, &key_file, client_ca.as_deref()))
}

fn load_config(
    cert_file: &str,
    key_file: &str,
    client_ca: Option<&str>,
) -> Result<Arc<ServerConfig>, String> {
    let certificates = CertificateDer::pem_reader_iter(
        FileReader::open(cert_file).map_err(|_| "cannot open certificate file")?,
    )
    .collect::<Result<Vec<_>, _>>()
    .map_err(|_| "invalid certificate chain")?;
    let key = PrivateKeyDer::from_pem_reader(
        FileReader::open(key_file).map_err(|_| "cannot read PEM private key")?,
    )
    .map_err(|_| "cannot read PEM private key")?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let mut config = if let Some(path) = client_ca {
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_reader_iter(
            FileReader::open(path).map_err(|_| "cannot open client CA file")?,
        ) {
            roots
                .add(cert.map_err(|_| "invalid client CA certificate")?)
                .map_err(|_| "invalid client CA certificate")?;
        }
        let verifier =
            rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|_| "invalid or empty client CA store")?;
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    }
    .with_single_cert(certificates, key)
    .map_err(|_| "invalid certificate or mismatched private key")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub(crate) struct Tls(pub StreamOwned<ServerConnection, crate::http_io::Socket>);

impl Drop for Tls {
    fn drop(&mut self) {
        // A cancelled write can leave ciphertext queued in rustls. Do
        // not retry it after the request scope (and its deadline) ended.
        if !self.0.conn.is_handshaking()
            && !self.0.conn.wants_write()
            && self
                .0
                .sock
                .0
                .set_write_timeout(Some(crate::http_cancel::STEP))
                .is_ok()
        {
            self.0.conn.send_close_notify();
            let _ = self.0.flush();
        }
    }
}

pub(crate) enum State {
    Fresh(TcpStream, Arc<ServerConfig>),
    Http1(Box<Tls>),
    Http2(crate::http2::Session),
    Quic(Box<quinn::Incoming>),
    Http3(crate::http2::Session),
    Closed,
}

impl State {
    pub(crate) fn negotiate(
        &mut self,
        path: &str,
        advertisement: Option<crate::http3::Advertisement>,
        server: Arc<crate::http_server::Server>,
    ) -> Result<&'static str, String> {
        if matches!(self, Self::Quic(_)) {
            let Self::Quic(incoming) = std::mem::replace(self, Self::Closed) else {
                unreachable!()
            };
            *self = Self::Http3(crate::http3::session(
                *incoming,
                Arc::from(path),
                server.clone(),
            )?);
        }
        if matches!(self, Self::Fresh(..)) {
            let Self::Fresh(stream, mut config) = std::mem::replace(self, Self::Closed) else {
                unreachable!()
            };
            Arc::make_mut(&mut config)
                .alpn_protocols
                .insert(0, b"h2".to_vec());
            *self =
                crate::http2::negotiate(stream, config, Arc::from(path), advertisement, server)?;
        }
        match self {
            Self::Http2(_) => Ok("h2"),
            Self::Http3(_) => Ok("h3"),
            Self::Http1(_) => Ok("http/1.1"),
            _ => Err("TLS connection closed".into()),
        }
    }

    pub(crate) fn raw(
        &mut self,
    ) -> Result<&mut StreamOwned<ServerConnection, crate::http_io::Socket>, String> {
        if matches!(self, Self::Fresh(..)) {
            let Self::Fresh(stream, config) = std::mem::replace(self, Self::Closed) else {
                unreachable!()
            };
            let conn = ServerConnection::new(config).map_err(|e| e.to_string())?;
            *self = Self::Http1(Box::new(Tls(StreamOwned::new(
                conn,
                crate::http_io::Socket(stream),
            ))));
        }
        match self {
            Self::Http1(tls) => Ok(&mut tls.0),
            _ => Err("expected a byte stream".into()),
        }
    }
}
