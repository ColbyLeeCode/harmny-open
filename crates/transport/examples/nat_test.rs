//! Standalone NAT traversal test.
//!
//! Verifies STUN server-reflexive gathering and optionally TURN relay allocation.
//!
//! # STUN only (no server needed)
//!
//! ```text
//! cargo run -p rip-transport --example nat_test -- --stun-server stun.l.google.com:19302
//! ```
//!
//! # STUN + TURN (requires a coturn server)
//!
//! ```text
//! cargo run -p rip-transport --example nat_test -- \
//!     --stun-server stun.l.google.com:19302 \
//!     --turn-server my-coturn:3478 \
//!     --turn-user alice --turn-pass secret
//! ```
//!
//! # Generate time-limited credentials
//!
//! ```text
//! cargo run -p rip-transport --example nat_test -- --gen-creds --secret <test-secret> --name alice
//! ```

use anyhow::{Context, Result};
use clap::Parser;
use std::net::SocketAddr;
use tokio::net::UdpSocket;

use rip_transport::stun;
use rip_transport::turn::TurnClient;
use rip_transport::webrtc::detect_local_ip;

#[derive(Parser)]
#[command(name = "nat-test", about = "Test STUN/TURN NAT traversal")]
struct Args {
    /// STUN server address (e.g., stun.l.google.com:19302).
    #[arg(long)]
    stun_server: Option<String>,

    /// TURN server address (e.g., turn.example.com:3478).
    #[arg(long)]
    turn_server: Option<String>,

    /// TURN username.
    #[arg(long)]
    turn_user: Option<String>,

    /// TURN password.
    #[arg(long)]
    turn_pass: Option<String>,

    /// Generate time-limited TURN credentials from a shared secret.
    #[arg(long)]
    gen_creds: bool,

    /// Shared secret for time-limited credential generation.
    #[arg(long)]
    secret: Option<String>,

    /// Username component for time-limited credentials.
    #[arg(long, default_value = "test-user")]
    name: String,
}

/// Resolve a host:port string to a SocketAddr, preferring IPv4.
async fn resolve_addr(s: &str) -> Result<SocketAddr> {
    use tokio::net::lookup_host;
    let addrs: Vec<SocketAddr> = lookup_host(s)
        .await
        .context(format!("Failed to resolve {}", s))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .context(format!("No addresses for {}", s))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();

    // ── Generate credentials ────────────────────────────────────────
    if args.gen_creds {
        let secret = args.secret.as_deref().unwrap_or("default-secret");
        let (username, password) = stun::generate_turn_credentials(secret, &args.name, 86400);
        println!("Generated TURN credentials (valid for 24 hours):");
        println!("  Username: {}", username);
        println!("  Password: {}", password);
        return Ok(());
    }

    // ── Detect local IP ─────────────────────────────────────────────
    let local_ip = detect_local_ip()?;
    println!("Local IP: {}", local_ip);

    // ── Bind socket ─────────────────────────────────────────────────
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    let local_addr = socket.local_addr()?;
    println!("Bound to: {}", local_addr);

    // ── STUN test ───────────────────────────────────────────────────
    if let Some(ref stun_str) = args.stun_server {
        let stun_addr = resolve_addr(stun_str).await?;
        println!("\n--- STUN Test ---");
        println!("Server: {} (resolved to {})", stun_str, stun_addr);

        match stun::gather_srflx(&socket, stun_addr).await {
            Ok(srflx) => {
                println!("Server-reflexive address: {}", srflx);
                if srflx.ip() == local_ip {
                    println!("  -> Same as local IP (no NAT detected or hairpin)");
                } else {
                    println!("  -> Behind NAT: {} -> {}", local_ip, srflx.ip());
                }
                println!("  Port mapping: {} -> {}", local_addr.port(), srflx.port());
                if local_addr.port() == srflx.port() {
                    println!("  -> Port preserved (endpoint-independent mapping, good!)");
                } else {
                    println!("  -> Port changed (endpoint-dependent mapping or symmetric NAT)");
                }
            }
            Err(e) => {
                println!("STUN failed: {}", e);
            }
        }
    }

    // ── TURN test ───────────────────────────────────────────────────
    if let Some(ref turn_str) = args.turn_server {
        let turn_addr = resolve_addr(turn_str).await?;
        let user = args.turn_user.as_deref().unwrap_or("test");
        let pass = args.turn_pass.as_deref().unwrap_or("test");

        println!("\n--- TURN Test ---");
        println!("Server: {} (resolved to {})", turn_str, turn_addr);
        println!("Username: {}", user);

        let mut client = TurnClient::new(turn_addr, user, pass);

        match client.allocate(&socket).await {
            Ok(relay) => {
                println!("Relay address: {}", relay);
                if let Some(srflx) = client.srflx_addr() {
                    println!("Server-reflexive (from TURN): {}", srflx);
                }
                println!("Allocation active: {}", client.is_allocated());

                // Test refresh.
                match client.refresh(&socket).await {
                    Ok(()) => println!("Refresh: OK"),
                    Err(e) => println!("Refresh failed: {}", e),
                }
            }
            Err(e) => {
                println!("TURN allocation failed: {}", e);
            }
        }
    }

    if args.stun_server.is_none() && args.turn_server.is_none() && !args.gen_creds {
        println!("\nNo --stun-server or --turn-server specified. Use --help for options.");
    }

    Ok(())
}
