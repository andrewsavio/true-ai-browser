use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{BrowserError, Result};

mod serde_duration_ms {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(duration: &Duration, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let ms = u64::try_from(duration.as_millis()).map_err(serde::ser::Error::custom)?;
        serializer.serialize_u64(ms)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> std::result::Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let ms = u64::deserialize(deserializer)?;
        Ok(Duration::from_millis(ms))
    }
}

mod serde_opt_duration_ms {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(
        duration: &Option<Duration>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match duration {
            Some(d) => {
                let ms = u64::try_from(d.as_millis()).map_err(serde::ser::Error::custom)?;
                serializer.serialize_some(&ms)
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> std::result::Result<Option<Duration>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<u64>::deserialize(deserializer)?;
        Ok(opt.map(Duration::from_millis))
    }
}

/// TLS 1.3 / BoringSSL connector settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TlsConfig {
    #[serde(with = "serde_duration_ms")]
    pub connect_timeout: Duration,
    #[serde(with = "serde_duration_ms")]
    pub handshake_timeout: Duration,
    pub verify_certificates: bool,
    pub custom_root_ca_pem: Option<Vec<u8>>,
    pub tcp_nodelay: bool,
    pub large_client_hello_warn_bytes: usize,
    pub session_tickets: bool,
    pub allow_http1_fallback: bool,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_millis(10_000),
            handshake_timeout: Duration::from_millis(10_000),
            verify_certificates: true,
            custom_root_ca_pem: None,
            tcp_nodelay: true,
            large_client_hello_warn_bytes: 1460,
            session_tickets: true,
            allow_http1_fallback: true,
        }
    }
}

/// Connection pooling parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolConfig {
    pub max_connections_per_origin: usize,
    pub max_total_connections: usize,
    pub max_concurrent_streams_per_h2: usize,
    #[serde(with = "serde_duration_ms")]
    pub idle_timeout: Duration,
    #[serde(with = "serde_opt_duration_ms")]
    pub keep_alive_interval: Option<Duration>,
    #[serde(with = "serde_duration_ms")]
    pub max_connection_age: Duration,
    #[serde(with = "serde_duration_ms")]
    pub acquire_timeout: Duration,
    pub collect_rss_metrics: bool,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_connections_per_origin: 6,
            max_total_connections: 256,
            max_concurrent_streams_per_h2: 100,
            idle_timeout: Duration::from_millis(90_000),
            keep_alive_interval: Some(Duration::from_millis(30_000)),
            max_connection_age: Duration::from_millis(600_000),
            acquire_timeout: Duration::from_millis(15_000),
            collect_rss_metrics: true,
        }
    }
}

/// Strategy used by `ProxyManager` to pick endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProxyRotationStrategy {
    RoundRobin,
    LeastUsed,
    HealthWeighted,
    #[default]
    StickyWithFailover,
}

/// Enforcement level for desktop Persona vs proxy exit OS coherence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OsCoherencePolicy {
    #[default]
    Strict,
    Warn,
    AuditOnly,
}

/// Proxy management, quarantine, and OS coherence settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub rotation_strategy: ProxyRotationStrategy,
    pub os_coherence_policy: OsCoherencePolicy,
    #[serde(with = "serde_duration_ms")]
    pub connect_timeout: Duration,
    pub max_failures_before_quarantine: u32,
    #[serde(with = "serde_duration_ms")]
    pub quarantine_base_cooldown: Duration,
    #[serde(with = "serde_duration_ms")]
    pub quarantine_max_cooldown: Duration,
    pub allow_direct_when_empty: bool,
    pub ja4t_probe_enabled: bool,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            rotation_strategy: ProxyRotationStrategy::StickyWithFailover,
            os_coherence_policy: OsCoherencePolicy::Strict,
            connect_timeout: Duration::from_millis(10_000),
            max_failures_before_quarantine: 3,
            quarantine_base_cooldown: Duration::from_millis(30_000),
            quarantine_max_cooldown: Duration::from_millis(300_000),
            allow_direct_when_empty: true,
            ja4t_probe_enabled: false,
        }
    }
}

/// HTTP redirect policy settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedirectConfig {
    pub follow_redirects: bool,
    pub max_redirects: usize,
    pub strip_sensitive_headers_cross_origin: bool,
    pub allow_https_to_http_downgrade: bool,
}

impl Default for RedirectConfig {
    fn default() -> Self {
        Self {
            follow_redirects: true,
            max_redirects: 10,
            strip_sensitive_headers_cross_origin: true,
            allow_https_to_http_downgrade: false,
        }
    }
}

/// Bounded response decompression settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecompressionConfig {
    pub auto_decompress: bool,
    pub max_decompressed_bytes: usize,
}

impl Default for DecompressionConfig {
    fn default() -> Self {
        Self {
            auto_decompress: true,
            max_decompressed_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Phase 1 behavioral generator parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BehaviorConfig {
    pub default_seed: u64,
    pub fitts_a_ms: f64,
    pub fitts_b_ms_per_bit: f64,
    pub overshoot_probability: f64,
    pub iki_log_mu: f64,
    pub iki_log_sigma: f64,
    pub dwell_log_mu: f64,
    pub dwell_log_sigma: f64,
}

impl Default for BehaviorConfig {
    fn default() -> Self {
        Self {
            default_seed: 0x5452_5545_4149_0001,
            fitts_a_ms: 95.0,
            fitts_b_ms_per_bit: 125.0,
            overshoot_probability: 0.22,
            iki_log_mu: 4.75,
            iki_log_sigma: 0.42,
            dwell_log_mu: 4.48,
            dwell_log_sigma: 0.30,
        }
    }
}

/// Automated network audit & live reflector configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditConfig {
    pub enable_wire_tap: bool,
    pub allow_http_client_hints_for_local_test: bool,
    pub live_audit_enabled: bool,
    pub live_reflector_url: Option<String>,
    pub live_proxy_url: Option<String>,
    #[serde(with = "serde_duration_ms")]
    pub soak_duration: Duration,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            enable_wire_tap: true,
            allow_http_client_hints_for_local_test: false,
            live_audit_enabled: false,
            live_reflector_url: None,
            live_proxy_url: None,
            soak_duration: Duration::from_millis(1_800_000),
        }
    }
}

impl AuditConfig {
    /// Reads opt-in live audit configuration from environment variables:
    /// `TRUE_AI_LIVE_AUDIT=1`, `TRUE_AI_REFLECTOR_URL`, `TRUE_AI_PROXY_URL`.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(v) = std::env::var("TRUE_AI_LIVE_AUDIT") {
            cfg.live_audit_enabled = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(url) = std::env::var("TRUE_AI_REFLECTOR_URL")
            && !url.trim().is_empty()
        {
            cfg.live_reflector_url = Some(url);
        }
        if let Ok(proxy) = std::env::var("TRUE_AI_PROXY_URL")
            && !proxy.trim().is_empty()
        {
            cfg.live_proxy_url = Some(proxy);
        }
        cfg
    }
}

/// Top-level configuration for `BrowserClient`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientConfig {
    pub tls: TlsConfig,
    pub pool: PoolConfig,
    pub proxy: ProxyConfig,
    pub redirect: RedirectConfig,
    pub decompression: DecompressionConfig,
    pub behavior: BehaviorConfig,
    pub audit: AuditConfig,
    #[serde(with = "serde_duration_ms")]
    pub request_timeout: Duration,
    pub max_critical_ch_retries: u8,
    pub enable_cookies: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            tls: TlsConfig::default(),
            pool: PoolConfig::default(),
            proxy: ProxyConfig::default(),
            redirect: RedirectConfig::default(),
            decompression: DecompressionConfig::default(),
            behavior: BehaviorConfig::default(),
            audit: AuditConfig::default(),
            request_timeout: Duration::from_millis(30_000),
            max_critical_ch_retries: 1,
            enable_cookies: true,
        }
    }
}

fn validate_duration_ms(name: &str, duration: Duration, allow_zero: bool) -> Result<()> {
    if !allow_zero && duration.is_zero() {
        return Err(BrowserError::config(format!("{name} must be > 0")));
    }
    if u64::try_from(duration.as_millis()).is_err() {
        return Err(BrowserError::config(format!(
            "{name} milliseconds exceed u64::MAX and cannot be serialized"
        )));
    }
    Ok(())
}

fn validate_config_url(field: &str, raw: &str, allowed_schemes: &[&str]) -> Result<()> {
    if raw.trim().is_empty() || raw != raw.trim() {
        return Err(BrowserError::config(format!(
            "{field} must not be empty or have leading/trailing whitespace"
        )));
    }
    if !raw.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Err(BrowserError::config(format!(
            "{field} must contain only printable ASCII characters"
        )));
    }
    let parsed = url::Url::parse(raw).map_err(|err| {
        BrowserError::config(format!("{field} is not a valid URL '{raw}': {err}"))
    })?;
    if !allowed_schemes.contains(&parsed.scheme()) {
        return Err(BrowserError::config(format!(
            "{field} scheme '{}' must be one of {:?}",
            parsed.scheme(),
            allowed_schemes
        )));
    }
    if !parsed.has_host() {
        return Err(BrowserError::config(format!(
            "{field} '{raw}' must include a host"
        )));
    }
    Ok(())
}

impl ClientConfig {
    /// Validates all invariants across sub-configs and returns `BrowserError::Config` on violation.
    pub fn validate(&self) -> Result<()> {
        validate_duration_ms("request_timeout", self.request_timeout, false)?;
        validate_duration_ms("tls.connect_timeout", self.tls.connect_timeout, false)?;
        validate_duration_ms("tls.handshake_timeout", self.tls.handshake_timeout, false)?;
        if let Some(pem) = &self.tls.custom_root_ca_pem
            && pem.is_empty()
        {
            return Err(BrowserError::config(
                "tls.custom_root_ca_pem must not be empty when set",
            ));
        }
        validate_duration_ms("proxy.connect_timeout", self.proxy.connect_timeout, false)?;
        if self.tls.large_client_hello_warn_bytes < 512 {
            return Err(BrowserError::config(
                "tls.large_client_hello_warn_bytes must be >= 512",
            ));
        }

        if self.pool.max_connections_per_origin < 1 {
            return Err(BrowserError::config(
                "pool.max_connections_per_origin must be >= 1",
            ));
        }
        if self.pool.max_total_connections < self.pool.max_connections_per_origin {
            return Err(BrowserError::config(
                "pool.max_total_connections must be >= pool.max_connections_per_origin",
            ));
        }
        if self.pool.max_concurrent_streams_per_h2 < 1 {
            return Err(BrowserError::config(
                "pool.max_concurrent_streams_per_h2 must be >= 1",
            ));
        }
        validate_duration_ms("pool.idle_timeout", self.pool.idle_timeout, false)?;
        validate_duration_ms("pool.acquire_timeout", self.pool.acquire_timeout, false)?;
        validate_duration_ms(
            "pool.max_connection_age",
            self.pool.max_connection_age,
            false,
        )?;
        if self.pool.max_connection_age < self.pool.idle_timeout {
            return Err(BrowserError::config(
                "pool.max_connection_age must be >= pool.idle_timeout",
            ));
        }
        if let Some(ka) = self.pool.keep_alive_interval {
            validate_duration_ms("pool.keep_alive_interval", ka, false)?;
            if ka > self.pool.idle_timeout {
                return Err(BrowserError::config(
                    "pool.keep_alive_interval must be <= pool.idle_timeout",
                ));
            }
        }

        if self.proxy.max_failures_before_quarantine < 1 {
            return Err(BrowserError::config(
                "proxy.max_failures_before_quarantine must be >= 1",
            ));
        }
        validate_duration_ms(
            "proxy.quarantine_base_cooldown",
            self.proxy.quarantine_base_cooldown,
            false,
        )?;
        validate_duration_ms(
            "proxy.quarantine_max_cooldown",
            self.proxy.quarantine_max_cooldown,
            false,
        )?;
        if self.proxy.quarantine_max_cooldown < self.proxy.quarantine_base_cooldown {
            return Err(BrowserError::config(
                "proxy.quarantine_max_cooldown must be >= proxy.quarantine_base_cooldown",
            ));
        }

        if self.redirect.follow_redirects && self.redirect.max_redirects < 1 {
            return Err(BrowserError::config(
                "redirect.max_redirects must be >= 1 when follow_redirects is true",
            ));
        }

        if self.decompression.max_decompressed_bytes < 1024 {
            return Err(BrowserError::config(
                "decompression.max_decompressed_bytes must be >= 1024",
            ));
        }

        if self.max_critical_ch_retries > 1 {
            return Err(BrowserError::config(
                "max_critical_ch_retries must be <= 1 to prevent Critical-CH retry loops",
            ));
        }

        validate_duration_ms("audit.soak_duration", self.audit.soak_duration, false)?;
        if let Some(raw) = &self.audit.live_reflector_url {
            validate_config_url("audit.live_reflector_url", raw, &["http", "https"])?;
        }
        if let Some(raw) = &self.audit.live_proxy_url {
            validate_config_url(
                "audit.live_proxy_url",
                raw,
                &["http", "https", "socks5", "socks5h"],
            )?;
        }

        if !self.behavior.fitts_a_ms.is_finite() || self.behavior.fitts_a_ms < 0.0 {
            return Err(BrowserError::config(
                "behavior.fitts_a_ms must be finite and >= 0.0",
            ));
        }
        if !self.behavior.fitts_b_ms_per_bit.is_finite() || self.behavior.fitts_b_ms_per_bit <= 0.0
        {
            return Err(BrowserError::config(
                "behavior.fitts_b_ms_per_bit must be finite and > 0.0",
            ));
        }
        if !self.behavior.overshoot_probability.is_finite()
            || !(0.0..=1.0).contains(&self.behavior.overshoot_probability)
        {
            return Err(BrowserError::config(
                "behavior.overshoot_probability must be finite and in 0.0..=1.0",
            ));
        }
        if !self.behavior.iki_log_mu.is_finite()
            || !self.behavior.iki_log_sigma.is_finite()
            || self.behavior.iki_log_sigma <= 0.0
        {
            return Err(BrowserError::config(
                "behavior.iki_log_mu must be finite and iki_log_sigma must be finite and > 0.0",
            ));
        }
        if !self.behavior.dwell_log_mu.is_finite()
            || !self.behavior.dwell_log_sigma.is_finite()
            || self.behavior.dwell_log_sigma <= 0.0
        {
            return Err(BrowserError::config(
                "behavior.dwell_log_mu must be finite and dwell_log_sigma must be finite and > 0.0",
            ));
        }

        Ok(())
    }
}
