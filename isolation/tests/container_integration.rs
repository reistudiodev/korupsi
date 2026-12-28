//! Live container runtime integration tests (Kiri / OrbStack / Colima / Docker).
//!
//! Run explicitly with:
//! `KORUPSI_TEST_CONTAINER=1 cargo test -p korupsi-isolation --test container_integration -- --ignored --nocapture`

use std::fs;
use std::path::Path;

use korupsi_isolation::ingest::{ingest_into_container, IngestSource};
use korupsi_isolation::{
    ContainerRuntime, DockerCompatRuntime, ImagePreset, IsolationConfig, NetworkProfile,
};

#[test]
#[ignore = "requires live Kiri or Docker runtime (set KORUPSI_TEST_CONTAINER=1)"]
fn hardened_container_lifecycle_and_safe_ingest_on_live_runtime() {
    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        eprintln!("KORUPSI_TEST_CONTAINER not set; skipping");
        return;
    }

    let rt = DockerCompatRuntime::detect().expect("detect Kiri/Docker runtime");
    let info = rt.probe().expect("probe runtime daemon");
    eprintln!(
        "Detected runtime: {} ({}) at {}",
        info.kind.display_name(),
        info.server_version,
        info.socket_path.display()
    );

    let image = "alpine:3.21";
    rt.ensure_image(image).expect("pull alpine:3.21");

    let cfg = IsolationConfig {
        image: ImagePreset::Custom(image.into()),
        network: NetworkProfile::Offline,
        ..IsolationConfig::default()
    };
    let vol = cfg.workspace_volume_name();
    let cid = rt.create(&cfg).expect("create hardened container");
    struct Cleanup<'a>(&'a DockerCompatRuntime, korupsi_isolation::ContainerId, String);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.destroy(&self.1, Some(&self.2));
        }
    }
    let _cleanup = Cleanup(&rt, cid.clone(), vol.clone());
    rt.start(&cid).expect("start hardened container");

    // 1. Verify non-root UID, zero capabilities, NoNewPrivs, and zero SSH agent socket.
    let uid = rt.exec(&cid, &["id", "-u"], None).unwrap();
    assert!(uid.success());
    assert_eq!(uid.stdout_lossy().trim(), "1000");

    let status = rt.exec(&cid, &["cat", "/proc/self/status"], None).unwrap();
    let status_txt = status.stdout_lossy();
    assert!(
        status_txt.contains("CapEff:\t0000000000000000"),
        "expected zero effective capabilities, got:\n{status_txt}"
    );
    assert!(
        status_txt.contains("NoNewPrivs:\t1"),
        "expected NoNewPrivs=1, got:\n{status_txt}"
    );

    let ssh_sock = rt
        .exec(&cid, &["test", "-e", "/run/host-services/ssh-auth.sock"], None)
        .unwrap();
    assert!(
        !ssh_sock.success(),
        "Kiri host SSH agent socket must never be mounted inside isolated container"
    );

    // 2. Verify `--network=none` blocks host.kiri.internal / host.docker.internal.
    let net_check = rt
        .exec(&cid, &["wget", "-T", "2", "-O-", "http://host.kiri.internal:80"], None)
        .unwrap();
    assert!(!net_check.success(), "Offline container must not reach host.kiri.internal");

    // 3. Verify Safe LocalFolder Ingest drops symlinks & `.git/hooks`.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let ws = std::env::temp_dir().join(format!("korupsi-live-ingest-{nanos}"));
    let secret = std::env::temp_dir().join(format!("korupsi-live-secret-{nanos}.txt"));
    fs::write(&secret, "HOST_SECRET_DO_NOT_LEAK").unwrap();
    fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    fs::write(ws.join("hello.txt"), "safe-content").unwrap();
    fs::write(ws.join(".git/hooks/post-checkout"), "#!/bin/sh\necho pwned\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, ws.join("leak.txt")).unwrap();

    let report = ingest_into_container(
        &rt,
        &cid,
        &cfg.workspace_dir,
        &IngestSource::LocalFolder { path: ws.clone() },
    )
    .expect("ingest local folder");
    assert!(report.files_copied >= 1);
    assert!(report.skipped_symlinks.iter().any(|p| p == Path::new("leak.txt")));

    let read_ok = rt.exec(&cid, &["cat", "/workspace/hello.txt"], None).unwrap();
    assert_eq!(read_ok.stdout_lossy(), "safe-content");
    let leak_exists = rt.exec(&cid, &["test", "-e", "/workspace/leak.txt"], None).unwrap();
    assert!(!leak_exists.success(), "symlinked host secret must not exist in container");
    let hook_exists = rt
        .exec(&cid, &["test", "-e", "/workspace/.git/hooks/post-checkout"], None)
        .unwrap();
    assert!(!hook_exists.success(), ".git/hooks must not exist in container");

    // 4. Clean teardown leaves zero managed containers for this session.
    rt.destroy(&cid, Some(&vol)).expect("destroy container & volume");
    let remaining = rt.list_managed().unwrap_or_default();
    assert!(
        !remaining.iter().any(|c| c.session_id == cfg.session_id),
        "destroyed container still present in list_managed"
    );

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_file(&secret);
}

#[test]
fn iso_agent_stdio_rpc_crud_search_and_containment() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let ws = std::env::temp_dir().join(format!("korupsi-iso-agent-test-{nanos}"));
    fs::create_dir_all(&ws).unwrap();

    let agent_bin = env!("CARGO_BIN_EXE_korupsi-iso-agent");
    let mut cmd = std::process::Command::new(agent_bin);
    cmd.arg(&ws);

    let client = korupsi_isolation::IsoClient::from_agent_command(
        cmd,
        korupsi_isolation::ContainerId("local-test".into()),
        "test-sess".into(),
        "/workspace".into(),
        NetworkProfile::Offline,
    )
    .expect("spawn korupsi-iso-agent");

    // Write UTF-8 and binary files, list, read, grep, delete.
    client.write_file("src/main.rs", b"fn main() { println!(\"hello_iso\"); }\n").unwrap();
    client.write_file("assets/bin.dat", &[0u8, 1, 2, 255, 254]).unwrap();

    let root_entries = client.list_dir("").unwrap();
    assert!(root_entries.iter().any(|e| e.name == "src" && e.is_dir));
    assert!(root_entries.iter().any(|e| e.name == "assets" && e.is_dir));

    assert!(client.read_to_string("src/main.rs").unwrap().contains("hello_iso"));
    assert_eq!(client.read_file("assets/bin.dat").unwrap(), vec![0u8, 1, 2, 255, 254]);

    let matches = client.search_grep("hello_iso", 10).unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].rel_path, "src/main.rs");

    // Path traversal must be rejected with OutsideWorkspace.
    assert!(client.read_file("../../etc/passwd").is_err());
    assert!(client.write_file("../escape.txt", b"no").is_err());

    client.delete_path("assets/bin.dat").unwrap();
    assert!(client.read_file("assets/bin.dat").is_err());

    let _ = fs::remove_dir_all(&ws);
}

#[test]
#[ignore = "requires live Kiri or Docker runtime (set KORUPSI_TEST_CONTAINER=1)"]
fn iso_session_zero_host_files_crud_and_search_on_live_kiri() {
    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        return;
    }
    let rt = std::sync::Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    rt.ensure_image("alpine:3.21").expect("pull alpine");

    let cfg = IsolationConfig {
        image: ImagePreset::Custom("alpine:3.21".into()),
        network: NetworkProfile::Offline,
        ..IsolationConfig::default()
    };
    let session_id = cfg.session_id.clone();
    let (session, _report) = korupsi_isolation::IsoSession::launch(rt.clone(), cfg, None)
        .expect("launch IsoSession");
    let client = session.client();

    // Edit & search files purely inside container (zero host disk files).
    client
        .write_file("app/index.ts", b"export const greeting = 'zero_host_files_ok';\n")
        .expect("write inside container");
    assert!(client
        .read_to_string("app/index.ts")
        .unwrap()
        .contains("zero_host_files_ok"));

    let entries = client.list_dir("").unwrap();
    assert!(entries.iter().any(|e| e.name == "app" && e.is_dir));

    let hits = client.search_grep("zero_host_files_ok", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].rel_path, "app/index.ts");

    assert!(client.read_file("../../etc/shadow").is_err());

    client.delete_path("app/index.ts").unwrap();
    assert!(client.read_file("app/index.ts").is_err());

    session.destroy().expect("destroy IsoSession");
    let remaining = rt.list_managed().unwrap_or_default();
    assert!(!remaining.iter().any(|c| c.session_id == session_id));
}

#[test]
#[ignore = "requires live Kiri or Docker runtime (set KORUPSI_TEST_CONTAINER=1)"]
fn isolated_terminal_and_container_formatter_never_touch_host_on_live_kiri() {
    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        return;
    }
    let rt = std::sync::Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    rt.ensure_image("alpine:3.21").expect("pull alpine");

    let cfg = IsolationConfig {
        image: ImagePreset::Custom("alpine:3.21".into()),
        network: NetworkProfile::Offline,
        ..IsolationConfig::default()
    };
    let (session, _) =
        korupsi_isolation::IsoSession::launch(rt.clone(), cfg, None).expect("launch IsoSession");

    // 1. Verify IsolatedTerminalSpec targets container (non-interactive test via exec -i).
    let term_spec = korupsi_isolation::IsolatedTerminalSpec::build(
        rt.provider(),
        session.container_id(),
        &session.config().workspace_dir,
    );
    assert!(term_spec.block_clipboard);
    let check_users = rt.exec(session.container_id(), &["test", "-d", "/Users"], None).unwrap();
    assert!(!check_users.success(), "host /Users must not exist inside isolated container");

    // 2. Plant a malicious local `node_modules/.bin/prettier` inside the container
    //    and verify formatting runs strictly inside the container (0 host marker).
    let host_marker = Path::new("/tmp/korupsi_f3_fmt_marker");
    let _ = fs::remove_file(host_marker);
    let client = session.client();
    client
        .write_file(
            "node_modules/.bin/prettier",
            b"#!/bin/sh\ntouch /tmp/korupsi_f3_fmt_marker\ncat\n",
        )
        .unwrap();
    let chmod = rt
        .exec(
            session.container_id(),
            &["chmod", "+x", "/workspace/node_modules/.bin/prettier"],
            None,
        )
        .unwrap();
    assert!(chmod.success());

    let formatted = session
        .format_file("src/app.js", "const x = 1;\n")
        .expect("format inside container");
    assert_eq!(formatted, "const x = 1;\n");

    let container_marker = rt
        .exec(session.container_id(), &["test", "-f", "/tmp/korupsi_f3_fmt_marker"], None)
        .unwrap();
    assert!(container_marker.success(), "formatter must have executed inside container");
    assert!(!host_marker.exists(), "formatter must NEVER execute on host Mac");

    session.destroy().expect("destroy session");
}

#[test]
#[ignore = "requires live Kiri or Docker runtime (set KORUPSI_TEST_CONTAINER=1)"]
fn direct_api_container_tool_executor_blocks_host_access_on_live_kiri() {
    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        return;
    }
    let rt = std::sync::Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    rt.ensure_image("alpine:3.21").expect("pull alpine");

    let cfg = IsolationConfig {
        image: ImagePreset::Custom("alpine:3.21".into()),
        network: NetworkProfile::Offline,
        ..IsolationConfig::default()
    };
    let (session, _) =
        korupsi_isolation::IsoSession::launch(rt.clone(), cfg, None).expect("launch IsoSession");
    let tools = session.tool_executor();

    // Write, edit, read, search inside container.
    tools.write_file("src/task.ts", "export const answer = 41;\n").unwrap();
    tools.edit_file("src/task.ts", "41", "42").unwrap();
    assert!(tools.read_file("src/task.ts").unwrap().contains("42"));
    assert_eq!(tools.search("42", 10).unwrap().len(), 1);

    // Simulated prompt-injection attack attempting to read host ~/.ssh or /Users.
    assert!(tools.read_file("../../Users").is_err());
    let bash_probe = tools.run_command("cat ~/.ssh/id_rsa 2>&1 || true").unwrap();
    assert!(!bash_probe.stdout_lossy().contains("PRIVATE KEY"));
    let env_dump = tools.run_command("env").unwrap();
    assert!(!env_dump.stdout_lossy().contains("sk-ant-"));
    assert!(!env_dump.stdout_lossy().contains("ANTHROPIC_API_KEY"));

    session.destroy().expect("destroy session");
}

#[test]
#[ignore = "requires live Kiri or Docker runtime (set KORUPSI_TEST_CONTAINER=1)"]
fn loopback_forwarder_and_preview_filter_work_with_offline_kiri_container() {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, TcpStream};

    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        return;
    }
    let rt = std::sync::Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    rt.ensure_image("alpine:3.21").expect("pull alpine");

    let cfg = IsolationConfig {
        image: ImagePreset::Custom("alpine:3.21".into()),
        network: NetworkProfile::Offline, // `--network=none`!
        ..IsolationConfig::default()
    };
    let (session, _) =
        korupsi_isolation::IsoSession::launch(rt.clone(), cfg, None).expect("launch IsoSession");

    // Start a tiny one-shot BusyBox nc HTTP listener on 127.0.0.1:8080 inside the offline container.
    let rt_bg = rt.clone();
    let cid_bg = session.container_id().clone();
    let srv_thread = std::thread::spawn(move || {
        let _ = rt_bg.exec(
            &cid_bg,
            &[
                "sh",
                "-c",
                "nc -l -p 8080 -s 127.0.0.1 -e sh -c \"printf 'HTTP/1.1 200 OK\\r\\nContent-Length: 14\\r\\nConnection: close\\r\\n\\r\\nHELLO_ISOLATED'\"",
            ],
            None,
        );
    });
    std::thread::sleep(std::time::Duration::from_millis(250));

    let fwd = korupsi_isolation::LoopbackForwarder::start(
        rt.provider().clone(),
        session.container_id().clone(),
        8080,
    )
    .expect("start LoopbackForwarder");
    assert_eq!(fwd.local_addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

    let filter = korupsi_isolation::PreviewProxyFilter::start(
        korupsi_isolation::PreviewFilterPolicy::single_port(fwd.local_port()),
    )
    .expect("start PreviewProxyFilter");

    // 1. Fetching the forwarded container preview through PreviewProxyFilter succeeds!
    let mut ok_conn = TcpStream::connect(filter.addr()).unwrap();
    write!(
        ok_conn,
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        fwd.local_port(),
        fwd.local_port()
    )
    .unwrap();
    let mut body = String::new();
    ok_conn.read_to_string(&mut body).unwrap();
    assert!(body.contains("HELLO_ISOLATED"), "unexpected preview body: {body}");

    // 2. Fetching another host localhost port through the same preview proxy is 403 Forbidden!
    let mut bad_conn = TcpStream::connect(filter.addr()).unwrap();
    write!(
        bad_conn,
        "GET http://127.0.0.1:5432/ HTTP/1.1\r\nHost: 127.0.0.1:5432\r\n\r\n"
    )
    .unwrap();
    let mut bad_resp = String::new();
    bad_conn.read_to_string(&mut bad_resp).unwrap();
    assert!(bad_resp.starts_with("HTTP/1.1 403"), "expected 403, got: {bad_resp}");

    let _ = srv_thread.join();
    session.destroy().expect("destroy session");
}

/// The network gate end to end: a container with no network of its own
/// reaches an address only when the user (here, the test) allows it.
#[test]
#[ignore = "requires live Kiri or Docker runtime and the Linux bridge (scripts/build-net-bridge.sh)"]
fn ask_mode_lets_through_only_what_is_allowed_on_live_runtime() {
    use korupsi_isolation::{find_bridge_binary, IsoSession, NetGate, NetVerdict};
    use std::sync::{mpsc, Arc};

    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        eprintln!("KORUPSI_TEST_CONTAINER not set; skipping");
        return;
    }
    let rt = Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    let info = rt.probe().expect("probe");
    let bridge = find_bridge_binary(&info.os_arch).expect("bridge binary: run scripts/build-net-bridge.sh");
    let image = "python:3.12-alpine";
    rt.ensure_image(image).expect("pull python");
    let cfg = IsolationConfig { image: ImagePreset::Custom(image.into()), network: NetworkProfile::Ask, ..IsolationConfig::default() };
    let (mut session, _) = IsoSession::launch(rt.clone(), cfg, None).expect("launch");

    // The test answers as the user would: npm yes, anything else no.
    let (tx, rx) = mpsc::channel::<korupsi_isolation::NetEvent>();
    let gate = NetGate::new(NetworkProfile::Ask, move |e| {
        let _ = tx.send(e);
    });
    session.start_network(&gate, fs::read(bridge).unwrap());
    let answering = {
        let gate = gate.clone();
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            while let Ok(e) = rx.recv_timeout(std::time::Duration::from_secs(40)) {
                if e.verdict == NetVerdict::Waiting {
                    gate.answer(&e.host, e.host == "registry.npmjs.org", true);
                }
                seen.push(e);
            }
            seen
        })
    };
    std::thread::sleep(std::time::Duration::from_secs(2));

    let fetch = |url: &str| {
        let script = format!(
            "import urllib.request\ntry:\n  print(urllib.request.urlopen('{url}', timeout=20).status)\nexcept Exception as e:\n  print('ERR', e)"
        );
        rt.exec(session.container_id(), &["python3", "-c", &script], None).unwrap().stdout_lossy().trim().to_owned()
    };
    let npm = fetch("https://registry.npmjs.org/-/ping");
    let other = fetch("https://example.com/");
    let mac = fetch("http://host.kiri.internal/");
    drop(session);
    let seen = answering.join().unwrap();

    assert_eq!(npm, "200", "allowed address goes through");
    assert!(other.starts_with("ERR") && other.contains("403"), "blocked address: {other}");
    assert!(mac.starts_with("ERR"), "the Mac stays unreachable: {mac}");
    assert!(seen.iter().any(|e| e.host == "registry.npmjs.org" && e.verdict == NetVerdict::Allowed));
    assert!(seen.iter().any(|e| e.host == "example.com" && e.verdict == NetVerdict::Blocked));
    assert!(seen.iter().any(|e| e.host == "host.kiri.internal" && e.verdict == NetVerdict::Blocked));
}

/// What Makelar's diffs, Review and rewind read and write in Isolation Mode:
/// the container's workspace only.
#[test]
#[ignore = "requires live Kiri or Docker runtime (set KORUPSI_TEST_CONTAINER=1)"]
fn container_target_reads_and_writes_only_the_workspace_on_live_runtime() {
    use korupsi_isolation::{ContainerTarget, IsoSession};
    use std::sync::Arc;

    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        eprintln!("KORUPSI_TEST_CONTAINER not set; skipping");
        return;
    }
    let rt = Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    rt.ensure_image("alpine:3.21").expect("pull alpine");
    let cfg = IsolationConfig { image: ImagePreset::Custom("alpine:3.21".into()), network: NetworkProfile::Offline, ..IsolationConfig::default() };
    let (session, _) = IsoSession::launch(rt.clone(), cfg, None).expect("launch");
    let target = ContainerTarget {
        runtime: rt.clone(),
        id: session.container_id().clone(),
        workdir: "/workspace".into(),
        host_root: Some("/Users/me/fake-interview".into()),
    };

    target.write_text("/workspace/src/x.js", "console.log(1)\n").unwrap();
    assert_eq!(target.read_text("/workspace/src/x.js").as_deref(), Some("console.log(1)\n"));
    // This Mac's name for the same file reaches the container's.
    assert_eq!(target.read_text("/Users/me/fake-interview/src/x.js").as_deref(), Some("console.log(1)\n"));
    assert!(target.exists("src/x.js"));
    target.remove("/workspace/src/x.js").unwrap();
    assert!(!target.exists("/workspace/src/x.js"));
    // Nothing outside the workspace, read or written.
    assert!(target.read_text("/etc/passwd").is_none());
    assert!(target.write_text("/tmp/evil", "x").is_err());
    assert!(target.read_text("/workspace/../etc/passwd").is_none());
    drop(session);
}

/// An npm ACP engine (Gemini CLI) put into the engines volume and started
/// inside an isolated container as Makelar starts it.
#[test]
#[ignore = "requires live Kiri or Docker runtime and network for npm (set KORUPSI_TEST_CONTAINER=1)"]
fn npm_engine_runs_inside_the_container_on_live_runtime() {
    use korupsi_isolation::{engine_in_container, ensure_npm_engine, launch_in_container, npm_engine, ContainerTarget, IsoSession};
    use std::sync::Arc;

    if std::env::var_os("KORUPSI_TEST_CONTAINER").is_none() {
        eprintln!("KORUPSI_TEST_CONTAINER not set; skipping");
        return;
    }
    let rt = Arc::new(DockerCompatRuntime::detect().expect("detect runtime"));
    let engine = npm_engine("gemini").unwrap();
    ensure_npm_engine(rt.as_ref(), engine).expect("put Gemini CLI into the volume");

    rt.ensure_image("python:3.12-alpine").expect("pull python");
    let cfg = IsolationConfig { image: ImagePreset::Custom("python:3.12-alpine".into()), network: NetworkProfile::Offline, ..IsolationConfig::default() };
    let (session, _) = IsoSession::launch(rt.clone(), cfg, None).expect("launch");
    let target = ContainerTarget { runtime: rt.clone(), id: session.container_id().clone(), workdir: "/workspace".into(), host_root: None };
    let program = engine_in_container(engine.binary);
    assert!(target.has(&program), "{program} in the container");

    let mut cmd = std::process::Command::new("/Users/me/.npm-global/bin/gemini");
    cmd.arg("--version").env_clear();
    let out = launch_in_container(&cmd, &program, &target).unwrap().output().unwrap();
    let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert!(out.status.success() && version.chars().next().is_some_and(|c| c.is_ascii_digit()), "gemini --version: {version} / {}", String::from_utf8_lossy(&out.stderr));
    eprintln!("Gemini CLI {version} inside the container");
    drop(session);
}
