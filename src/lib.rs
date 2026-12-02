//! True AI Browser — Phase 1: Outbound Network & Transport Foundation.
//!
//! The transport sends HTTP/1.1 and HTTP/2 requests with standard TLS, explicit
//! proxy routes, a bounded connection pool, and request/response hooks.

pub mod config;
pub mod error;
pub mod persona;

pub mod fingerprint;
pub mod headers;
pub mod http2;
pub mod human_behavior;
pub mod net_audit;
pub mod pool;
pub mod proxy;
pub mod request;
pub mod tls;

pub use config::{
    AuditConfig, BehaviorConfig, ClientConfig, DecompressionConfig, OsCoherencePolicy, PoolConfig,
    ProxyConfig, ProxyRotationStrategy, RedirectConfig, TlsConfig,
};
pub use error::{BrowserError, Result};
pub use persona::{
    BrandVersionType, BrowserFamily, InputDeviceStory, OperatingSystem, Persona, PersonaCatalog,
    PersonaClientHints, PersonaH2Profile, PersonaHeaderProfile, PersonaId, PersonaParts,
    PersonaTlsProfile, PseudoHeader, RequestMode, SubresourceKind, UserAgentBrandVersion,
    format_brand_version_list, generate_brand_version_list, get_greased_user_agent_brand_version,
};
pub use request::{BrowserClient, Request, RequestHook, Response, ResponseHook};
