// SPDX-License-Identifier: GPL-3.0-only

use std::{net::TcpListener, time::Duration};

use termera_remote::{
    Event, Failure, Provider, RdpConfig, Session, SessionOptions, rdp::CertificatePolicy,
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn a_refused_rdp_connection_is_reported_without_an_unbounded_retry() {
    let port = free_port();
    let config = RdpConfig::new("127.0.0.1", port, "operator")
        .unwrap()
        .with_certificate(CertificatePolicy::AcceptAny);
    let stop = CancellationToken::new();
    let mut session = Session::start(
        Provider::Rdp(config),
        SessionOptions {
            auto_reconnect: false,
            ..SessionOptions::default()
        },
        stop,
    )
    .unwrap();
    let mut events = session.events();
    let failure = timeout(TEST_TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(Event::Failure(failure)) => break failure,
                Ok(_) => {}
                Err(_) => panic!("event stream closed"),
            }
        }
    })
    .await
    .expect("no failure event");
    assert!(matches!(
        failure,
        Failure::Connect | Failure::Timeout | Failure::Disconnected
    ));
    let _ = session.shutdown();
}

#[test]
fn rdp_configuration_rejects_unsafe_or_incomplete_values() {
    assert!(RdpConfig::new("rdp.example", 3389, "operator").is_ok());
    assert!(RdpConfig::new("", 3389, "operator").is_err());
    assert!(RdpConfig::new("rdp.example", 0, "operator").is_err());
    assert!(RdpConfig::new("rdp.example", 3389, " ").is_err());
    assert!(RdpConfig::new("rdp.example", 3389, "bad\nuser").is_err());
    let config = RdpConfig::new("rdp.example", 3389, "operator")
        .unwrap()
        .with_domain("EXAMPLE")
        .with_size(termera_remote::Size::new(1920, 1080).unwrap());
    assert_eq!(config.domain, "EXAMPLE");
    assert_eq!(config.size, termera_remote::Size::new(1920, 1080).unwrap());
    assert!(config.validate().is_ok());
}
