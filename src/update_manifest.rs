//! Ed25519-signed update manifests, artifact digests, and update-key rotation.
//!
//! The network-facing updater treats every byte as hostile until this module has
//! verified the manifest signature with the pinned trust root. Signatures cover a
//! deterministic canonical JSON encoding, so whitespace and object key order do not
//! affect verification.

use anyhow::{Context, Result, anyhow, bail};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub const MANIFEST_SCHEMA: &str = "tdrive.update-manifest/v1";
pub const MANIFEST_FORMAT_VERSION: u32 = 1;
pub const MANIFEST_FILE_NAME: &str = "tdrive-update-manifest.json";
pub const SIGNING_KEY_ENV: &str = "TDRIVE_UPDATE_SIGNING_KEY";
pub const NEXT_PUBLIC_KEY_ENV: &str = "TDRIVE_UPDATE_NEXT_PUBLIC_KEY";

/// Production update trust root. This placeholder is deliberately non-functional:
/// replace it with the public key printed by `tdrive-update-manifest keygen` before
/// publishing signed releases. Never put the private key in this repository.
pub const EMBEDDED_UPDATE_PUBLIC_KEY_HEX: &str =
    "37149ea9e998390a893ba104c3211e8e08aec160616d30c0e69393a761d1e565";

const MANIFEST_DOMAIN: &[u8] = b"TDrive update manifest v1\0";
const ROTATION_DOMAIN: &[u8] = b"TDrive update key rotation v1\0";
const PLACEHOLDER_PUBLIC_KEY_HEX: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdateArtifact {
    /// File name as attached to the GitHub release.
    pub name: String,
    /// Platform tuple, for example `windows-x86_64` or `macos-aarch64`.
    pub platform: String,
    /// Artifact role, for example `winui-setup`, `winui-msi`, or `gpui-setup`.
    pub kind: String,
    pub url: String,
    /// Lowercase hexadecimal SHA-256 digest of the exact artifact bytes.
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NextKeyRecord {
    /// SHA-256 of the next raw Ed25519 public key, lowercase hex.
    pub key_id: String,
    /// Next raw Ed25519 public key, lowercase hex.
    pub public_key: String,
    /// Signature by the currently valid signing key over the canonical
    /// `{key_id, public_key}` rotation payload.
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifest {
    pub schema: String,
    pub format_version: u32,
    /// Release version without a leading `v`.
    pub version: String,
    pub tag: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default)]
    pub mandatory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog_url: Option<String>,
    pub artifacts: Vec<UpdateArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_key: Option<NextKeyRecord>,
    /// SHA-256 of the raw public key that produced `signature`, lowercase hex.
    pub key_id: String,
    /// Ed25519 signature over the domain-separated canonical manifest bytes.
    pub signature: String,
}

fn default_channel() -> String {
    "stable".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustedKey {
    pub key_id: String,
    pub public_key: String,
}

impl TrustedKey {
    pub fn from_public_key_hex(public_key: &str) -> Result<Self> {
        let bytes = decode_hex_exact(public_key, 32, "Ed25519 public key")?;
        Ok(Self {
            key_id: hex::encode(Sha256::digest(&bytes)),
            public_key: public_key.to_ascii_lowercase(),
        })
    }

    fn verifying_key(&self) -> Result<VerifyingKey> {
        parse_verifying_key_hex(&self.public_key)
    }
}

/// The client's pinned update keys. `current_key` is rooted in the executable;
/// `next_key` is only populated after a key-rotation record was signed by the
/// currently trusted operational key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdateTrustStore {
    pub schema: String,
    pub current_key: TrustedKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_key: Option<TrustedKey>,
}

impl UpdateTrustStore {
    pub fn new(current_public_key_hex: &str) -> Result<Self> {
        Ok(Self {
            schema: "tdrive.update-trust-store/v1".to_string(),
            current_key: TrustedKey::from_public_key_hex(current_public_key_hex)?,
            next_key: None,
        })
    }

    pub fn embedded() -> Result<Self> {
        if EMBEDDED_UPDATE_PUBLIC_KEY_HEX == PLACEHOLDER_PUBLIC_KEY_HEX {
            bail!(
                "the embedded update public key is still the non-functional placeholder; see packaging/UPDATE_SIGNING.md"
            );
        }
        Self::new(EMBEDDED_UPDATE_PUBLIC_KEY_HEX)
    }

    fn signer(&self, key_id: &str) -> Option<(TrustedKey, bool)> {
        if self.current_key.key_id == key_id {
            return Some((self.current_key.clone(), false));
        }
        if let Some(next) = &self.next_key {
            if next.key_id == key_id {
                return Some((next.clone(), true));
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustTransition {
    None,
    NextAccepted,
    PromotedNext,
    PromotedAndNextAccepted,
}

#[derive(Debug, Clone)]
pub struct VerifiedManifest {
    pub manifest: UpdateManifest,
    pub updated_trust: UpdateTrustStore,
    pub transition: TrustTransition,
}

/// Recursively canonicalizes JSON: object keys are sorted, arrays keep order,
/// and serialization uses compact UTF-8 without insignificant whitespace.
pub fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>> {
    let canonical = canonical_value(value);
    serde_json::to_vec(&canonical).context("failed to encode canonical JSON")
}

fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonical_value(v)))
                .collect();
            let mut out = Map::new();
            for (key, val) in sorted {
                out.insert(key, val);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        _ => value.clone(),
    }
}

fn domain_message(domain: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(domain.len() + payload.len());
    out.extend_from_slice(domain);
    out.extend_from_slice(payload);
    out
}

impl UpdateManifest {
    pub fn unsigned(version: &str, tag: &str) -> Self {
        Self {
            schema: MANIFEST_SCHEMA.to_string(),
            format_version: MANIFEST_FORMAT_VERSION,
            version: version.to_string(),
            tag: tag.to_string(),
            channel: default_channel(),
            min_version: None,
            mandatory: false,
            changelog_url: None,
            artifacts: Vec::new(),
            next_key: None,
            key_id: String::new(),
            signature: String::new(),
        }
    }

    /// Canonical bytes covered by the outer Ed25519 signature. Only the top-level
    /// `signature` member is excluded; the key id and rotation record are signed.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>> {
        let mut value = serde_json::to_value(self).context("failed to encode update manifest")?;
        if let Some(obj) = value.as_object_mut() {
            obj.remove("signature");
        }
        let canonical = canonical_json_bytes(&value)?;
        Ok(domain_message(MANIFEST_DOMAIN, &canonical))
    }

    fn validate_structure(&self, require_signature: bool) -> Result<()> {
        if self.schema != MANIFEST_SCHEMA {
            bail!("unsupported update manifest schema {:?}", self.schema);
        }
        if self.format_version != MANIFEST_FORMAT_VERSION {
            bail!(
                "unsupported update manifest format version {}",
                self.format_version
            );
        }
        validate_nonempty(&self.version, "version")?;
        validate_nonempty(&self.tag, "tag")?;
        validate_nonempty(&self.channel, "channel")?;
        if self.artifacts.is_empty() {
            bail!("update manifest contains no artifacts");
        }
        validate_lower_hex(&self.key_id, 32, "manifest key id")?;
        if require_signature {
            validate_lower_hex(&self.signature, 64, "manifest signature")?;
        }
        if let Some(url) = &self.changelog_url {
            validate_https_url(url, "changelog URL")?;
        }

        let mut seen = BTreeSet::new();
        for artifact in &self.artifacts {
            validate_nonempty(&artifact.name, "artifact name")?;
            validate_nonempty(&artifact.platform, "artifact platform")?;
            validate_nonempty(&artifact.kind, "artifact kind")?;
            validate_https_url(&artifact.url, "artifact URL")?;
            validate_lower_hex(&artifact.sha256, 32, "artifact sha256")?;
            if artifact.size == 0 {
                bail!("artifact {} has zero size", artifact.name);
            }
            if !seen.insert((artifact.platform.clone(), artifact.kind.clone())) {
                bail!(
                    "duplicate artifact for platform {} kind {}",
                    artifact.platform,
                    artifact.kind
                );
            }
        }

        if let Some(next) = &self.next_key {
            validate_lower_hex(&next.key_id, 32, "next key id")?;
            validate_lower_hex(&next.public_key, 32, "next public key")?;
            validate_lower_hex(&next.signature, 64, "next key signature")?;
        }
        Ok(())
    }
}

fn validate_nonempty(value: &str, field: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("update manifest has an empty {field}");
    }
    Ok(())
}

fn validate_https_url(value: &str, field: &str) -> Result<()> {
    if !value.starts_with("https://") {
        bail!("{field} must use https: {value}");
    }
    Ok(())
}

fn validate_lower_hex(value: &str, byte_len: usize, field: &str) -> Result<()> {
    if value.len() != byte_len * 2
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        bail!("{field} must be {byte_len} bytes of lowercase hex");
    }
    Ok(())
}

fn decode_hex_exact(value: &str, byte_len: usize, field: &str) -> Result<Vec<u8>> {
    validate_lower_hex(&value.to_ascii_lowercase(), byte_len, field)?;
    let bytes = hex::decode(value).with_context(|| format!("invalid {field} hex"))?;
    if bytes.len() != byte_len {
        bail!("{field} must be exactly {byte_len} bytes");
    }
    Ok(bytes)
}

pub fn parse_signing_key_hex(value: &str) -> Result<SigningKey> {
    let bytes = decode_hex_exact(value, 32, "Ed25519 private signing key")?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(SigningKey::from_bytes(&key))
}

pub fn parse_verifying_key_hex(value: &str) -> Result<VerifyingKey> {
    let bytes = decode_hex_exact(value, 32, "Ed25519 public key")?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    VerifyingKey::from_bytes(&key).context("invalid Ed25519 public key")
}

pub fn public_key_hex(signing_key: &SigningKey) -> String {
    hex::encode(signing_key.verifying_key().to_bytes())
}

pub fn generate_signing_key() -> SigningKey {
    let mut secret = [0u8; 32];
    rand::fill(&mut secret);
    SigningKey::from_bytes(&secret)
}

/// Creates the rotation record for `next_public_key_hex`, signed by the current
/// operational key. The record itself is also covered by the outer manifest signature.
pub fn make_next_key_record(
    current_signing_key: &SigningKey,
    next_public_key_hex: &str,
) -> Result<NextKeyRecord> {
    let next = TrustedKey::from_public_key_hex(next_public_key_hex)?;
    let payload = rotation_signing_bytes(&next)?;
    let signature = current_signing_key.sign(&payload);
    Ok(NextKeyRecord {
        key_id: next.key_id,
        public_key: next.public_key,
        signature: hex::encode(signature.to_bytes()),
    })
}

fn rotation_signing_bytes(next: &TrustedKey) -> Result<Vec<u8>> {
    let payload = serde_json::json!({
        "key_id": next.key_id,
        "public_key": next.public_key,
    });
    let canonical = canonical_json_bytes(&payload)?;
    Ok(domain_message(ROTATION_DOMAIN, &canonical))
}

/// Signs a complete unsigned manifest in-place and returns it. `next_key`, when
/// present, must already have been produced by `make_next_key_record`.
pub fn sign_manifest(
    mut manifest: UpdateManifest,
    signing_key: &SigningKey,
) -> Result<UpdateManifest> {
    let public_key = public_key_hex(signing_key);
    manifest.key_id = TrustedKey::from_public_key_hex(&public_key)?.key_id;
    manifest.signature.clear();
    manifest.validate_structure(false)?;
    let message = manifest.canonical_signing_bytes()?;
    let signature = signing_key.sign(&message);
    manifest.signature = hex::encode(signature.to_bytes());
    Ok(manifest)
}

fn decode_signature_hex(value: &str, field: &str) -> Result<Signature> {
    let bytes = decode_hex_exact(value, 64, field)?;
    let mut raw = [0u8; 64];
    raw.copy_from_slice(&bytes);
    Ok(Signature::from_bytes(&raw))
}

/// Parses and cryptographically verifies a signed manifest. The returned trust
/// store reflects a valid rotation announcement or promotion of a previously
/// accepted next key; callers must persist it only after this function succeeds.
pub fn verify_manifest_json(bytes: &[u8], trust: &UpdateTrustStore) -> Result<VerifiedManifest> {
    if bytes.len() > 1024 * 1024 {
        bail!("update manifest exceeds 1 MiB");
    }
    let manifest: UpdateManifest =
        serde_json::from_slice(bytes).context("update manifest is not valid JSON")?;
    verify_manifest(manifest, trust)
}

pub fn verify_manifest(
    manifest: UpdateManifest,
    trust: &UpdateTrustStore,
) -> Result<VerifiedManifest> {
    manifest.validate_structure(true)?;
    let Some((signer, signer_was_next)) = trust.signer(&manifest.key_id) else {
        bail!("update manifest was not signed by a pinned key");
    };
    let verifying_key = signer.verifying_key()?;
    let signature = decode_signature_hex(&manifest.signature, "manifest signature")?;
    let message = manifest.canonical_signing_bytes()?;
    verifying_key
        .verify_strict(&message, &signature)
        .map_err(|_| anyhow!("update manifest signature verification failed"))?;

    let mut updated = trust.clone();
    let mut promoted = false;
    if signer_was_next {
        updated.current_key = signer.clone();
        updated.next_key = None;
        promoted = true;
    }

    let mut rotation_accepted = false;
    if let Some(record) = &manifest.next_key {
        let next = TrustedKey::from_public_key_hex(&record.public_key)?;
        if next.key_id != record.key_id {
            bail!("next-key record id does not match its public key");
        }
        if next.key_id == updated.current_key.key_id {
            bail!("next-key record rotates to the current key");
        }
        let rotation_message = rotation_signing_bytes(&next)?;
        let rotation_sig = decode_signature_hex(&record.signature, "next key signature")?;
        verifying_key
            .verify_strict(&rotation_message, &rotation_sig)
            .map_err(|_| anyhow!("next-key rotation signature verification failed"))?;
        updated.next_key = Some(next);
        rotation_accepted = true;
    }

    let transition = match (promoted, rotation_accepted) {
        (true, true) => TrustTransition::PromotedAndNextAccepted,
        (true, false) => TrustTransition::PromotedNext,
        (false, true) => TrustTransition::NextAccepted,
        (false, false) => TrustTransition::None,
    };
    Ok(VerifiedManifest {
        manifest,
        updated_trust: updated,
        transition,
    })
}

pub fn load_trust_store(path: &Path) -> Result<UpdateTrustStore> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let store: UpdateTrustStore =
                serde_json::from_slice(&bytes).context("invalid update trust store JSON")?;
            if store.schema != "tdrive.update-trust-store/v1" {
                bail!("unsupported update trust store schema");
            }
            store.current_key.verifying_key()?;
            if let Some(next) = &store.next_key {
                next.verifying_key()?;
                let computed = TrustedKey::from_public_key_hex(&next.public_key)?;
                if computed.key_id != next.key_id {
                    bail!("stored next-key id does not match its public key");
                }
            }
            Ok(store)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => UpdateTrustStore::embedded(),
        Err(e) => Err(e).context("failed to read update trust store"),
    }
}

pub fn save_trust_store(path: &Path, store: &UpdateTrustStore) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(store)?;
    atomic_write(path, &bytes)
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!(
        "tmp-{}",
        std::process::id()
    ));
    std::fs::write(&tmp, bytes)
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("failed to replace {}", path.display()))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("failed to rename {}", tmp.display()))?;
    Ok(())
}

/// Selects the first artifact matching `platform` in preference order.
pub fn select_artifact<'a>(
    manifest: &'a UpdateManifest,
    platform: &str,
    preferred_kinds: &[&str],
) -> Option<&'a UpdateArtifact> {
    for kind in preferred_kinds {
        if let Some(artifact) = manifest
            .artifacts
            .iter()
            .find(|a| a.platform == platform && a.kind == *kind)
        {
            return Some(artifact);
        }
    }
    None
}

pub fn sha256_file(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("failed to read {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hasher.finalize())))
}

/// Verifies exact artifact size and SHA-256. Callers must delete or quarantine
/// the file when this returns an error.
pub fn verify_artifact_file(path: &Path, artifact: &UpdateArtifact) -> Result<()> {
    verify_file_digest(path, artifact.size, &artifact.sha256)
}

pub fn verify_file_digest(path: &Path, expected_size: u64, expected_sha256: &str) -> Result<()> {
    validate_lower_hex(expected_sha256, 32, "expected sha256")?;
    let (size, digest) = sha256_file(path)?;
    if size != expected_size {
        bail!(
            "artifact size mismatch: expected {} bytes, got {}",
            expected_size,
            size
        );
    }
    if !digest.eq_ignore_ascii_case(expected_sha256) {
        bail!("artifact sha256 mismatch");
    }
    Ok(())
}

/// Infers release metadata from the artifact naming scheme used by the release workflow.
pub fn infer_artifact_kind(file_name: &str) -> Option<(String, String)> {
    let n = file_name.to_ascii_lowercase();
    let (platform, kind) = if n.starts_with("tdrive-windows-x86_64-winui-portable-") && n.ends_with(".exe") {
        ("windows-x86_64", "winui-portable")
    } else if n.starts_with("tdrive-windows-x86_64-winui-setup-") && n.ends_with(".exe") {
        ("windows-x86_64", "winui-setup")
    } else if n.starts_with("tdrive-windows-x86_64-winui-") && n.ends_with(".msi") {
        ("windows-x86_64", "winui-msi")
    } else if n.starts_with("tdrive-windows-x86_64-portable-") && n.ends_with(".exe") {
        ("windows-x86_64", "gpui-portable")
    } else if n.starts_with("tdrive-windows-x86_64-setup-") && n.ends_with(".exe") {
        ("windows-x86_64", "gpui-setup")
    } else if n.starts_with("tdrive-windows-x86_64-") && n.ends_with(".msi") {
        ("windows-x86_64", "gpui-msi")
    } else if n.starts_with("tdrive-macos-aarch64-") && n.ends_with(".dmg") {
        ("macos-aarch64", "macos-dmg")
    } else if n.starts_with("tdrive-macos-x86_64-") && n.ends_with(".dmg") {
        ("macos-x86_64", "macos-dmg")
    } else if n.starts_with("tdrive-macos-aarch64-") && n.ends_with(".tar.gz") {
        ("macos-aarch64", "macos-tarball")
    } else if n.starts_with("tdrive-macos-x86_64-") && n.ends_with(".tar.gz") {
        ("macos-x86_64", "macos-tarball")
    } else if n.starts_with("tdrive-linux-x86_64-") && n.ends_with(".tar.gz") {
        ("linux-x86_64", "linux-tarball")
    } else if n.starts_with("tdrive-android-") && n.ends_with(".apk") {
        ("android-universal", "android-apk")
    } else {
        return None;
    };
    Some((platform.to_string(), kind.to_string()))
}

pub fn artifact_for_file(path: &Path, base_url: &str) -> Result<UpdateArtifact> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("artifact path has no UTF-8 file name: {}", path.display()))?
        .to_string();
    let Some((platform, kind)) = infer_artifact_kind(&name) else {
        bail!("unrecognized release artifact name: {name}");
    };
    let (size, sha256) = sha256_file(path)?;
    let encoded_name = urlencoding::encode(&name).into_owned();
    Ok(UpdateArtifact {
        name,
        platform,
        kind,
        url: format!("{}/{}", base_url.trim_end_matches('/'), encoded_name),
        sha256,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> SigningKey {
        SigningKey::from_bytes(&[byte; 32])
    }

    fn trust_for(signing: &SigningKey) -> UpdateTrustStore {
        UpdateTrustStore::new(&public_key_hex(signing)).unwrap()
    }

    fn artifact(name: &str) -> UpdateArtifact {
        UpdateArtifact {
            name: name.to_string(),
            platform: "windows-x86_64".to_string(),
            kind: "winui-setup".to_string(),
            url: format!("https://github.com/Coobyk/tdrive/releases/download/v0.4.0/{name}"),
            sha256: hex::encode(Sha256::digest(b"artifact")),
            size: 8,
        }
    }

    fn signed_manifest(signing: &SigningKey) -> UpdateManifest {
        let mut manifest = UpdateManifest::unsigned("0.4.0", "v0.4.0");
        manifest.changelog_url = Some("https://github.com/Coobyk/tdrive/releases/tag/v0.4.0".into());
        manifest.artifacts.push(artifact("tdrive-windows-x86_64-winui-setup-0.4.0.exe"));
        sign_manifest(manifest, signing).unwrap()
    }

    #[test]
    fn canonicalization_sorts_object_keys_recursively() {
        let a = serde_json::json!({"z":1,"a":{"d":4,"c":3},"arr":[{"b":2,"a":1}]});
        let b = serde_json::json!({"arr":[{"a":1,"b":2}],"a":{"c":3,"d":4},"z":1});
        assert_eq!(canonical_json_bytes(&a).unwrap(), canonical_json_bytes(&b).unwrap());
        let text = String::from_utf8(canonical_json_bytes(&a).unwrap()).unwrap();
        assert!(text.find("\"a\"").unwrap() < text.find("\"z\"").unwrap());
    }

    #[test]
    fn sign_verify_roundtrip_accepts_reordered_json() {
        let signing = key(7);
        let trust = trust_for(&signing);
        let manifest = signed_manifest(&signing);
        let value = serde_json::to_value(&manifest).unwrap();
        let mut obj = value.as_object().unwrap().clone();
        let mut reordered = Map::new();
        for (k, v) in obj.iter().rev() {
            reordered.insert(k.clone(), v.clone());
        }
        obj = reordered;
        let bytes = serde_json::to_vec_pretty(&Value::Object(obj)).unwrap();
        let verified = verify_manifest_json(&bytes, &trust).unwrap();
        assert_eq!(verified.manifest.version, "0.4.0");
        assert_eq!(verified.transition, TrustTransition::None);
    }

    #[test]
    fn tampered_manifest_is_rejected() {
        let signing = key(8);
        let trust = trust_for(&signing);
        let mut manifest = signed_manifest(&signing);
        manifest.version = "0.4.1".into();
        let bytes = serde_json::to_vec(&manifest).unwrap();
        assert!(verify_manifest_json(&bytes, &trust).is_err());

        let mut manifest = signed_manifest(&signing);
        manifest.artifacts[0].sha256 = hex::encode(Sha256::digest(b"tampered"));
        let bytes = serde_json::to_vec(&manifest).unwrap();
        assert!(verify_manifest_json(&bytes, &trust).is_err());
    }

    #[test]
    fn unknown_signer_is_rejected() {
        let signing = key(9);
        let wrong = key(10);
        let trust = trust_for(&wrong);
        let manifest = signed_manifest(&signing);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let err = verify_manifest_json(&bytes, &trust).unwrap_err().to_string();
        assert!(err.contains("not signed by a pinned key"));
    }

    #[test]
    fn valid_key_rotation_is_accepted_then_promoted() {
        let current = key(11);
        let next = key(12);
        let trust = trust_for(&current);
        let mut manifest = signed_manifest(&current);
        manifest.next_key = Some(make_next_key_record(&current, &public_key_hex(&next)).unwrap());
        let manifest = sign_manifest(manifest, &current).unwrap();
        let verified = verify_manifest_json(&serde_json::to_vec(&manifest).unwrap(), &trust).unwrap();
        assert_eq!(verified.transition, TrustTransition::NextAccepted);
        assert!(verified.updated_trust.next_key.is_some());

        let later = signed_manifest(&next);
        let verified2 = verify_manifest_json(
            &serde_json::to_vec(&later).unwrap(),
            &verified.updated_trust,
        )
        .unwrap();
        assert_eq!(verified2.transition, TrustTransition::PromotedNext);
        assert_eq!(
            verified2.updated_trust.current_key.key_id,
            TrustedKey::from_public_key_hex(&public_key_hex(&next)).unwrap().key_id
        );
        assert!(verified2.updated_trust.next_key.is_none());
    }

    #[test]
    fn forged_or_wrong_key_rotation_is_rejected() {
        let current = key(13);
        let next = key(14);
        let attacker = key(15);
        let trust = trust_for(&current);

        let mut manifest = signed_manifest(&current);
        manifest.next_key = Some(make_next_key_record(&attacker, &public_key_hex(&next)).unwrap());
        let manifest = sign_manifest(manifest, &current).unwrap();
        assert!(verify_manifest_json(&serde_json::to_vec(&manifest).unwrap(), &trust).is_err());

        let mut manifest = signed_manifest(&current);
        let mut record = make_next_key_record(&current, &public_key_hex(&next)).unwrap();
        record.public_key = public_key_hex(&attacker);
        manifest.next_key = Some(record);
        let manifest = sign_manifest(manifest, &current).unwrap();
        assert!(verify_manifest_json(&serde_json::to_vec(&manifest).unwrap(), &trust).is_err());
    }

    #[test]
    fn artifact_digest_verification_accepts_and_rejects_correctly() {
        let path = std::env::temp_dir().join(format!("td-manifest-sha-test-{}", std::process::id()));
        std::fs::write(&path, b"artifact").unwrap();
        let digest = hex::encode(Sha256::digest(b"artifact"));
        verify_file_digest(&path, 8, &digest).unwrap();
        assert!(verify_file_digest(&path, 7, &digest).is_err());
        assert!(verify_file_digest(&path, 8, &hex::encode(Sha256::digest(b"other"))).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn artifact_inference_covers_release_names() {
        assert_eq!(
            infer_artifact_kind("tdrive-windows-x86_64-winui-setup-0.4.0.exe").unwrap(),
            ("windows-x86_64".to_string(), "winui-setup".to_string())
        );
        assert_eq!(
            infer_artifact_kind("tdrive-macos-aarch64-0.4.0.dmg").unwrap(),
            ("macos-aarch64".to_string(), "macos-dmg".to_string())
        );
        assert!(infer_artifact_kind("tdrive-update-manifest.json").is_none());
    }

    #[test]
    fn embedded_key_is_a_valid_trust_root() {
        assert_ne!(EMBEDDED_UPDATE_PUBLIC_KEY_HEX, PLACEHOLDER_PUBLIC_KEY_HEX);
        assert!(UpdateTrustStore::embedded().is_ok());
    }
}
