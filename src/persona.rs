use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{BrowserError, Result};

/// Identifier for a registered or custom `Persona`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PersonaId {
    Chrome159Win11X64,
    Custom(String),
}

impl PersonaId {
    pub const WIN11_X64_CHROME_159_STR: &'static str = "win11-x86_64-chrome-159";
    pub const MACOS_ARM64_CHROME_159_STR: &'static str = "macos-arm64-chrome-159";
    pub const LINUX_X64_CHROME_159_STR: &'static str = "linux-x86_64-chrome-159";
    pub const WIN11_X64_CHROME_120_STR: &'static str = "win11-x86_64-chrome-120";

    pub fn as_str(&self) -> &str {
        match self {
            Self::Chrome159Win11X64 => Self::WIN11_X64_CHROME_159_STR,
            Self::Custom(id) => id.as_str(),
        }
    }
}

impl From<&str> for PersonaId {
    fn from(value: &str) -> Self {
        if value == Self::WIN11_X64_CHROME_159_STR {
            Self::Chrome159Win11X64
        } else {
            Self::Custom(value.to_string())
        }
    }
}

impl From<String> for PersonaId {
    fn from(value: String) -> Self {
        if value == Self::WIN11_X64_CHROME_159_STR {
            Self::Chrome159Win11X64
        } else {
            Self::Custom(value)
        }
    }
}

impl fmt::Display for PersonaId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Target operating system claimed by a `Persona`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperatingSystem {
    Windows,
    MacOs,
    Linux,
    Android,
}

impl OperatingSystem {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::MacOs => "macOS",
            Self::Linux => "Linux",
            Self::Android => "Android",
        }
    }
}

/// Browser engine family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BrowserFamily {
    Chrome,
}

/// HTTP/2 pseudo-header token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PseudoHeader {
    Method,
    Authority,
    Scheme,
    Path,
}

impl PseudoHeader {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Method => ":method",
            Self::Authority => ":authority",
            Self::Scheme => ":scheme",
            Self::Path => ":path",
        }
    }

    pub fn akamai_char(&self) -> char {
        match self {
            Self::Method => 'm',
            Self::Authority => 'a',
            Self::Scheme => 's',
            Self::Path => 'p',
        }
    }
}

/// Subresource kind for mode-aware header construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubresourceKind {
    Script,
    Style,
    Image,
    Font,
}

/// Request mode governing ordered header templates and `Sec-Fetch-*` semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RequestMode {
    Navigate,
    Fetch,
    Subresource { kind: SubresourceKind },
}

/// Single entry in a Structured Header `sec-ch-ua*` brand-version list.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UserAgentBrandVersion {
    pub brand: String,
    pub version: String,
}

/// Whether GREASE brand-version generation outputs major or full `.0.0.0` version strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BrandVersionType {
    MajorVersion,
    FullVersion,
}

const GREASEY_CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
const GREASED_VERSIONS: [&str; 3] = ["8", "99", "24"];

/// Mirrors Chromium `GetGreasedUserAgentBrandVersion` from
/// `components/embedder_support/user_agent_utils.cc`.
pub fn get_greased_user_agent_brand_version(
    seed: u32,
    output_version_type: BrandVersionType,
) -> Result<UserAgentBrandVersion> {
    if seed == 0 {
        return Err(BrowserError::persona_coherence(
            "GREASE seed (major Chrome version) must be >= 1",
        ));
    }

    let idx = seed as usize;
    let c1 = GREASEY_CHARS[idx % GREASEY_CHARS.len()];
    let c2 = GREASEY_CHARS[(idx + 1) % GREASEY_CHARS.len()];
    let brand = format!("Not{c1}A{c2}Brand");

    let base_ver = GREASED_VERSIONS[idx % GREASED_VERSIONS.len()];
    let version = match output_version_type {
        BrandVersionType::MajorVersion => base_ver.to_string(),
        BrandVersionType::FullVersion => format!("{base_ver}.0.0.0"),
    };

    Ok(UserAgentBrandVersion { brand, version })
}

fn validate_sf_string_value(label: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() || value != value.trim() {
        return Err(BrowserError::persona_coherence(format!(
            "{label} '{value}' must not be empty or have leading/trailing whitespace"
        )));
    }
    if value
        .bytes()
        .any(|b| b == b'"' || b == b'\\' || !(0x20..=0x7E).contains(&b))
    {
        return Err(BrowserError::persona_coherence(format!(
            "{label} '{value}' contains forbidden quote, backslash, or non-printable-ASCII characters"
        )));
    }
    Ok(())
}

/// Mirrors Chromium `GenerateBrandVersionList` + `ShuffleBrandList` from
/// `components/embedder_support/user_agent_utils.cc`.
///
/// Note: `ShuffleBrandList` uses scatter indexing (`shuffled[order[i]] = list[i]`).
pub fn generate_brand_version_list(
    seed: u32,
    brand: Option<&str>,
    version: &str,
    output_version_type: BrandVersionType,
) -> Result<Vec<UserAgentBrandVersion>> {
    if seed == 0 {
        return Err(BrowserError::persona_coherence(
            "GREASE seed (major Chrome version) must be >= 1",
        ));
    }
    validate_sf_string_value("brand version string", version)?;

    let greasey_bv = get_greased_user_agent_brand_version(seed, output_version_type)?;
    let chromium_bv = UserAgentBrandVersion {
        brand: "Chromium".to_string(),
        version: version.to_string(),
    };

    let idx = seed as usize;
    if let Some(primary_brand) = brand {
        validate_sf_string_value("brand name", primary_brand)?;
        let base_list = [
            greasey_bv,
            chromium_bv,
            UserAgentBrandVersion {
                brand: primary_brand.to_string(),
                version: version.to_string(),
            },
        ];
        const ORDERS_3: [[usize; 3]; 6] = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        let order = ORDERS_3[idx % ORDERS_3.len()];
        let mut shuffled: [Option<UserAgentBrandVersion>; 3] = [None, None, None];
        for (i, &target_idx) in order.iter().enumerate() {
            shuffled[target_idx] = Some(base_list[i].clone());
        }
        Ok(shuffled.into_iter().flatten().collect())
    } else {
        let base_list = [greasey_bv, chromium_bv];
        const ORDERS_2: [[usize; 2]; 2] = [[0, 1], [1, 0]];
        let order = ORDERS_2[idx % ORDERS_2.len()];
        let mut shuffled: [Option<UserAgentBrandVersion>; 2] = [None, None];
        for (i, &target_idx) in order.iter().enumerate() {
            shuffled[target_idx] = Some(base_list[i].clone());
        }
        Ok(shuffled.into_iter().flatten().collect())
    }
}

/// Formats a brand-version list into an RFC 8941 Structured Header string,
/// validating every entry against empty/whitespace, quotes, backslashes, and control characters.
pub fn format_brand_version_list(list: &[UserAgentBrandVersion]) -> Result<String> {
    let mut parts = Vec::with_capacity(list.len());
    for bv in list {
        validate_sf_string_value("brand name", &bv.brand)?;
        validate_sf_string_value("brand version", &bv.version)?;
        parts.push(format!("\"{}\";v=\"{}\"", bv.brand, bv.version));
    }
    Ok(parts.join(", "))
}

/// Precomputed Structured Header Client Hints values bound to a `Persona`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaClientHints {
    pub sec_ch_ua: String,
    pub sec_ch_ua_full_version_list: String,
    pub platform: String,
    pub platform_version: String,
    pub arch: String,
    pub bitness: String,
    pub mobile: String,
    pub wow64: String,
    pub model: String,
}

/// TLS 1.3 BoringSSL ClientHello profile bound to a `Persona`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaTlsProfile {
    pub ciphers: Vec<u16>,
    pub curves: Vec<String>,
    pub sigalgs: Vec<String>,
    pub grease: bool,
    pub permute_extensions: bool,
    pub ech_grease: bool,
    pub alpn: Vec<String>,
    pub alps_new_codepoint: bool,
    pub cert_compression_brotli: bool,
    pub expected_ja4_prefix: String,
}

/// HTTP/2 connection & frame profile bound to a `Persona`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaH2Profile {
    pub settings: Vec<(u16, u32)>,
    pub connection_window_update: u32,
    pub send_priority_frames: bool,
    pub pseudo_order: [PseudoHeader; 4],
}

impl PersonaH2Profile {
    /// Formats the Akamai-style HTTP/2 fingerprint string, e.g.
    /// `1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p`.
    pub fn akamai_string(&self) -> String {
        let settings_str = self
            .settings
            .iter()
            .map(|(id, val)| format!("{id}:{val}"))
            .collect::<Vec<_>>()
            .join(";");
        let priority_flag = if self.send_priority_frames { 1 } else { 0 };
        let pseudo_str = self
            .pseudo_order
            .iter()
            .map(|p| p.akamai_char().to_string())
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{}|{}|{}|{}",
            settings_str, self.connection_window_update, priority_flag, pseudo_str
        )
    }
}

/// Mode-aware header order and default header values bound to a `Persona`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaHeaderProfile {
    pub navigate_order: Vec<String>,
    pub fetch_order: Vec<String>,
    pub subresource_script_order: Vec<String>,
    pub subresource_style_order: Vec<String>,
    pub subresource_image_order: Vec<String>,
    pub subresource_font_order: Vec<String>,
    pub navigate_accept: String,
    pub fetch_accept: String,
    pub image_accept: String,
    pub style_accept: String,
    pub font_accept: String,
    pub accept_encoding: String,
    pub navigate_priority: String,
    pub fetch_priority: String,
}

impl PersonaHeaderProfile {
    pub fn order_for(&self, mode: RequestMode) -> &[String] {
        match mode {
            RequestMode::Navigate => &self.navigate_order,
            RequestMode::Fetch => &self.fetch_order,
            RequestMode::Subresource { kind } => match kind {
                SubresourceKind::Script => &self.subresource_script_order,
                SubresourceKind::Style => &self.subresource_style_order,
                SubresourceKind::Image => &self.subresource_image_order,
                SubresourceKind::Font => &self.subresource_font_order,
            },
        }
    }
}

/// Input device characteristics consistent with the persona's OS and form factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceStory {
    pub poll_rate_hz: u32,
    pub has_fine_pointer: bool,
    pub has_hover: bool,
    pub max_touch_points: u8,
}

/// Public DTO used to construct, inspect, mutate (in tests), or serialize a [`Persona`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaParts {
    pub id: String,
    pub browser_family: BrowserFamily,
    pub major_version: u32,
    pub full_version: String,
    pub user_agent: String,
    pub os: OperatingSystem,
    pub os_version: String,
    pub arch: String,
    pub bitness: String,
    pub mobile: bool,
    pub wow64: bool,
    pub model: String,
    pub accept_language: String,
    pub client_hints: PersonaClientHints,
    pub tls: PersonaTlsProfile,
    pub http2: PersonaH2Profile,
    pub headers: PersonaHeaderProfile,
    pub input_device: InputDeviceStory,
}

/// First-class, immutable, coherence-validated browser identity.
///
/// Fields are private so a `Persona` can never exist in an unvalidated state
/// and cannot be constructed from a bare User-Agent string alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persona {
    id: String,
    browser_family: BrowserFamily,
    major_version: u32,
    full_version: String,
    user_agent: String,
    os: OperatingSystem,
    os_version: String,
    arch: String,
    bitness: String,
    mobile: bool,
    wow64: bool,
    model: String,
    accept_language: String,
    client_hints: PersonaClientHints,
    tls: PersonaTlsProfile,
    http2: PersonaH2Profile,
    headers: PersonaHeaderProfile,
    input_device: InputDeviceStory,
}

impl TryFrom<PersonaParts> for Persona {
    type Error = BrowserError;

    fn try_from(parts: PersonaParts) -> Result<Self> {
        Self::try_new(parts)
    }
}

impl Serialize for Persona {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.to_parts().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Persona {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let parts = PersonaParts::deserialize(deserializer)?;
        Persona::try_new(parts).map_err(serde::de::Error::custom)
    }
}

impl Persona {
    /// Constructs a [`Persona`] from complete [`PersonaParts`] and validates cross-layer coherence.
    pub fn try_new(parts: PersonaParts) -> Result<Self> {
        let persona = Self {
            id: parts.id,
            browser_family: parts.browser_family,
            major_version: parts.major_version,
            full_version: parts.full_version,
            user_agent: parts.user_agent,
            os: parts.os,
            os_version: parts.os_version,
            arch: parts.arch,
            bitness: parts.bitness,
            mobile: parts.mobile,
            wow64: parts.wow64,
            model: parts.model,
            accept_language: parts.accept_language,
            client_hints: parts.client_hints,
            tls: parts.tls,
            http2: parts.http2,
            headers: parts.headers,
            input_device: parts.input_device,
        };
        persona.validate_coherence()?;
        Ok(persona)
    }

    /// Exports a clone of the underlying parts for serialization or controlled test mutation.
    pub fn to_parts(&self) -> PersonaParts {
        PersonaParts {
            id: self.id.clone(),
            browser_family: self.browser_family,
            major_version: self.major_version,
            full_version: self.full_version.clone(),
            user_agent: self.user_agent.clone(),
            os: self.os,
            os_version: self.os_version.clone(),
            arch: self.arch.clone(),
            bitness: self.bitness.clone(),
            mobile: self.mobile,
            wow64: self.wow64,
            model: self.model.clone(),
            accept_language: self.accept_language.clone(),
            client_hints: self.client_hints.clone(),
            tls: self.tls.clone(),
            http2: self.http2.clone(),
            headers: self.headers.clone(),
            input_device: self.input_device,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn persona_id(&self) -> PersonaId {
        PersonaId::from(self.id.as_str())
    }

    pub fn browser_family(&self) -> BrowserFamily {
        self.browser_family
    }

    pub fn major_version(&self) -> u32 {
        self.major_version
    }

    pub fn full_version(&self) -> &str {
        &self.full_version
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    pub fn os(&self) -> OperatingSystem {
        self.os
    }

    pub fn os_version(&self) -> &str {
        &self.os_version
    }

    pub fn arch(&self) -> &str {
        &self.arch
    }

    pub fn bitness(&self) -> &str {
        &self.bitness
    }

    pub fn mobile(&self) -> bool {
        self.mobile
    }

    pub fn wow64(&self) -> bool {
        self.wow64
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn accept_language(&self) -> &str {
        &self.accept_language
    }

    pub fn client_hints(&self) -> &PersonaClientHints {
        &self.client_hints
    }

    pub fn tls(&self) -> &PersonaTlsProfile {
        &self.tls
    }

    pub fn http2(&self) -> &PersonaH2Profile {
        &self.http2
    }

    pub fn headers(&self) -> &PersonaHeaderProfile {
        &self.headers
    }

    pub fn input_device(&self) -> &InputDeviceStory {
        &self.input_device
    }

    /// Primary desktop Phase 1 baseline: Windows 11 x86_64 + Chrome 159 (`159.0.8154.33`).
    pub fn win11_chrome_159() -> Self {
        Self::build_chrome_desktop(
            PersonaId::WIN11_X64_CHROME_159_STR,
            159,
            "159.0.8154.33",
            OperatingSystem::Windows,
            "19.0.0",
            "x86",
            "64",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
        )
        .expect("built-in win11_chrome_159 persona must satisfy validate_coherence")
    }

    /// Built-in macOS arm64 + Chrome 159 (`159.0.8154.33`) persona.
    pub fn macos_arm64_chrome_159() -> Self {
        Self::build_chrome_desktop(
            PersonaId::MACOS_ARM64_CHROME_159_STR,
            159,
            "159.0.8154.33",
            OperatingSystem::MacOs,
            "15.3.0",
            "arm",
            "64",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
        )
        .expect("built-in macos_arm64_chrome_159 persona must satisfy validate_coherence")
    }

    /// Built-in Linux x86_64 + Chrome 159 (`159.0.8154.33`) persona.
    pub fn linux_x86_64_chrome_159() -> Self {
        Self::build_chrome_desktop(
            PersonaId::LINUX_X64_CHROME_159_STR,
            159,
            "159.0.8154.33",
            OperatingSystem::Linux,
            "",
            "x86",
            "64",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
        )
        .expect("built-in linux_x86_64_chrome_159 persona must satisfy validate_coherence")
    }

    /// Built-in Windows 11 x86_64 + Chrome 120 (`120.0.6099.130`) legacy persona (pre-MLKEM, legacy ALPS).
    pub fn win11_chrome_120() -> Self {
        Self::build_chrome_desktop(
            PersonaId::WIN11_X64_CHROME_120_STR,
            120,
            "120.0.6099.130",
            OperatingSystem::Windows,
            "19.0.0",
            "x86",
            "64",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
        )
        .expect("built-in win11_chrome_120 persona must satisfy validate_coherence")
    }

    #[allow(clippy::too_many_arguments)]
    fn build_chrome_desktop(
        id: &str,
        major_version: u32,
        full_version: &str,
        os: OperatingSystem,
        os_version: &str,
        arch: &str,
        bitness: &str,
        user_agent: &str,
    ) -> Result<Self> {
        let major_str = major_version.to_string();
        let sec_ch_ua = format_brand_version_list(&generate_brand_version_list(
            major_version,
            Some("Google Chrome"),
            &major_str,
            BrandVersionType::MajorVersion,
        )?)?;
        let sec_ch_ua_full_version_list =
            format_brand_version_list(&generate_brand_version_list(
                major_version,
                Some("Google Chrome"),
                full_version,
                BrandVersionType::FullVersion,
            )?)?;

        let curves = if major_version >= 131 {
            vec![
                "X25519MLKEM768".to_string(),
                "X25519".to_string(),
                "P-256".to_string(),
                "P-384".to_string(),
            ]
        } else {
            vec![
                "X25519".to_string(),
                "P-256".to_string(),
                "P-384".to_string(),
            ]
        };

        let alps_new_codepoint = major_version >= 133;
        let expected_ja4_prefix = if major_version >= 131 {
            "t13d1516h2".to_string()
        } else {
            "t13d1515h2".to_string()
        };

        let accept_encoding = if major_version >= 123 {
            "gzip, deflate, br, zstd".to_string()
        } else {
            "gzip, deflate, br".to_string()
        };

        let navigate_order = vec![
            "sec-ch-ua",
            "sec-ch-ua-mobile",
            "sec-ch-ua-platform",
            "upgrade-insecure-requests",
            "user-agent",
            "accept",
            "sec-fetch-site",
            "sec-fetch-mode",
            "sec-fetch-user",
            "sec-fetch-dest",
            "referer",
            "accept-encoding",
            "accept-language",
            "cookie",
            "priority",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let subresource_order: Vec<String> = vec![
            "sec-ch-ua",
            "sec-ch-ua-mobile",
            "sec-ch-ua-platform",
            "user-agent",
            "accept",
            "sec-fetch-site",
            "sec-fetch-mode",
            "sec-fetch-dest",
            "referer",
            "accept-encoding",
            "accept-language",
            "cookie",
            "priority",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let parts = PersonaParts {
            id: id.to_string(),
            browser_family: BrowserFamily::Chrome,
            major_version,
            full_version: full_version.to_string(),
            user_agent: user_agent.to_string(),
            os,
            os_version: os_version.to_string(),
            arch: arch.to_string(),
            bitness: bitness.to_string(),
            mobile: false,
            wow64: false,
            model: String::new(),
            accept_language: "en-US,en;q=0.9".to_string(),
            client_hints: PersonaClientHints {
                sec_ch_ua,
                sec_ch_ua_full_version_list,
                platform: format!("\"{}\"", os.as_str()),
                platform_version: format!("\"{os_version}\""),
                arch: format!("\"{arch}\""),
                bitness: format!("\"{bitness}\""),
                mobile: "?0".to_string(),
                wow64: "?0".to_string(),
                model: "\"\"".to_string(),
            },
            tls: PersonaTlsProfile {
                ciphers: vec![
                    0x1301, 0x1302, 0x1303, 0xc02b, 0xc02f, 0xc02c, 0xc030, 0xcca9, 0xcca8, 0xc013,
                    0xc014, 0x009c, 0x009d, 0x002f, 0x0035,
                ],
                curves,
                sigalgs: vec![
                    "ecdsa_secp256r1_sha256",
                    "rsa_pss_rsae_sha256",
                    "rsa_pkcs1_sha256",
                    "ecdsa_secp384r1_sha384",
                    "rsa_pss_rsae_sha384",
                    "rsa_pkcs1_sha384",
                    "rsa_pss_rsae_sha512",
                    "rsa_pkcs1_sha512",
                ]
                .into_iter()
                .map(str::to_string)
                .collect(),
                grease: true,
                permute_extensions: true,
                ech_grease: true,
                alpn: vec!["h2".to_string(), "http/1.1".to_string()],
                alps_new_codepoint,
                cert_compression_brotli: true,
                expected_ja4_prefix,
            },
            http2: PersonaH2Profile {
                settings: vec![(1, 65536), (2, 0), (4, 6291456), (6, 262144)],
                connection_window_update: 15_663_105,
                send_priority_frames: false,
                pseudo_order: [
                    PseudoHeader::Method,
                    PseudoHeader::Authority,
                    PseudoHeader::Scheme,
                    PseudoHeader::Path,
                ],
            },
            headers: PersonaHeaderProfile {
                navigate_order,
                fetch_order: subresource_order.clone(),
                subresource_script_order: subresource_order.clone(),
                subresource_style_order: subresource_order.clone(),
                subresource_image_order: subresource_order.clone(),
                subresource_font_order: subresource_order,
                navigate_accept: "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7".to_string(),
                fetch_accept: "*/*".to_string(),
                image_accept: "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8".to_string(),
                style_accept: "text/css,*/*;q=0.1".to_string(),
                font_accept: "*/*".to_string(),
                accept_encoding,
                navigate_priority: "u=0, i".to_string(),
                fetch_priority: "u=1, i".to_string(),
            },
            input_device: InputDeviceStory {
                poll_rate_hz: 125,
                has_fine_pointer: true,
                has_hover: true,
                max_touch_points: 0,
            },
        };

        Self::try_new(parts)
    }

    /// Validates cross-layer coherence across identity, UA, OS, Client Hints,
    /// TLS, HTTP/2, header templates, and input device story (Gates A8 & A10).
    pub fn validate_coherence(&self) -> Result<()> {
        // 0. Printable-ASCII Sweep Across All String Fields (0x20..=0x7E)
        check_printable_ascii("id", &self.id)?;
        check_printable_ascii("full_version", &self.full_version)?;
        check_printable_ascii("user_agent", &self.user_agent)?;
        check_printable_ascii("os_version", &self.os_version)?;
        check_printable_ascii("arch", &self.arch)?;
        check_printable_ascii("bitness", &self.bitness)?;
        check_printable_ascii("model", &self.model)?;
        check_printable_ascii("accept_language", &self.accept_language)?;
        check_printable_ascii("client_hints.sec_ch_ua", &self.client_hints.sec_ch_ua)?;
        check_printable_ascii(
            "client_hints.sec_ch_ua_full_version_list",
            &self.client_hints.sec_ch_ua_full_version_list,
        )?;
        check_printable_ascii("client_hints.platform", &self.client_hints.platform)?;
        check_printable_ascii(
            "client_hints.platform_version",
            &self.client_hints.platform_version,
        )?;
        check_printable_ascii("client_hints.arch", &self.client_hints.arch)?;
        check_printable_ascii("client_hints.bitness", &self.client_hints.bitness)?;
        check_printable_ascii("client_hints.mobile", &self.client_hints.mobile)?;
        check_printable_ascii("client_hints.wow64", &self.client_hints.wow64)?;
        check_printable_ascii("client_hints.model", &self.client_hints.model)?;
        check_printable_ascii("tls.expected_ja4_prefix", &self.tls.expected_ja4_prefix)?;
        check_printable_ascii("headers.navigate_accept", &self.headers.navigate_accept)?;
        check_printable_ascii("headers.fetch_accept", &self.headers.fetch_accept)?;
        check_printable_ascii("headers.image_accept", &self.headers.image_accept)?;
        check_printable_ascii("headers.style_accept", &self.headers.style_accept)?;
        check_printable_ascii("headers.font_accept", &self.headers.font_accept)?;
        check_printable_ascii("headers.accept_encoding", &self.headers.accept_encoding)?;
        check_printable_ascii("headers.navigate_priority", &self.headers.navigate_priority)?;
        check_printable_ascii("headers.fetch_priority", &self.headers.fetch_priority)?;

        // 1. Version & ID
        if self.id.trim().is_empty() || self.id != self.id.trim() {
            return Err(BrowserError::persona_coherence(
                "persona id must not be empty or have leading/trailing whitespace",
            ));
        }
        if self.major_version < 100 {
            return Err(BrowserError::persona_coherence(format!(
                "major_version {} must be >= 100",
                self.major_version
            )));
        }
        let version_segments = parse_numeric_dotted_version(&self.full_version, 4, 4).ok_or_else(|| {
            BrowserError::persona_coherence(format!(
                "full_version '{}' must have 4 valid u32 dot-segments without leading zeros",
                self.full_version
            ))
        })?;
        if version_segments[0] != self.major_version {
            return Err(BrowserError::persona_coherence(format!(
                "full_version '{}' major segment {} != major_version {}",
                self.full_version, version_segments[0], self.major_version
            )));
        }

        // Built-in reserved ID binding
        let expected_binding = match self.id.as_str() {
            PersonaId::WIN11_X64_CHROME_159_STR => Some((OperatingSystem::Windows, "x86", "64", 159)),
            PersonaId::MACOS_ARM64_CHROME_159_STR => Some((OperatingSystem::MacOs, "arm", "64", 159)),
            PersonaId::LINUX_X64_CHROME_159_STR => Some((OperatingSystem::Linux, "x86", "64", 159)),
            PersonaId::WIN11_X64_CHROME_120_STR => Some((OperatingSystem::Windows, "x86", "64", 120)),
            _ => None,
        };
        if let Some((exp_os, exp_arch, exp_bitness, exp_major)) = expected_binding
            && (self.os != exp_os
                || self.arch != exp_arch
                || self.bitness != exp_bitness
                || self.major_version != exp_major)
        {
            return Err(BrowserError::persona_coherence(format!(
                "reserved id '{}' must bind to {:?} {} {}-bit Chrome {}",
                self.id, exp_os, exp_arch, exp_bitness, exp_major
            )));
        }

        // 2. UA <-> Version & Browser (strict Chrome UA structure & token order)
        if self.user_agent.trim().is_empty() || self.user_agent != self.user_agent.trim() {
            return Err(BrowserError::persona_coherence(
                "user_agent must not be empty or have leading/trailing whitespace",
            ));
        }
        const UA_PREFIX: &str = "Mozilla/5.0 (";
        const UA_MID_SEP: &str = ") AppleWebKit/537.36 (KHTML, like Gecko) ";
        let os_comment = match self.browser_family {
            BrowserFamily::Chrome => {
                for forbidden in ["Firefox/", "Edg/", "OPR/"] {
                    if self.user_agent.contains(forbidden) {
                        return Err(BrowserError::persona_coherence(format!(
                            "Chrome user_agent '{}' must not contain '{}'",
                            self.user_agent, forbidden
                        )));
                    }
                }
                let after_prefix = self.user_agent.strip_prefix(UA_PREFIX).ok_or_else(|| {
                    BrowserError::persona_coherence(format!(
                        "user_agent '{}' must start with '{UA_PREFIX}'",
                        self.user_agent
                    ))
                })?;
                let (os_comment, ua_tail) = after_prefix.split_once(UA_MID_SEP).ok_or_else(|| {
                    BrowserError::persona_coherence(format!(
                        "user_agent '{}' must contain '{UA_MID_SEP}'",
                        self.user_agent
                    ))
                })?;
                if os_comment.trim().is_empty()
                    || os_comment != os_comment.trim()
                    || os_comment.contains("Chrome/")
                    || os_comment.contains('(')
                    || os_comment.contains(')')
                {
                    return Err(BrowserError::persona_coherence(format!(
                        "user_agent '{}' has invalid OS parenthetical segment '{}'",
                        self.user_agent, os_comment
                    )));
                }
                let expected_tail = if self.mobile {
                    format!("Chrome/{}.0.0.0 Mobile Safari/537.36", self.major_version)
                } else {
                    format!("Chrome/{}.0.0.0 Safari/537.36", self.major_version)
                };
                if ua_tail != expected_tail {
                    return Err(BrowserError::persona_coherence(format!(
                        "user_agent '{}' tail '{}' must equal '{}'",
                        self.user_agent, ua_tail, expected_tail
                    )));
                }
                os_comment
            }
        };

        // 3. UA <-> OS / Arch / Bitness / Mobile / OS-Version / Model
        match self.os {
            OperatingSystem::Windows => {
                if self.mobile {
                    return Err(BrowserError::persona_coherence(
                        "Windows desktop persona must have mobile = false",
                    ));
                }
                if self.wow64 {
                    return Err(BrowserError::persona_coherence(
                        "native 64-bit Windows persona must have wow64 = false",
                    ));
                }
                if self.arch != "x86" && self.arch != "arm" {
                    return Err(BrowserError::persona_coherence(format!(
                        "Windows persona arch '{}' must be 'x86' or 'arm'",
                        self.arch
                    )));
                }
                if self.bitness != "64" {
                    return Err(BrowserError::persona_coherence(format!(
                        "Windows persona bitness '{}' must be '64'",
                        self.bitness
                    )));
                }
                if self.arch == "x86" && !os_comment.contains("Windows NT 10.0; Win64; x64") {
                    return Err(BrowserError::persona_coherence(
                        "Windows x86_64 desktop UA must contain 'Windows NT 10.0; Win64; x64'",
                    ));
                }
                if self.arch == "arm"
                    && !os_comment.contains("Windows NT 10.0; Win64; x64")
                    && !os_comment.contains("Windows NT 10.0; ARM64")
                {
                    return Err(BrowserError::persona_coherence(
                        "Windows ARM64 desktop UA must contain 'Windows NT 10.0; Win64; x64' or 'Windows NT 10.0; ARM64'",
                    ));
                }
                if os_comment.contains("Macintosh")
                    || os_comment.contains("Linux")
                    || os_comment.contains("Android")
                {
                    return Err(BrowserError::persona_coherence(
                        "Windows UA must not contain Macintosh/Linux/Android tokens",
                    ));
                }
                if self.os_version.is_empty()
                    || parse_numeric_dotted_version(&self.os_version, 1, 4).is_none()
                {
                    return Err(BrowserError::persona_coherence(format!(
                        "Windows os_version '{}' must be a valid dotted numeric version",
                        self.os_version
                    )));
                }
            }
            OperatingSystem::MacOs => {
                if self.mobile {
                    return Err(BrowserError::persona_coherence(
                        "macOS desktop persona must have mobile = false",
                    ));
                }
                if self.wow64 {
                    return Err(BrowserError::persona_coherence(
                        "macOS persona must have wow64 = false",
                    ));
                }
                if self.arch != "arm" && self.arch != "x86" {
                    return Err(BrowserError::persona_coherence(format!(
                        "macOS persona arch '{}' must be 'arm' or 'x86'",
                        self.arch
                    )));
                }
                if self.bitness != "64" {
                    return Err(BrowserError::persona_coherence(format!(
                        "macOS persona bitness '{}' must be '64'",
                        self.bitness
                    )));
                }
                if !os_comment.contains("Macintosh; Intel Mac OS X 10_15_7") {
                    return Err(BrowserError::persona_coherence(
                        "macOS Chrome UA must contain 'Macintosh; Intel Mac OS X 10_15_7'",
                    ));
                }
                if os_comment.contains("Windows NT")
                    || os_comment.contains("Linux")
                    || os_comment.contains("Android")
                {
                    return Err(BrowserError::persona_coherence(
                        "macOS UA must not contain Windows NT/Linux/Android tokens",
                    ));
                }
                if self.os_version.is_empty()
                    || parse_numeric_dotted_version(&self.os_version, 1, 4).is_none()
                {
                    return Err(BrowserError::persona_coherence(format!(
                        "macOS os_version '{}' must be a valid dotted numeric version",
                        self.os_version
                    )));
                }
            }
            OperatingSystem::Linux => {
                if self.mobile {
                    return Err(BrowserError::persona_coherence(
                        "Linux desktop persona must have mobile = false",
                    ));
                }
                if self.wow64 {
                    return Err(BrowserError::persona_coherence(
                        "Linux persona must have wow64 = false",
                    ));
                }
                if self.arch != "x86" && self.arch != "arm" {
                    return Err(BrowserError::persona_coherence(format!(
                        "Linux persona arch '{}' must be 'x86' or 'arm'",
                        self.arch
                    )));
                }
                if self.bitness != "64" {
                    return Err(BrowserError::persona_coherence(format!(
                        "Linux persona bitness '{}' must be '64'",
                        self.bitness
                    )));
                }
                if self.arch == "x86" && !os_comment.contains("X11; Linux x86_64") {
                    return Err(BrowserError::persona_coherence(
                        "Linux x86_64 desktop UA must contain 'X11; Linux x86_64'",
                    ));
                }
                if self.arch == "arm" && !os_comment.contains("X11; Linux aarch64") {
                    return Err(BrowserError::persona_coherence(
                        "Linux arm64 desktop UA must contain 'X11; Linux aarch64'",
                    ));
                }
                if os_comment.contains("Windows NT")
                    || os_comment.contains("Macintosh")
                    || os_comment.contains("Android")
                {
                    return Err(BrowserError::persona_coherence(
                        "Linux UA must not contain Windows NT/Macintosh/Android tokens",
                    ));
                }
                if !self.os_version.is_empty() {
                    return Err(BrowserError::persona_coherence(
                        "Linux Chrome persona must have empty os_version (platformVersion)",
                    ));
                }
            }
            OperatingSystem::Android => {
                if !self.mobile {
                    return Err(BrowserError::persona_coherence(
                        "Android persona must have mobile = true",
                    ));
                }
                if self.wow64 {
                    return Err(BrowserError::persona_coherence(
                        "Android persona must have wow64 = false",
                    ));
                }
                if self.arch != "arm" && self.arch != "x86" {
                    return Err(BrowserError::persona_coherence(format!(
                        "Android persona arch '{}' must be 'arm' or 'x86'",
                        self.arch
                    )));
                }
                if self.bitness != "64" && self.bitness != "32" {
                    return Err(BrowserError::persona_coherence(format!(
                        "Android persona bitness '{}' must be '64' or '32'",
                        self.bitness
                    )));
                }
                if !os_comment.contains("Linux; Android") {
                    return Err(BrowserError::persona_coherence(
                        "Android UA must contain 'Linux; Android'",
                    ));
                }
                if os_comment.contains("Windows NT") || os_comment.contains("Macintosh") {
                    return Err(BrowserError::persona_coherence(
                        "Android UA must not contain Windows NT/Macintosh tokens",
                    ));
                }
                if self.os_version.is_empty()
                    || parse_numeric_dotted_version(&self.os_version, 1, 4).is_none()
                {
                    return Err(BrowserError::persona_coherence(format!(
                        "Android os_version '{}' must be a valid dotted numeric version",
                        self.os_version
                    )));
                }
            }
        }
        if !self.mobile && !self.model.is_empty() {
            return Err(BrowserError::persona_coherence(
                "non-mobile persona must have empty model",
            ));
        }
        if !self.model.is_empty() {
            validate_sf_string_value("persona.model", &self.model)?;
        }

        // 4. Client Hints <-> GREASE & Platform
        let expected_ch_ua = format_brand_version_list(&generate_brand_version_list(
            self.major_version,
            Some("Google Chrome"),
            &self.major_version.to_string(),
            BrandVersionType::MajorVersion,
        )?)?;
        if self.client_hints.sec_ch_ua != expected_ch_ua {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua '{}' does not match Chromium GREASE output '{}'",
                self.client_hints.sec_ch_ua, expected_ch_ua
            )));
        }

        let expected_ch_full = format_brand_version_list(&generate_brand_version_list(
            self.major_version,
            Some("Google Chrome"),
            &self.full_version,
            BrandVersionType::FullVersion,
        )?)?;
        if self.client_hints.sec_ch_ua_full_version_list != expected_ch_full {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-full-version-list '{}' does not match expected '{}'",
                self.client_hints.sec_ch_ua_full_version_list, expected_ch_full
            )));
        }

        let expected_platform = format!("\"{}\"", self.os.as_str());
        if self.client_hints.platform != expected_platform {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-platform '{}' != expected '{}'",
                self.client_hints.platform, expected_platform
            )));
        }
        let expected_platform_ver = format!("\"{}\"", self.os_version);
        if self.client_hints.platform_version != expected_platform_ver {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-platform-version '{}' != expected '{}'",
                self.client_hints.platform_version, expected_platform_ver
            )));
        }
        let expected_arch = format!("\"{}\"", self.arch);
        if self.client_hints.arch != expected_arch {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-arch '{}' != expected '{}'",
                self.client_hints.arch, expected_arch
            )));
        }
        let expected_bitness = format!("\"{}\"", self.bitness);
        if self.client_hints.bitness != expected_bitness {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-bitness '{}' != expected '{}'",
                self.client_hints.bitness, expected_bitness
            )));
        }
        let expected_mobile = if self.mobile { "?1" } else { "?0" };
        if self.client_hints.mobile != expected_mobile {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-mobile '{}' != expected '{}'",
                self.client_hints.mobile, expected_mobile
            )));
        }
        let expected_wow64 = if self.wow64 { "?1" } else { "?0" };
        if self.client_hints.wow64 != expected_wow64 {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-wow64 '{}' != expected '{}'",
                self.client_hints.wow64, expected_wow64
            )));
        }
        let expected_model = format!("\"{}\"", self.model);
        if self.client_hints.model != expected_model {
            return Err(BrowserError::persona_coherence(format!(
                "sec-ch-ua-model '{}' != expected '{}'",
                self.client_hints.model, expected_model
            )));
        }
        if self.accept_language.trim().is_empty() || self.accept_language != self.accept_language.trim()
        {
            return Err(BrowserError::persona_coherence(
                "accept_language must not be empty or have leading/trailing whitespace",
            ));
        }

        // 5. TLS Coherence
        if self.tls.ciphers.is_empty() {
            return Err(BrowserError::persona_coherence(
                "tls.ciphers must not be empty",
            ));
        }
        let mut seen_ciphers = HashSet::with_capacity(self.tls.ciphers.len());
        for &c in &self.tls.ciphers {
            if !seen_ciphers.insert(c) {
                return Err(BrowserError::persona_coherence(format!(
                    "tls.ciphers contains duplicate cipher 0x{c:04x}"
                )));
            }
        }
        for required_tls13 in [0x1301u16, 0x1302, 0x1303] {
            if !self.tls.ciphers.contains(&required_tls13) {
                return Err(BrowserError::persona_coherence(format!(
                    "tls.ciphers missing required TLS 1.3 cipher 0x{required_tls13:04x}"
                )));
            }
        }
        if !self.tls.grease {
            return Err(BrowserError::persona_coherence("tls.grease must be true"));
        }
        if !self.tls.permute_extensions {
            return Err(BrowserError::persona_coherence(
                "tls.permute_extensions must be true",
            ));
        }
        if !self.tls.cert_compression_brotli {
            return Err(BrowserError::persona_coherence(
                "tls.cert_compression_brotli must be true",
            ));
        }
        if !self.tls.ech_grease {
            return Err(BrowserError::persona_coherence(
                "tls.ech_grease must be true",
            ));
        }

        validate_unique_nonempty_tokens("tls.alpn", &self.tls.alpn)?;
        if self.tls.alpn.first().map(String::as_str) != Some("h2") {
            return Err(BrowserError::persona_coherence(
                "tls.alpn must have 'h2' as primary protocol",
            ));
        }
        validate_unique_nonempty_tokens("tls.sigalgs", &self.tls.sigalgs)?;
        validate_unique_nonempty_tokens("tls.curves", &self.tls.curves)?;

        let has_x25519 = self.tls.curves.iter().any(|c| c == "X25519");
        let has_mlkem = self.tls.curves.iter().any(|c| c == "X25519MLKEM768");
        if self.major_version >= 131 {
            if self.tls.curves.first().map(String::as_str) != Some("X25519MLKEM768")
                || !has_x25519
            {
                return Err(BrowserError::persona_coherence(format!(
                    "Chrome {} requires X25519MLKEM768 as the first curve and X25519 in tls.curves",
                    self.major_version
                )));
            }
        } else {
            if has_mlkem {
                return Err(BrowserError::persona_coherence(format!(
                    "Chrome {} (< 131) must not claim X25519MLKEM768",
                    self.major_version
                )));
            }
            if !has_x25519 {
                return Err(BrowserError::persona_coherence(
                    "tls.curves must include X25519",
                ));
            }
        }

        let ja4_bytes = self.tls.expected_ja4_prefix.as_bytes();
        let expected_cipher_digits = format!("{:02}", self.tls.ciphers.len().min(99));
        if ja4_bytes.len() != 10
            || &ja4_bytes[0..4] != b"t13d"
            || !ja4_bytes[4..8].iter().all(u8::is_ascii_digit)
            || &ja4_bytes[8..10] != b"h2"
            || self.tls.expected_ja4_prefix[4..6] != expected_cipher_digits
            || &ja4_bytes[6..8] == b"00"
        {
            return Err(BrowserError::persona_coherence(format!(
                "expected_ja4_prefix '{}' must match 't13d' + 2-digit cipher count ('{}') + non-zero 2-digit ext count ('01'..'99') + 'h2'",
                self.tls.expected_ja4_prefix, expected_cipher_digits
            )));
        }

        if self.major_version >= 133 && !self.tls.alps_new_codepoint {
            return Err(BrowserError::persona_coherence(format!(
                "Chrome {} (>= 133) requires tls.alps_new_codepoint = true (0x44cd)",
                self.major_version
            )));
        }
        if self.major_version < 133 && self.tls.alps_new_codepoint {
            return Err(BrowserError::persona_coherence(format!(
                "Chrome {} (< 133) requires tls.alps_new_codepoint = false (0x4469)",
                self.major_version
            )));
        }

        // 6. HTTP/2 Coherence
        if self.http2.pseudo_order
            != [
                PseudoHeader::Method,
                PseudoHeader::Authority,
                PseudoHeader::Scheme,
                PseudoHeader::Path,
            ]
        {
            return Err(BrowserError::persona_coherence(
                "http2.pseudo_order must be [Method, Authority, Scheme, Path] (m,a,s,p)",
            ));
        }
        if self.http2.send_priority_frames {
            return Err(BrowserError::persona_coherence(
                "http2.send_priority_frames must be false for modern Chrome",
            ));
        }
        if self.http2.connection_window_update != 15_663_105 {
            return Err(BrowserError::persona_coherence(format!(
                "http2.connection_window_update {} != Chrome 15663105",
                self.http2.connection_window_update
            )));
        }
        if self.http2.settings != [(1, 65536), (2, 0), (4, 6291456), (6, 262144)] {
            return Err(BrowserError::persona_coherence(
                "http2.settings must match Chrome order/values [(1,65536),(2,0),(4,6291456),(6,262144)]",
            ));
        }

        // 7. Header Order Coherence
        validate_header_order_template("navigate_order", &self.headers.navigate_order, true)?;
        validate_header_order_template("fetch_order", &self.headers.fetch_order, false)?;
        validate_header_order_template(
            "subresource_script_order",
            &self.headers.subresource_script_order,
            false,
        )?;
        validate_header_order_template(
            "subresource_style_order",
            &self.headers.subresource_style_order,
            false,
        )?;
        validate_header_order_template(
            "subresource_image_order",
            &self.headers.subresource_image_order,
            false,
        )?;
        validate_header_order_template(
            "subresource_font_order",
            &self.headers.subresource_font_order,
            false,
        )?;

        let mut ae_tokens = HashSet::new();
        for raw_tok in self.headers.accept_encoding.split(',') {
            let tok = raw_tok.trim();
            if tok.is_empty() || !is_lowercase_http_header_name(tok) {
                return Err(BrowserError::persona_coherence(format!(
                    "headers.accept_encoding '{}' contains invalid encoding token '{tok}'",
                    self.headers.accept_encoding
                )));
            }
            if !ae_tokens.insert(tok) {
                return Err(BrowserError::persona_coherence(format!(
                    "headers.accept_encoding '{}' contains duplicate token '{tok}'",
                    self.headers.accept_encoding
                )));
            }
        }
        if !ae_tokens.contains("br") {
            return Err(BrowserError::persona_coherence(
                "headers.accept_encoding must include exact token 'br'",
            ));
        }
        if self.major_version >= 123 && !ae_tokens.contains("zstd") {
            return Err(BrowserError::persona_coherence(format!(
                "Chrome {} (>= 123) headers.accept_encoding must include exact token 'zstd'",
                self.major_version
            )));
        }
        for (field, value) in [
            ("headers.navigate_accept", &self.headers.navigate_accept),
            ("headers.fetch_accept", &self.headers.fetch_accept),
            ("headers.image_accept", &self.headers.image_accept),
            ("headers.style_accept", &self.headers.style_accept),
            ("headers.font_accept", &self.headers.font_accept),
            ("headers.accept_encoding", &self.headers.accept_encoding),
            ("headers.navigate_priority", &self.headers.navigate_priority),
            ("headers.fetch_priority", &self.headers.fetch_priority),
        ] {
            if value.trim().is_empty() || value != value.trim() {
                return Err(BrowserError::persona_coherence(format!(
                    "{field} must not be empty or have leading/trailing whitespace"
                )));
            }
        }

        // 8. Input Device Story Coherence
        if !matches!(
            self.input_device.poll_rate_hz,
            60 | 120 | 125 | 250 | 500 | 1000
        ) {
            return Err(BrowserError::persona_coherence(format!(
                "input_device.poll_rate_hz {} must be one of 60/120/125/250/500/1000",
                self.input_device.poll_rate_hz
            )));
        }
        if !self.mobile {
            if !self.input_device.has_fine_pointer
                || !self.input_device.has_hover
                || self.input_device.max_touch_points != 0
            {
                return Err(BrowserError::persona_coherence(
                    "desktop persona must have fine pointer, hover, and max_touch_points == 0",
                ));
            }
        } else if self.input_device.has_fine_pointer
            || self.input_device.has_hover
            || self.input_device.max_touch_points < 1
        {
            return Err(BrowserError::persona_coherence(
                "mobile persona must have coarse pointer, no hover, and max_touch_points >= 1",
            ));
        }

        Ok(())
    }
}

fn check_printable_ascii(label: &str, value: &str) -> Result<()> {
    if !value.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Err(BrowserError::persona_coherence(format!(
            "{label} must contain only printable ASCII characters (0x20..=0x7E)"
        )));
    }
    Ok(())
}

fn parse_numeric_dotted_version(
    value: &str,
    min_segments: usize,
    max_segments: usize,
) -> Option<Vec<u32>> {
    let segs: Vec<&str> = value.split('.').collect();
    if segs.len() < min_segments || segs.len() > max_segments {
        return None;
    }
    let mut parsed = Vec::with_capacity(segs.len());
    for seg in segs {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if seg.len() > 1 && seg.starts_with('0') {
            return None;
        }
        let num = seg.parse::<u32>().ok()?;
        parsed.push(num);
    }
    Some(parsed)
}

fn validate_unique_nonempty_tokens(label: &str, items: &[String]) -> Result<()> {
    if items.is_empty() {
        return Err(BrowserError::persona_coherence(format!(
            "{label} must not be empty"
        )));
    }
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        check_printable_ascii(label, item)?;
        if item.trim().is_empty() || item != item.trim() {
            return Err(BrowserError::persona_coherence(format!(
                "{label} contains empty or whitespace-padded entry '{item}'"
            )));
        }
        if !seen.insert(item.as_str()) {
            return Err(BrowserError::persona_coherence(format!(
                "{label} contains duplicate entry '{item}'"
            )));
        }
    }
    Ok(())
}

fn is_lowercase_http_header_name(h: &str) -> bool {
    !h.is_empty()
        && h.bytes().all(|b| {
            matches!(
                b,
                b'a'..=b'z'
                    | b'0'..=b'9'
                    | b'!'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
        })
}

fn validate_header_order_template(name: &str, order: &[String], is_navigate: bool) -> Result<()> {
    let mut seen = HashSet::with_capacity(order.len());
    for h in order {
        if !is_lowercase_http_header_name(h) {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} contains invalid or non-lowercase RFC 9110 header name '{h}'"
            )));
        }
        if !seen.insert(h.as_str()) {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} contains duplicate header '{h}'"
            )));
        }
    }

    let pos = |target: &str| -> Result<usize> {
        order.iter().position(|h| h == target).ok_or_else(|| {
            BrowserError::persona_coherence(format!(
                "headers.{name} missing required header '{target}'"
            ))
        })
    };

    if is_navigate {
        let p_ch = pos("sec-ch-ua")?;
        let p_ch_mob = pos("sec-ch-ua-mobile")?;
        let p_ch_plat = pos("sec-ch-ua-platform")?;
        let p_uir = pos("upgrade-insecure-requests")?;
        let p_ua = pos("user-agent")?;
        let p_acc = pos("accept")?;
        let p_sfs = pos("sec-fetch-site")?;
        let p_sfm = pos("sec-fetch-mode")?;
        let p_sfu = pos("sec-fetch-user")?;
        let p_sfd = pos("sec-fetch-dest")?;
        let p_ae = pos("accept-encoding")?;
        let p_al = pos("accept-language")?;
        let p_pri = pos("priority")?;

        if !(p_ch < p_ch_mob
            && p_ch_mob < p_ch_plat
            && p_ch_plat < p_uir
            && p_uir < p_ua
            && p_ua < p_acc
            && p_acc < p_sfs
            && p_sfs < p_sfm
            && p_sfm < p_sfu
            && p_sfu < p_sfd
            && p_sfd < p_ae
            && p_ae < p_al
            && p_al < p_pri)
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} violates Chrome navigate header ordering"
            )));
        }
        if let Some(p_ref) = order.iter().position(|h| h == "referer")
            && !(p_sfd < p_ref && p_ref < p_ae)
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} must place 'referer' between 'sec-fetch-dest' and 'accept-encoding'"
            )));
        }
        if let Some(p_cookie) = order.iter().position(|h| h == "cookie")
            && !(p_al < p_cookie && p_cookie < p_pri)
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} must place 'cookie' between 'accept-language' and 'priority'"
            )));
        }
    } else {
        if order
            .iter()
            .any(|h| h == "upgrade-insecure-requests" || h == "sec-fetch-user")
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} must omit navigate-only headers (upgrade-insecure-requests / sec-fetch-user)"
            )));
        }
        let p_ch = pos("sec-ch-ua")?;
        let p_ch_mob = pos("sec-ch-ua-mobile")?;
        let p_ch_plat = pos("sec-ch-ua-platform")?;
        let p_ua = pos("user-agent")?;
        let p_acc = pos("accept")?;
        let p_sfs = pos("sec-fetch-site")?;
        let p_sfm = pos("sec-fetch-mode")?;
        let p_sfd = pos("sec-fetch-dest")?;
        let p_ae = pos("accept-encoding")?;
        let p_al = pos("accept-language")?;
        let p_pri = pos("priority")?;

        if !(p_ch < p_ch_mob
            && p_ch_mob < p_ch_plat
            && p_ch_plat < p_ua
            && p_ua < p_acc
            && p_acc < p_sfs
            && p_sfs < p_sfm
            && p_sfm < p_sfd
            && p_sfd < p_ae
            && p_ae < p_al
            && p_al < p_pri)
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} violates Chrome non-navigate header ordering"
            )));
        }
        if let Some(p_ref) = order.iter().position(|h| h == "referer")
            && !(p_sfd < p_ref && p_ref < p_ae)
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} must place 'referer' between 'sec-fetch-dest' and 'accept-encoding'"
            )));
        }
        if let Some(p_cookie) = order.iter().position(|h| h == "cookie")
            && !(p_al < p_cookie && p_cookie < p_pri)
        {
            return Err(BrowserError::persona_coherence(format!(
                "headers.{name} must place 'cookie' between 'accept-language' and 'priority'"
            )));
        }
    }

    Ok(())
}

fn is_reserved_builtin_id(id: &str) -> bool {
    matches!(
        id,
        PersonaId::WIN11_X64_CHROME_159_STR
            | PersonaId::MACOS_ARM64_CHROME_159_STR
            | PersonaId::LINUX_X64_CHROME_159_STR
            | PersonaId::WIN11_X64_CHROME_120_STR
    )
}

/// Extensible registry of validated [`Persona`] definitions.
#[derive(Debug, Clone)]
pub struct PersonaCatalog {
    personas: HashMap<String, Arc<Persona>>,
}

impl Default for PersonaCatalog {
    fn default() -> Self {
        let mut catalog = Self {
            personas: HashMap::new(),
        };
        for persona in [
            Persona::win11_chrome_159(),
            Persona::macos_arm64_chrome_159(),
            Persona::linux_x86_64_chrome_159(),
            Persona::win11_chrome_120(),
        ] {
            catalog
                .register(persona)
                .expect("built-in catalog personas must be valid");
        }
        catalog
    }
}

impl PersonaCatalog {
    /// Creates an empty catalog (use `PersonaCatalog::default()` for built-in profiles).
    pub fn empty() -> Self {
        Self {
            personas: HashMap::new(),
        }
    }

    /// Registers a new persona after re-validating its cross-layer coherence.
    /// Rejects overwriting an already-registered ID; use [`Self::register_or_replace`]
    /// to explicitly replace a custom persona.
    pub fn register(&mut self, persona: Persona) -> Result<()> {
        persona.validate_coherence()?;
        if self.personas.contains_key(persona.id()) {
            return Err(BrowserError::persona_coherence(format!(
                "persona id '{}' is already registered",
                persona.id()
            )));
        }
        self.personas
            .insert(persona.id().to_string(), Arc::new(persona));
        Ok(())
    }

    /// Registers or replaces a non-built-in persona after re-validating coherence.
    /// Rejects overwriting an already-registered built-in reserved persona ID.
    pub fn register_or_replace(&mut self, persona: Persona) -> Result<()> {
        persona.validate_coherence()?;
        if is_reserved_builtin_id(persona.id()) && self.personas.contains_key(persona.id()) {
            return Err(BrowserError::persona_coherence(format!(
                "cannot overwrite built-in reserved persona id '{}'",
                persona.id()
            )));
        }
        self.personas
            .insert(persona.id().to_string(), Arc::new(persona));
        Ok(())
    }

    /// Resolves a persona by [`PersonaId`], returning [`BrowserError::UnknownPersona`] if absent.
    pub fn get(&self, id: &PersonaId) -> Result<Arc<Persona>> {
        self.get_by_str(id.as_str())
    }

    /// Resolves a persona by string ID, returning [`BrowserError::UnknownPersona`] if absent.
    pub fn get_by_str(&self, id: &str) -> Result<Arc<Persona>> {
        self.personas
            .get(id)
            .cloned()
            .ok_or_else(|| BrowserError::unknown_persona(id))
    }

    /// Lists registered persona IDs in deterministic sorted order.
    pub fn list_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.personas.keys().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }
}
