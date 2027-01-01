//! Cryptographic signature verification for WASM plugin host functions.
//!
//! Provides JWT signature verification using `aws-lc-rs` for RSA, ECDSA and
//! ML-DSA (RFC 9964) algorithms. Called by `host_verify_signature` to keep
//! crypto in trusted host code rather than inside the WASM sandbox.

use aws_lc_rs::signature;
use base64::Engine;
use serde::Deserialize;

/// Request from a WASM plugin to verify a cryptographic signature.
#[derive(Debug, Deserialize)]
pub struct VerifySignatureRequest {
    /// Algorithm identifier (e.g., "RS256", "ES256", "ML-DSA-65").
    pub algorithm: String,

    /// JWK public key.
    pub jwk: JwkPublicKey,

    /// Signing input: the `header.payload` portion of the JWT (UTF-8 string).
    pub message: String,

    /// Raw signature bytes (decoded from base64url).
    pub signature: Vec<u8>,
}

/// A JWK public key (subset of fields needed for verification).
#[derive(Debug, Deserialize)]
pub struct JwkPublicKey {
    /// Key type: "RSA", "EC", "AKP" or "OKP".
    pub kty: String,

    /// The algorithm the key is for. Required for an AKP key.
    #[serde(default)]
    pub alg: Option<String>,

    // RSA fields
    /// RSA modulus (base64url-encoded).
    #[serde(default)]
    pub n: Option<String>,
    /// RSA public exponent (base64url-encoded).
    #[serde(default)]
    pub e: Option<String>,

    // EC and OKP fields
    /// EC x coordinate, or the OKP public key (base64url-encoded).
    #[serde(default)]
    pub x: Option<String>,
    /// EC y coordinate (base64url-encoded).
    #[serde(default)]
    pub y: Option<String>,
    /// EC curve name ("P-256", "P-384"), or OKP subtype ("Ed25519").
    #[serde(default)]
    pub crv: Option<String>,

    // AKP fields
    /// AKP public key (base64url-encoded).
    #[serde(default, rename = "pub")]
    pub public: Option<String>,
}

/// Verify a signature using the provided JWK and algorithm.
///
/// Returns `Ok(true)` if the signature is valid, `Ok(false)` if invalid,
/// or `Err` if the request is malformed (bad key format, unsupported algorithm, etc.).
pub fn verify_signature(req: &VerifySignatureRequest) -> Result<bool, String> {
    let message = req.message.as_bytes();
    let sig = &req.signature;

    match req.jwk.kty.as_str() {
        "RSA" => verify_rsa(req, message, sig),
        "EC" => verify_ec(req, message, sig),
        "AKP" => verify_akp(req, message, sig),
        "OKP" => verify_okp(req, message, sig),
        other => Err(format!("unsupported key type: {}", other)),
    }
}

fn verify_rsa(req: &VerifySignatureRequest, message: &[u8], sig: &[u8]) -> Result<bool, String> {
    let params: &signature::RsaParameters = match req.algorithm.as_str() {
        "RS256" => &signature::RSA_PKCS1_2048_8192_SHA256,
        "RS384" => &signature::RSA_PKCS1_2048_8192_SHA384,
        "RS512" => &signature::RSA_PKCS1_2048_8192_SHA512,
        other => return Err(format!("unsupported RSA algorithm: {}", other)),
    };

    let n_b64 = req.jwk.n.as_ref().ok_or("missing RSA modulus (n)")?;
    let e_b64 = req.jwk.e.as_ref().ok_or("missing RSA exponent (e)")?;

    let n_bytes = decode_b64url(n_b64).map_err(|e| format!("invalid base64url in n: {}", e))?;
    let e_bytes = decode_b64url(e_b64).map_err(|e| format!("invalid base64url in e: {}", e))?;

    // Verify directly from the modulus/exponent instead of hand-building a DER
    // SubjectPublicKeyInfo.
    let public_key = signature::RsaPublicKeyComponents {
        n: n_bytes,
        e: e_bytes,
    };

    match public_key.verify(params, message, sig) {
        Ok(()) => Ok(true),
        Err(_) => Ok(false),
    }
}

fn verify_ec(req: &VerifySignatureRequest, message: &[u8], sig: &[u8]) -> Result<bool, String> {
    let alg: &signature::EcdsaVerificationAlgorithm = match req.algorithm.as_str() {
        "ES256" => &signature::ECDSA_P256_SHA256_FIXED,
        "ES384" => &signature::ECDSA_P384_SHA384_FIXED,
        other => return Err(format!("unsupported EC algorithm: {}", other)),
    };

    let crv = req.jwk.crv.as_deref().ok_or("missing EC curve (crv)")?;

    // Validate curve matches algorithm
    match (req.algorithm.as_str(), crv) {
        ("ES256", "P-256") | ("ES384", "P-384") => {}
        _ => {
            return Err(format!(
                "algorithm {} incompatible with curve {}",
                req.algorithm, crv
            ))
        }
    }

    let x_b64 = req.jwk.x.as_ref().ok_or("missing EC x coordinate")?;
    let y_b64 = req.jwk.y.as_ref().ok_or("missing EC y coordinate")?;

    let x_bytes = decode_b64url(x_b64).map_err(|e| format!("invalid base64url in x: {}", e))?;
    let y_bytes = decode_b64url(y_b64).map_err(|e| format!("invalid base64url in y: {}", e))?;

    // Uncompressed EC point: 0x04 || x || y
    let mut point = Vec::with_capacity(1 + x_bytes.len() + y_bytes.len());
    point.push(0x04);
    point.extend_from_slice(&x_bytes);
    point.extend_from_slice(&y_bytes);

    let public_key = signature::UnparsedPublicKey::new(alg, &point);

    match public_key.verify(message, sig) {
        Ok(()) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// ML-DSA (RFC 9964). The key's `alg` is required and must be the token's, and
/// the public key must have the length of that parameter set (FIPS 204).
fn verify_akp(req: &VerifySignatureRequest, message: &[u8], sig: &[u8]) -> Result<bool, String> {
    let (alg, public_key_len): (&signature::PqdsaVerificationAlgorithm, usize) =
        match req.algorithm.as_str() {
            "ML-DSA-44" => (&signature::ML_DSA_44, 1312),
            "ML-DSA-65" => (&signature::ML_DSA_65, 1952),
            "ML-DSA-87" => (&signature::ML_DSA_87, 2592),
            other => return Err(format!("unsupported AKP algorithm: {}", other)),
        };

    let key_alg = req
        .jwk
        .alg
        .as_deref()
        .ok_or("missing AKP key algorithm (alg)")?;
    if key_alg != req.algorithm {
        return Err(format!(
            "algorithm {} incompatible with key algorithm {}",
            req.algorithm, key_alg
        ));
    }

    let pub_b64 = req
        .jwk
        .public
        .as_ref()
        .ok_or("missing AKP public key (pub)")?;
    let public_key =
        decode_b64url(pub_b64).map_err(|e| format!("invalid base64url in pub: {}", e))?;
    if public_key.len() != public_key_len {
        return Err(format!(
            "{} public key must be {} bytes, got {}",
            req.algorithm,
            public_key_len,
            public_key.len()
        ));
    }

    match signature::UnparsedPublicKey::new(alg, &public_key).verify(message, sig) {
        Ok(()) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Ed25519 (RFC 8037, RFC 9864): the token's `alg` is `Ed25519`, or `EdDSA`,
/// which RFC 9864 deprecates and which the key's `crv` then pins to Ed25519.
/// The key's `x` is the 32-byte public key; its `alg`, when present, must be
/// the token's.
fn verify_okp(req: &VerifySignatureRequest, message: &[u8], sig: &[u8]) -> Result<bool, String> {
    if !matches!(req.algorithm.as_str(), "Ed25519" | "EdDSA") {
        return Err(format!("unsupported OKP algorithm: {}", req.algorithm));
    }
    let crv = req.jwk.crv.as_deref().ok_or("missing OKP curve (crv)")?;
    if crv != "Ed25519" {
        return Err(format!(
            "algorithm {} incompatible with curve {}",
            req.algorithm, crv
        ));
    }
    if let Some(key_alg) = req.jwk.alg.as_deref() {
        if key_alg != req.algorithm {
            return Err(format!(
                "algorithm {} incompatible with key algorithm {}",
                req.algorithm, key_alg
            ));
        }
    }
    let x_b64 = req.jwk.x.as_ref().ok_or("missing OKP public key (x)")?;
    let public_key = decode_b64url(x_b64).map_err(|e| format!("invalid base64url in x: {}", e))?;
    if public_key.len() != 32 {
        return Err(format!(
            "Ed25519 public key must be 32 bytes, got {}",
            public_key.len()
        ));
    }

    match signature::UnparsedPublicKey::new(&signature::ED25519, &public_key).verify(message, sig) {
        Ok(()) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Decode a base64url string (padding optional) into bytes, rejecting invalid
/// or non-canonical input. JWK members (`n`, `e`, `x`, `y`) are base64url per
/// RFC 7517.
fn decode_b64url(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test RSA key pair generated for testing (2048-bit).
    // These are real keys — the JWT was signed with the private key.
    //
    // Generated via: openssl genrsa 2048 | openssl rsa -pubout
    // Token: header={"alg":"RS256","typ":"JWT"}, payload={"sub":"test","iss":"barbacane"}
    const TEST_RSA_N: &str = "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw";
    const TEST_RSA_E: &str = "AQAB";

    #[test]
    fn decode_b64url_simple() {
        assert_eq!(decode_b64url("AQAB").unwrap(), vec![0x01, 0x00, 0x01]); // 65537
    }

    #[test]
    fn decode_b64url_url_safe_chars() {
        // base64url uses - and _ in place of + and /
        assert_eq!(
            decode_b64url("a-b_cA").unwrap(),
            base64::engine::general_purpose::STANDARD
                .decode("a+b/cA==")
                .unwrap()
        );
    }

    #[test]
    fn decode_b64url_empty() {
        assert!(decode_b64url("").unwrap().is_empty());
    }

    #[test]
    fn decode_b64url_invalid_char() {
        assert!(decode_b64url("abc!").is_err());
    }

    #[test]
    fn rsa_components_path_returns_false_on_bad_signature() {
        // A real modulus/exponent with a bogus signature must verify to
        // Ok(false), not Err — exercises the RsaPublicKeyComponents path.
        let req = VerifySignatureRequest {
            algorithm: "RS256".to_string(),
            jwk: JwkPublicKey {
                kty: "RSA".to_string(),
                n: Some(TEST_RSA_N.to_string()),
                e: Some(TEST_RSA_E.to_string()),
                x: None,
                y: None,
                crv: None,
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0u8; 256],
        };
        assert_eq!(verify_signature(&req), Ok(false));
    }

    #[test]
    fn verify_unsupported_key_type() {
        let req = VerifySignatureRequest {
            algorithm: "RS256".to_string(),
            jwk: JwkPublicKey {
                kty: "oct".to_string(),
                n: None,
                e: None,
                x: None,
                y: None,
                crv: None,
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0; 32],
        };

        let result = verify_signature(&req);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("unsupported key type"));
    }

    #[test]
    fn verify_unsupported_rsa_algorithm() {
        let req = VerifySignatureRequest {
            algorithm: "RS1024".to_string(),
            jwk: JwkPublicKey {
                kty: "RSA".to_string(),
                n: Some(TEST_RSA_N.to_string()),
                e: Some(TEST_RSA_E.to_string()),
                x: None,
                y: None,
                crv: None,
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0; 256],
        };

        let result = verify_signature(&req);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("unsupported RSA algorithm"));
    }

    #[test]
    fn verify_missing_rsa_modulus() {
        let req = VerifySignatureRequest {
            algorithm: "RS256".to_string(),
            jwk: JwkPublicKey {
                kty: "RSA".to_string(),
                n: None,
                e: Some(TEST_RSA_E.to_string()),
                x: None,
                y: None,
                crv: None,
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0; 256],
        };

        let result = verify_signature(&req);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("missing RSA modulus"));
    }

    #[test]
    fn verify_missing_ec_curve() {
        let req = VerifySignatureRequest {
            algorithm: "ES256".to_string(),
            jwk: JwkPublicKey {
                kty: "EC".to_string(),
                n: None,
                e: None,
                x: Some("test".to_string()),
                y: Some("test".to_string()),
                crv: None,
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0; 64],
        };

        let result = verify_signature(&req);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("missing EC curve"));
    }

    #[test]
    fn verify_ec_algorithm_curve_mismatch() {
        let req = VerifySignatureRequest {
            algorithm: "ES256".to_string(),
            jwk: JwkPublicKey {
                kty: "EC".to_string(),
                n: None,
                e: None,
                x: Some("test".to_string()),
                y: Some("test".to_string()),
                crv: Some("P-384".to_string()),
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0; 64],
        };

        let result = verify_signature(&req);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("incompatible with curve"));
    }

    #[test]
    fn verify_rsa_invalid_signature_returns_false() {
        let req = VerifySignatureRequest {
            algorithm: "RS256".to_string(),
            jwk: JwkPublicKey {
                kty: "RSA".to_string(),
                n: Some(TEST_RSA_N.to_string()),
                e: Some(TEST_RSA_E.to_string()),
                x: None,
                y: None,
                crv: None,
                alg: None,
                public: None,
            },
            message: "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0".to_string(),
            signature: vec![0; 256],
        };

        let result = verify_signature(&req);
        assert!(result.is_ok());
        assert!(!result.unwrap(), "garbage signature should be invalid");
    }

    #[test]
    fn verify_unsupported_ec_algorithm() {
        let req = VerifySignatureRequest {
            algorithm: "ES512".to_string(),
            jwk: JwkPublicKey {
                kty: "EC".to_string(),
                n: None,
                e: None,
                x: Some("test".to_string()),
                y: Some("test".to_string()),
                crv: Some("P-521".to_string()),
                alg: None,
                public: None,
            },
            message: "header.payload".to_string(),
            signature: vec![0; 132],
        };

        let result = verify_signature(&req);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("unsupported EC algorithm"));
    }

    // Signatures OpenSSL made over VALID_MESSAGE: one 2048-bit RSA key with
    // PKCS#1 v1.5 and SHA-256, -384 and -512, a P-256 and a P-384 key with ECDSA,
    // as JWS encodes them (r || s).
    const VALID_MESSAGE: &str = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJiYXJiYWNhbmUifQ";
    const VALID_RSA_N: &str = "u5VEJBy5uycXhJrk7mGytUYMyEUtJDyMNbMm9TnesbMBZDJ62hJsAnLouoJr4xy8dqF7w2h3NaP6UPr3dZZH-fIWJmw-cR4BKWNiQD5Ftg-W3oxTBz_51YM9rHRyOg1ahlcx1iV18hwTg_sI8oN2IqXVuGvUkgqrceEMeICzD_jxTCzbFMhfKAWJCeuivY8ke_x8BIFIY39SKjwxcIUrGwvwZQa_udHzJQZbd8Qe1KgdO7rxugXvXHZMERvDGaBMnmm5laaKpVvb4K_gftfOZgeNNpy3oJSl3ZsNuIteilJKBA8mcT940IFcWdY0PcyDQttaclh2-bXCqRCfAOudyw";
    const VALID_RSA_E: &str = "AQAB";
    const RS256_SIGNATURE: &str = "n4FPPVjeWsktSvCrvw0hpSS7pbCOTtBHxfdnkaXO1IpxO9ackW-axlxJ7Ic7yqnwo5mFIfSgtPzLNscguQl9xMlMkr9Ko4qkirAf5WYQ87qw5sY-chfUS_cOI63c0n_yar0GsR3lL32Y-BrqKH58OUOrOCwkb4XIzwTfjfDRhEAOreUjWOCCIQNjeVn5lGBWk429hag1VUrVyC9PsqOvi2WcIACIYfAlIRXGsCREKdmbhQHhpfnO5jjKEoC_JRK7Mzo2gTdurU3nGcgKMbQfOXuVhJmWGc1mVTO24y9eSTTJvEppoNdZ1-pDFgTSnvXw0m_mlZk0TqgNmaxqyP6OCA";
    const RS384_SIGNATURE: &str = "IMLJCxThfIRErzBQWPcquA4E38q5qma-_P7GEaTtsI2rK1CPtdmOaKVNJMshui6RL3mdry9ZYvT0iU8fwgmyXewW9VWia_NFQPV24W6ExlabEUUTignHuHS7jfljOrBX0D6G-ioQjiHl3RCmIZJSB_BtdFp3b9tPiybwKAVSa3At3umw4vdGr8PkxXOGKBP8g2DcLOKDydBYrtNZcgxBJEurSpJvx32IjjncOaDn6vro0lSeZMCXAQQqOpw5x9jfA9auUEmzeeeOOcLhnjGTz9p13wYon-Ofp3J6ZD15o_0BRhnskuBqjDWpoqSSJzK1HrIMEdInJ9wt-td1F2-nzA";
    const RS512_SIGNATURE: &str = "R4MoivnsCpBKh9OrQD-4U8ePhzeE9Zq1-8sv9Xj23X0ySVjM_8oEIQgwFRVYea9ZPU3o5Bh5gsw0PoX44YJCRYVcLUoVmAHoUyPvHIdepN6B1kGYrhqU2HAUJANIS4F_nr1yrEXeA3oe3M3_lXxxKRwrSNgooSvYwsp9vPu9X2-dAId4gZFCqQH3_rv1zyjW-vl8QqlMndZVqay-9ucSG-YD77QpeM233rtJFsp0Wq1g2YpMCoys_eTbvfoesE9QWQO0g6JAuf2xsCcOQ15Wpj79J6ghogjsFJdgzUefGKeztYQx8DRb_xCbbhu-SgGuZGXmBlQ-dkPXBCUnM457yg";
    const ES256_X: &str = "z5wgvLJ1fyUKpXBuNJ6MX_d05LY2bv-CzOy4kI9bXVg";
    const ES256_Y: &str = "6iSm95wzzhU02wjNl0PfAc-xdepQNedm9VvZsBUJARs";
    const ES256_SIGNATURE: &str =
        "7_QLG60FdVT65i58b0m05hVse2YH-W4eKxrzZbau0zkllg-_NQzgbuh1ZNsz0_PdZvlPx3uLNkbtr8jjlpcXPA";
    const ES384_X: &str = "uEfi6dgTacSCqDNvOTCwk7eJcQTeDt5ym02PW4AzllGxYq6y7Pu-urxBKzPkncpe";
    const ES384_Y: &str = "jEKonig00HuW3YMpWzfJvJahPWxvsbQNSNGHKKnmlccFZ9wPzzwTkC3VZ9Fx1nq4";
    const ES384_SIGNATURE: &str = "9v1t7DXgD3bW5YlKIkawx5O1R-KkbMxkdrhK2WjSY0lM6EkcIPqVff3tm2IXQK1Dvnk_3h33tKQmXFPIo70v3RDGZsj6dJog8qx7_8S23MvoYrHHQSL7o0-xqIB-8ADH";

    fn valid_request(
        algorithm: &str,
        jwk: JwkPublicKey,
        signature: &str,
    ) -> VerifySignatureRequest {
        VerifySignatureRequest {
            algorithm: algorithm.to_string(),
            jwk,
            message: VALID_MESSAGE.to_string(),
            signature: decode_b64url(signature).unwrap(),
        }
    }

    fn rsa_jwk() -> JwkPublicKey {
        JwkPublicKey {
            kty: "RSA".to_string(),
            n: Some(VALID_RSA_N.to_string()),
            e: Some(VALID_RSA_E.to_string()),
            x: None,
            y: None,
            crv: None,
            alg: None,
            public: None,
        }
    }

    fn ec_jwk(crv: &str, x: &str, y: &str) -> JwkPublicKey {
        JwkPublicKey {
            kty: "EC".to_string(),
            n: None,
            e: None,
            x: Some(x.to_string()),
            y: Some(y.to_string()),
            crv: Some(crv.to_string()),
            alg: None,
            public: None,
        }
    }

    #[test]
    fn valid_rsa_signatures_verify() {
        for (algorithm, signature) in [
            ("RS256", RS256_SIGNATURE),
            ("RS384", RS384_SIGNATURE),
            ("RS512", RS512_SIGNATURE),
        ] {
            let req = valid_request(algorithm, rsa_jwk(), signature);
            assert_eq!(verify_signature(&req), Ok(true), "{algorithm}");
        }
    }

    #[test]
    fn valid_ecdsa_signatures_verify() {
        let es256 = valid_request("ES256", ec_jwk("P-256", ES256_X, ES256_Y), ES256_SIGNATURE);
        assert_eq!(verify_signature(&es256), Ok(true));
        let es384 = valid_request("ES384", ec_jwk("P-384", ES384_X, ES384_Y), ES384_SIGNATURE);
        assert_eq!(verify_signature(&es384), Ok(true));
    }

    #[test]
    fn a_signature_does_not_verify_under_another_hash_or_message() {
        let req = valid_request("RS384", rsa_jwk(), RS256_SIGNATURE);
        assert_eq!(verify_signature(&req), Ok(false));
        let mut req = valid_request("ES256", ec_jwk("P-256", ES256_X, ES256_Y), ES256_SIGNATURE);
        req.message.push('x');
        assert_eq!(verify_signature(&req), Ok(false));
    }

    /// Whether a compact JWS verifies under `jwk`, read as the `jwt-auth` and
    /// `oidc-auth` plugins read a token: the header's `alg`, the signature as
    /// unpadded base64url, the JWK as given.
    fn accepts(jws: &str, jwk: &serde_json::Value) -> bool {
        let decode = |segment: &str| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(segment)
                .ok()
        };
        let [header_b64, payload_b64, signature_b64] = jws.split('.').collect::<Vec<_>>()[..]
        else {
            return false;
        };
        let Some(header) =
            decode(header_b64).and_then(|h| serde_json::from_slice::<serde_json::Value>(&h).ok())
        else {
            return false;
        };
        let (Some(alg), Some(signature), Ok(jwk)) = (
            header.get("alg").and_then(serde_json::Value::as_str),
            decode(signature_b64),
            serde_json::from_value::<JwkPublicKey>(jwk.clone()),
        ) else {
            return false;
        };
        let req = VerifySignatureRequest {
            algorithm: alg.to_string(),
            jwk,
            message: format!("{header_b64}.{payload_b64}"),
            signature,
        };
        verify_signature(&req) == Ok(true)
    }

    /// RFC 8037 Appendix A: the public key of A.2 and the JWS of A.4.
    const RFC8037_X: &str = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";
    const RFC8037_JWS: &str = "eyJhbGciOiJFZERTQSJ9.RXhhbXBsZSBvZiBFZDI1NTE5IHNpZ25pbmc.hgyY0il_MGCjP0JzlnLWG1PPOt7-09PGcvMg3AIbQR6dWbhijcNR4ki4iylGjg5BhVsPt9g7sVvpAr_MuM0KAg";

    /// A JWS of `payload` with `{"alg": alg}`, signed by a fresh Ed25519 key,
    /// and that key's JWK.
    fn ed25519_jws(alg: &str, payload: &str) -> (String, serde_json::Value) {
        use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let pkcs8 =
            Ed25519KeyPair::generate_pkcs8(&aws_lc_rs::rand::SystemRandom::new()).expect("key");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("pair");
        let input = format!(
            "{}.{}",
            b64(format!(r#"{{"alg":"{alg}"}}"#).as_bytes()),
            b64(payload.as_bytes())
        );
        let jws = format!("{input}.{}", b64(pair.sign(input.as_bytes()).as_ref()));
        let jwk = serde_json::json!({"kty": "OKP", "crv": "Ed25519", "x": b64(pair.public_key().as_ref())});
        (jws, jwk)
    }

    #[test]
    fn the_rfc_8037_ed25519_example_verifies() {
        let jwk = serde_json::json!({"kty": "OKP", "crv": "Ed25519", "x": RFC8037_X});
        assert!(accepts(RFC8037_JWS, &jwk));
        let tampered = RFC8037_JWS.replace(
            "RXhhbXBsZSBvZiBFZDI1NTE5IHNpZ25pbmc",
            "RXhhbXBsZSBvZiBFZDI1NTE5IHNpZ25pbmd",
        );
        assert!(!accepts(&tampered, &jwk));
    }

    #[test]
    fn ed25519_and_eddsa_tokens_verify_and_a_tampered_one_does_not() {
        for alg in ["Ed25519", "EdDSA"] {
            let (jws, jwk) = ed25519_jws(alg, r#"{"sub":"alice"}"#);
            assert!(accepts(&jws, &jwk), "{alg}");
            let mut signature: Vec<u8> =
                jws.rsplit('.').next().expect("signature").bytes().collect();
            signature[0] = if signature[0] == b'A' { b'B' } else { b'A' };
            let tampered = format!(
                "{}.{}",
                jws.rsplit_once('.').expect("segments").0,
                String::from_utf8(signature).expect("ascii")
            );
            assert!(!accepts(&tampered, &jwk), "{alg} tampered");
        }
    }

    #[test]
    fn an_okp_key_of_another_curve_length_or_algorithm_is_refused() {
        let (jws, jwk) = ed25519_jws("EdDSA", "{}");
        let with = |key: &str, value: serde_json::Value| {
            let mut jwk = jwk.clone();
            jwk[key] = value;
            jwk
        };
        assert!(!accepts(&jws, &with("crv", serde_json::json!("Ed448"))));
        assert!(!accepts(&jws, &with("crv", serde_json::json!("X25519"))));
        assert!(!accepts(
            &jws,
            &with("x", serde_json::json!(&RFC8037_X[..42]))
        ));
        assert!(!accepts(&jws, &with("alg", serde_json::json!("Ed25519"))));
        assert!(accepts(&jws, &with("alg", serde_json::json!("EdDSA"))));
        let (es_jws, _) = ed25519_jws("ES256", "{}");
        assert!(
            !accepts(&es_jws, &jwk),
            "an OKP key verifies no ECDSA token"
        );
    }

    /// Every `verify` test of the JOSE post-quantum vectors
    /// (`tests/fixtures/jose-pq-vectors`): tokens of each ML-DSA parameter set a
    /// verifier must accept and must reject, and tokens Authentik issued.
    #[test]
    fn every_jose_pq_vector_verifies_as_expected() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/jose-pq-vectors");
        let mut checked = 0;
        let mut wrong = Vec::new();
        for file in [
            "ml-dsa-44.json",
            "ml-dsa-65.json",
            "ml-dsa-87.json",
            "authentik-2026.11.0.json",
        ] {
            let text = std::fs::read_to_string(dir.join(file)).unwrap();
            let vectors: serde_json::Value = serde_json::from_str(&text).unwrap();
            for test in vectors["tests"].as_array().unwrap() {
                if test["kind"] != "verify" {
                    continue;
                }
                checked += 1;
                let expected = test["expected"] == "valid";
                if accepts(test["jws"].as_str().unwrap(), &test["jwk"]) != expected {
                    wrong.push(format!("{} (expected {})", test["id"], test["expected"]));
                }
            }
        }
        assert_eq!(checked, 70, "every verify test was read");
        assert!(
            wrong.is_empty(),
            "{} vectors wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }

    #[test]
    fn an_akp_key_of_another_length_is_refused() {
        let req = VerifySignatureRequest {
            algorithm: "ML-DSA-65".to_string(),
            jwk: JwkPublicKey {
                kty: "AKP".to_string(),
                n: None,
                e: None,
                x: None,
                y: None,
                crv: None,
                alg: Some("ML-DSA-65".to_string()),
                public: Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 1312])),
            },
            message: "a.b".to_string(),
            signature: vec![0; 3309],
        };
        assert_eq!(
            verify_signature(&req),
            Err("ML-DSA-65 public key must be 1952 bytes, got 1312".to_string())
        );
    }
}
