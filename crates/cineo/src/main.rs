use clap::Parser;

#[tokio::main]
async fn main() {
    let cli = cineo_cli::Cli::parse();
    std::process::exit(cineo_cli::run(cli).await);
}
