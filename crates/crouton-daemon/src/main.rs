use crouton_daemon::AppState;
use std::{env, net::SocketAddr};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let enrollment_token = env::var("CROUTON_ENROLLMENT_TOKEN")
        .map_err(|_| "set CROUTON_ENROLLMENT_TOKEN before starting the hub")?;
    let operator_token = env::var("CROUTON_OPERATOR_TOKEN")
        .map_err(|_| "set CROUTON_OPERATOR_TOKEN before starting the hub")?;
    if operator_token.trim().is_empty() {
        return Err("CROUTON_OPERATOR_TOKEN cannot be empty".into());
    }
    let listen_address = env::var("CROUTON_LISTEN_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:7400".to_owned())
        .parse::<SocketAddr>()?;
    let exchange_limit = env::var("CROUTON_THREAD_EXCHANGE_LIMIT")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(crouton_core::DEFAULT_THREAD_EXCHANGE_LIMIT);
    let database_path = env::var_os("CROUTON_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join(".local/share/crouton/crouton.sqlite3")
        });
    let state = AppState::new(
        enrollment_token,
        operator_token,
        database_path,
        exchange_limit,
    )?;
    println!("Crouton daemon listening on {listen_address}");
    let listener = tokio::net::TcpListener::bind(listen_address).await?;
    axum::serve(listener, state.router()).await?;
    Ok(())
}
