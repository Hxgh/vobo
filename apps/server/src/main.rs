#[tokio::main]
async fn main() -> anyhow::Result<()> {
    zelu_server::server::run_cli(std::env::args().skip(1).collect()).await
}
