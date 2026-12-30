use crate::emacs_core::gnutls_entries::{
    builtin_gnutls_error_fatalp, builtin_gnutls_error_string,
    builtin_gnutls_peer_status_warning_describe,
};
use crate::emacs_core::value::Value;
use neovm_system::emacs_core::tls::{
    GnutlsCredentialType, TlsBackendError, TlsCloseNotifyResult, TlsStreamIo, TlsTrustRoots,
    certificate_details_value_pem, der_certificate_to_pem, format_x509_certificate_pem,
    gnutls_available_capabilities, gnutls_close_notify_result_value, gnutls_peer_status_to_value,
    parse_gnutls_boot_parameters, read_rustls_process_output, rustls_root_store,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Error, ServerConfig, ServerConnection,
    SignatureScheme,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject};
use std::io::{Cursor, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;

const TEST_CERTIFICATE_PEM: &str = concat!(
    "-----BEGIN CERTIFICATE-----\n",
    "MIIFWzCCBEOgAwIBAgISAyBIAwu7NBD5CTxX8suDCMgFMA0GCSqGSIb3DQEBCwUA\n",
    "MEoxCzAJBgNVBAYTAlVTMRYwFAYDVQQKEw1MZXQncyBFbmNyeXB0MSMwIQYDVQQD\n",
    "ExpMZXQncyBFbmNyeXB0IEF1dGhvcml0eSBYMzAeFw0xOTA3MTIxMTEyMzBaFw0x\n",
    "OTEwMTAxMTEyMzBaMB0xGzAZBgNVBAMTEmxpc3RzLmZvci1vdXIuaW5mbzCCASIw\n",
    "DQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAMVoti34X46DaI2nX24C+aZ2Ofkm\n",
    "hKbidiXiRTon1MLSMGl1oNW9MyRyYYCzP4j6DNKChJnr8ZnVShh2oZD+yHWP9lpn\n",
    "XMGkbsUxejRMU9hnaAB50pXRIDAzavkVFCguFlJ8nKkv/Y1Avlw7tc2aZOd3lOZB\n",
    "Er8gJ8mRDGqqsNU+Z12I6slEstzGMpsq6AewCVw4lMjdWWgugzUrxQTRAsG87on6\n",
    "gOiQH2cMODN3L7Fq4KOLQIjb3/luQhAQhpdKmEGFLin3c+f5or3thCDuwwDtOU1l\n",
    "Zf+8t9S8pZPLrZrIs6H2xjXqCRuUY7iRNbO18Ukc6rlDYhBj9LT+cpmBbHECAwEA\n",
    "AaOCAmYwggJiMA4GA1UdDwEB/wQEAwIFoDAdBgNVHSUEFjAUBggrBgEFBQcDAQYI\n",
    "KwYBBQUHAwIwDAYDVR0TAQH/BAIwADAdBgNVHQ4EFgQUJj2pvRtl3GloH3He6FX1\n",
    "ds3X0VEwHwYDVR0jBBgwFoAUqEpqYwR93brm0Tm3pkVl7/Oo7KEwbwYIKwYBBQUH\n",
    "AQEEYzBhMC4GCCsGAQUFBzABhiJodHRwOi8vb2NzcC5pbnQteDMubGV0c2VuY3J5\n",
    "cHQub3JnMC8GCCsGAQUFBzAChiNodHRwOi8vY2VydC5pbnQteDMubGV0c2VuY3J5\n",
    "cHQub3JnLzAdBgNVHREEFjAUghJsaXN0cy5mb3Itb3VyLmluZm8wTAYDVR0gBEUw\n",
    "QzAIBgZngQwBAgEwNwYLKwYBBAGC3xMBAQEwKDAmBggrBgEFBQcCARYaaHR0cDov\n",
    "L2Nwcy5sZXRzZW5jcnlwdC5vcmcwggEDBgorBgEEAdZ5AgQCBIH0BIHxAO8AdgAp\n",
    "PFGWVMg5ZbqqUPxYB9S3b79Yeily3KTDDPTlRUf0eAAAAWvmGV7yAAAEAwBHMEUC\n",
    "ICQL2Sm14aCMLxX9a9RbySgyBfichMRdbu6QA2Mbrl4eAiEA1vgJ7snqUWCgoqEE\n",
    "3SEfK3ioMopzWBsPvG6LdCuCMRAAdQBvU3asMfAxGdiZAKRRFf93FRwR2QLBACkG\n",
    "jbIImjfZEwAAAWvmGV9oAAAEAwBGMEQCIExGqw3Lo0nSCyUuTRf92FgGASwWYji5\n",
    "UGnXuYnpJrAvAiBw8AWVag8fzZ4ogAhY9EFRNdLrUcBjStipL888vyuxKzANBgkq\n",
    "hkiG9w0BAQsFAAOCAQEAF8BBLDvSWZg57B6aDtzfUTSGetCYs3k0vJqCJlL+Pz7/\n",
    "UruCSsojQzp5R6jvvgYQ83MaIdwe2mgt+OCQB5v7ylctyBzBmYIw9nPnxEC7HlcJ\n",
    "L2K/k5ZjJFRnv4kV1Si8+TIpEAV0ksf39KGKemG8kGi4GXV1v03zSv0p8aCarpuo\n",
    "SKBJ4qlB0CvmS2MqV4KnzO0O2h0c/ZQ4jg7l53eiN7VPdRMMO1DRw+MaW6I/hEZp\n",
    "+oZQ7hhKXgKUBvF4IGwyrfyIZ8AeWKG4IP98COgyRbz7qtrAVevRKCM0ZC2t04A2\n",
    "Fcix40FKEeiE093Aj3cweMYxNLPgwgQP8Xu3kA5QEw==\n",
    "-----END CERTIFICATE-----\n",
);

#[derive(Debug)]
struct AcceptAnyServerCertificate;

impl ServerCertVerifier for AcceptAnyServerCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
        ]
    }
}

#[test]
fn nonblocking_tls_reads_drain_buffered_plaintext_before_waiting_for_ciphertext() {
    let certificate = CertificateDer::from_pem_slice(include_bytes!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/test/lisp/net/network-stream-resources/cert.pem"
    )))
    .expect("test certificate");
    let private_key = PrivateKeyDer::from_pem_slice(include_bytes!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/test/lisp/net/network-stream-resources/key.pem"
    )))
    .expect("test private key");
    let server_config = ServerConfig::builder_with_provider(loopback::default_crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("default protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate], private_key)
        .expect("server certificate and key");
    let client_config = ClientConfig::builder_with_provider(loopback::default_crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCertificate))
        .with_no_client_auth();
    let server_name = ServerName::try_from("localhost").expect("valid server name");
    let mut connection =
        ClientConnection::new(Arc::new(client_config), server_name).expect("TLS client connection");
    let mut server_connection =
        ServerConnection::new(Arc::new(server_config)).expect("TLS server connection");

    for _ in 0..10 {
        let mut client_wire = Vec::new();
        connection
            .write_tls(&mut client_wire)
            .expect("write client handshake records");
        if !client_wire.is_empty() {
            server_connection
                .read_tls(&mut Cursor::new(client_wire))
                .expect("read client handshake records");
            server_connection
                .process_new_packets()
                .expect("process client handshake records");
        }

        let mut server_wire = Vec::new();
        server_connection
            .write_tls(&mut server_wire)
            .expect("write server handshake records");
        if !server_wire.is_empty() {
            connection
                .read_tls(&mut Cursor::new(server_wire))
                .expect("read server handshake records");
            connection
                .process_new_packets()
                .expect("process server handshake records");
        }
        if !connection.is_handshaking() && !server_connection.is_handshaking() {
            break;
        }
    }
    assert!(
        !connection.is_handshaking(),
        "client handshake should finish"
    );
    assert!(
        !server_connection.is_handshaking(),
        "server handshake should finish"
    );
    // Flush post-handshake records (for example TLS 1.3 tickets and the
    // client's Finished) before constructing the application-data scenario.
    for _ in 0..4 {
        let mut client_wire = Vec::new();
        connection
            .write_tls(&mut client_wire)
            .expect("flush client post-handshake records");
        if !client_wire.is_empty() {
            server_connection
                .read_tls(&mut Cursor::new(client_wire))
                .expect("read client post-handshake records");
            server_connection
                .process_new_packets()
                .expect("process client post-handshake records");
        }

        let mut server_wire = Vec::new();
        server_connection
            .write_tls(&mut server_wire)
            .expect("flush server post-handshake records");
        if !server_wire.is_empty() {
            connection
                .read_tls(&mut Cursor::new(server_wire))
                .expect("read server post-handshake records");
            connection
                .process_new_packets()
                .expect("process server post-handshake records");
        }
        if !connection.wants_write() && !server_connection.wants_write() {
            break;
        }
    }

    let expected = vec![b'x'; 8_000];
    server_connection
        .writer()
        .write_all(&expected)
        .expect("buffer TLS test plaintext");
    let mut application_records = Vec::new();
    server_connection
        .write_tls(&mut application_records)
        .expect("write TLS application records");
    let application_records_len = application_records.len() as u64;
    let mut application_records = Cursor::new(application_records);
    let mut plaintext_bytes = 0;
    while application_records.position() < application_records_len {
        connection
            .read_tls(&mut application_records)
            .expect("read TLS application records");
        plaintext_bytes = connection
            .process_new_packets()
            .expect("decrypt TLS application records")
            .plaintext_bytes_to_read();
        if plaintext_bytes == expected.len() {
            break;
        }
    }
    assert_eq!(plaintext_bytes, expected.len());

    // Give the helper a live nonblocking socket with no bytes ready. The only
    // readable bytes are the plaintext already buffered inside rustls.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind empty test socket");
    let mut socket = TcpStream::connect(listener.local_addr().expect("listener address"))
        .expect("connect empty test socket");
    let (_peer, _) = listener.accept().expect("accept empty test socket");
    socket
        .set_nonblocking(true)
        .expect("set TLS test client nonblocking");
    // Make an outstanding TLS write hit WouldBlock. `rustls::Stream::read'
    // flushes such writes before exposing already-decrypted plaintext.
    let filler = vec![0; 65_536];
    loop {
        match socket.write(&filler) {
            Ok(0) => panic!("test socket stopped accepting filler bytes"),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) => panic!("fill test socket send buffer: {err}"),
        }
    }
    connection
        .writer()
        .write_all(b"pending TLS transport write")
        .expect("queue pending TLS write");
    assert!(connection.wants_write(), "TLS write should remain queued");

    let mut actual = Vec::new();
    let mut chunk = vec![0; 65_536];
    while actual.len() < expected.len() {
        let read = read_rustls_process_output(&mut connection, &mut socket, &mut chunk)
            .expect("buffered plaintext must not report WouldBlock");
        assert!(read > 0, "the complete TLS payload should remain readable");
        actual.extend_from_slice(&chunk[..read]);
    }

    assert_eq!(actual.len(), expected.len());
    assert!(actual.iter().all(|byte| *byte == b'x'));
}

#[test]
fn backend_errors_render_boundary_messages() {
    assert_eq!(
        TlsBackendError::InvalidHostname("bad host".to_owned()).to_string(),
        "Invalid hostname for TLS: bad host"
    );
    assert_eq!(
        TlsBackendError::Connect("bad cert".to_owned()).to_string(),
        "TLS handshake failed: bad cert"
    );
    assert_eq!(
        TlsBackendError::TrustFile {
            path: PathBuf::from("roots.pem"),
            reason: "no PEM certificates found".to_owned(),
        }
        .to_string(),
        "Invalid TLS trust file roots.pem: no PEM certificates found"
    );
    assert_eq!(
        TlsBackendError::UnexpectedEof.to_string(),
        "TLS handshake: unexpected EOF"
    );
}

#[test]
fn rustls_backend_advertises_conservative_gnutls_compatibility() {
    assert_eq!(
        gnutls_available_capabilities(),
        &[
            "macs",
            "AEAD-ciphers",
            "ciphers",
            "digests",
            "gnutls3",
            "gnutls",
        ]
    );
}

#[test]
fn gnutls_boot_parameters_parse_x509_hostname() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    let parameters = parse_gnutls_boot_parameters(
        &mut ctx,
        Value::symbol("gnutls-x509pki"),
        Value::list(vec![
            Value::keyword(":hostname"),
            Value::string("example.org"),
        ]),
    )
    .expect("valid parameters");
    assert_eq!(
        parameters.credential_type_for_test(),
        GnutlsCredentialType::X509Pki
    );
    assert_eq!(
        parameters.client_for_test().hostname_for_test(),
        "example.org"
    );
    assert_eq!(
        parameters.client_for_test().trust_roots_for_test(),
        &TlsTrustRoots::Default
    );
}

#[test]
fn gnutls_boot_parameters_preserve_trust_files_as_additional_roots() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    let parameters = parse_gnutls_boot_parameters(
        &mut ctx,
        Value::symbol("gnutls-x509pki"),
        Value::list(vec![
            Value::keyword(":hostname"),
            Value::string("example.org"),
            Value::keyword(":trustfiles"),
            Value::list(vec![
                Value::string("/first.pem"),
                Value::string("/second.pem"),
            ]),
        ]),
    )
    .expect("valid trust files");

    assert_eq!(
        parameters.client_for_test().trust_roots_for_test(),
        &TlsTrustRoots::DefaultPlusFiles(vec![
            crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(b"/first.pem"),
            crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(b"/second.pem"),
        ])
    );
}

#[cfg(unix)]
#[test]
fn gnutls_boot_parameters_encode_trust_files_with_file_name_coding_system() {
    use std::os::unix::ffi::OsStrExt;
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    ctx.set_variable("file-name-coding-system", Value::symbol("iso-8859-1"));
    let parameters = parse_gnutls_boot_parameters(
        &mut ctx,
        Value::symbol("gnutls-x509pki"),
        Value::list(vec![
            Value::keyword(":hostname"),
            Value::string("example.org"),
            Value::keyword(":trustfiles"),
            Value::list(vec![Value::string("/café.pem")]),
        ]),
    )
    .expect("latin-1 trustfile must encode through ENCODE_FILE");

    let TlsTrustRoots::DefaultPlusFiles(files) =
        parameters.client_for_test().trust_roots_for_test()
    else {
        panic!("expected DefaultPlusFiles");
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].as_os_str().as_bytes(), b"/caf\xe9.pem");

    // Embedded NUL must be rejected by ENCODE_FILE just like GNU `gnutls.c:2147`.
    let nul_path = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
        b"/bad\0.pem".to_vec(),
    ));
    assert!(
        parse_gnutls_boot_parameters(
            &mut ctx,
            Value::symbol("gnutls-x509pki"),
            Value::list(vec![
                Value::keyword(":hostname"),
                Value::string("example.org"),
                Value::keyword(":trustfiles"),
                Value::list(vec![nul_path]),
            ]),
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn gnutls_boot_parameters_survive_gc_and_plist_mutation_during_trustfile_encoding() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::load_boot::create_bootstrap_evaluator_cached()
        .expect("cached bootstrap evaluator");
    ctx.eval_str(
        r#"(progn
             (defvar tls-gc-proplist nil)
             (defvar tls-gc-runs 0)
             (defun tls-gc-pre-write (_from _to)
               (setq tls-gc-runs (1+ tls-gc-runs))
               (when (consp tls-gc-proplist)
                 (setcdr (cdr tls-gc-proplist) nil))
               (garbage-collect)
               nil)
             (define-coding-system 'tls-gc-utf-8
               "UTF-8 coding that detaches proplist and triggers GC"
               :coding-type 'utf-8
               :mnemonic ?G
               :pre-write-conversion 'tls-gc-pre-write))"#,
    )
    .expect("coding hook setup");
    ctx.set_variable("file-name-coding-system", Value::symbol("tls-gc-utf-8"));
    let proplist = Value::list(vec![
        Value::keyword(":hostname"),
        Value::string("example.org"),
        Value::keyword(":trustfiles"),
        Value::list(vec![
            Value::string("/first-\u{00e9}.pem"),
            Value::string("/second-\u{00e9}.pem"),
        ]),
        Value::keyword(":complete-negotiation"),
        Value::T,
    ]);
    ctx.set_variable("tls-gc-proplist", proplist);

    let parameters =
        parse_gnutls_boot_parameters(&mut ctx, Value::symbol("gnutls-x509pki"), proplist)
            .expect("detached trustfiles and complete-negotiation must survive GC");
    assert_eq!(
        ctx.visible_variable_value_or_nil("tls-gc-runs"),
        Value::fixnum(2)
    );
    assert_eq!(
        parameters.client_for_test().trust_roots_for_test(),
        &TlsTrustRoots::DefaultPlusFiles(vec![
            crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(
                "/first-\u{00e9}.pem".as_bytes()
            ),
            crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(
                "/second-\u{00e9}.pem".as_bytes()
            ),
        ])
    );
}

#[test]
fn gnutls_boot_parameters_reject_non_string_trust_file_entries() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    let error = parse_gnutls_boot_parameters(
        &mut ctx,
        Value::symbol("gnutls-x509pki"),
        Value::list(vec![
            Value::keyword(":hostname"),
            Value::string("example.org"),
            Value::keyword(":trustfiles"),
            Value::list(vec![Value::fixnum(1)]),
        ]),
    )
    .unwrap_err();

    match error.into_kind() {
        neovm_value::error::FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            assert_eq!(signal.data, vec![Value::string("Invalid trustfile")]);
        }
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn rustls_root_store_adds_certificates_from_explicit_trust_files() {
    let certificate = crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(
        crate::test_utils::workspace_root()
            .join("test/lisp/net/network-stream-resources/cert.pem")
            .as_os_str()
            .as_encoded_bytes(),
    );
    let default_roots = rustls_root_store(&TlsTrustRoots::Default).expect("default roots");
    let augmented_roots = rustls_root_store(&TlsTrustRoots::DefaultPlusFiles(vec![certificate]))
        .expect("explicit PEM root");

    assert_eq!(augmented_roots.len(), default_roots.len() + 1);
}

#[test]
fn gnutls_boot_parameters_validate_gnu_argument_shape() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    let type_error =
        parse_gnutls_boot_parameters(&mut ctx, Value::fixnum(1), Value::NIL).unwrap_err();
    match type_error.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }

    let list_error =
        parse_gnutls_boot_parameters(&mut ctx, Value::symbol("gnutls-x509pki"), Value::fixnum(1))
            .unwrap_err();
    match list_error.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }

    let hostname_error =
        parse_gnutls_boot_parameters(&mut ctx, Value::symbol("gnutls-x509pki"), Value::NIL)
            .unwrap_err();
    match hostname_error.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string(
                    "gnutls-boot: invalid :hostname parameter (not a string)"
                )]
            );
        }
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn format_x509_certificate_rejects_invalid_pem() {
    assert!(format_x509_certificate_pem(b"x").is_err());
}

#[test]
fn format_x509_certificate_extracts_parsed_fields() {
    let formatted =
        format_x509_certificate_pem(TEST_CERTIFICATE_PEM.as_bytes()).expect("valid cert");
    assert!(formatted.contains("X.509 Certificate"));
    assert!(formatted.contains("Subject: CN=lists.for-our.info"));
    assert!(formatted.contains("Issuer: C=US, O=Let's Encrypt, CN=Let's Encrypt Authority X3"));
    assert!(formatted.contains("Signature Algorithm: 1.2.840.113549.1.1.11"));
}

#[test]
fn der_certificates_are_formatted_as_pem_blocks() {
    assert_eq!(
        der_certificate_to_pem(&[1, 2, 3]),
        "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n"
    );
}

#[test]
fn certificate_details_value_uses_gnu_peer_status_plist_shape() {
    crate::test_utils::init_test_tracing();
    let details = certificate_details_value_pem(TEST_CERTIFICATE_PEM).expect("valid cert");
    let items = neovm_value::value::list_to_vec(&details).expect("plist");
    assert_eq!(items[0], Value::keyword(":version"));
    assert_eq!(items[1], Value::fixnum(3));
    assert_eq!(items[2], Value::keyword(":serial-number"));
    assert_eq!(items[4], Value::keyword(":issuer"));
    assert_eq!(
        items[5],
        Value::string("C=US, O=Let's Encrypt, CN=Let's Encrypt Authority X3")
    );
    assert_eq!(items[6], Value::keyword(":valid-from"));
    assert_eq!(items[7], Value::string("2019-07-12"));
    assert_eq!(items[8], Value::keyword(":valid-to"));
    assert_eq!(items[9], Value::string("2019-10-10"));
    assert_eq!(items[10], Value::keyword(":subject"));
    assert_eq!(items[11], Value::string("CN=lists.for-our.info"));
    assert!(items.contains(&Value::keyword(":pem")));
}

#[test]
fn gnutls_close_notify_results_use_gnu_error_symbols() {
    assert_eq!(
        gnutls_close_notify_result_value(TlsCloseNotifyResult::Success),
        Value::T
    );
    assert_eq!(
        gnutls_close_notify_result_value(TlsCloseNotifyResult::Again),
        Value::symbol("gnutls-e-again")
    );
    assert_eq!(
        gnutls_close_notify_result_value(TlsCloseNotifyResult::Interrupted),
        Value::symbol("gnutls-e-interrupted")
    );
}

#[test]
fn gnutls_peer_status_plist_matches_gnu_certificate_shape() {
    crate::test_utils::init_test_tracing();
    let status = neovm_system::test_support::authority::tls_peer_status_for_test(
        vec![":unknown-ca"],
        vec![certificate_details_value_pem(TEST_CERTIFICATE_PEM).expect("valid cert")],
        Some("ECDHE-RSA".to_owned()),
        Some("TLS1.3".to_owned()),
        Some("AES-256-GCM".to_owned()),
        Some("AEAD".to_owned()),
        Some(false),
    );

    let plist = gnutls_peer_status_to_value(&status);
    let items = neovm_value::value::list_to_vec(&plist).expect("plist");
    assert_eq!(items[0], Value::keyword(":warnings"));
    assert_eq!(
        neovm_value::value::list_to_vec(&items[1]).expect("warnings"),
        vec![Value::keyword(":unknown-ca")]
    );
    assert_eq!(items[2], Value::keyword(":certificates"));
    assert_eq!(items[4], Value::keyword(":certificate"));
    assert_eq!(items[6], Value::keyword(":key-exchange"));
    assert_eq!(items[7], Value::string("ECDHE-RSA"));
    assert_eq!(items[8], Value::keyword(":protocol"));
    assert_eq!(items[9], Value::string("TLS1.3"));
    assert_eq!(items[10], Value::keyword(":cipher"));
    assert_eq!(items[11], Value::string("AES-256-GCM"));
    assert_eq!(items[12], Value::keyword(":mac"));
    assert_eq!(items[13], Value::string("AEAD"));
    assert_eq!(items[14], Value::keyword(":encrypt-then-mac"));
    assert_eq!(items[15], Value::NIL);
    let certificate = neovm_value::value::list_to_vec(&items[5]).expect("certificate plist");
    assert!(certificate.contains(&Value::keyword(":subject")));
    assert!(certificate.contains(&Value::string("CN=lists.for-our.info")));
}

#[test]
fn gnutls_peer_status_warning_descriptions_match_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        builtin_gnutls_peer_status_warning_describe(
            &[Value::keyword(":unknown-ca")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("description"),
        Value::string("the certificate was signed by an unknown and therefore untrusted authority")
    );
    assert_eq!(
        builtin_gnutls_peer_status_warning_describe(
            &[Value::keyword(":expired")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("description"),
        Value::string("certificate has expired")
    );
    assert_eq!(
        builtin_gnutls_peer_status_warning_describe(
            &[Value::keyword(":not-a-warning")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("unknown warning"),
        Value::NIL
    );
}

#[test]
fn gnutls_error_helpers_match_gnu_type_and_known_code_rules() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        builtin_gnutls_error_string(
            &[Value::string("x")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("string"),
        Value::string("Not an error symbol or code")
    );
    assert_eq!(
        builtin_gnutls_error_string(
            &[Value::symbol("no-such")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("string"),
        Value::string("Symbol has no numeric gnutls-code property")
    );
    assert_eq!(
        builtin_gnutls_error_string(
            &[Value::symbol("gnutls-e-invalid-session")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("string"),
        Value::string("The specified session has been invalidated for some reason.")
    );

    assert_eq!(
        builtin_gnutls_error_fatalp(
            &[Value::fixnum(1)],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("fatalp"),
        Value::NIL
    );
    assert_eq!(
        builtin_gnutls_error_fatalp(
            &[Value::fixnum(-1)],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("fatalp"),
        Value::T
    );
    assert_eq!(
        builtin_gnutls_error_fatalp(
            &[Value::symbol("gnutls-e-again")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("fatalp"),
        Value::NIL
    );
    assert_eq!(
        builtin_gnutls_error_fatalp(
            &[Value::symbol("gnutls-e-invalid-session")],
            neovm_value::tagged::value::SymbolMode::Bare
        )
        .expect("fatalp"),
        Value::T
    );

    let invalid_object = builtin_gnutls_error_fatalp(
        &[Value::string("x")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .unwrap_err();
    match invalid_object.into_kind() {
        neovm_value::error::FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("Not an error symbol or code")]);
        }
        other => panic!("expected error, got {other:?}"),
    }
}

#[path = "../../../../../../../../../../test/support/tls_loopback.rs"]
pub(super) mod loopback;

#[test]
fn tls_backend_verifies_the_peer_before_exposing_encrypted_output() {
    use neovm_system::emacs_core::tls::{RustlsBackend, TlsClientBackend, TlsHandshakeProgress};
    let ca = crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(
        loopback::resources()
            .join("ca.pem")
            .as_os_str()
            .as_encoded_bytes(),
    );
    for (hostname, trust_roots, accepted) in [
        (
            "localhost",
            TlsTrustRoots::DefaultPlusFiles(vec![ca.clone()]),
            true,
        ),
        (
            "wrong.example",
            TlsTrustRoots::DefaultPlusFiles(vec![ca]),
            false,
        ),
        ("localhost", TlsTrustRoots::Default, false),
    ] {
        let peer = loopback::TlsPeer::spawn(1, std::time::Duration::ZERO, false);
        let port = peer.port;
        let socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut tls = RustlsBackend::start_client(
            socket,
            &neovm_system::test_support::authority::tls_client_parameters_for_test(
                hostname.to_owned(),
                trust_roots,
            ),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let handshake = loop {
            match tls.advance_handshake() {
                Ok(TlsHandshakeProgress::Pending(_)) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                result => break result,
            }
        };
        assert_eq!(
            matches!(handshake, Ok(TlsHandshakeProgress::Ready)),
            accepted,
            "{hostname}: {handshake:?}"
        );
        if accepted {
            let mut output = [0; 64];
            let count = loop {
                match tls.read_process_output(&mut output) {
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    result => break result.unwrap(),
                }
            };
            assert_eq!(&output[..count], b"verified loopback\n");
        } else {
            assert!(
                handshake.is_err(),
                "verification must fail, rather than remain pending"
            );
        }
        drop(tls);
        drop(peer);
    }
}

#[test]
fn tls_backend_keeps_final_handshake_writes_pending_until_flushed() {
    use neovm_system::emacs_core::tls::{
        TlsHandshakeInterest, TlsHandshakeProgress, advance_rustls_handshake,
    };
    use std::io::{ErrorKind, Read};
    struct BackpressuredTransport {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
        write_budget: usize,
    }
    impl Read for BackpressuredTransport {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            match self.input.read(bytes)? {
                0 => Err(ErrorKind::WouldBlock.into()),
                count => Ok(count),
            }
        }
    }
    impl Write for BackpressuredTransport {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let count = bytes.len().min(self.write_budget);
            if count == 0 {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.output.extend_from_slice(&bytes[..count]);
            self.write_budget -= count;
            Ok(count)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let resources = loopback::resources();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(resources.join("ca.pem")).unwrap())
        .unwrap();
    let mut client = ClientConnection::new(
        Arc::new(
            ClientConfig::builder_with_provider(loopback::default_crypto_provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        ),
        ServerName::try_from("localhost").unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(Arc::new(
        ServerConfig::builder_with_provider(loopback::default_crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_file(resources.join("server.pem")).unwrap()],
                PrivateKeyDer::from_pem_file(resources.join("server-key.pem")).unwrap(),
            )
            .unwrap(),
    ))
    .unwrap();
    let mut hello = Vec::new();
    client.write_tls(&mut hello).unwrap();
    server.read_tls(&mut Cursor::new(hello)).unwrap();
    server.process_new_packets().unwrap();
    let mut server_flight = Vec::new();
    server.write_tls(&mut server_flight).unwrap();
    let mut transport = BackpressuredTransport {
        input: Cursor::new(server_flight),
        output: Vec::new(),
        write_budget: 0,
    };
    let progress = advance_rustls_handshake(&mut client, &mut transport).unwrap();
    assert!(
        !client.is_handshaking(),
        "certificate verification has finished"
    );
    assert!(
        matches!(
            progress,
            TlsHandshakeProgress::Pending(
                TlsHandshakeInterest::Writable | TlsHandshakeInterest::ReadableAndWritable
            )
        ),
        "the peer still needs ClientFinished: {progress:?}"
    );
    transport.write_budget = 5;
    assert!(
        matches!(
            advance_rustls_handshake(&mut client, &mut transport).unwrap(),
            TlsHandshakeProgress::Pending(_)
        ),
        "partial final writes must remain pending"
    );
    transport.write_budget = usize::MAX;
    assert_eq!(
        advance_rustls_handshake(&mut client, &mut transport).unwrap(),
        TlsHandshakeProgress::Ready
    );
    server.read_tls(&mut Cursor::new(transport.output)).unwrap();
    server.process_new_packets().unwrap();
    assert!(
        !server.is_handshaking(),
        "Ready must permit the peer to finish too"
    );
}

#[test]
fn positioned_tls_credentials_and_plist_keys_follow_symbol_policy() {
    // GNU gnutls.c:2021 CHECK_SYMBOL and 2036 plist_get/EQ.
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    let credential = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("gnutls-x509pki"), Value::fixnum(4));
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    let hostname = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::keyword(":hostname"), Value::fixnum(5));
    let proplist = Value::list(vec![hostname, Value::string("example.org")]);
    ctx.set_variable("symbols-with-pos-enabled", Value::NIL);
    assert!(parse_gnutls_boot_parameters(&mut ctx, credential, proplist).is_err());
    assert!(
        parse_gnutls_boot_parameters(&mut ctx, Value::symbol("gnutls-x509pki"), proplist).is_err()
    );
    ctx.set_variable("symbols-with-pos-enabled", Value::T);
    let parameters = parse_gnutls_boot_parameters(&mut ctx, credential, proplist).unwrap();
    assert_eq!(
        parameters.client_for_test().hostname_for_test(),
        "example.org"
    );
}

#[test]
fn positioned_gnutls_status_and_algorithm_operands_follow_symbol_policy() {
    // GNU gnutls.c:1008-1009 EQ, 1329 CHECK_SYMBOL, 2890 SYMBOLP.
    use crate::emacs_core::gnutls_entries::{builtin_gnutls_errorp, builtin_gnutls_hash_digest};
    use neovm_value::tagged::value::SymbolMode;
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    let again = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("gnutls-e-again"), Value::fixnum(4));
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    let warning = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::keyword(":expired"), Value::fixnum(5));
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    let algorithm = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("SHA256"), Value::fixnum(6));
    assert_eq!(
        builtin_gnutls_errorp(&[again], SymbolMode::Bare).unwrap(),
        Value::T
    );
    assert_eq!(
        builtin_gnutls_errorp(&[again], SymbolMode::Positioned).unwrap(),
        Value::NIL
    );
    assert!(builtin_gnutls_peer_status_warning_describe(&[warning], SymbolMode::Bare).is_err());
    assert!(
        builtin_gnutls_peer_status_warning_describe(&[warning], SymbolMode::Positioned)
            .unwrap()
            .is_string()
    );
    assert!(
        builtin_gnutls_hash_digest(&[algorithm, Value::string("a")], SymbolMode::Bare).is_err()
    );
    let result =
        builtin_gnutls_hash_digest(&[algorithm, Value::string("a")], SymbolMode::Positioned)
            .unwrap();
    assert_eq!(result.as_lisp_string().unwrap().as_bytes().len(), 32);
}
