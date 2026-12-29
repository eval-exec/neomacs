//! GnuTLS Lisp entries (the system/network surface).
//!
//! `gnutls-available-p`, the cipher/digest/mac tables, the error accessors,
//! `gnutls-format-certificate` and the hash/symmetric helpers bind the
//! system TLS implementation (including the X.509 PEM formatter), so their
//! bodies stay in the core command layer (STAGE4 design §5, R0; peer ruling
//! 13:3xZ) and call the system layer downward.  The subr declarations stay
//! in `subrs/mod.rs` (C14): names, arity, order and module_path unchanged.

use crate::emacs_core::builtins::expect_lisp_string;
use crate::emacs_core::error::LispCondition;
use crate::emacs_core::error::{EvalResult, expect_args, expect_args_range, signal};
use crate::emacs_core::eval::Context;
use crate::emacs_core::intern::intern;
use crate::emacs_core::tls::format_x509_certificate_pem;
use crate::emacs_core::value::{Value, ValueKind, VecLikeType, list_to_vec};
use crate::tagged::value::SymbolMode;
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::NoPadding};
use aes::{Aes128, Aes192, Aes256};
use hmac::{KeyInit, Mac, SimpleHmac};
use ring::aead;
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

pub(crate) fn builtin_gnutls_available_p(args: &[Value]) -> EvalResult {
    expect_args("gnutls-available-p", &args, 0)?;
    Ok(Value::list(
        crate::emacs_core::tls::gnutls_available_capabilities()
            .iter()
            .map(|capability| Value::symbol(*capability))
            .collect(),
    ))
}

pub(crate) fn builtin_gnutls_ciphers(args: &[Value]) -> EvalResult {
    expect_args("gnutls-ciphers", &args, 0)?;
    Ok(Value::list(
        CIPHER_ALGORITHMS
            .iter()
            .map(|algorithm| algorithm.cipher_plist())
            .collect(),
    ))
}

pub(crate) fn builtin_gnutls_digests(args: &[Value]) -> EvalResult {
    expect_args("gnutls-digests", &args, 0)?;
    Ok(Value::list(
        DIGEST_ALGORITHMS
            .iter()
            .map(|algorithm| algorithm.digest_plist())
            .collect(),
    ))
}

pub(crate) fn builtin_gnutls_macs(args: &[Value]) -> EvalResult {
    expect_args("gnutls-macs", &args, 0)?;
    Ok(Value::list(
        MAC_ALGORITHMS
            .iter()
            .map(|algorithm| algorithm.mac_plist())
            .collect(),
    ))
}

pub(crate) fn builtin_gnutls_errorp(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("gnutls-errorp", &args, 1)?;
    if mode.unwrap(args[0]) == Value::T || args[0].is_symbol_named("gnutls-e-again", mode) {
        Ok(Value::NIL)
    } else {
        Ok(Value::T)
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gnutls_error_string(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("gnutls-error-string", &args, 1)?;
    gnutls_error_string_impl(None, args[0], mode)
}

pub(crate) fn builtin_gnutls_error_string_with_ctx(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-error-string", &args, 1)?;
    gnutls_error_string_impl(Some(eval), args[0], eval.symbol_mode())
}

fn gnutls_error_string_impl(eval: Option<&Context>, error: Value, mode: SymbolMode) -> EvalResult {
    let message = match gnutls_error_code(eval, error, mode) {
        GnutlsErrorCode::SuccessSentinel => "Not an error",
        GnutlsErrorCode::Code(code) => gnutls_error_code_string(code),
        GnutlsErrorCode::SymbolWithoutCode => "Symbol has no numeric gnutls-code property",
        GnutlsErrorCode::InvalidObject => "Not an error symbol or code",
    };
    Ok(Value::string(message))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_gnutls_error_fatalp(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("gnutls-error-fatalp", &args, 1)?;
    gnutls_error_fatalp_impl(None, args[0], mode)
}

pub(crate) fn builtin_gnutls_error_fatalp_with_ctx(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args("gnutls-error-fatalp", &args, 1)?;
    gnutls_error_fatalp_impl(Some(eval), args[0], eval.symbol_mode())
}

fn gnutls_error_fatalp_impl(eval: Option<&Context>, error: Value, mode: SymbolMode) -> EvalResult {
    match gnutls_error_code(eval, error, mode) {
        GnutlsErrorCode::SuccessSentinel | GnutlsErrorCode::Code(0) => Ok(Value::NIL),
        GnutlsErrorCode::Code(-28 | -52) => Ok(Value::NIL),
        GnutlsErrorCode::Code(code) if code < 0 => Ok(Value::T),
        GnutlsErrorCode::Code(_) => Ok(Value::NIL),
        GnutlsErrorCode::SymbolWithoutCode => Err(signal(
            "error",
            vec![Value::string("Symbol has no numeric gnutls-code property")],
        )),
        GnutlsErrorCode::InvalidObject => Err(signal(
            "error",
            vec![Value::string("Not an error symbol or code")],
        )),
    }
}

enum GnutlsErrorCode {
    SuccessSentinel,
    Code(i64),
    SymbolWithoutCode,
    InvalidObject,
}

fn gnutls_error_code(eval: Option<&Context>, value: Value, mode: SymbolMode) -> GnutlsErrorCode {
    if mode.unwrap(value) == Value::T {
        return GnutlsErrorCode::SuccessSentinel;
    }
    match mode.unwrap(value).kind() {
        ValueKind::Fixnum(code) => GnutlsErrorCode::Code(code),
        ValueKind::Nil => GnutlsErrorCode::SymbolWithoutCode,
        ValueKind::Symbol(_) => gnutls_symbol_error_code(eval, value, mode),
        _ => GnutlsErrorCode::InvalidObject,
    }
}

fn gnutls_symbol_error_code(
    eval: Option<&Context>,
    value: Value,
    mode: SymbolMode,
) -> GnutlsErrorCode {
    if let Some(eval) = eval
        && let Some(symbol) = value.as_symbol_id(mode)
        && let Some(code) = eval
            .obarray()
            .get_property_id(symbol, intern("gnutls-code"))
    {
        return match code.kind() {
            ValueKind::Fixnum(code) => GnutlsErrorCode::Code(code),
            ValueKind::Float | ValueKind::Veclike(VecLikeType::Bignum) => {
                GnutlsErrorCode::InvalidObject
            }
            _ => GnutlsErrorCode::SymbolWithoutCode,
        };
    }

    match value.as_symbol_name(mode) {
        Some("gnutls-e-again") => GnutlsErrorCode::Code(-28),
        Some("gnutls-e-interrupted") => GnutlsErrorCode::Code(-52),
        Some("gnutls-e-invalid-session") => GnutlsErrorCode::Code(-10),
        Some("gnutls-e-not-ready-for-handshake") => GnutlsErrorCode::Code(-65500),
        _ => GnutlsErrorCode::SymbolWithoutCode,
    }
}

fn gnutls_error_code_string(code: i64) -> &'static str {
    match code {
        0 => "Success.",
        -9 => "Error decoding the received TLS packet.",
        -10 => "The specified session has been invalidated for some reason.",
        -15 => "An unexpected TLS packet was received.",
        -28 => "Resource temporarily unavailable, try again.",
        -52 => "Function was interrupted.",
        -53 => "Error in the push function.",
        -54 => "Error in the pull function.",
        -110 => "The TLS connection was non-properly terminated.",
        _ => "(unknown error code)",
    }
}

pub(crate) fn builtin_gnutls_peer_status_warning_describe(
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("gnutls-peer-status-warning-describe", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    let Some(symbol) = args[0].as_symbol_name(mode) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    };
    let Some(description) = gnutls_peer_status_warning_description(symbol) else {
        return Ok(Value::NIL);
    };
    Ok(Value::string(description))
}

fn gnutls_peer_status_warning_description(symbol: &str) -> Option<&'static str> {
    match symbol {
        ":invalid" => Some("certificate could not be verified"),
        ":revoked" => Some("certificate was revoked (CRL)"),
        ":self-signed" => Some("certificate signer was not found (self-signed)"),
        ":unknown-ca" => {
            Some("the certificate was signed by an unknown and therefore untrusted authority")
        }
        ":not-ca" => Some("certificate signer is not a CA"),
        ":insecure" => Some("certificate was signed with an insecure algorithm"),
        ":not-activated" => Some("certificate is not yet activated"),
        ":expired" => Some("certificate has expired"),
        ":no-host-match" => Some("certificate host does not match hostname"),
        ":signature-failure" => Some("certificate signature could not be verified"),
        ":revocation-data-superseded" => {
            Some("certificate revocation data are old and have been superseded")
        }
        ":revocation-data-issued-in-future" => {
            Some("certificate revocation data have a future issue date")
        }
        ":signer-constraints-failure" => Some("certificate signer constraints were violated"),
        ":purpose-mismatch" => Some("certificate does not match the intended purpose"),
        ":missing-ocsp-status" => Some(
            "certificate requires the server to send a OCSP certificate status, but no status was received",
        ),
        ":invalid-ocsp-status" => Some("the received OCSP certificate status is invalid"),
        _ => None,
    }
}

pub(crate) fn builtin_gnutls_format_certificate(args: &[Value]) -> EvalResult {
    expect_args("gnutls-format-certificate", &args, 1)?;
    let cert = expect_lisp_string(&args[0])?;
    let formatted = format_x509_certificate_pem(cert.as_bytes()).map_err(|err| {
        signal(
            "error",
            vec![Value::string(format!(
                "gnutls-format-certificate error: {err}"
            ))],
        )
    })?;
    Ok(Value::string(formatted))
}

pub(crate) fn builtin_gnutls_hash_digest(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("gnutls-hash-digest", &args, 2)?;
    // GNU `Fgnutls_hash_digest` (`src/gnutls.c:2879-2882`) validates INPUT's
    // buffer/string/cons shape before resolving DIGEST-METHOD.
    validate_gnutls_crypto_input_shape(args[1])?;
    let algorithm = gnutls_digest_algorithm(&args[0], mode)?;
    let input = gnutls_crypto_input_bytes(&args[1], "digest input")?;
    Ok(unibyte_value(&algorithm.digest(&input)))
}

pub(crate) fn builtin_gnutls_hash_mac(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("gnutls-hash-mac", &args, 3)?;
    // GNU `Fgnutls_hash_mac` (`src/gnutls.c:2784-2792`) validates INPUT, then
    // KEY, before resolving HASH-METHOD.
    validate_gnutls_crypto_input_shape(args[2])?;
    validate_gnutls_crypto_input_shape(args[1])?;
    let algorithm = gnutls_mac_algorithm(&args[0], mode)?;
    let key = gnutls_crypto_input_bytes(&args[1], "MAC key")?;
    let input = gnutls_crypto_input_bytes(&args[2], "MAC input")?;
    Ok(unibyte_value(&algorithm.hmac(&key, &input)?))
}

pub(crate) fn builtin_gnutls_symmetric_decrypt(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args_range("gnutls-symmetric-decrypt", &args, 4, 5)?;
    gnutls_symmetric_cipher(args, GnutlsCipherOperation::Decrypt, mode)
}

pub(crate) fn builtin_gnutls_symmetric_encrypt(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args_range("gnutls-symmetric-encrypt", &args, 4, 5)?;
    gnutls_symmetric_cipher(args, GnutlsCipherOperation::Encrypt, mode)
}

#[derive(Clone, Copy)]
struct GnutlsDigestAlgorithm {
    name: &'static str,
    id: i64,
    length: usize,
}

const DIGEST_ALGORITHMS: &[GnutlsDigestAlgorithm] = &[
    GnutlsDigestAlgorithm {
        name: "SHA1",
        id: 1,
        length: 20,
    },
    GnutlsDigestAlgorithm {
        name: "SHA224",
        id: 2,
        length: 28,
    },
    GnutlsDigestAlgorithm {
        name: "SHA256",
        id: 3,
        length: 32,
    },
    GnutlsDigestAlgorithm {
        name: "SHA384",
        id: 4,
        length: 48,
    },
    GnutlsDigestAlgorithm {
        name: "SHA512",
        id: 5,
        length: 64,
    },
];

const MAC_ALGORITHMS: &[GnutlsDigestAlgorithm] = DIGEST_ALGORITHMS;

/// Strongly-typed CBC cipher backend (all AES-CBC variants via `aes`+`cbc`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AesCbcCipher {
    Aes128,
    Aes192,
    Aes256,
}

/// Strongly-typed AEAD cipher backend (via `ring::aead`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingAeadCipher {
    Aes128Gcm,
    Aes256Gcm,
    ChaCha20Poly1305,
}

impl RingAeadCipher {
    fn algorithm(self) -> &'static aead::Algorithm {
        match self {
            Self::Aes128Gcm => &aead::AES_128_GCM,
            Self::Aes256Gcm => &aead::AES_256_GCM,
            Self::ChaCha20Poly1305 => &aead::CHACHA20_POLY1305,
        }
    }
}

/// Single-source-of-truth cipher mode + implementation dispatch so invalid
/// mode/algorithm combinations are unrepresentable at compile time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GnutlsCipherSpec {
    Cbc(AesCbcCipher),
    Aead {
        cipher: RingAeadCipher,
        tag_size: usize,
    },
}

#[derive(Clone, Copy, Debug)]
struct GnutlsCipherAlgorithm {
    name: &'static str,
    id: i64,
    spec: GnutlsCipherSpec,
    block_size: usize,
    key_size: usize,
    iv_size: usize,
}

const CIPHER_ALGORITHMS: &[GnutlsCipherAlgorithm] = &[
    GnutlsCipherAlgorithm {
        name: "AES-128-CBC",
        id: 4,
        spec: GnutlsCipherSpec::Cbc(AesCbcCipher::Aes128),
        block_size: 16,
        key_size: 16,
        iv_size: 16,
    },
    GnutlsCipherAlgorithm {
        name: "AES-192-CBC",
        id: 9,
        spec: GnutlsCipherSpec::Cbc(AesCbcCipher::Aes192),
        block_size: 16,
        key_size: 24,
        iv_size: 16,
    },
    GnutlsCipherAlgorithm {
        name: "AES-256-CBC",
        id: 5,
        spec: GnutlsCipherSpec::Cbc(AesCbcCipher::Aes256),
        block_size: 16,
        key_size: 32,
        iv_size: 16,
    },
    GnutlsCipherAlgorithm {
        name: "AES-128-GCM",
        id: 10,
        spec: GnutlsCipherSpec::Aead {
            cipher: RingAeadCipher::Aes128Gcm,
            tag_size: 16,
        },
        block_size: 16,
        key_size: 16,
        iv_size: 12,
    },
    GnutlsCipherAlgorithm {
        name: "AES-256-GCM",
        id: 11,
        spec: GnutlsCipherSpec::Aead {
            cipher: RingAeadCipher::Aes256Gcm,
            tag_size: 16,
        },
        block_size: 16,
        key_size: 32,
        iv_size: 12,
    },
    GnutlsCipherAlgorithm {
        name: "CHACHA20-POLY1305",
        id: 23,
        spec: GnutlsCipherSpec::Aead {
            cipher: RingAeadCipher::ChaCha20Poly1305,
            tag_size: 16,
        },
        block_size: 64,
        key_size: 32,
        iv_size: 12,
    },
];

impl GnutlsDigestAlgorithm {
    fn digest_plist(self) -> Value {
        Value::list(vec![
            Value::symbol(self.name),
            Value::keyword(":digest-algorithm-id"),
            Value::fixnum(self.id),
            Value::keyword(":type"),
            Value::symbol("gnutls-digest-algorithm"),
            Value::keyword(":digest-algorithm-length"),
            Value::fixnum(self.length as i64),
        ])
    }

    fn mac_plist(self) -> Value {
        Value::list(vec![
            Value::symbol(self.name),
            Value::keyword(":mac-algorithm-id"),
            Value::fixnum(self.id),
            Value::keyword(":type"),
            Value::symbol("gnutls-mac-algorithm"),
            Value::keyword(":mac-algorithm-length"),
            Value::fixnum(self.length as i64),
            Value::keyword(":mac-algorithm-keysize"),
            Value::fixnum(self.length as i64),
            Value::keyword(":mac-algorithm-noncesize"),
            Value::fixnum(0),
        ])
    }

    fn digest(self, input: &[u8]) -> Vec<u8> {
        match self.name {
            "SHA1" => digest_with::<Sha1>(input),
            "SHA224" => digest_with::<Sha224>(input),
            "SHA256" => digest_with::<Sha256>(input),
            "SHA384" => digest_with::<Sha384>(input),
            "SHA512" => digest_with::<Sha512>(input),
            _ => unreachable!("unknown GnuTLS digest algorithm"),
        }
    }

    fn hmac(self, key: &[u8], input: &[u8]) -> Result<Vec<u8>, crate::emacs_core::error::Flow> {
        match self.name {
            "SHA1" => hmac_with::<Sha1>(key, input),
            "SHA224" => hmac_with::<Sha224>(key, input),
            "SHA256" => hmac_with::<Sha256>(key, input),
            "SHA384" => hmac_with::<Sha384>(key, input),
            "SHA512" => hmac_with::<Sha512>(key, input),
            _ => unreachable!("unknown GnuTLS MAC algorithm"),
        }
    }
}

impl GnutlsCipherAlgorithm {
    fn tag_size(self) -> usize {
        match self.spec {
            GnutlsCipherSpec::Cbc(_) => 0,
            GnutlsCipherSpec::Aead { tag_size, .. } => tag_size,
        }
    }

    fn is_aead(self) -> bool {
        matches!(self.spec, GnutlsCipherSpec::Aead { .. })
    }

    fn cipher_plist(self) -> Value {
        Value::list(vec![
            Value::symbol(self.name),
            Value::keyword(":cipher-id"),
            Value::fixnum(self.id),
            Value::keyword(":type"),
            Value::symbol("gnutls-symmetric-cipher"),
            Value::keyword(":cipher-aead-capable"),
            Value::bool_val(self.is_aead()),
            Value::keyword(":cipher-tagsize"),
            Value::fixnum(self.tag_size() as i64),
            Value::keyword(":cipher-blocksize"),
            Value::fixnum(self.block_size as i64),
            Value::keyword(":cipher-keysize"),
            Value::fixnum(self.key_size as i64),
            Value::keyword(":cipher-ivsize"),
            Value::fixnum(self.iv_size as i64),
        ])
    }
}

enum GnutlsCipherOperation {
    Encrypt,
    Decrypt,
}

/// Wipe the key Lisp string in-place after cipher execution, matching GNU
/// `src/gnutls.c:2592-2593, 2626-2627` (`if (STRINGP (XCAR (key))) Fclear_string (XCAR (key))`).
fn clear_gnutls_key_string(key_arg: Value) {
    if key_arg.is_string() {
        let _ = key_arg.clear_string_contents();
    } else if key_arg.is_cons() {
        let car = key_arg.cons_car();
        if car.is_string() {
            let _ = car.clear_string_contents();
        }
    }
}

fn gnutls_symmetric_cipher(
    args: &[Value],
    operation: GnutlsCipherOperation,
    mode: SymbolMode,
) -> Result<Value, crate::emacs_core::error::Flow> {
    // GNU `gnutls_symmetric` (`src/gnutls.c:2497-2510`) validates KEY, then
    // INPUT, then IV as buffer/string/cons before resolving CIPHER.
    validate_gnutls_crypto_input_shape(args[1])?;
    validate_gnutls_crypto_input_shape(args[3])?;
    validate_gnutls_crypto_input_shape(args[2])?;

    let algorithm = gnutls_cipher_algorithm(&args[0], mode)?;
    let aead_auth_arg = args.get(4).filter(|v| !v.is_nil());

    let key = gnutls_crypto_input_bytes(&args[1], "cipher key")?;
    if key.len() != algorithm.key_size {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "GnuTLS cipher key length must be {} bytes",
                algorithm.key_size
            ))],
        ));
    }

    let iv = gnutls_cipher_iv_bytes(&args[2], algorithm.iv_size, mode)?;
    let input = gnutls_crypto_input_bytes(&args[3], "cipher input")?;

    let result = match algorithm.spec {
        GnutlsCipherSpec::Cbc(cbc_cipher) => {
            // GNU `src/gnutls.c:2584-2643` ignores `aead_auth` for non-AEAD ciphers.
            if input.len() % algorithm.block_size != 0 {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "GnuTLS cipher input length must be a multiple of {} bytes",
                        algorithm.block_size
                    ))],
                ));
            }
            let out = match (cbc_cipher, operation) {
                (AesCbcCipher::Aes128, GnutlsCipherOperation::Encrypt) => {
                    encrypt_aes_cbc::<Aes128>(&key, &iv, &input)
                }
                (AesCbcCipher::Aes128, GnutlsCipherOperation::Decrypt) => {
                    decrypt_aes_cbc::<Aes128>(&key, &iv, &input)
                }
                (AesCbcCipher::Aes192, GnutlsCipherOperation::Encrypt) => {
                    encrypt_aes_cbc::<Aes192>(&key, &iv, &input)
                }
                (AesCbcCipher::Aes192, GnutlsCipherOperation::Decrypt) => {
                    decrypt_aes_cbc::<Aes192>(&key, &iv, &input)
                }
                (AesCbcCipher::Aes256, GnutlsCipherOperation::Encrypt) => {
                    encrypt_aes_cbc::<Aes256>(&key, &iv, &input)
                }
                (AesCbcCipher::Aes256, GnutlsCipherOperation::Decrypt) => {
                    decrypt_aes_cbc::<Aes256>(&key, &iv, &input)
                }
            };
            clear_gnutls_key_string(args[1]);
            out?
        }
        GnutlsCipherSpec::Aead { cipher, .. } => {
            let aad_bytes = match aead_auth_arg {
                Some(auth) => gnutls_crypto_input_bytes(auth, "AEAD cipher auth")?,
                None => Vec::new(),
            };
            let out = run_ring_aead(
                algorithm.name,
                cipher.algorithm(),
                &key,
                &iv,
                &aad_bytes,
                &input,
                operation,
            );
            clear_gnutls_key_string(args[1]);
            out?
        }
    };
    Ok(Value::list(vec![
        unibyte_value(&result),
        unibyte_value(&iv),
    ]))
}

fn encrypt_aes_cbc<C>(
    key: &[u8],
    iv: &[u8],
    input: &[u8],
) -> Result<Vec<u8>, crate::emacs_core::error::Flow>
where
    C: aes::cipher::BlockCipherEncrypt + aes::cipher::KeyInit,
{
    Ok(cbc::Encryptor::<C>::new_from_slices(key, iv)
        .map_err(|_| gnutls_cipher_extraction_error("cipher parameters"))?
        .encrypt_padded_vec::<NoPadding>(input))
}

fn decrypt_aes_cbc<C>(
    key: &[u8],
    iv: &[u8],
    input: &[u8],
) -> Result<Vec<u8>, crate::emacs_core::error::Flow>
where
    C: aes::cipher::BlockCipherDecrypt + aes::cipher::KeyInit,
{
    cbc::Decryptor::<C>::new_from_slices(key, iv)
        .map_err(|_| gnutls_cipher_extraction_error("cipher parameters"))?
        .decrypt_padded_vec::<NoPadding>(input)
        .map_err(|_| {
            signal(
                "error",
                vec![Value::string("GnuTLS cipher decryption failed")],
            )
        })
}

fn run_ring_aead(
    name: &'static str,
    algorithm: &'static aead::Algorithm,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    input: &[u8],
    operation: GnutlsCipherOperation,
) -> Result<Vec<u8>, crate::emacs_core::error::Flow> {
    let unbound = aead::UnboundKey::new(algorithm, key).map_err(|_| {
        signal(
            "error",
            vec![Value::string(format!(
                "GnuTLS AEAD cipher {name} initialization failed"
            ))],
        )
    })?;
    let less_safe = aead::LessSafeKey::new(unbound);
    let nonce = aead::Nonce::try_assume_unique_for_key(iv)
        .map_err(|_| gnutls_cipher_extraction_error("cipher IV"))?;
    let aad = aead::Aad::from(aad);
    let mut in_out = input.to_vec();
    match operation {
        GnutlsCipherOperation::Encrypt => {
            less_safe
                .seal_in_place_append_tag(nonce, aad, &mut in_out)
                .map_err(|_| {
                    signal(
                        "error",
                        vec![Value::string(format!(
                            "GnuTLS AEAD cipher {name} encryption failed"
                        ))],
                    )
                })?;
            Ok(in_out)
        }
        GnutlsCipherOperation::Decrypt => {
            let plaintext = less_safe
                .open_in_place(nonce, aad, &mut in_out)
                .map_err(|_| {
                    signal(
                        "error",
                        vec![Value::string(format!(
                            "GnuTLS AEAD cipher {name} decryption failed"
                        ))],
                    )
                })?;
            Ok(plaintext.to_vec())
        }
    }
}

fn digest_with<D>(input: &[u8]) -> Vec<u8>
where
    D: Digest + Default,
{
    let mut digest = D::new();
    digest.update(input);
    digest.finalize().to_vec()
}

fn hmac_with<D>(key: &[u8], input: &[u8]) -> Result<Vec<u8>, crate::emacs_core::error::Flow>
where
    D: Digest + Default + Clone + hmac::digest::block_api::BlockSizeUser,
{
    let mut mac = SimpleHmac::<D>::new_from_slice(key).map_err(|_| {
        signal(
            "error",
            vec![Value::string("GnuTLS MAC key extraction failed")],
        )
    })?;
    Mac::update(&mut mac, input);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn gnutls_digest_algorithm(
    value: &Value,
    mode: SymbolMode,
) -> Result<GnutlsDigestAlgorithm, crate::emacs_core::error::Flow> {
    gnutls_algorithm(
        value,
        DIGEST_ALGORITHMS,
        ":digest-algorithm-id",
        "digest-method",
        mode,
    )
}

fn gnutls_mac_algorithm(
    value: &Value,
    mode: SymbolMode,
) -> Result<GnutlsDigestAlgorithm, crate::emacs_core::error::Flow> {
    gnutls_algorithm(
        value,
        MAC_ALGORITHMS,
        ":mac-algorithm-id",
        "MAC-method",
        mode,
    )
}

fn gnutls_cipher_algorithm(
    value: &Value,
    mode: SymbolMode,
) -> Result<GnutlsCipherAlgorithm, crate::emacs_core::error::Flow> {
    if let Some(name) = value.as_symbol_name(mode).or_else(|| value.as_utf8_str()) {
        if let Some(algorithm) = CIPHER_ALGORITHMS
            .iter()
            .find(|algorithm| algorithm.name == name)
        {
            return Ok(*algorithm);
        }
        return Err(invalid_gnutls_algorithm("cipher", *value));
    }

    if let ValueKind::Fixnum(id) = value.kind() {
        if let Some(algorithm) = CIPHER_ALGORITHMS
            .iter()
            .find(|algorithm| algorithm.id == id)
        {
            return Ok(*algorithm);
        }
        return Err(invalid_gnutls_algorithm("cipher", *value));
    }

    if let Some(items) = list_to_vec(value)
        && let Some(id) = plist_fixnum(&items, ":cipher-id", mode)
        && let Some(algorithm) = CIPHER_ALGORITHMS
            .iter()
            .find(|algorithm| algorithm.id == id)
    {
        return Ok(*algorithm);
    }

    Err(invalid_gnutls_algorithm("cipher", *value))
}

fn gnutls_algorithm(
    value: &Value,
    algorithms: &[GnutlsDigestAlgorithm],
    id_key: &str,
    description: &str,
    mode: SymbolMode,
) -> Result<GnutlsDigestAlgorithm, crate::emacs_core::error::Flow> {
    if let Some(name) = value.as_symbol_name(mode).or_else(|| value.as_utf8_str()) {
        if let Some(algorithm) = algorithms.iter().find(|algorithm| algorithm.name == name) {
            return Ok(*algorithm);
        }
        return Err(invalid_gnutls_algorithm(description, *value));
    }

    if let ValueKind::Fixnum(id) = value.kind() {
        if let Some(algorithm) = algorithms.iter().find(|algorithm| algorithm.id == id) {
            return Ok(*algorithm);
        }
        return Err(invalid_gnutls_algorithm(description, *value));
    }

    if let Some(items) = list_to_vec(value)
        && let Some(id) = plist_fixnum(&items, id_key, mode)
        && let Some(algorithm) = algorithms.iter().find(|algorithm| algorithm.id == id)
    {
        return Ok(*algorithm);
    }

    Err(invalid_gnutls_algorithm(description, *value))
}

fn plist_fixnum(items: &[Value], key: &str, mode: SymbolMode) -> Option<i64> {
    items.windows(2).find_map(|pair| {
        if pair[0].is_symbol_named(key, mode)
            && let ValueKind::Fixnum(id) = pair[1].kind()
        {
            return Some(id);
        }
        None
    })
}

fn invalid_gnutls_algorithm(description: &str, value: Value) -> crate::emacs_core::error::Flow {
    signal(
        "error",
        vec![
            Value::string(format!("GnuTLS {description} is invalid or not found")),
            value,
        ],
    )
}

/// GNU `src/gnutls.c` wraps a buffer or string in a 1-element list and runs
/// `CHECK_CONS` on the result before resolving the digest/MAC/cipher
/// algorithm (`gnutls_symmetric`, `Fgnutls_hash_mac`, `Fgnutls_hash_digest`).
fn validate_gnutls_crypto_input_shape(value: Value) -> Result<(), crate::emacs_core::error::Flow> {
    if value.is_buffer() || value.is_string() || value.is_cons() {
        Ok(())
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), value],
        ))
    }
}

fn gnutls_crypto_input_bytes(
    value: &Value,
    description: &str,
) -> Result<Vec<u8>, crate::emacs_core::error::Flow> {
    if let Some(string) = value.as_lisp_string() {
        return Ok(string.as_bytes().to_vec());
    }

    if !value.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), *value],
        ));
    }

    let Some(items) = list_to_vec(value) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), *value],
        ));
    };

    let mut bytes = Vec::new();
    for item in items {
        let string = expect_lisp_string(&item).map_err(|_| {
            signal(
                "error",
                vec![Value::string(format!(
                    "GnuTLS {description} extraction failed"
                ))],
            )
        })?;
        bytes.extend_from_slice(string.as_bytes());
    }
    Ok(bytes)
}

fn gnutls_cipher_iv_bytes(
    value: &Value,
    expected_size: usize,
    mode: SymbolMode,
) -> Result<Vec<u8>, crate::emacs_core::error::Flow> {
    if let Some(items) = list_to_vec(value)
        && items.len() == 2
        && items[0].as_symbol_name(mode) == Some("iv-auto")
    {
        let ValueKind::Fixnum(size) = items[1].kind() else {
            return Err(gnutls_cipher_extraction_error("cipher IV"));
        };
        if size < 0 || size as usize != expected_size {
            return Err(gnutls_cipher_extraction_error("cipher IV"));
        }
        let mut iv = vec![0; expected_size];
        getrandom::fill(&mut iv).map_err(|err| {
            signal(
                "error",
                vec![Value::string(format!(
                    "GnuTLS cipher IV generation failed: {err}"
                ))],
            )
        })?;
        return Ok(iv);
    }

    let iv = gnutls_crypto_input_bytes(value, "cipher IV")?;
    if iv.len() != expected_size {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "GnuTLS cipher IV length must be {expected_size} bytes"
            ))],
        ));
    }
    Ok(iv)
}

fn gnutls_cipher_extraction_error(description: &str) -> crate::emacs_core::error::Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "GnuTLS {description} extraction failed"
        ))],
    )
}

fn unibyte_value(bytes: &[u8]) -> Value {
    Value::heap_string(crate::heap_types::LispString::from_unibyte(bytes.to_vec()))
}
