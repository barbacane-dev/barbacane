//! Keys that sign artifacts: Ed25519, or ML-DSA-87 (FIPS 204) for a signature
//! a quantum computer cannot forge.
//!
//! A signing key is a PKCS#8 document, DER or PEM. An Ed25519 key is in
//! version 1 (as `openssl genpkey -algorithm ed25519` writes it) or version 2
//! (as [`generate_signing_key`] writes it); an ML-DSA-87 key holds its seed,
//! its expanded key, or both. A data plane pins the matching public key in
//! `BARBACANE_TRUSTED_PUBKEY`: hex for Ed25519, `ml-dsa-87:` then hex for
//! ML-DSA-87.

use aws_lc_rs::signature::{
    Ed25519KeyPair, KeyPair, PqdsaKeyPair, UnparsedPublicKey, ED25519, ML_DSA_87, ML_DSA_87_SIGNING,
};
use base64::Engine as _;

/// The prefix of an ML-DSA-87 public key in `BARBACANE_TRUSTED_PUBKEY`.
pub const ML_DSA_87_PREFIX: &str = "ml-dsa-87:";

/// The algorithm a signing key signs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningAlgorithm {
    Ed25519,
    MlDsa87,
}

impl SigningAlgorithm {
    /// The algorithm's name, as logs and errors give it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519",
            Self::MlDsa87 => "ML-DSA-87",
        }
    }
}

/// A key that signs artifacts.
pub enum SigningKey {
    Ed25519(Ed25519KeyPair),
    MlDsa87(PqdsaKeyPair),
}

impl SigningKey {
    /// The algorithm the key signs with.
    pub fn algorithm(&self) -> SigningAlgorithm {
        match self {
            Self::Ed25519(_) => SigningAlgorithm::Ed25519,
            Self::MlDsa87(_) => SigningAlgorithm::MlDsa87,
        }
    }

    /// The signature of `message`.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Self::Ed25519(key) => Ok(key.sign(message).as_ref().to_vec()),
            Self::MlDsa87(key) => {
                let mut signature = vec![0; ML_DSA_87_SIGNING.signature_len()];
                let len = key
                    .sign(message, &mut signature)
                    .map_err(|_| "signing with the ML-DSA-87 key failed".to_string())?;
                signature.truncate(len);
                Ok(signature)
            }
        }
    }

    /// The public key, as `BARBACANE_TRUSTED_PUBKEY` takes it.
    pub fn public_key(&self) -> String {
        match self {
            Self::Ed25519(key) => hex::encode(key.public_key().as_ref()),
            Self::MlDsa87(key) => format!(
                "{ML_DSA_87_PREFIX}{}",
                hex::encode(key.public_key().as_ref())
            ),
        }
    }
}

/// Generate a signing key, as a PKCS#8 DER document: version 2 for Ed25519,
/// version 1 holding the seed for ML-DSA-87.
pub fn generate_signing_key(algorithm: SigningAlgorithm) -> Result<Vec<u8>, String> {
    match algorithm {
        SigningAlgorithm::Ed25519 => {
            let rng = aws_lc_rs::rand::SystemRandom::new();
            Ed25519KeyPair::generate_pkcs8(&rng)
                .map(|doc| doc.as_ref().to_vec())
                .map_err(|e| format!("generating an Ed25519 key: {e}"))
        }
        SigningAlgorithm::MlDsa87 => PqdsaKeyPair::generate(&ML_DSA_87_SIGNING)
            .and_then(|key| key.to_pkcs8v1())
            .map(|doc| doc.as_ref().to_vec())
            .map_err(|_| "generating an ML-DSA-87 key failed".to_string()),
    }
}

/// The public key of the signing key in `key_file`, as
/// `BARBACANE_TRUSTED_PUBKEY` takes it.
pub fn signing_public_key(key_file: &[u8]) -> Result<String, String> {
    Ok(load_signing_key(key_file)?.public_key())
}

/// Read a signing key from the bytes of a PKCS#8 file, DER or PEM.
pub fn load_signing_key(key_file: &[u8]) -> Result<SigningKey, String> {
    let der = pkcs8_der(key_file)?;
    if let Ok(key) = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der) {
        return Ok(SigningKey::Ed25519(key));
    }
    PqdsaKeyPair::from_pkcs8(&ML_DSA_87_SIGNING, &der)
        .map(SigningKey::MlDsa87)
        .map_err(|_| "not a PKCS#8 Ed25519 or ML-DSA-87 private key".to_string())
}

/// A public key as `BARBACANE_TRUSTED_PUBKEY` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    algorithm: SigningAlgorithm,
    bytes: Vec<u8>,
}

impl TrustedKey {
    /// Parse a public key: 64 hex characters for Ed25519, `ml-dsa-87:` and
    /// 5184 hex characters for ML-DSA-87.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (algorithm, digits, len) = match text.strip_prefix(ML_DSA_87_PREFIX) {
            Some(digits) => (SigningAlgorithm::MlDsa87, digits, 2592),
            None => (SigningAlgorithm::Ed25519, text, 32),
        };
        match hex::decode(digits) {
            Ok(bytes) if bytes.len() == len => Ok(Self { algorithm, bytes }),
            _ => Err(format!(
                "not an Ed25519 public key (64 hex characters) or an ML-DSA-87 one \
                 (`{ML_DSA_87_PREFIX}` and 5184 hex characters), as `barbacane key public` \
                 prints them"
            )),
        }
    }

    /// The algorithm the key verifies.
    pub fn algorithm(&self) -> SigningAlgorithm {
        self.algorithm
    }

    /// Whether `signature` is this key's signature of `message`.
    pub fn verifies(&self, message: &[u8], signature: &[u8]) -> bool {
        match self.algorithm {
            SigningAlgorithm::Ed25519 => UnparsedPublicKey::new(&ED25519, &self.bytes)
                .verify(message, signature)
                .is_ok(),
            SigningAlgorithm::MlDsa87 => UnparsedPublicKey::new(&ML_DSA_87, &self.bytes)
                .verify(message, signature)
                .is_ok(),
        }
    }
}

/// What a deployment's signature covers: the project, the deployment's
/// number, which rises with each deploy of the project, and the artifact by
/// id and file checksum. A data plane builds it with its own project, so a
/// signature made for another project, or for another artifact, does not
/// verify, and it refuses a number not above the one it runs.
pub fn deployment_statement(
    project_id: &str,
    sequence: u64,
    artifact_id: &str,
    sha256: &str,
) -> Vec<u8> {
    format!(
        "barbacane-deployment-v1\nproject={project_id:?}\nsequence={sequence}\n\
         artifact={artifact_id:?}\nsha256={sha256:?}\n"
    )
    .into_bytes()
}

/// Sign a deployment statement; the signature is hex.
pub fn sign_deployment(key: &SigningKey, statement: &[u8]) -> Result<String, String> {
    key.sign(statement).map(hex::encode)
}

/// Check `signature` (hex) over a deployment statement against the key
/// `BARBACANE_TRUSTED_PUBKEY` pins.
pub fn verify_deployment(trusted: &str, statement: &[u8], signature: &str) -> Result<(), String> {
    let key = TrustedKey::parse(trusted)?;
    let signature = hex::decode(signature.trim()).map_err(|_| "the signature is not hex")?;
    if key.verifies(statement, &signature) {
        Ok(())
    } else {
        Err("its signature is not made with the key BARBACANE_TRUSTED_PUBKEY pins".to_string())
    }
}

/// The DER bytes of a PKCS#8 file: the file itself, or the body of a PEM
/// `PRIVATE KEY` block.
fn pkcs8_der(key_file: &[u8]) -> Result<Vec<u8>, String> {
    let pem_body = std::str::from_utf8(key_file).ok().and_then(|text| {
        text.trim()
            .strip_prefix("-----BEGIN PRIVATE KEY-----")?
            .strip_suffix("-----END PRIVATE KEY-----")
    });
    match pem_body {
        Some(body) => {
            let encoded: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|e| format!("the PEM block is not base64: {e}"))
        }
        None => Ok(key_file.to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PKCS#8 v1 private key of RFC 8410 section 10.3, as `openssl genpkey`
    /// writes one.
    const RFC8410_V1_DER: &str =
        "302e020100300506032b657004220420d4ee72dbf913584ad5b6d8f1f769f8ad3afe7c28cbf1d4fbe097a88f44755842";

    /// Its public key, from the same section.
    const RFC8410_PUBLIC: &str = "19bf44096984cdfe8541bac167dc3b96c85086aa30b6b6cb0c5c38ad703166e1";

    /// An Ed25519 key `ring` 0.17 generated: a PKCS#8 v2 document, as
    /// `barbacane key generate` writes one.
    const RING_KEY: &[u8] = include_bytes!("../../../tests/fixtures/signing/ed25519.pk8");

    /// Its public key, and its signature of [`RING_MESSAGE`], both from `ring`.
    const RING_PUBLIC: &str = "73b89a0409b6669ccbd25904bd085846cb2c2dfc15dbfd276ebb4b184b283acb";
    const RING_SIGNATURE: &str = "f647ab555859eedeaaffc97012110681f098c6e2e7080e72bccdeceeebe5bd86e6493023ad4fca450d26a2a578ed8ad56fce954d143458e530ff803460032d09";
    const RING_MESSAGE: &[u8] = b"barbacane signing fixture";

    /// A deployment signature holds only for the project, number, artifact
    /// and checksum it was made for.
    #[test]
    fn a_deployment_signature_binds_project_number_and_artifact() {
        let project = "6f1c2a7e-0000-4000-8000-000000000001";
        let artifact = "6f1c2a7e-0000-4000-8000-0000000000a1";
        for algorithm in [SigningAlgorithm::Ed25519, SigningAlgorithm::MlDsa87] {
            let key = load_signing_key(&generate_signing_key(algorithm).unwrap()).unwrap();
            let trusted = key.public_key();
            let signature =
                sign_deployment(&key, &deployment_statement(project, 7, artifact, "ab12")).unwrap();
            assert!(verify_deployment(
                &trusted,
                &deployment_statement(project, 7, artifact, "ab12"),
                &signature
            )
            .is_ok());
            for (label, statement) in [
                (
                    "project",
                    deployment_statement(
                        "6f1c2a7e-0000-4000-8000-000000000002",
                        7,
                        artifact,
                        "ab12",
                    ),
                ),
                ("number", deployment_statement(project, 6, artifact, "ab12")),
                (
                    "artifact",
                    deployment_statement(
                        project,
                        7,
                        "6f1c2a7e-0000-4000-8000-0000000000a2",
                        "ab12",
                    ),
                ),
                (
                    "checksum",
                    deployment_statement(project, 7, artifact, "ab13"),
                ),
            ] {
                assert!(
                    verify_deployment(&trusted, &statement, &signature).is_err(),
                    "{algorithm:?}: another {label} verified"
                );
            }
        }
    }

    #[test]
    fn a_key_ring_generated_loads_and_signs_as_ring_did() {
        let key = load_signing_key(RING_KEY).unwrap();
        assert_eq!(key.algorithm(), SigningAlgorithm::Ed25519);
        assert_eq!(key.public_key(), RING_PUBLIC);
        assert_eq!(hex::encode(key.sign(RING_MESSAGE).unwrap()), RING_SIGNATURE);
        let trusted = TrustedKey::parse(RING_PUBLIC).unwrap();
        assert!(trusted.verifies(RING_MESSAGE, &hex::decode(RING_SIGNATURE).unwrap()));
    }

    #[test]
    fn a_generated_ed25519_key_is_a_pkcs8_v2_document_as_ring_writes() {
        let key = generate_signing_key(SigningAlgorithm::Ed25519).unwrap();
        assert_eq!(key.len(), RING_KEY.len());
        // SEQUENCE, version 1 (v2), the Ed25519 OID, the seed, then [1] the public key.
        assert_eq!(key[..16], RING_KEY[..16]);
        assert_eq!(key[48..51], RING_KEY[48..51]);
    }

    #[test]
    fn a_generated_key_loads_and_has_a_32_byte_public_key() {
        let key = generate_signing_key(SigningAlgorithm::Ed25519).unwrap();
        let public = signing_public_key(&key).unwrap();
        assert_eq!(public.len(), 64);
        assert_ne!(
            public,
            signing_public_key(&generate_signing_key(SigningAlgorithm::Ed25519).unwrap()).unwrap()
        );
    }

    #[test]
    fn an_ml_dsa_87_key_signs_what_its_public_key_verifies() {
        let file = generate_signing_key(SigningAlgorithm::MlDsa87).unwrap();
        let key = load_signing_key(&file).unwrap();
        assert_eq!(key.algorithm(), SigningAlgorithm::MlDsa87);
        let public = key.public_key();
        assert!(public.starts_with(ML_DSA_87_PREFIX), "{public}");
        assert_eq!(public.len(), ML_DSA_87_PREFIX.len() + 2 * 2592);

        let trusted = TrustedKey::parse(&public).unwrap();
        let signature = key.sign(b"artifact hash").unwrap();
        assert_eq!(signature.len(), 4627);
        assert!(trusted.verifies(b"artifact hash", &signature));
        assert!(!trusted.verifies(b"another hash", &signature));

        let other = load_signing_key(&generate_signing_key(SigningAlgorithm::MlDsa87).unwrap())
            .unwrap()
            .sign(b"artifact hash")
            .unwrap();
        assert!(!trusted.verifies(b"artifact hash", &other));
    }

    #[test]
    fn a_key_of_one_algorithm_does_not_verify_the_other() {
        let ed =
            load_signing_key(&generate_signing_key(SigningAlgorithm::Ed25519).unwrap()).unwrap();
        let ml =
            load_signing_key(&generate_signing_key(SigningAlgorithm::MlDsa87).unwrap()).unwrap();
        let ed_trusted = TrustedKey::parse(&ed.public_key()).unwrap();
        let ml_trusted = TrustedKey::parse(&ml.public_key()).unwrap();
        assert!(!ed_trusted.verifies(b"m", &ml.sign(b"m").unwrap()));
        assert!(!ml_trusted.verifies(b"m", &ed.sign(b"m").unwrap()));
    }

    #[test]
    fn a_trusted_key_is_parsed_by_its_prefix_and_length() {
        assert_eq!(
            TrustedKey::parse(RFC8410_PUBLIC).unwrap().algorithm(),
            SigningAlgorithm::Ed25519
        );
        for bad in [
            "",
            "abc",
            &RFC8410_PUBLIC[2..],
            &format!("{ML_DSA_87_PREFIX}{RFC8410_PUBLIC}"),
            &format!("ml-dsa-65:{}", "00".repeat(1952)),
        ] {
            assert!(TrustedKey::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_version_1_der_key_loads() {
        let der = hex::decode(RFC8410_V1_DER).unwrap();
        assert_eq!(signing_public_key(&der).unwrap(), RFC8410_PUBLIC);
    }

    #[test]
    fn a_pem_key_loads() {
        let der = hex::decode(RFC8410_V1_DER).unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(der)
        );
        assert_eq!(signing_public_key(pem.as_bytes()).unwrap(), RFC8410_PUBLIC);
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(signing_public_key(b"not a key").is_err());
        assert!(
            signing_public_key(b"-----BEGIN PRIVATE KEY-----\n!!\n-----END PRIVATE KEY-----")
                .is_err()
        );
    }
}
