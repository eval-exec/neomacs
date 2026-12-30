//! TLS transport and GNU-compatible TLS facade support.
//!
//! Rustls is the default transport backend, but it is deliberately kept behind
//! this module so process management and Elisp builtins do not depend on
//! rustls-specific types.

use base64::Engine;
use neovm_eval::emacs_core::builtins::{EvalResult, signal};
pub(crate) use neovm_eval::emacs_core::eval::data::process_tls::{RustlsTlsStream, TlsStream};
use neovm_value::error::Flow;
use neovm_value::error::LispCondition;
use neovm_value::error::expect_args;
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::Value;
use neovm_value::value::list_to_vec;
use rustls_pki_types::{CertificateDer, pem::PemObject};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use x509_parser::prelude::{FromDer, X509Certificate, parse_x509_pem};

#[doc(hidden)]
pub fn gnutls_available_capabilities() -> &'static [&'static str] {
    &[
        "macs",
        "AEAD-ciphers",
        "ciphers",
        "digests",
        "gnutls3",
        "gnutls",
    ]
}

#[doc(hidden)]
pub(crate) fn builtin_neomacs_tls_available_p(args: &[Value]) -> EvalResult {
    expect_args("neomacs-tls-available-p", &args, 0)?;
    Ok(Value::T)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum GnutlsCredentialType {
    X509Pki,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct GnutlsBootParameters {
    pub(crate) credential_type: GnutlsCredentialType,
    pub(crate) client: TlsClientParameters,
    pub(crate) complete_negotiation: bool,
}

/// Certificate roots a TLS client must use for peer verification.
///
/// GNU always loads system roots before adding every `:trustfiles` entry.  The
/// two variants keep the additive nature explicit: a Lisp trust file augments
/// the defaults instead of replacing them or disabling verification.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum TlsTrustRoots {
    Default,
    DefaultPlusFiles(Vec<crate::emacs_core::fileio::EncodedOsPath>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct TlsClientParameters {
    pub(crate) hostname: String,
    pub(crate) trust_roots: TlsTrustRoots,
}

impl TlsClientParameters {
    pub(crate) fn default_roots(hostname: String) -> Self {
        Self {
            hostname,
            trust_roots: TlsTrustRoots::Default,
        }
    }

    /// Borrowed client hostname (peer #1005 field remediation): the field is
    /// `pub(crate)` in every arm; the moved TLS oracle reads this getter.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn hostname_for_test(&self) -> &String {
        &self.hostname
    }

    /// Borrowed client trust roots (peer #1005 field remediation).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn trust_roots_for_test(&self) -> &TlsTrustRoots {
        &self.trust_roots
    }
}

/// Read surfaces for the moved TLS oracle (peer #1005 field remediation):
/// every field is `pub(crate)` in every arm; the oracle reads the parsed boot
/// parameters through these getters.
#[cfg(any(test, feature = "test-support"))]
impl GnutlsBootParameters {
    /// Copied negotiated credential type.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn credential_type_for_test(&self) -> GnutlsCredentialType {
        self.credential_type
    }

    /// Borrowed client parameters.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn client_for_test(&self) -> &TlsClientParameters {
        &self.client
    }
}

fn plist_first(items: &[Value], key: &str, mode: SymbolMode) -> Option<Value> {
    items
        .chunks_exact(2)
        .find(|pair| pair[0].as_symbol_name(mode) == Some(key))
        .map(|pair| pair[1])
}

fn parse_trust_files(
    roots: &mut neovm_eval::emacs_core::eval::data::file_coding::FileCodingRoots<'_>,
    items: &[Value],
    mode: SymbolMode,
) -> Result<Vec<crate::emacs_core::fileio::EncodedOsPath>, Flow> {
    let mut tail = plist_first(items, ":trustfiles", mode).unwrap_or(Value::NIL);
    let mut files = Vec::new();
    while tail.is_cons() {
        let trust_file = tail.cons_car();
        let Some(filename) = trust_file.as_lisp_string().cloned() else {
            return Err(signal("error", vec![Value::string("Invalid trustfile")]));
        };
        // GNU `Fgnutls_boot` (`src/gnutls.c:2147`) encodes each trustfile
        // through `ENCODE_FILE` before handing it to the TLS library.
        // Root `tail` in a per-step scope across `ENCODE_FILE`: a Lisp coding
        // hook can detach `:trustfiles` from `proplist` and run GC before we
        // read `tail.cons_cdr()`.
        let next = {
            let mut step_roots =
                neovm_eval::emacs_core::eval::data::file_coding::FileCodingRoots::enter(
                    roots.context(),
                );
            step_roots.root_value(tail);
            files.push(crate::emacs_core::fileio::EncodedOsPath::encode(
                step_roots.context(),
                &filename,
            )?);
            tail.cons_cdr()
        };
        tail = next;
    }
    Ok(files)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn parse_gnutls_boot_parameters(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    credential_type: Value,
    proplist: Value,
) -> Result<GnutlsBootParameters, Flow> {
    let mut roots = neovm_eval::emacs_core::eval::data::file_coding::FileCodingRoots::enter(eval);
    roots.root_value(credential_type);
    roots.root_value(proplist);
    let mode = roots.context().symbol_mode();
    let credential_type = match credential_type.as_symbol_name(mode) {
        Some("gnutls-x509pki") => GnutlsCredentialType::X509Pki,
        Some("gnutls-anon") => {
            return Err(signal(
                "error",
                vec![Value::string(
                    "GnuTLS anonymous credentials are not available",
                )],
            ));
        }
        Some(_) => {
            return Err(signal(
                "error",
                vec![Value::string("Invalid GnuTLS credential type")],
            ));
        }
        None => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), credential_type],
            ));
        }
    };

    let Some(items) = list_to_vec(&proplist) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), proplist],
        ));
    };
    roots.root_slice(&items);

    let Some(hostname) = plist_first(&items, ":hostname", mode).and_then(|v| {
        v.as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
    }) else {
        return Err(signal(
            "error",
            vec![Value::string(
                "gnutls-boot: invalid :hostname parameter (not a string)",
            )],
        ));
    };
    let complete_negotiation =
        plist_first(&items, ":complete-negotiation", mode).is_some_and(|v| !v.is_nil());
    let trust_files = parse_trust_files(&mut roots, &items, mode)?;
    let trust_roots = if trust_files.is_empty() {
        TlsTrustRoots::Default
    } else {
        TlsTrustRoots::DefaultPlusFiles(trust_files)
    };

    Ok(GnutlsBootParameters {
        credential_type,
        client: TlsClientParameters {
            hostname,
            trust_roots,
        },
        complete_negotiation,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct TlsPeerStatus {
    pub(crate) warnings: Vec<&'static str>,
    pub(crate) certificates: Vec<Value>,
    pub(crate) key_exchange: Option<String>,
    pub(crate) protocol: Option<String>,
    pub(crate) cipher: Option<String>,
    pub(crate) mac: Option<String>,
    pub(crate) encrypt_then_mac: Option<bool>,
}

impl TlsPeerStatus {
    fn new() -> Self {
        Self {
            warnings: Vec::new(),
            certificates: Vec::new(),
            key_exchange: None,
            protocol: None,
            cipher: None,
            mac: None,
            encrypt_then_mac: None,
        }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum TlsCloseNotifyResult {
    Success,
    Again,
    Interrupted,
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn gnutls_close_notify_result_value(result: TlsCloseNotifyResult) -> Value {
    match result {
        TlsCloseNotifyResult::Success => Value::T,
        TlsCloseNotifyResult::Again => Value::symbol("gnutls-e-again"),
        TlsCloseNotifyResult::Interrupted => Value::symbol("gnutls-e-interrupted"),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn gnutls_peer_status_to_value(status: &TlsPeerStatus) -> Value {
    let mut entries = Vec::new();

    if !status.warnings.is_empty() {
        entries.push(Value::keyword(":warnings"));
        entries.push(Value::list(
            status
                .warnings
                .iter()
                .map(|name| Value::keyword(*name))
                .collect(),
        ));
    }

    if !status.certificates.is_empty() {
        let certificates = Value::list(status.certificates.to_vec());
        entries.push(Value::keyword(":certificates"));
        entries.push(certificates);
        entries.push(Value::keyword(":certificate"));
        entries.push(status.certificates[0]);
    }

    if let Some(key_exchange) = &status.key_exchange {
        entries.push(Value::keyword(":key-exchange"));
        entries.push(Value::string(key_exchange.clone()));
    }

    if let Some(protocol) = &status.protocol {
        entries.push(Value::keyword(":protocol"));
        entries.push(Value::string(protocol.clone()));
    }

    if let Some(cipher) = &status.cipher {
        entries.push(Value::keyword(":cipher"));
        entries.push(Value::string(cipher.clone()));
    }

    if let Some(mac) = &status.mac {
        entries.push(Value::keyword(":mac"));
        entries.push(Value::string(mac.clone()));
    }

    if let Some(encrypt_then_mac) = status.encrypt_then_mac {
        entries.push(Value::keyword(":encrypt-then-mac"));
        entries.push(if encrypt_then_mac {
            Value::T
        } else {
            Value::NIL
        });
    }

    Value::list(entries)
}

#[derive(Debug)]
#[doc(hidden)]
pub struct CertificateFormatError {
    message: String,
}

impl CertificateFormatError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CertificateFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[doc(hidden)]
pub fn format_x509_certificate_pem(pem_bytes: &[u8]) -> Result<String, CertificateFormatError> {
    with_x509_certificate_pem(pem_bytes, format_x509_certificate)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn certificate_details_value_pem(pem: &str) -> Result<Value, CertificateFormatError> {
    with_x509_certificate_pem(pem.as_bytes(), |cert| {
        let validity = cert.validity();
        let mut entries = vec![
            Value::keyword(":version"),
            Value::fixnum(i64::from(cert.version().0 + 1)),
            Value::keyword(":serial-number"),
            Value::string(cert.raw_serial_as_string()),
            Value::keyword(":issuer"),
            Value::string(cert.issuer().to_string()),
            Value::keyword(":valid-from"),
            Value::string(asn1_date_string(&validity.not_before)),
            Value::keyword(":valid-to"),
            Value::string(asn1_date_string(&validity.not_after)),
            Value::keyword(":subject"),
            Value::string(cert.subject().to_string()),
            Value::keyword(":public-key-algorithm"),
            Value::string(public_key_algorithm_name(cert)),
            Value::keyword(":signature-algorithm"),
            Value::string(signature_algorithm_name(cert)),
            Value::keyword(":pem"),
            Value::string(pem.to_owned()),
        ];
        entries.shrink_to_fit();
        Value::list(entries)
    })
}

fn with_x509_certificate_pem<R>(
    pem_bytes: &[u8],
    f: impl FnOnce(&X509Certificate<'_>) -> R,
) -> Result<R, CertificateFormatError> {
    let (_, pem) = parse_x509_pem(pem_bytes)
        .map_err(|err| CertificateFormatError::new(format!("cannot import X.509 PEM: {err}")))?;
    if pem.label != "CERTIFICATE" {
        return Err(CertificateFormatError::new(format!(
            "expected CERTIFICATE PEM block, got {}",
            pem.label
        )));
    }

    let (remaining, cert) = X509Certificate::from_der(&pem.contents)
        .map_err(|err| CertificateFormatError::new(format!("cannot parse X.509 DER: {err}")))?;
    if !remaining.is_empty() {
        return Err(CertificateFormatError::new(
            "trailing data after X.509 certificate",
        ));
    }

    Ok(f(&cert))
}

fn format_x509_certificate(cert: &X509Certificate<'_>) -> String {
    let validity = cert.validity();
    let mut out = String::new();
    out.push_str("X.509 Certificate\n");
    out.push_str(&format!("Version: {}\n", cert.version().0 + 1));
    out.push_str(&format!("Serial Number: {}\n", cert.raw_serial_as_string()));
    out.push_str(&format!("Issuer: {}\n", cert.issuer()));
    out.push_str(&format!("Subject: {}\n", cert.subject()));
    out.push_str(&format!("Not Before: {}\n", validity.not_before));
    out.push_str(&format!("Not After: {}\n", validity.not_after));
    out.push_str(&format!(
        "Public Key Algorithm: {}\n",
        cert.public_key().algorithm.algorithm
    ));
    out.push_str(&format!(
        "Signature Algorithm: {}\n",
        cert.signature_algorithm.algorithm
    ));
    if !cert.extensions().is_empty() {
        out.push_str("Extensions:\n");
        for extension in cert.extensions() {
            out.push_str(&format!(
                "  {}{}\n",
                extension.oid,
                if extension.critical {
                    " (critical)"
                } else {
                    ""
                }
            ));
        }
    }
    out
}

fn asn1_date_string(time: &x509_parser::time::ASN1Time) -> String {
    let datetime = time.to_datetime();
    format!(
        "{:04}-{:02}-{:02}",
        datetime.year(),
        u8::from(datetime.month()),
        datetime.day()
    )
}

fn public_key_algorithm_name(cert: &X509Certificate<'_>) -> String {
    match cert
        .public_key()
        .algorithm
        .algorithm
        .to_id_string()
        .as_str()
    {
        "1.2.840.113549.1.1.1" => "RSA".to_owned(),
        "1.2.840.10045.2.1" => "EC/ECDSA".to_owned(),
        other => other.to_owned(),
    }
}

fn signature_algorithm_name(cert: &X509Certificate<'_>) -> String {
    match cert.signature_algorithm.algorithm.to_id_string().as_str() {
        "1.2.840.113549.1.1.5" => "RSA-SHA1".to_owned(),
        "1.2.840.113549.1.1.11" => "RSA-SHA256".to_owned(),
        "1.2.840.113549.1.1.12" => "RSA-SHA384".to_owned(),
        "1.2.840.113549.1.1.13" => "RSA-SHA512".to_owned(),
        "1.2.840.10045.4.3.2" => "ECDSA-SHA256".to_owned(),
        "1.2.840.10045.4.3.3" => "ECDSA-SHA384".to_owned(),
        "1.2.840.10045.4.3.4" => "ECDSA-SHA512".to_owned(),
        other => other.to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TlsHandshakeInterest {
    Readable,
    Writable,
    ReadableAndWritable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum TlsHandshakeProgress {
    Pending(TlsHandshakeInterest),
    Ready,
}

/// TLS handshake and stream IO for the evaluator-owned stream state (peer
/// ruling 16:2xZ).  Declared and implemented in the system layer; the state
/// type lives in eval data and only its fields are read here.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) trait TlsStreamIo {
    fn handshake_interest(&self) -> TlsHandshakeInterest;
    fn advance_handshake(&mut self) -> Result<TlsHandshakeProgress, TlsBackendError>;
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()>;
    fn write_process_input_once(&mut self, bytes: &[u8]) -> std::io::Result<usize>;
    fn read_process_output(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;
    fn peer_status(&self) -> TlsPeerStatus;
    fn send_close_notify(&mut self, wait_for_peer: bool) -> std::io::Result<TlsCloseNotifyResult>;
}

impl TlsStreamIo for TlsStream {
    fn handshake_interest(&self) -> TlsHandshakeInterest {
        match self {
            Self::Rustls(stream) => rustls_handshake_interest(&stream.inner.conn),
        }
    }

    /// A bounded nonblocking turn; process ownership persists across waits.
    fn advance_handshake(&mut self) -> Result<TlsHandshakeProgress, TlsBackendError> {
        match self {
            Self::Rustls(stream) => {
                let progress =
                    advance_rustls_handshake(&mut stream.inner.conn, &mut stream.inner.sock)?;
                if progress == TlsHandshakeProgress::Ready {
                    stream.peer_certificates_pem = stream
                        .inner
                        .conn
                        .peer_certificates()
                        .map(|certs| {
                            certs
                                .iter()
                                .map(|cert| der_certificate_to_pem(cert.as_ref()))
                                .collect()
                        })
                        .unwrap_or_default();
                }
                Ok(progress)
            }
        }
    }

    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        match self {
            Self::Rustls(stream) => stream.inner.sock.set_nonblocking(nonblocking),
        }
    }

    fn write_process_input_once(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.set_nonblocking(true)?;
        match self {
            Self::Rustls(stream) => match stream.inner.write(bytes) {
                Ok(n) => {
                    match stream.inner.flush() {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(err) => return Err(err),
                    }
                    Ok(n)
                }
                Err(err) => Err(err),
            },
        }
    }

    fn read_process_output(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Rustls(stream) => {
                read_rustls_process_output(&mut stream.inner.conn, &mut stream.inner.sock, buf)
            }
        }
    }

    fn peer_status(&self) -> TlsPeerStatus {
        match self {
            Self::Rustls(stream) => rustls_peer_status(stream),
        }
    }

    fn send_close_notify(&mut self, _wait_for_peer: bool) -> std::io::Result<TlsCloseNotifyResult> {
        match self {
            Self::Rustls(stream) => {
                stream.inner.conn.send_close_notify();
                rustls_complete_io_result(stream)
            }
        }
    }
}

impl TlsStreamIo
    for neovm_eval::emacs_core::eval::data::process_state::PollRegistration<TlsStream>
{
    fn handshake_interest(&self) -> TlsHandshakeInterest {
        (**self).handshake_interest()
    }

    fn advance_handshake(&mut self) -> Result<TlsHandshakeProgress, TlsBackendError> {
        self.with_rustls_mut(|conn, sock, certs| {
            let mut transport = sock;
            let progress = advance_rustls_handshake(conn, &mut transport)?;
            if progress == TlsHandshakeProgress::Ready {
                *certs = conn
                    .peer_certificates()
                    .map(|peer_certs| {
                        peer_certs
                            .iter()
                            .map(|cert| der_certificate_to_pem(cert.as_ref()))
                            .collect()
                    })
                    .unwrap_or_default();
            }
            Ok(progress)
        })
    }

    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        (**self).set_nonblocking(nonblocking)
    }

    fn write_process_input_once(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.set_nonblocking(true)?;
        self.with_rustls_mut(|conn, sock, _| {
            let mut transport = sock;
            let mut stream = rustls::Stream::new(conn, &mut transport);
            match stream.write(bytes) {
                Ok(n) => {
                    match stream.flush() {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(err) => return Err(err),
                    }
                    Ok(n)
                }
                Err(err) => Err(err),
            }
        })
    }

    fn read_process_output(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.with_rustls_mut(|conn, sock, _| {
            let mut transport = sock;
            read_rustls_process_output(conn, &mut transport, buf)
        })
    }

    fn peer_status(&self) -> TlsPeerStatus {
        (**self).peer_status()
    }

    fn send_close_notify(&mut self, _wait_for_peer: bool) -> std::io::Result<TlsCloseNotifyResult> {
        self.with_rustls_mut(|conn, sock, _| {
            conn.send_close_notify();
            let mut transport = sock;
            rustls_complete_io_result_parts(conn, &mut transport)
        })
    }
}

fn rustls_handshake_interest(connection: &rustls::ClientConnection) -> TlsHandshakeInterest {
    match (connection.wants_read(), connection.wants_write()) {
        (true, true) => TlsHandshakeInterest::ReadableAndWritable,
        (false, true) => TlsHandshakeInterest::Writable,
        _ => TlsHandshakeInterest::Readable,
    }
}

/// Drive one bounded TLS turn over a nonblocking transport. Read and write
/// remain independent so callers can retain the required readiness interest.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn advance_rustls_handshake(
    connection: &mut rustls::ClientConnection,
    transport: &mut (impl Read + Write),
) -> Result<TlsHandshakeProgress, TlsBackendError> {
    for read in [false, true, false] {
        let result = if read && connection.wants_read() {
            match connection.read_tls(transport) {
                Ok(0) if connection.is_handshaking() => return Err(TlsBackendError::UnexpectedEof),
                Ok(_) => match connection.process_new_packets() {
                    Ok(_) => Ok(()),
                    Err(error) => return Err(TlsBackendError::Protocol(error.to_string())),
                },
                Err(error) => Err(error),
            }
        } else if !read && connection.wants_write() {
            connection.write_tls(transport).map(|_| ())
        } else {
            Ok(())
        };
        match result {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(TlsBackendError::Io(error)),
        }
    }
    if !connection.is_handshaking() && !connection.wants_write() {
        Ok(TlsHandshakeProgress::Ready)
    } else {
        Ok(TlsHandshakeProgress::Pending(rustls_handshake_interest(
            connection,
        )))
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn read_rustls_process_output(
    connection: &mut rustls::ClientConnection,
    socket: &mut (impl Read + Write),
    buf: &mut [u8],
) -> std::io::Result<usize> {
    if buf.is_empty() {
        return Ok(0);
    }

    loop {
        // Rustls may already have decrypted application data from a previous
        // socket read. Drain it before asking the nonblocking socket for
        // another TLS record: `rustls::Stream::read' flushes pending writes
        // first and can return WouldBlock with plaintext still available.
        match connection.reader().read(buf) {
            Ok(read) => return Ok(read),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }

        match connection.complete_io(socket) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

fn rustls_complete_io_result_parts(
    connection: &mut rustls::ClientConnection,
    socket: &mut (impl Read + Write),
) -> std::io::Result<TlsCloseNotifyResult> {
    match connection.complete_io(socket) {
        Ok(_) => Ok(TlsCloseNotifyResult::Success),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(TlsCloseNotifyResult::Again),
        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
            Ok(TlsCloseNotifyResult::Interrupted)
        }
        Err(err) => Err(err),
    }
}

fn rustls_complete_io_result(
    stream: &mut RustlsTlsStream,
) -> std::io::Result<TlsCloseNotifyResult> {
    rustls_complete_io_result_parts(&mut stream.inner.conn, &mut stream.inner.sock)
}

fn rustls_peer_status(stream: &RustlsTlsStream) -> TlsPeerStatus {
    let mut status = TlsPeerStatus::new();
    status.certificates = stream
        .peer_certificates_pem
        .iter()
        .map(|cert| certificate_details_value_pem(cert).unwrap_or_else(|_| Value::string(cert)))
        .collect();
    status.protocol = stream
        .inner
        .conn
        .protocol_version()
        .map(rustls_protocol_name);
    if let Some(suite) = stream.inner.conn.negotiated_cipher_suite() {
        let cipher_suite = suite.suite();
        status.key_exchange = Some(rustls_key_exchange_name(cipher_suite, stream));
        status.cipher = Some(rustls_cipher_name(cipher_suite));
        status.mac = Some(rustls_mac_name(cipher_suite));
        status.encrypt_then_mac = Some(false);
    }
    status
}

fn rustls_protocol_name(version: rustls::ProtocolVersion) -> String {
    match version {
        rustls::ProtocolVersion::SSLv2 => "SSL2.0".to_owned(),
        rustls::ProtocolVersion::SSLv3 => "SSL3.0".to_owned(),
        rustls::ProtocolVersion::TLSv1_0 => "TLS1.0".to_owned(),
        rustls::ProtocolVersion::TLSv1_1 => "TLS1.1".to_owned(),
        rustls::ProtocolVersion::TLSv1_2 => "TLS1.2".to_owned(),
        rustls::ProtocolVersion::TLSv1_3 => "TLS1.3".to_owned(),
        other => format!("{other:?}"),
    }
}

fn rustls_cipher_name(cipher_suite: rustls::CipherSuite) -> String {
    match cipher_suite {
        rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => "AES-128-GCM".to_owned(),
        rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => "AES-256-GCM".to_owned(),
        rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => {
            "CHACHA20-POLY1305".to_owned()
        }
        rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256 => "AES-128-CBC".to_owned(),
        rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA384
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA384 => "AES-256-CBC".to_owned(),
        other => format!("{other:?}"),
    }
}

fn rustls_key_exchange_name(cipher_suite: rustls::CipherSuite, stream: &RustlsTlsStream) -> String {
    match cipher_suite {
        rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA384 => "ECDHE-ECDSA".to_owned(),
        rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA384 => "ECDHE-RSA".to_owned(),
        rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256 => {
            let auth = stream
                .peer_certificates_pem
                .first()
                .and_then(|pem| certificate_public_key_exchange_name(pem).ok())
                .unwrap_or_else(|| "UNKNOWN".to_owned());
            format!("ECDHE-{auth}")
        }
        other => format!("{other:?}"),
    }
}

fn certificate_public_key_exchange_name(pem: &str) -> Result<String, CertificateFormatError> {
    with_x509_certificate_pem(pem.as_bytes(), |cert| {
        match public_key_algorithm_name(cert).as_str() {
            "RSA" => "RSA".to_owned(),
            "EC/ECDSA" => "ECDSA".to_owned(),
            other => other.to_owned(),
        }
    })
}

fn rustls_mac_name(cipher_suite: rustls::CipherSuite) -> String {
    match cipher_suite {
        rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => "AEAD".to_owned(),
        rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA => "SHA1".to_owned(),
        rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256 => "SHA256".to_owned(),
        rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA384
        | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA384 => "SHA384".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Error produced by a TLS backend before conversion to GNU-shaped Lisp errors.
#[derive(Debug)]
#[doc(hidden)]
pub enum TlsBackendError {
    InvalidHostname(String),
    TrustFile { path: PathBuf, reason: String },
    Connect(String),
    Protocol(String),
    UnexpectedEof,
    Io(std::io::Error),
}

impl std::fmt::Display for TlsBackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidHostname(host) => write!(f, "Invalid hostname for TLS: {host}"),
            Self::TrustFile { path, reason } => {
                write!(f, "Invalid TLS trust file {}: {reason}", path.display())
            }
            Self::Connect(err) => write!(f, "TLS handshake failed: {err}"),
            Self::Protocol(err) => write!(f, "TLS handshake: {err}"),
            Self::UnexpectedEof => f.write_str("TLS handshake: unexpected EOF"),
            Self::Io(err) => write!(f, "TLS handshake: {err}"),
        }
    }
}

/// TLS transport backend boundary.
///
/// The process layer owns backend-neutral `TlsStream` values, while each
/// backend starts a verified client without waiting for any peer I/O.
/// `TlsStream::advance_handshake` drives bounded turns; the evaluator owns
/// readiness waits, callbacks, and cancellation between those turns.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) trait TlsClientBackend {
    fn start_client(
        tcp_stream: TcpStream,
        parameters: &TlsClientParameters,
    ) -> Result<TlsStream, TlsBackendError>;
}

/// Rustls-backed TLS transport implementation.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct RustlsBackend;

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn rustls_root_store(
    trust_roots: &TlsTrustRoots,
) -> Result<rustls::RootCertStore, TlsBackendError> {
    let mut root_store =
        rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let TlsTrustRoots::DefaultPlusFiles(files) = trust_roots else {
        return Ok(root_store);
    };

    for path in files {
        let pem = std::fs::read(path).map_err(|error| TlsBackendError::TrustFile {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
        let certificates = CertificateDer::pem_slice_iter(&pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| TlsBackendError::TrustFile {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
        if certificates.is_empty() {
            return Err(TlsBackendError::TrustFile {
                path: path.to_path_buf(),
                reason: "no PEM certificates found".to_owned(),
            });
        }
        for certificate in certificates {
            root_store
                .add(certificate)
                .map_err(|error| TlsBackendError::TrustFile {
                    path: path.to_path_buf(),
                    reason: error.to_string(),
                })?;
        }
    }
    Ok(root_store)
}

fn rustls_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: std::sync::OnceLock<Arc<rustls::crypto::CryptoProvider>> =
        std::sync::OnceLock::new();
    Arc::clone(PROVIDER.get_or_init(|| {
        #[expect(
            deprecated,
            reason = "workspace pins rustls `ring` feature without aws-lc-rs for portable builds"
        )]
        Arc::new(rustls::crypto::ring::default_provider())
    }))
}

impl TlsClientBackend for RustlsBackend {
    fn start_client(
        tcp_stream: TcpStream,
        parameters: &TlsClientParameters,
    ) -> Result<TlsStream, TlsBackendError> {
        let root_store = rustls_root_store(&parameters.trust_roots)?;
        let config = rustls::ClientConfig::builder_with_provider(rustls_crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|err| TlsBackendError::Connect(err.to_string()))?
            .with_root_certificates(root_store)
            .with_no_client_auth();

        let server_name: rustls_pki_types::ServerName<'_> = parameters
            .hostname
            .to_owned()
            .try_into()
            .map_err(|_| TlsBackendError::InvalidHostname(parameters.hostname.clone()))?;

        let tls_conn = rustls::ClientConnection::new(Arc::new(config), server_name)
            .map_err(|err| TlsBackendError::Connect(err.to_string()))?;

        tcp_stream
            .set_nonblocking(true)
            .map_err(TlsBackendError::Io)?;
        Ok(TlsStream::rustls(
            rustls::StreamOwned::new(tls_conn, tcp_stream),
            Vec::new(),
        ))
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn der_certificate_to_pem(der: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 output is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}
