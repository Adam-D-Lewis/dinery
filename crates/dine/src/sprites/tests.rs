use super::fake::{Fake, TOKEN};
use super::*;

async fn fake() -> (Fake, Sprites) {
    fake_exec(Box::new(|_| (0, String::new()))).await
}

async fn fake_exec(exec: Box<fake::ExecFn>) -> (Fake, Sprites) {
    let f = Fake::start(exec).await;
    let s = Sprites::new(&f.base, TOKEN.into()).unwrap();
    (f, s)
}

const SIZE: Size = Size {
    cpus: 4,
    memory_mib: 4096,
};

#[tokio::test]
async fn create_makes_a_running_sprite_of_the_size_asked() {
    let (f, s) = fake().await;
    s.create("dine-w1", SIZE, None).await.unwrap();
    assert_eq!(f.state.lock().unwrap().sprites["dine-w1"], "running");
    let log = f.state.lock().unwrap().log.clone();
    let (_, body) = log.iter().find(|(r, _)| r == "POST /v1/sprites").unwrap();
    let v: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(v["config"]["max_cpus"], 4);
    assert_eq!(v["config"]["max_ram_gb"], 4.0);
    assert_eq!(v["config"]["auto_idle"], "suspend");
}

#[tokio::test]
async fn create_is_refused_while_three_dine_sprites_exist() {
    let (f, s) = fake().await;
    f.add("dine-a", "running");
    f.add("dine-b", "suspended");
    f.add("dine-c", "cold");
    f.add("someone-elses", "running");
    let e = s.create("dine-d", SIZE, None).await.unwrap_err();
    assert!(e.to_string().contains("3 Sprites"), "{e}");
    assert!(!f.requests().iter().any(|r| r == "POST /v1/sprites"));
}

#[tokio::test]
async fn sprites_outside_dine_names_are_never_touched() {
    let (f, s) = fake().await;
    f.add("prod-db", "running");
    for name in [
        "prod-db",
        "dine-",
        "dine--x",
        "Dine-x",
        "dine-x/../../prod-db",
    ] {
        assert!(s.create(name, SIZE, None).await.is_err(), "{name}");
        assert!(s.delete(name).await.is_err(), "{name}");
    }
    assert!(f.requests().is_empty(), "{:?}", f.requests());
    assert!(f.state.lock().unwrap().sprites.contains_key("prod-db"));
}

#[tokio::test]
async fn state_tells_running_asleep_broken_and_gone_apart() {
    let (f, s) = fake().await;
    for (name, status) in [
        ("dine-r", "running"),
        ("dine-w", "warm"),
        ("dine-s", "suspended"),
        ("dine-c", "cold"),
        ("dine-e", "error"),
    ] {
        f.add(name, status);
    }
    assert_eq!(s.state("dine-r").await.unwrap(), State::Running);
    assert_eq!(s.state("dine-w").await.unwrap(), State::Asleep);
    assert_eq!(s.state("dine-s").await.unwrap(), State::Asleep);
    assert_eq!(s.state("dine-c").await.unwrap(), State::Asleep);
    assert_eq!(s.state("dine-e").await.unwrap(), State::Broken);
    assert_eq!(s.state("dine-none").await.unwrap(), State::Gone);
}

#[tokio::test]
async fn a_refused_call_names_the_error_but_never_the_token() {
    let f = Fake::start(Box::new(|_| (0, String::new()))).await;
    let s = Sprites::new(&f.base, "wrong-token".into()).unwrap();
    let e = format!("{:#}", s.state("dine-x").await.unwrap_err());
    assert!(e.contains("401") && e.contains("unauthorized"), "{e}");
    assert!(!e.contains("wrong-token"), "{e}");
}

#[tokio::test]
async fn exec_returns_the_commands_output_and_exit_status() {
    let (_f, s) = fake_exec(Box::new(|argv| match argv {
        [echo, rest @ ..] if echo == "echo" => (0, format!("{}\n", rest.join(" "))),
        _ => (3, String::new()),
    }))
    .await;
    _f.add("dine-x", "running");
    let ok = s
        .exec("dine-x", &["echo", "hi", "\u{e9}"], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        (ok.status, ok.stdout.as_slice()),
        (0, "hi \u{e9}\n".as_bytes())
    );
    let failed = s
        .exec("dine-x", &["false"], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(failed.status, 3);
}

#[tokio::test]
async fn exec_that_times_out_or_hits_a_missing_sprite_is_an_error() {
    let (f, s) = fake_exec(Box::new(|_| (-1, String::new()))).await;
    f.add("dine-x", "running");
    let e = s
        .exec("dine-x", &["sleep", "99"], Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("exec_timeout"), "{e}");
    let e = s
        .exec("dine-gone", &["true"], Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("404"), "{e}");
}

#[tokio::test]
async fn stop_suspend_and_start_move_a_sprite_between_asleep_and_running() {
    let (f, s) = fake().await;
    f.add("dine-x", "running");
    s.stop("dine-x").await.unwrap();
    assert_eq!(s.state("dine-x").await.unwrap(), State::Asleep);
    s.start("dine-x").await.unwrap();
    assert_eq!(s.state("dine-x").await.unwrap(), State::Running);
    s.suspend("dine-x").await.unwrap();
    assert_eq!(f.state.lock().unwrap().sprites["dine-x"], "suspended");
    assert!(s.stop("dine-gone").await.is_err());
}

#[tokio::test]
async fn keep_awake_holds_a_lease_until_released() {
    let (f, s) = fake().await;
    f.add("dine-x", "running");
    s.keep_awake("dine-x", Duration::from_secs(600))
        .await
        .unwrap();
    assert_eq!(f.state.lock().unwrap().leases["dine-x"], 600_000);
    s.release("dine-x").await.unwrap();
    assert!(f.state.lock().unwrap().leases.is_empty());
}

#[tokio::test]
async fn write_file_puts_the_exact_bytes_at_a_path_with_a_mode() {
    let (f, s) = fake().await;
    f.add("dine-x", "running");
    let bytes: Vec<u8> = (0..=255).collect();
    s.write_file("dine-x", "/.dine/bin/dine-guest.new", 0o755, &bytes)
        .await
        .unwrap();
    let st = f.state.lock().unwrap();
    let (mode, got) = &st.files[&("dine-x".to_owned(), "/.dine/bin/dine-guest.new".to_owned())];
    assert_eq!((mode.as_str(), got), ("755", &bytes));
}

#[tokio::test]
async fn pipe_carries_every_byte_both_ways_and_the_exit_status() {
    let (f, s) = fake().await;
    f.add("dine-x", "running");
    let input: Vec<u8> = (0..=255u8).cycle().take(1 << 20).collect();
    let mut out = Vec::new();
    let status = s
        .pipe(
            "dine-x",
            &Command::new(&["cat"]),
            &input[..],
            &mut out,
            tokio::io::sink(),
        )
        .await
        .unwrap();
    assert_eq!(status, 0);
    assert!(out == input, "{} bytes back of {}", out.len(), input.len());
    let status = s
        .pipe(
            "dine-x",
            &Command::new(&["exit", "7"]),
            &b""[..],
            &mut Vec::new(),
            tokio::io::sink(),
        )
        .await
        .unwrap();
    assert_eq!(status, 7);
    // The token goes in a header, never in the URL Fly may log.
    assert!(f.requests().iter().all(|r| !r.contains(TOKEN)));
}

#[tokio::test]
async fn the_pipe_helper_takes_its_orders_and_the_token_on_stdin() {
    let (f, _) = fake().await;
    f.add("dine-x", "running");
    let orders = PipeOrders {
        base: f.base.clone(),
        token: TOKEN.into(),
        sprite: "dine-x".into(),
        command: Command {
            user: Some("dine".into()),
            argv: vec!["cat".into()],
            env: vec![],
        },
    };
    let mut stdin = serde_json::to_vec(&orders).unwrap();
    stdin.push(b'\n');
    stdin.extend_from_slice(b"hello\0world");
    let mut out = Vec::new();
    let status = run_pipe(&stdin[..], &mut out).await.unwrap();
    assert_eq!((status, out.as_slice()), (0, &b"hello\0world"[..]));
    let ws = f
        .requests()
        .into_iter()
        .find(|r| r.starts_with("WS "))
        .unwrap();
    assert!(ws.contains("cmd=cat") && ws.contains("user=dine"), "{ws}");
}

#[test]
fn sprites_are_used_only_when_switched_on_on_the_control_plane_with_a_fly_token() {
    use crate::vault::Credential;
    let fly = Credential {
        name: "fly".into(),
        env: "FLY_API_TOKEN".into(),
        value: "fly-token-value".into(),
        ..Default::default()
    };
    let mine = Credential {
        name: "u-1234abcd-fly".into(),
        ..fly.clone()
    };
    let vault = vec![fly.clone()];
    assert_eq!(token_from(true, true, &vault).unwrap(), "fly-token-value");
    let off = token_from(false, true, &vault).unwrap_err().to_string();
    assert!(off.contains("DINE_SPRITES"), "{off}");
    let worker = token_from(true, false, &vault).unwrap_err().to_string();
    assert!(worker.contains("control plane"), "{worker}");
    // A person's own credential named fly is not the fleet's token.
    let none = token_from(true, true, &[mine]).unwrap_err().to_string();
    assert!(none.contains("dine cred add fly"), "{none}");
}

#[test]
fn a_sprite_awake_past_its_daily_hours_is_flagged_and_a_new_day_starts_over() {
    let mut a = Awake::default();
    let day = 20_000 * 86_400; // a UTC midnight
    assert!(!a.add(day + 60, Duration::from_secs(7 * 3600)));
    assert!(!a.add(day + 7 * 3600, Duration::from_secs(3599)));
    assert!(
        a.add(day + 8 * 3600, Duration::from_secs(2)),
        "past 8 hours"
    );
    // The next UTC day counts from nothing.
    assert!(!a.add(day + 86_400 + 5, Duration::from_secs(60)));
}
