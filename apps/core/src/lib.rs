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
pub mod sync;
pub mod sysproxy;
pub use runtime::VoboCore;
pub use vobo_proto as proto;
fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}
/// Installs ring as the process-wide rustls provider unless the host chose one.
/// rustls 0.23.48+ deprecates ring for lacking post-quantum key exchange. Vobo
/// uses rustls only for control-plane fetches; proxied traffic runs in mihomo.
pub fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}
fn client() -> reqwest::ClientBuilder {
    install_crypto_provider();
    let builder = reqwest::Client::builder();
    // The :core process has no Activity or rustls-platform-verifier Java context.
    #[cfg(target_os = "android")]
    let builder = {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| {
                #[allow(deprecated)]
                rustls::crypto::ring::default_provider().into()
            });
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("installed provider supports TLS 1.2 or 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        builder.tls_backend_preconfigured(tls)
    };
    builder
        .no_proxy()
        .timeout(std::time::Duration::from_secs(8))
}
