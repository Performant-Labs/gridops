//! The cache's per-machine CA and the `github.com` certificate it signs.
//!
//! The CA is created once in the cache's root: its certificate in `ca.pem`
//! (0644, the one file a runner container is given) and its key in
//! `ca-key.pem` (0600, the agent user's only). The `github.com` certificate
//! is made afresh at every start and lives only in memory.

use std::{
    fs,
    io::Write as _,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{self, pki_types::PrivateKeyDer},
};

use super::{CA_FILE, GITHUB_HOST};

const CA_KEY_FILE: &str = "ca-key.pem";
const DAY: Duration = Duration::from_hours(24);

/// A TLS acceptor that presents `github.com`, signed by the CA in `root`
/// (created if it is missing or unreadable).
pub(super) fn acceptor(root: &Path) -> Result<TlsAcceptor> {
    let issuer = ca(root)?;
    let key = KeyPair::generate()?;
    let mut params = CertificateParams::new(vec![GITHUB_HOST.to_owned()])?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, GITHUB_HOST);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let now = SystemTime::now();
    params.not_before = (now - DAY).into();
    params.not_after = (now + 3650 * DAY).into();
    let certificate = params.signed_by(&key, &issuer)?;
    // The provider reqwest's rustls uses, named here: a process default is a
    // global choice this module must not make.
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![certificate.der().clone()],
        PrivateKeyDer::Pkcs8(key.serialize_der().into()),
    )?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// The CA in `root`, created there if it is missing or unreadable.
fn ca(root: &Path) -> Result<Issuer<'static, KeyPair>> {
    let (certificate, key) = (root.join(CA_FILE), root.join(CA_KEY_FILE));
    if certificate.exists() || key.exists() {
        if let Some(issuer) = load(&certificate, &key) {
            // As created, in case something loosened them.
            set_mode(&key, 0o600)?;
            set_mode(&certificate, 0o644)?;
            return Ok(issuer);
        }
        tracing::warn!(
            "Git cache: the CA in {} is unreadable; making a new one (recycle persistent runners)",
            root.display()
        );
    }
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::OrganizationName, "GridOps");
    params
        .distinguished_name
        .push(DnType::CommonName, "GridOps Git cache CA");
    // It signs the github.com certificate and nothing below it.
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let now = SystemTime::now();
    params.not_before = (now - DAY).into();
    params.not_after = (now + 30 * 365 * DAY).into();
    let issuer = CertifiedIssuer::self_signed(params, KeyPair::generate()?)?;
    write_key(&key, &issuer.key().serialize_pem())?;
    // In place, not replaced: a running container's bind mount follows the
    // file it was given.
    fs::write(&certificate, issuer.pem())
        .with_context(|| format!("cannot write {}", certificate.display()))?;
    set_mode(&certificate, 0o644)?;
    tracing::info!("Git cache: made a new CA in {}", root.display());
    // Read back as a restart reads it.
    load(&certificate, &key).context("the Git cache cannot read back the CA it made")
}

/// The CA whose certificate and key are in these files.
fn load(certificate: &Path, key: &Path) -> Option<Issuer<'static, KeyPair>> {
    let pem = fs::read_to_string(certificate).ok()?;
    let signing_key = KeyPair::from_pem(&fs::read_to_string(key).ok()?).ok()?;
    Issuer::from_ca_cert_pem(&pem, signing_key).ok()
}

/// Writes the CA key, never readable by anyone but the agent user, not even
/// for a moment.
fn write_key(path: &Path, pem: &str) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    set_mode(path, 0o600)?;
    file.write_all(pem.as_bytes())?;
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("cannot set the mode of {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}
