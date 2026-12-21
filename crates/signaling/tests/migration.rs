//! Session coordination over real loopback WebSockets, without audio devices.
use axum::{routing::get, Router};
use futures::StreamExt;
use rip_signaling::{state::AppState, ws};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{timeout, Duration},
};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect(base: &str, path: &str) -> Socket {
    connect_async(format!("{base}/ws/{path}")).await.unwrap().0
}

async fn expect(socket: &mut Socket, kind: &str) {
    let msg = socket.next().await.expect("socket closed").unwrap();
    let json: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(json["type"], kind);
}

#[tokio::test]
async fn stale_host_cannot_remove_replacement() {
    let state = AppState::new();
    let (old, _old_rx) = tokio::sync::mpsc::unbounded_channel();
    let (new, _new_rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(state.register_host("a", "a", old.clone()).await);
    state.remove_session("a", "a").await;
    assert!(state.register_host("a", "a", new.clone()).await);
    assert!(!state.remove_if_current_host("a", "a", &old).await);
    assert!(state.has_active_session("a", "a").await);
    assert!(state.remove_if_current_host("a", "a", &new).await);
    assert!(!state.has_active_session("a", "a").await);
}

#[tokio::test]
async fn host_exit_promotes_standby_and_guest_can_rejoin() {
    // Exercise the same handlers as the server with default local settings.
    let state = AppState::new();
    let app = Router::new()
        .route("/ws/session", get(ws::ws_session))
        .route("/ws/host", get(ws::ws_host))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    timeout(Duration::from_secs(10), async {
        let mut owner = connect(&base, "session?room=demo&name=Mira").await;
        expect(&mut owner, "BecomeHost").await;
        let mut bridge = connect(&base, "host?room=demo").await;
        let mut standby = connect(&base, "session?room=demo&name=Theo").await;
        expect(&mut standby, "SessionJoined").await;
        expect(&mut standby, "StandbyAssigned").await;
        let guest_url = "session?room=demo&name=Jules&can_host=false";
        let mut guest = connect(&base, guest_url).await;
        expect(&mut guest, "SessionJoined").await;
        owner.close(None).await.unwrap();
        expect(&mut standby, "BecomeHost").await;
        expect(&mut guest, "HostChanged").await;
        standby.close(None).await.unwrap();
        guest.close(None).await.unwrap();
        while state.participant_count("demo", "demo").await != 0 {
            tokio::task::yield_now().await;
        }
        let mut next = connect(&base, "session?room=demo&name=Theo").await;
        expect(&mut next, "BecomeHost").await;
        let _new_bridge = connect(&base, "host?room=demo").await;
        let mut returning = connect(&base, guest_url).await;
        expect(&mut returning, "SessionJoined").await;
        // Removing the old session must also release its WebSocket bridge.
        // Drain join notifications queued before migration.
        loop {
            let message = bridge.next().await.expect("missing close frame").unwrap();
            if message.is_close() {
                break;
            }
            assert!(message.is_text());
        }
        next.close(None).await.unwrap();
        expect(&mut returning, "SessionEnded").await;
        assert!(!state.has_active_session("demo", "demo").await);
    })
    .await
    .expect("migration timed out");
    server.abort();
}
