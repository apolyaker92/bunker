#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => bunker_server::run().await,
        ["reset-password", username] => bunker_server::reset_password(username).await,
        _ => {
            println!(
                "bunker-server                             runs the server\nbunker-server reset-password <username>   makes a new password"
            );
            Ok(())
        }
    }
}
