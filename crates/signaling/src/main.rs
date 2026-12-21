//! rip-disc signaling server.
//!
//! Manages group/channel directory and relays WebSocket signaling between
//! SFU hosts and voice clients.
//!
//! ```text
//! cargo run -p rip-signaling -- --port 8080
//! ```

use axum::routing::{get, post};
use axum::Router;
use clap::Parser;
use tower_http::cors::CorsLayer;

use rip_signaling::beta_keys::BetaKeyStore;
use rip_signaling::routes;
use rip_signaling::state::AppState;
use rip_signaling::ws;

#[derive(Parser)]
#[command(name = "rip-signaling", about = "Signaling & directory server")]
struct Args {
    /// Bind only to this computer unless the operator opts into network access.
    #[arg(long, default_value = "127.0.0.1")]
    bind: std::net::IpAddr,

    /// HTTP port.
    #[arg(long, default_value = "8080")]
    port: u16,

    /// Heartbeat timeout in seconds. Sessions are removed if the host
    /// doesn't send a heartbeat within this interval.
    #[arg(long, default_value = "15")]
    heartbeat_timeout: u64,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let state = AppState::new();

    // Background task: reap expired sessions and spent invite nonces.
    let reap_state = state.clone();
    let timeout = args.heartbeat_timeout;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            interval.tick().await;
            let expired = reap_state.reap_expired_sessions(timeout).await;
            for (gid, cid) in &expired {
                tracing::warn!(group = %gid, channel = %cid, "Session expired (heartbeat timeout)");
            }
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            reap_state.reap_spent_nonces(now_secs).await;
        }
    });

    let beta_store = BetaKeyStore::from_env();
    if beta_store.enabled() {
        tracing::info!(keys = beta_store.key_count(), "Beta key gating ACTIVE");
    } else {
        tracing::info!("Beta key gating disabled (no BETA_KEYS or BETA_KEYS_FILE set)");
    }

    let app = Router::new()
        // REST directory API.
        .route(
            "/api/groups",
            post(routes::create_group).get(routes::list_groups),
        )
        .route("/api/groups/{id}", get(routes::get_group))
        .route("/api/groups/{id}/channels", post(routes::create_channel))
        .route(
            "/api/groups/{group_id}/channels/{ch_id}",
            get(routes::get_channel),
        )
        // Invite redemption: single-use token exchange.
        .route("/api/invite/redeem", post(routes::redeem_invite))
        // TURN credential vending.
        .route("/api/turn-credentials", get(routes::turn_credentials))
        // WebSocket endpoints.
        .route("/ws/host", get(ws::ws_host))
        .route("/ws/client", get(ws::ws_client))
        .route("/ws/session", get(ws::ws_session))
        .layer(axum::middleware::from_fn(
            rip_signaling::beta_keys::require_beta_key,
        ))
        .layer(axum::Extension(beta_store))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(args.port);

    let addr = std::net::SocketAddr::new(args.bind, port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    println!("\n=== rip-disc Signaling Server ===");
    println!("  HTTP + WS: http://{}", addr);
    println!("  REST API:  http://{}/api/groups", addr);
    println!("  Host WS:   ws://{}/ws/host?group=X&channel=Y", addr);
    println!(
        "  Client WS: ws://{}/ws/client?group=X&channel=Y&name=Z",
        addr
    );
    println!(
        "  Session:   ws://{}/ws/session?group=X&channel=Y&name=Z&can_host=true\n",
        addr
    );

    axum::serve(listener, app).await?;

    Ok(())
}
