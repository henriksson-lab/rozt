mod cli;
mod cli_encoding;
mod cli_source;

fn main() -> Result<(), String> {
    cli::run()
}
