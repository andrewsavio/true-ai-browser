use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use boring::pkey::PKey;
use boring::ssl::{SslAcceptor, SslAcceptorBuilder, SslConnector, SslConnectorBuilder, SslMethod, SslVerifyMode};
use boring::x509::X509;
use boring::x509::store::X509StoreBuilder;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use true_ai_browser::config::TlsConfig;

use super::fixtures::TempDir;

/// Standard SANs covered by the ephemeral test leaf certificate.
pub const TEST_PKI_SANS: [&str; 10] = [
    "localhost",
    "127.0.0.1",
    "origin-a.test",
    "origin-b.test",
    "sub.origin-a.test",
    "proxy.test",
    "a.test",
    "b.test",
    "app.mock",
    "example.test",
];

/// Ephemeral in-memory + TempDir PKI (Root CA + leaf cert covering [`TEST_PKI_SANS`]).
#[derive(Debug)]
pub struct TestPki {
    ca_cert_pem: Vec<u8>,
    ca_cert_der: Vec<u8>,
    leaf_cert_pem: Vec<u8>,
    leaf_key_pem: Vec<u8>,
    temp_dir: TempDir,
    ca_cert_path: PathBuf,
    leaf_cert_path: PathBuf,
    leaf_key_path: PathBuf,
}

impl Default for TestPki {
    fn default() -> Self {
        Self::new()
    }
}

impl TestPki {
    /// Generates a new ephemeral Root CA and leaf certificate.
    pub fn new() -> Self {
        Self::generate().expect("failed to generate ephemeral TestPki")
    }

    /// Fallible constructor generating an ephemeral Root CA and signed leaf certificate.
    pub fn generate() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let mut ca_params = CertificateParams::new(Vec::new())?;
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "True AI Browser Test Root CA");
        ca_params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
        ];
        ca_params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        ca_params.not_after = rcgen::date_time_ymd(2030, 1, 1);

        let ca_key = KeyPair::generate()?;
        let ca_cert = ca_params.self_signed(&ca_key)?;
        let ca_cert_pem = ca_cert.pem().into_bytes();
        let ca_cert_der = ca_cert.der().to_vec();
        let issuer = Issuer::new(ca_params, ca_key);

        let sans: Vec<String> = TEST_PKI_SANS.iter().map(|s| (*s).to_string()).collect();
        let mut leaf_params = CertificateParams::new(sans)?;
        leaf_params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        leaf_params.use_authority_key_identifier_extension = true;
        leaf_params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        leaf_params.not_after = rcgen::date_time_ymd(2030, 1, 1);

        let leaf_key = KeyPair::generate()?;
        let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer)?;
        let leaf_cert_pem = leaf_cert.pem().into_bytes();
        let leaf_key_pem = leaf_key.serialize_pem().into_bytes();

        let temp_dir = TempDir::new("true_ai_browser_pki")?;
        let ca_cert_path = temp_dir.child("ca.pem");
        let leaf_cert_path = temp_dir.child("leaf.pem");
        let leaf_key_path = temp_dir.child("leaf.key.pem");

        fs::write(&ca_cert_path, &ca_cert_pem)?;
        fs::write(&leaf_cert_path, &leaf_cert_pem)?;
        fs::write(&leaf_key_path, &leaf_key_pem)?;

        Ok(Self {
            ca_cert_pem,
            ca_cert_der,
            leaf_cert_pem,
            leaf_key_pem,
            temp_dir,
            ca_cert_path,
            leaf_cert_path,
            leaf_key_path,
        })
    }

    pub fn ca_cert_pem(&self) -> &[u8] {
        &self.ca_cert_pem
    }

    pub fn ca_cert_der(&self) -> &[u8] {
        &self.ca_cert_der
    }

    pub fn leaf_cert_pem(&self) -> &[u8] {
        &self.leaf_cert_pem
    }

    pub fn leaf_key_pem(&self) -> &[u8] {
        &self.leaf_key_pem
    }

    pub fn ca_cert_path(&self) -> &Path {
        &self.ca_cert_path
    }

    pub fn leaf_cert_path(&self) -> &Path {
        &self.leaf_cert_path
    }

    pub fn leaf_key_path(&self) -> &Path {
        &self.leaf_key_path
    }

    pub fn temp_dir_path(&self) -> &Path {
        self.temp_dir.path()
    }

    /// Returns a `TlsConfig` trusting only this ephemeral Root CA (never touches OS stores).
    pub fn tls_config_trusting_test_ca(&self) -> TlsConfig {
        TlsConfig {
            custom_root_ca_pem: Some(self.ca_cert_pem.clone()),
            verify_certificates: true,
            ..TlsConfig::default()
        }
    }

    /// Builds a BoringSSL `SslAcceptorBuilder` configured with the leaf cert, CA chain, and private key.
    pub fn boring_ssl_acceptor_builder(&self) -> Result<SslAcceptorBuilder, boring::error::ErrorStack> {
        let mut builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls())?;
        let leaf = X509::from_pem(&self.leaf_cert_pem)?;
        let ca = X509::from_pem(&self.ca_cert_pem)?;
        let pkey = PKey::private_key_from_pem(&self.leaf_key_pem)?;
        builder.set_certificate(&leaf)?;
        builder.add_extra_chain_cert(ca)?;
        builder.set_private_key(&pkey)?;
        builder.check_private_key()?;
        Ok(builder)
    }

    /// Builds a BoringSSL `SslConnectorBuilder` trusting this `TestPki`'s Root CA.
    pub fn boring_client_connector_builder(
        &self,
    ) -> Result<SslConnectorBuilder, boring::error::ErrorStack> {
        let mut builder = SslConnector::builder(SslMethod::tls())?;
        let mut store = X509StoreBuilder::new()?;
        let ca = X509::from_pem(&self.ca_cert_pem)?;
        store.add_cert(&ca)?;
        builder.set_verify_cert_store(store.build())?;
        builder.set_verify(SslVerifyMode::PEER);
        Ok(builder)
    }
}
