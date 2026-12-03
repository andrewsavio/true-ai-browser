//! A headless browser core with verified HTTP transport, an HTML5 DOM, and V8 sessions.
//!
//! The transport sends HTTP/1.1 and HTTP/2 requests with standard TLS, explicit
//! proxy routes, a bounded connection pool, and request/response hooks.
//! Browser sessions build a DOM and can run trusted JavaScript in an isolated context.

mod batch;
pub mod classifier;
pub mod config;
pub mod diff_engine;
pub mod dom;
pub mod error;
mod handoff;
pub mod isolate_pool;
mod js_engine;
pub mod mcp_server;
pub mod network_bridge;
pub mod ocr_fallback;
pub mod persona;
mod ref_manager;
pub mod session;
pub mod snapshot;
pub mod token_counter;
pub mod tools;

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
pub use isolate_pool::{IsolatePool, IsolatePoolConfig};
pub use persona::{
    BrandVersionType, BrowserFamily, InputDeviceStory, OperatingSystem, Persona, PersonaCatalog,
    PersonaClientHints, PersonaH2Profile, PersonaHeaderProfile, PersonaId, PersonaParts,
    PersonaTlsProfile, PseudoHeader, RequestMode, SubresourceKind, UserAgentBrandVersion,
    format_brand_version_list, generate_brand_version_list, get_greased_user_agent_brand_version,
};
pub use request::{BrowserClient, Request, RequestHook, Response, ResponseHook};
pub use session::{BrowserSession, Navigation, ScriptIssue, ScriptPolicy};
