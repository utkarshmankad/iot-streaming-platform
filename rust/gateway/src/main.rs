#![forbid(unsafe_code)]

use std::error::Error;
use tokio::{net::TcpListener, signal};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let app = iot_gateway::router().await?;
    let listener = TcpListener::bind("0.0.0.0:8080").await?;
    #[cfg(unix)]
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            #[cfg(unix)]
            tokio::select! {
                _ = terminate.recv() => {}
                _ = signal::ctrl_c() => {}
            }
            #[cfg(not(unix))]
            let _ = signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
