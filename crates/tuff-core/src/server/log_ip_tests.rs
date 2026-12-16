use super::*;

#[tuff_core::watchdog]
#[test]
fn the_peer_address_is_logged_only_when_log_ips_is_on() {
    let err = anyhow::anyhow!("boom");
    let addr: SocketAddr = "203.0.113.9:5000".parse().unwrap();
    assert!(disconnect_message(Some(addr), &err).contains("203.0.113.9"));
    let hidden = disconnect_message(None, &err);
    assert!(!hidden.contains("203.0.113.9") && hidden.contains("boom"));
}
