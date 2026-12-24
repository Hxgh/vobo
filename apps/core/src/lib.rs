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
/// Installs ring as the process-wide rustls provider unless the host chose one.
/// rustls 0.23.48+ deprecates ring for lacking post-quantum key exchange. Zelu
/// uses rustls only for control-plane fetches; proxied traffic runs in mihomo.
pub fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}
fn client() -> reqwest::ClientBuilder {
    install_crypto_provider();
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(8))
}
