use dine::app::asset;

#[test]
fn serves_index_for_the_root_and_nothing_outside_the_bundle() {
    if !bundled() {
        return;
    }
    assert_eq!(asset("/"), asset("/index.html"));
    assert_eq!(asset("/#agent=abc"), asset("/index.html"));
    // The app's own addresses open the app, so a pasted link or a reload works.
    for p in [
        "/a/m1/a1%3A0",
        "/a/m1/a1%3A0/settings?x=1",
        "/r/my%20repo",
        "/h/m1",
        "/needs",
        "/profile",
        "/new",
        "/settings",
        "/settings/appearance",
    ] {
        assert_eq!(asset(p), asset("/index.html"), "{p}");
    }
    for p in [
        "/../Cargo.toml",
        "/..%2fCargo.toml",
        "/etc/passwd",
        "//etc/passwd",
        "/nope.js",
    ] {
        assert!(asset(p).is_none(), "{p}");
    }
}

#[tokio::test]
async fn serves_the_app_over_http_with_security_headers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if !bundled() || !loopback_works().await {
        return;
    }
    tokio::spawn(dine::app::serve(17433, None, Default::default()));
    let mut conn = loop {
        match tokio::net::TcpStream::connect(("127.0.0.1", 17433)).await {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    };
    // An address the app answers: it refuses other names (DNS rebinding).
    conn.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1:17433\r\n\r\n")
        .await
        .unwrap();
    let mut out = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        conn.read_to_string(&mut out),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
    assert!(out.contains("content-security-policy: default-src 'self'"));
    assert!(out.contains("<title>dine</title>"));
}

#[tokio::test]
async fn config_names_the_preview_origin_it_was_given() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if !bundled() || !loopback_works().await {
        return;
    }
    let mut fleet = dine::app::FleetConfig::new();
    fleet.insert(
        "machines".into(),
        serde_json::json!([{ "id": "m-1", "name": "machine-a", "relay": "https://relay.example.net" }]),
    );
    tokio::spawn(dine::app::serve(
        17533,
        Some("https://preview.example.net".into()),
        fleet,
    ));
    let mut conn = loop {
        match tokio::net::TcpStream::connect(("127.0.0.1", 17533)).await {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    };
    conn.write_all(b"GET /config.json HTTP/1.1\r\nHost: 127.0.0.1:17533\r\n\r\n")
        .await
        .unwrap();
    let mut out = String::new();
    conn.read_to_string(&mut out).await.unwrap();
    assert!(
        out.contains(r#""previewOrigin":"https://preview.example.net""#)
            && out.contains(r#""machines":[{"id":"m-1""#),
        "{out}"
    );
}

/// Whether this build carries the web app (web/dist, crates/dine/build.rs).
/// A build without it skips the app's tests, except on CI, whose test
/// builds carry a stand-in (.github/actions/test-build): there a missing
/// bundle fails them. Before, CI built none and every test here that
/// needs it passed by skipping.
fn bundled() -> bool {
    if asset("/").is_some() {
        return true;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "this CI test build carries no web/dist: the app's tests would be skipped"
    );
    eprintln!("skipped: built without web/dist");
    false
}

/// Some sandboxed hosts complete loopback connects without delivering
/// them; CI's runner is not one.
async fn loopback_works() -> bool {
    let works = loopback_answers().await;
    assert!(
        works || std::env::var_os("CI").is_none(),
        "loopback TCP does not work on this CI runner: the app's tests would be skipped"
    );
    if !works {
        eprintln!("skipped: this host intercepts loopback TCP");
    }
    works
}

async fn loopback_answers() -> bool {
    let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await else {
        return false;
    };
    let addr = l.local_addr().unwrap();
    let accept = tokio::spawn(async move { l.accept().await.is_ok() });
    let _c = tokio::net::TcpStream::connect(addr).await;
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(1), accept).await,
        Ok(Ok(true))
    )
}

#[test]
fn the_server_sends_the_pages_own_policy_and_fonts_come_only_from_the_app() {
    let html = include_str!("../../../web/public/index.html");
    let meta = html
        .split(r#"http-equiv="Content-Security-Policy" content=""#)
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("index.html carries its policy");
    // A meta policy cannot carry frame-ancestors; the header adds it.
    assert_eq!(dine::app::csp(), format!("{meta}; frame-ancestors 'none'"));
    assert!(meta.split("; ").any(|d| d == "font-src 'self'"));
    assert!(!meta.contains("googleapis") && !meta.contains("gstatic"));
}

/// Connect GitHub posts the fleet's GitHub App manifest to github.com as
/// a form; no other form may leave the app.
#[test]
fn a_form_may_post_only_to_github() {
    let csp = dine::app::csp();
    assert!(
        csp.split("; ")
            .any(|d| d == "form-action https://github.com"),
        "{csp}"
    );
}
