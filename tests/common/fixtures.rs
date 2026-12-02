use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use true_ai_browser::config::BehaviorConfig;
use true_ai_browser::persona::{OperatingSystem, Persona, RequestMode};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Lightweight RAII temporary directory without requiring the `tempfile` crate.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory under `std::env::temp_dir()`.
    pub fn new(prefix: &str) -> io::Result<Self> {
        let sanitized: String = prefix
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let pid = std::process::id();
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir_name = format!("{sanitized}_{pid}_{seq}");
        let path = std::env::temp_dir().join(dir_name);
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Returns the path of the temporary directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns a child path inside this temporary directory.
    pub fn child(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn read_fixture_if_present<T: DeserializeOwned>(filename: &str) -> Option<T> {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(filename);
    let raw = fs::read_to_string(fixture_path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Golden expectation fixture for the primary Windows 11 x64 + Chrome 159 persona.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Win11Chrome159Golden {
    pub persona_id: String,
    pub major_version: u32,
    pub full_version: String,
    pub user_agent: String,
    pub sec_ch_ua: String,
    pub sec_ch_ua_full_version_list: String,
    pub platform: String,
    pub platform_version: String,
    pub arch: String,
    pub bitness: String,
    pub mobile: String,
    pub wow64: String,
    pub model: String,
    pub expected_ja4_prefix: String,
    pub expected_ja4_b: String,
    pub expected_curves: Vec<String>,
    pub expected_alpn: Vec<String>,
    pub akamai_h2_string: String,
    pub navigate_header_order: Vec<String>,
    pub fetch_header_order: Vec<String>,
}

/// Computes the FoxIO JA4_b hash (first 12 lowercase hex chars of SHA-256 of sorted 4-digit hex ciphers).
fn compute_ja4_b(ciphers: &[u16]) -> String {
    let mut hex_ciphers: Vec<String> = ciphers.iter().map(|c| format!("{c:04x}")).collect();
    hex_ciphers.sort();
    let joined = hex_ciphers.join(",");
    let digest = Sha256::digest(joined.as_bytes());
    let mut full_hex = String::with_capacity(64);
    for b in digest.as_slice() {
        use std::fmt::Write as _;
        let _ = write!(full_hex, "{b:02x}");
    }
    full_hex[..12].to_string()
}

/// Loads `tests/fixtures/win11_chrome_159.json` if present, otherwise builds deterministically in memory.
pub fn win11_chrome_159_golden() -> Win11Chrome159Golden {
    if let Some(parsed) = read_fixture_if_present::<Win11Chrome159Golden>("win11_chrome_159.json") {
        return parsed;
    }
    let p = Persona::win11_chrome_159();
    let ch = p.client_hints();
    let tls = p.tls();
    let headers = p.headers();
    Win11Chrome159Golden {
        persona_id: p.id().to_string(),
        major_version: p.major_version(),
        full_version: p.full_version().to_string(),
        user_agent: p.user_agent().to_string(),
        sec_ch_ua: ch.sec_ch_ua.clone(),
        sec_ch_ua_full_version_list: ch.sec_ch_ua_full_version_list.clone(),
        platform: ch.platform.clone(),
        platform_version: ch.platform_version.clone(),
        arch: ch.arch.clone(),
        bitness: ch.bitness.clone(),
        mobile: ch.mobile.clone(),
        wow64: ch.wow64.clone(),
        model: ch.model.clone(),
        expected_ja4_prefix: tls.expected_ja4_prefix.clone(),
        expected_ja4_b: compute_ja4_b(&tls.ciphers),
        expected_curves: tls.curves.clone(),
        expected_alpn: tls.alpn.clone(),
        akamai_h2_string: p.http2().akamai_string(),
        navigate_header_order: headers.order_for(RequestMode::Navigate).to_vec(),
        fetch_header_order: headers.order_for(RequestMode::Fetch).to_vec(),
    }
}

/// Statistical reference fixture for Gate E behavioral generators.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateEReference {
    pub default_seed: u64,
    pub iki_log_mu: f64,
    pub iki_log_sigma: f64,
    pub iki_samples_ms: Vec<f64>,
    pub dwell_log_mu: f64,
    pub dwell_log_sigma: f64,
    pub dwell_samples_ms: Vec<f64>,
    pub fitts_a_ms: f64,
    pub fitts_b_ms_per_bit: f64,
    pub fitts_mt_samples_ms: Vec<f64>,
    pub overshoot_rate_band: (f64, f64),
    pub offcenter_radial_sigma_band: (f64, f64),
    pub supported_poll_rates_hz: Vec<u32>,
}

fn next_unit_open_01(rng: &mut ChaCha8Rng) -> f64 {
    // 53-bit uniform in (0, 1]
    let bits = rng.next_u64() >> 11;
    ((bits as f64) + 0.5) / ((1u64 << 53) as f64)
}

fn sample_standard_normal(rng: &mut ChaCha8Rng) -> f64 {
    let u1 = next_unit_open_01(rng).max(1e-12);
    let u2 = next_unit_open_01(rng);
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

/// Loads `tests/fixtures/gate_e_reference.json` if present, otherwise synthesizes deterministically in memory.
pub fn gate_e_reference() -> GateEReference {
    if let Some(parsed) = read_fixture_if_present::<GateEReference>("gate_e_reference.json") {
        return parsed;
    }

    let cfg = BehaviorConfig::default();
    let mut rng = ChaCha8Rng::seed_from_u64(cfg.default_seed);

    let mut iki_samples_ms = Vec::with_capacity(500);
    for _ in 0..500 {
        let z = sample_standard_normal(&mut rng);
        let sample = (cfg.iki_log_mu + cfg.iki_log_sigma * z)
            .exp()
            .clamp(15.0, 2000.0);
        iki_samples_ms.push(sample);
    }

    let mut dwell_samples_ms = Vec::with_capacity(500);
    for _ in 0..500 {
        let z = sample_standard_normal(&mut rng);
        let sample = (cfg.dwell_log_mu + cfg.dwell_log_sigma * z)
            .exp()
            .clamp(15.0, 600.0);
        dwell_samples_ms.push(sample);
    }

    let mut fitts_mt_samples_ms = Vec::with_capacity(200);
    for i in 0..200 {
        let id = 1.0 + 4.0 * ((i as f64) / 199.0);
        let z = sample_standard_normal(&mut rng);
        let mean_mt = cfg.fitts_a_ms + cfg.fitts_b_ms_per_bit * id;
        let sample = (mean_mt * (0.08 * z).exp()).max(50.0);
        fitts_mt_samples_ms.push(sample);
    }

    GateEReference {
        default_seed: cfg.default_seed,
        iki_log_mu: cfg.iki_log_mu,
        iki_log_sigma: cfg.iki_log_sigma,
        iki_samples_ms,
        dwell_log_mu: cfg.dwell_log_mu,
        dwell_log_sigma: cfg.dwell_log_sigma,
        dwell_samples_ms,
        fitts_a_ms: cfg.fitts_a_ms,
        fitts_b_ms_per_bit: cfg.fitts_b_ms_per_bit,
        fitts_mt_samples_ms,
        overshoot_rate_band: (0.10, 0.35),
        offcenter_radial_sigma_band: (0.05, 0.45),
        supported_poll_rates_hz: vec![125, 250, 1000],
    }
}

/// Single TCP SYN JA4T capture reference entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ja4tCaptureFixture {
    pub label: String,
    pub ja4t: String,
    pub expected_os: OperatingSystem,
    pub network_type: String,
    pub has_tcp_timestamps_opt8: bool,
    pub mss: u16,
}

/// Collection of JA4T TCP SYN reference fixtures across OSes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ja4tReferenceSet {
    pub captures: Vec<Ja4tCaptureFixture>,
}

/// Loads `tests/fixtures/ja4t_captures.json` if present, otherwise builds canonical in-memory entries.
pub fn ja4t_captures() -> Ja4tReferenceSet {
    if let Some(parsed) = read_fixture_if_present::<Ja4tReferenceSet>("ja4t_captures.json") {
        return parsed;
    }

    Ja4tReferenceSet {
        captures: vec![
            Ja4tCaptureFixture {
                label: "windows_11".to_string(),
                ja4t: "64240_2-1-3-1-1-4_1460_8".to_string(),
                expected_os: OperatingSystem::Windows,
                network_type: "Residential".to_string(),
                has_tcp_timestamps_opt8: false,
                mss: 1460,
            },
            Ja4tCaptureFixture {
                label: "linux_desktop".to_string(),
                ja4t: "62727_2-4-8-1-3_8961_7".to_string(),
                expected_os: OperatingSystem::Linux,
                network_type: "Datacenter".to_string(),
                has_tcp_timestamps_opt8: true,
                mss: 8961,
            },
            Ja4tCaptureFixture {
                label: "linux_standard_mtu".to_string(),
                ja4t: "64240_2-4-8-1-3_1460_7".to_string(),
                expected_os: OperatingSystem::Linux,
                network_type: "Datacenter".to_string(),
                has_tcp_timestamps_opt8: true,
                mss: 1460,
            },
            Ja4tCaptureFixture {
                label: "android_cellular".to_string(),
                ja4t: "65535_2-4-8-1-3_1412_8".to_string(),
                expected_os: OperatingSystem::Android,
                network_type: "Mobile".to_string(),
                has_tcp_timestamps_opt8: true,
                mss: 1412,
            },
            Ja4tCaptureFixture {
                label: "macos_desktop".to_string(),
                ja4t: "65535_2-1-3-1-1-4-8_1460_6".to_string(),
                expected_os: OperatingSystem::MacOs,
                network_type: "Residential".to_string(),
                has_tcp_timestamps_opt8: true,
                mss: 1460,
            },
        ],
    }
}
