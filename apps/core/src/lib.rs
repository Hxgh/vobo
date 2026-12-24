pub mod compiler;
pub mod controller;
pub mod diagnostics;
pub mod engine;
pub mod healer;
pub mod prober;
pub mod region;
pub mod rules;
pub mod runtime;
pub mod selector;
pub mod store;
pub mod subscription;
pub mod sysproxy;
pub use runtime::ZeluCore;
pub use zelu_proto as proto;
fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}
fn client() -> reqwest::ClientBuilder {
    // rustls installs the provider selected by crate features unless the host supplied one.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::ClientConfig::builder();
    }
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(8))
}
