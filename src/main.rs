mod account;
mod cli;
mod decrypt;
mod export;
mod key;
mod media;
mod message;
mod output;

fn main() -> anyhow::Result<()> {
    cli::run()
}
