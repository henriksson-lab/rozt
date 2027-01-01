#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    rozt_server::run().await
}
