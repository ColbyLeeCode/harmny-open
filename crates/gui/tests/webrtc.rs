//! Exercise the same str0m backend as the desktop client without external hosts.
use rip_transport::str0m::{
    media::{Direction, MediaKind},
    net::{Protocol, Receive},
    Candidate, Input, Output, Rtc,
};
use std::{
    net::UdpSocket,
    time::{Duration, Instant},
};

#[test]
fn two_local_peers_negotiate_audio() -> anyhow::Result<()> {
    let start = Instant::now();
    let sockets = [
        UdpSocket::bind("127.0.0.1:0")?,
        UdpSocket::bind("127.0.0.1:0")?,
    ];
    let mut peers = [Rtc::new(start), Rtc::new(start)];
    for (peer, socket) in peers.iter_mut().zip(&sockets) {
        socket.set_nonblocking(true)?;
        peer.add_local_candidate(Candidate::host(socket.local_addr()?, "udp")?);
    }
    let mut api = peers[0].sdp_api();
    api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
    let (offer, pending) = api.apply().unwrap();
    let answer = peers[1].sdp_api().accept_offer(offer)?;
    peers[0].sdp_api().accept_answer(pending, answer)?;
    let mut buffer = [0; 4096];
    while start.elapsed() < Duration::from_secs(10) {
        for (peer, socket) in peers.iter_mut().zip(&sockets) {
            let deadline = loop {
                match peer.poll_output()? {
                    Output::Transmit(packet) => {
                        socket.send_to(&packet.contents, packet.destination)?;
                    }
                    Output::Timeout(at) => break at,
                    Output::Event(_) => {}
                }
            };
            match socket.recv_from(&mut buffer) {
                Ok((n, source)) => peer.handle_input(Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: socket.local_addr()?,
                        contents: buffer[..n].try_into().unwrap(),
                    },
                ))?,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        peer.handle_input(Input::Timeout(Instant::now()))?;
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        if peers.iter().all(Rtc::is_connected) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    anyhow::bail!("local WebRTC negotiation timed out")
}
