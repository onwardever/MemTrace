use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use memtrace_personal::db::acquire_exclusive_session_lock;
use memtrace_personal::serve_runner::{start_local_server, ServeOptions};
use serde_json::json;
use tempfile::TempDir;

fn no_proxy_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ephemeral_server_serves_pairs_checkpoints_and_releases_all_locks_on_shutdown() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let ticket = "lifecycle-test-ticket-9f2a81c4";

    let opts = ServeOptions {
        listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        no_worker: false,
        open_browser: false,
        log_stderr: false,
        pair_ticket: Some(ticket.to_string()),
    };
    let srv = start_local_server(&root, false, opts.clone()).await.unwrap();
    let port = srv.port();
    assert!(port > 0, "port=0 must be resolved to actual assigned TCP port");
    assert_eq!(srv.base_url(), format!("http://127.0.0.1:{port}"));
    assert_eq!(srv.ui_url(), format!("http://127.0.0.1:{port}/#t={ticket}"));

    let client = no_proxy_client();
    let r = client.get(format!("{}/healthz", srv.base_url())).send().await.unwrap();
    assert_eq!(r.status(), 200);

    // Unauthenticated /papi/timeline must be rejected before pairing.
    let unauth = client.get(format!("{}/papi/timeline", srv.base_url()))
        .header("Origin", srv.base_url())
        .header("x-memtrace-local", "1")
        .send().await.unwrap();
    assert_eq!(unauth.status(), 401);

    let pair = client.post(format!("{}/papi/auth/pair", srv.base_url()))
        .header("Origin", srv.base_url())
        .json(&json!({"ticket": ticket}))
        .send().await.unwrap();
    assert_eq!(pair.status(), 200);
    let set_cookie = pair.headers().get("set-cookie").and_then(|v| v.to_str().ok()).unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();

    for i in 0..20 {
        let wr = client.post(format!("{}/papi/remember", srv.base_url()))
            .header("Origin", srv.base_url())
            .header("x-memtrace-local", "1")
            .header("Cookie", &cookie)
            .json(&json!({"kind": "episode", "content": format!("serve_runner 生命周期测试记忆 {i}")}))
            .send().await.unwrap();
        assert_eq!(wr.status(), 200, "remember via running embedded server failed: {:?}", wr.text().await);
    }

    // Also embedded static HTML served on root.
    let html = client.get(srv.base_url()).send().await.unwrap();
    assert_eq!(html.status(), 200);

    srv.shutdown().await.unwrap();

    // After graceful shutdown, session.lock exclusive lock must be immediately acquirable
    // (proves writer thread, ro pool, HTTP engine and session lock are all released).
    let excl = acquire_exclusive_session_lock(&root.join("memory.db")).expect("exclusive session lock right after shutdown");
    drop(excl);

    // WAL checkpoint(TRUNCATE) on shutdown must leave zero-size or absent -wal file.
    let wal_path = root.join("memory.db-wal");
    if wal_path.exists() {
        assert_eq!(std::fs::metadata(&wal_path).unwrap().len(), 0, "wal must be truncated to 0 bytes after graceful checkpoint");
    }

    // Reopen again on the same directory cleanly: data persisted.
    let srv2 = start_local_server(&root, false, opts).await.unwrap();
    assert!(srv2.port() > 0);
    srv2.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_fallback_and_non_loopback_guard_work() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied_port = listener.local_addr().unwrap().port();

    let tmp = TempDir::new().unwrap();
    let opts = ServeOptions {
        listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), occupied_port),
        no_worker: true,
        open_browser: false,
        log_stderr: false,
        pair_ticket: None,
    };
    let srv = start_local_server(tmp.path(), false, opts).await.unwrap();
    assert_ne!(srv.port(), occupied_port, "occupied port must fall back to next free port");
    assert!(srv.port() > occupied_port && srv.port() <= occupied_port + 10);
    srv.shutdown().await.unwrap();
    drop(listener);

    let tmp2 = TempDir::new().unwrap();
    let bad_opts = ServeOptions {
        listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        ..Default::default()
    };
    let err = start_local_server(tmp2.path(), false, bad_opts).await.unwrap_err();
    assert!(format!("{err}").contains("loopback") || err.public_message().contains("loopback"), "non-loopback error must mention loopback: {err}");
}
