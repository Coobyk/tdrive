//! Release tooling for generating Ed25519 keypairs and signing update manifests.
//!
//! This binary is intentionally independent of the GUI runtime. CI invokes it after
//! all release artifacts have been assembled; developers can also run it locally for
//! key generation and signing verification.

use anyhow::{Context, Result, bail};
use std::path::PathBuf;

use tdrive::update_manifest::{
    NEXT_PUBLIC_KEY_ENV, SIGNING_KEY_ENV, UpdateManifest, UpdateTrustStore, artifact_for_file,
    generate_signing_key, make_next_key_record, parse_signing_key_hex, public_key_hex,
    sign_manifest, verify_manifest_json,
};

fn usage() -> ! {
    eprintln!(
        "usage:\n\
           tdrive-update-manifest keygen\n\
           tdrive-update-manifest sign --version VERSION --tag TAG --base-url URL --out PATH \\\n\
             --artifact PATH [--artifact PATH ...] [--changelog-url URL] [--min-version VERSION] \\\n\
             [--mandatory] [--private-key-hex HEX] [--next-public-key HEX]\n\
           tdrive-update-manifest verify --manifest PATH --public-key HEX\n\n\
         signing keys are raw 32-byte Ed25519 seeds encoded as lowercase hex. sign reads\n\
         {SIGNING_KEY_ENV} when --private-key-hex is omitted; rotation reads\n\
         {NEXT_PUBLIC_KEY_ENV} when --next-public-key is omitted."
    );
    std::process::exit(2)
}

fn take_value(args: &[String], index: &mut usize, flag: &str) -> Result<String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing value for {flag}"))
}

fn keygen() {
    let key = generate_signing_key();
    println!("TDRIVE_UPDATE_SIGNING_KEY={}", hex::encode(key.to_bytes()));
    println!("TDRIVE_UPDATE_PUBLIC_KEY={}", public_key_hex(&key));
}

fn sign(args: &[String]) -> Result<()> {
    let mut version = None;
    let mut tag = None;
    let mut base_url = None;
    let mut out = None;
    let mut artifacts = Vec::new();
    let mut changelog_url = None;
    let mut min_version = None;
    let mut mandatory = false;
    let mut private_key_hex = None;
    let mut next_public_key = None;

    let mut i = 0usize;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--version" => version = Some(take_value(args, &mut i, flag)?),
            "--tag" => tag = Some(take_value(args, &mut i, flag)?),
            "--base-url" => base_url = Some(take_value(args, &mut i, flag)?),
            "--out" => out = Some(take_value(args, &mut i, flag)?),
            "--artifact" => artifacts.push(PathBuf::from(take_value(args, &mut i, flag)?)),
            "--changelog-url" => changelog_url = Some(take_value(args, &mut i, flag)?),
            "--min-version" => min_version = Some(take_value(args, &mut i, flag)?),
            "--private-key-hex" => private_key_hex = Some(take_value(args, &mut i, flag)?),
            "--next-public-key" => next_public_key = Some(take_value(args, &mut i, flag)?),
            "--mandatory" => mandatory = true,
            _ => bail!("unknown sign argument: {flag}"),
        }
        i += 1;
    }

    let version = version.context("missing --version")?;
    let tag = tag.context("missing --tag")?;
    let base_url = base_url.context("missing --base-url")?;
    let out = PathBuf::from(out.context("missing --out")?);
    if artifacts.is_empty() {
        bail!("at least one --artifact is required");
    }

    let private_key_hex = match private_key_hex {
        Some(value) => value,
        None => std::env::var(SIGNING_KEY_ENV)
            .with_context(|| format!("missing --private-key-hex and ${SIGNING_KEY_ENV}"))?,
    };
    let signing_key = parse_signing_key_hex(&private_key_hex)?;

    let mut manifest = UpdateManifest::unsigned(&version, &tag);
    manifest.changelog_url = changelog_url;
    manifest.min_version = min_version;
    manifest.mandatory = mandatory;
    for artifact_path in artifacts {
        manifest
            .artifacts
            .push(artifact_for_file(&artifact_path, &base_url)?);
    }

    if next_public_key.is_none() {
        next_public_key = std::env::var(NEXT_PUBLIC_KEY_ENV).ok();
    }
    if let Some(next) = next_public_key.filter(|v| !v.trim().is_empty()) {
        manifest.next_key = Some(make_next_key_record(&signing_key, next.trim())?);
    }

    let signed = sign_manifest(manifest, &signing_key)?;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, serde_json::to_vec_pretty(&signed)?)
        .with_context(|| format!("failed to write {}", out.display()))?;
    println!(
        "signed {} artifact(s) for {} -> {}",
        signed.artifacts.len(),
        signed.tag,
        out.display()
    );
    Ok(())
}

fn verify(args: &[String]) -> Result<()> {
    let mut manifest_path = None;
    let mut public_key = None;
    let mut i = 0usize;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--manifest" => manifest_path = Some(take_value(args, &mut i, flag)?),
            "--public-key" => public_key = Some(take_value(args, &mut i, flag)?),
            _ => bail!("unknown verify argument: {flag}"),
        }
        i += 1;
    }
    let manifest_path = PathBuf::from(manifest_path.context("missing --manifest")?);
    let public_key = public_key.context("missing --public-key")?;
    let bytes = std::fs::read(&manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let trust = UpdateTrustStore::new(&public_key)?;
    let verified = verify_manifest_json(&bytes, &trust)?;
    println!(
        "manifest signature valid: version={} key_id={} artifacts={}",
        verified.manifest.version,
        verified.manifest.key_id,
        verified.manifest.artifacts.len()
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let result = match args[0].as_str() {
        "keygen" if args.len() == 1 => {
            keygen();
            Ok(())
        }
        "sign" => sign(&args[1..]),
        "verify" => verify(&args[1..]),
        _ => usage(),
    };
    if let Err(e) = result {
        eprintln!("tdrive-update-manifest: {e:#}");
        std::process::exit(1);
    }
}
