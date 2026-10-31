#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    newvolim_server::run().await
}
