#![allow(dead_code, unused_imports)]

pub mod fixtures;
pub mod pki;
pub mod proxy;
pub mod reflector;
pub mod servers;

pub use fixtures::{
    GateEReference, Ja4tCaptureFixture, Ja4tReferenceSet, TempDir, Win11Chrome159Golden,
    gate_e_reference, ja4t_captures, win11_chrome_159_golden,
};
pub use pki::{TEST_PKI_SANS, TestPki};
pub use proxy::{
    ConnectProxyConfig, ConnectProxyFault, ConnectProxyStats, MockConnectProxy, MockSocks5Proxy,
    ProxyAuthMode, Socks5Address, Socks5AuthMode, Socks5Stats,
};
pub use reflector::{
    CapturedClientHello, CapturedConnection, CapturedH1FallbackRequest, CapturedH2Request,
    FaultInjectionConfig, HpackDecoder, HpackEncoder, MockReflectorConfig, MockReflectorRule,
    MockRuleAction, MockRuleMatcher, MockTlsH2Reflector, ReflectorHandle, hpack_huffman_decode,
    hpack_huffman_encode,
};
pub use servers::{
    CapturedHttp1Request, ChallengeRule, CompressionEncoding, MockChallengeServer,
    MockCompressionServer, MockHttp1Server, MockRedirectServer,
};
