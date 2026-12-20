use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cache_file::{load_cache, save_cache};
use crate::discovery::{discover_dir_targets, resolve_targets};
use crate::hash::{hash_file, murmur2_curseforge, Murmur2CurseForge};
use crate::jar::extract_jar_meta;
use crate::model::{
    Config, LoaderHint, LocalCacheEntry, ModKind, RawInventoryRequest, RawJarMeta, RawModFile,
    ServerTarget, SideHint,
};
use crate::scan::{format_utc_rfc3339, scan_server};
use crate::update::{
    compare_versions, downloading_line, expected_sha256, install_binary, paint, run_update_with,
    UpdateOutcome,
};
use crate::upload::{get_bytes, post_with_chunk_loop, proxy_url_for, HttpClient};
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};
use tempfile::tempdir;
use url::Url;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

struct TestResponse {
    status: u16,
    location: Option<String>,
    body: String,
}

impl TestResponse {
    fn with_status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            location: None,
            body: body.into(),
        }
    }

    fn redirect(status: u16, location: impl Into<String>) -> Self {
        Self {
            status,
            location: Some(location.into()),
            body: "redirecting".to_string(),
        }
    }
}

impl From<String> for TestResponse {
    fn from(body: String) -> Self {
        Self::with_status(200, body)
    }
}

impl From<&str> for TestResponse {
    fn from(body: &str) -> Self {
        Self::with_status(200, body)
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

fn read_http_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).expect("read request headers");
        if n == 0 {
            panic!("connection closed before request headers");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).expect("read request body");
        if n == 0 {
            panic!("connection closed before request body");
        }
        body.extend_from_slice(&chunk[..n]);
    }
    (headers, body)
}

struct HttpTestServer {
    url: String,
    calls: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HttpTestServer {
    fn start<F, R>(handler: F) -> Self
    where
        F: Fn(usize, &str, &[u8]) -> R + Send + 'static,
        R: Into<TestResponse>,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let calls_clone = Arc::clone(&calls);
        let shutdown_clone = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            while !shutdown_clone.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let (headers, body) = read_http_request(&mut stream);
                        let n = calls_clone.fetch_add(1, Ordering::SeqCst) + 1;
                        let response = handler(n, &headers, &body).into();
                        let location_hdr = response
                            .location
                            .as_deref()
                            .map(|l| format!("Location: {l}\r\n"))
                            .unwrap_or_default();
                        let payload = format!(
                            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                            response.status,
                            reason_phrase(response.status),
                            location_hdr,
                            response.body.len(),
                            response.body
                        );
                        stream.write_all(payload.as_bytes()).unwrap();
                        stream.flush().unwrap();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            }
        });
        Self {
            url: format!("http://{addr}"),
            calls,
            shutdown,
            handle: Some(handle),
        }
    }

    fn stop(mut self) -> usize {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.join().expect("http test server thread panicked");
        }
        self.calls.load(Ordering::SeqCst)
    }
}

impl Drop for HttpTestServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

fn empty_inventory_request(server_id: &str) -> RawInventoryRequest {
    RawInventoryRequest {
        server_id: server_id.to_string(),
        inventory_hash: String::new(),
        scanned_at: String::new(),
        mods: Vec::new(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha512_hex(data: &[u8]) -> String {
    let mut hasher = Sha512::new();
    hasher.update(data);
    hex(&hasher.finalize()[..])
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex(&hasher.finalize()[..])
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = File::create(path).unwrap();
    let mut writer = ZipWriter::new(file);
    for (name, data) in entries {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

fn assert_rfc3339_utc_seconds(value: &str) {
    let bytes = value.as_bytes();
    assert_eq!(bytes.len(), 20, "scannedAt should be RFC3339 UTC seconds: {value}");
    assert_eq!(bytes[4], b'-');
    assert_eq!(bytes[7], b'-');
    assert_eq!(bytes[10], b'T');
    assert_eq!(bytes[13], b':');
    assert_eq!(bytes[16], b':');
    assert_eq!(bytes[19], b'Z');
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 7 | 10 | 13 | 16 | 19) {
            continue;
        }
        assert!(b.is_ascii_digit(), "unexpected byte {b:?} at {i} in {value}");
    }
}

fn targets_by_id(targets: &[ServerTarget]) -> BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> {
    targets
        .iter()
        .map(|t| (t.server_id.clone(), (t.mods_dir.clone(), t.plugins_dir.clone())))
        .collect()
}

fn scan_helper(
    target: &ServerTarget,
    cache: &mut BTreeMap<PathBuf, LocalCacheEntry>,
) -> Result<RawInventoryRequest, String> {
    let mut seen = HashSet::new();
    let mut dirty = false;
    scan_server(target, cache, &mut seen, &mut dirty)
}

#[test]
fn resolve_targets_scan_dirs() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("MinecraftServer");
    let single = tmp.path().join("single");
    let server1_mods = root.join("server-1").join("mods");
    let server2_plugins = root.join("server-2").join("plugins");
    let server3_mods = root.join("server-3").join("mods");
    let server3_plugins = root.join("server-3").join("plugins");
    let vanilla_world = root.join("vanilla").join("world");
    let single_mods = single.join("mods");

    for dir in [
        &server1_mods,
        &server2_plugins,
        &server3_mods,
        &server3_plugins,
        &vanilla_world,
        &single_mods,
    ] {
        fs::create_dir_all(dir).unwrap();
    }

    let cfg = Config {
        scan_dirs: vec![root.clone(), single.clone()],
        servers: vec![ServerTarget {
            server_id: "custom-1".to_string(),
            mods_dir: Some(server1_mods.clone()),
            plugins_dir: None,
        }],
        ..Default::default()
    };

    let (targets, errs) = resolve_targets(&cfg);
    assert!(errs.is_empty(), "unexpected errors: {errs:?}");

    let got = targets_by_id(&targets);
    let want = BTreeMap::from([
        ("custom-1".to_string(), (Some(server1_mods), None)),
        ("server-2".to_string(), (None, Some(server2_plugins))),
        (
            "server-3".to_string(),
            (Some(server3_mods), Some(server3_plugins)),
        ),
        ("single".to_string(), (Some(single_mods), None)),
    ]);
    assert_eq!(got, want);
}

#[test]
fn scan_server_hybrid_single_inventory() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().join("HybridServer");
    let mods_dir = folder.join("mods");
    let plugins_dir = folder.join("plugins");
    fs::create_dir_all(&mods_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();
    let mod_bytes = b"mod-bytes";
    let plugin_bytes = b"plugin-bytes";
    fs::write(mods_dir.join("forge-mod.jar"), mod_bytes).unwrap();
    fs::write(plugins_dir.join("EssentialsX.jar"), plugin_bytes).unwrap();

    let target = discover_dir_targets("HybridServer", &folder).expect("hybrid target");
    assert_eq!(target.server_id, "HybridServer");
    assert_eq!(target.mods_dir.as_ref(), Some(&mods_dir));
    assert_eq!(target.plugins_dir.as_ref(), Some(&plugins_dir));

    let mut cache = BTreeMap::new();
    let inv = scan_helper(&target, &mut cache).unwrap();
    assert_eq!(inv.server_id, "HybridServer");
    assert_eq!(inv.mods.len(), 2);
    assert_eq!(inv.mods[0].kind, ModKind::Mod);
    assert_eq!(inv.mods[0].filename, "forge-mod.jar");
    assert_eq!(inv.mods[1].kind, ModKind::Plugin);
    assert_eq!(inv.mods[1].filename, "EssentialsX.jar");

    let mod_sha = sha512_hex(mod_bytes);
    let plugin_sha = sha512_hex(plugin_bytes);
    let expected_hash = sha256_hex(
        format!("mod:forge-mod.jar:{mod_sha}\nplugin:EssentialsX.jar:{plugin_sha}\n").as_bytes(),
    );
    assert_eq!(inv.inventory_hash, expected_hash);
    assert_rfc3339_utc_seconds(&inv.scanned_at);

    let payload = serde_json::to_string(&inv).unwrap();
    assert!(payload.contains("\"kind\":\"plugin\""));
    assert!(payload.contains("\"kind\":\"mod\""));
    assert!(!payload.contains("jarMeta"));

    let cached_inv = scan_helper(&target, &mut cache).unwrap();
    assert_eq!(cached_inv.inventory_hash, inv.inventory_hash);
    assert_eq!(cache.len(), 2);
}

#[test]
fn resolve_targets_explicit_merges_discovered_hybrid_dirs() {
    for explicit_mods in [true, false] {
        let tmp = tempdir().unwrap();
        let hybrid = tmp.path().join("Hybrid");
        let mods_dir = hybrid.join("mods");
        let plugins_dir = hybrid.join("plugins");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(&plugins_dir).unwrap();

        let explicit = ServerTarget {
            server_id: "Hybrid".to_string(),
            mods_dir: explicit_mods.then(|| mods_dir.clone()),
            plugins_dir: (!explicit_mods).then(|| plugins_dir.clone()),
        };

        let cfg = Config {
            scan_dirs: vec![tmp.path().to_path_buf()],
            servers: vec![explicit],
            ..Default::default()
        };
        let (targets, errs) = resolve_targets(&cfg);
        assert!(errs.is_empty(), "explicit mods={explicit_mods}: {errs:?}");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].mods_dir.as_ref(), Some(&mods_dir));
        assert_eq!(targets[0].plugins_dir.as_ref(), Some(&plugins_dir));
    }
}

#[test]
fn resolve_targets_explicit_different_id_claims_discovered_dir() {
    let tmp = tempdir().unwrap();
    let hybrid = tmp.path().join("Hybrid");
    let mods_dir = hybrid.join("mods");
    let plugins_dir = hybrid.join("plugins");
    fs::create_dir_all(&mods_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();

    let cfg = Config {
        scan_dirs: vec![tmp.path().to_path_buf()],
        servers: vec![ServerTarget {
            server_id: "custom-hybrid".to_string(),
            mods_dir: Some(mods_dir.clone()),
            plugins_dir: None,
        }],
        ..Default::default()
    };
    let (targets, errs) = resolve_targets(&cfg);
    assert!(errs.is_empty(), "unexpected errors: {errs:?}");
    let got = targets_by_id(&targets);
    assert_eq!(got.get("custom-hybrid"), Some(&(Some(mods_dir), None)));
    assert_eq!(got.get("Hybrid"), Some(&(None, Some(plugins_dir))));
}

#[test]
fn resolve_targets_explicit_occupied_slot_still_duplicates() {
    let tmp = tempdir().unwrap();
    let hybrid = tmp.path().join("Hybrid");
    let mods_dir = hybrid.join("mods");
    let plugins_dir = hybrid.join("plugins");
    let other_plugins = tmp.path().join("other").join("plugins");
    fs::create_dir_all(&mods_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();

    let cfg = Config {
        scan_dirs: vec![tmp.path().to_path_buf()],
        servers: vec![ServerTarget {
            server_id: "Hybrid".to_string(),
            mods_dir: Some(mods_dir.clone()),
            plugins_dir: Some(other_plugins.clone()),
        }],
        ..Default::default()
    };
    let (targets, errs) = resolve_targets(&cfg);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].mods_dir.as_ref(), Some(&mods_dir));
    assert_eq!(targets[0].plugins_dir.as_ref(), Some(&other_plugins));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].contains("duplicate serverId") && errs[0].contains("Hybrid"));
}

#[test]
fn resolve_targets_explicit_duplicate_server_ids() {
    let tmp = tempdir().unwrap();
    let mods_dir = tmp.path().join("one").join("mods");
    let plugins_dir = tmp.path().join("two").join("plugins");
    fs::create_dir_all(&mods_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();

    let cfg = Config {
        servers: vec![
            ServerTarget {
                server_id: "Dup".to_string(),
                mods_dir: Some(mods_dir.clone()),
                plugins_dir: None,
            },
            ServerTarget {
                server_id: "Dup".to_string(),
                mods_dir: None,
                plugins_dir: Some(plugins_dir),
            },
        ],
        ..Default::default()
    };
    let (targets, errs) = resolve_targets(&cfg);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].mods_dir.as_ref(), Some(&mods_dir));
    assert!(targets[0].plugins_dir.is_none());
    assert_eq!(errs.len(), 1);
    assert!(errs[0].contains("duplicate serverId") && errs[0].contains("Dup"));
}

#[test]
fn resolve_targets_errors() {
    let tmp = tempdir().unwrap();
    let root_a = tmp.path().join("root-a");
    let root_b = tmp.path().join("root-b");
    let missing = tmp.path().join("does-not-exist");
    fs::create_dir_all(root_a.join("dup-srv").join("mods")).unwrap();
    fs::create_dir_all(root_b.join("dup-srv").join("mods")).unwrap();

    let cfg = Config {
        scan_dirs: vec![missing, root_a, root_b],
        ..Default::default()
    };
    let (targets, errs) = resolve_targets(&cfg);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].server_id, "dup-srv");
    assert_eq!(errs.len(), 2);
    assert!(errs[0].contains("scan dir"));
    assert!(errs[1].contains("duplicate serverId"));
}

#[test]
fn post_with_chunk_loop_unlimited_progress() {
    let server = HttpTestServer::start(|n, headers, body| {
        let lower_headers = headers.to_ascii_lowercase();
        assert!(lower_headers.contains("authorization: bearer tok"));
        assert!(lower_headers.contains("content-type: application/json"));
        let parsed: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(parsed.get("serverId").and_then(Value::as_str), Some("srv-1"));
        if n <= 12 {
            format!(r#"{{"status":"partial","remaining":{}}}"#, 650 - (n as i64) * 50)
        } else {
            r#"{"status":"ok"}"#.to_string()
        }
    });

    let mut client = HttpClient::new();
    let req_body = empty_inventory_request("srv-1");
    let result = post_with_chunk_loop(
        &mut client,
        &server.url,
        "tok",
        &req_body,
        0,
        Duration::from_millis(0),
    );
    let calls = server.stop();
    result.expect("unexpected error");
    assert_eq!(calls, 13);
}

#[test]
fn post_with_chunk_loop_stalled_and_invalid() {
    let mut client = HttpClient::new();

    {
        let server =
            HttpTestServer::start(|_, _, _| r#"{"status":"partial","remaining":100}"#.to_string());
        let err = post_with_chunk_loop(
            &mut client,
            &server.url,
            "tok",
            &empty_inventory_request("srv-stall"),
            0,
            Duration::from_millis(0),
        )
        .unwrap_err();
        assert_eq!(server.stop(), 2);
        assert!(err.contains("stalled"));
    }

    {
        let server =
            HttpTestServer::start(|_, _, _| r#"{"status":"partial","remaining":0}"#.to_string());
        let err = post_with_chunk_loop(
            &mut client,
            &server.url,
            "tok",
            &empty_inventory_request("srv-zero"),
            0,
            Duration::from_millis(0),
        )
        .unwrap_err();
        assert_eq!(server.stop(), 1);
        assert!(err.contains("non-positive"));
    }

    {
        let server = HttpTestServer::start(|n, _, _| {
            format!(r#"{{"status":"partial","remaining":{}}}"#, 300 - (n as i64) * 50)
        });
        let err = post_with_chunk_loop(
            &mut client,
            &server.url,
            "tok",
            &empty_inventory_request("srv-cap"),
            2,
            Duration::from_millis(0),
        )
        .unwrap_err();
        assert_eq!(server.stop(), 2);
        assert!(err.contains("exceeded max partial sync iterations (2)"));
    }
}

#[test]
fn post_with_chunk_loop_http_error_includes_status_and_body() {
    let mut client = HttpClient::new();

    for status in [400u16, 500] {
        let body = format!(r#"{{"error":"sync rejected {status}"}}"#);
        let handler_body = body.clone();
        let server = HttpTestServer::start(move |_, _, _| {
            TestResponse::with_status(status, handler_body.clone())
        });
        let err = post_with_chunk_loop(
            &mut client,
            &server.url,
            "tok",
            &empty_inventory_request("srv-error"),
            0,
            Duration::from_millis(0),
        )
        .unwrap_err();
        assert_eq!(server.stop(), 1);
        assert!(err.contains(&status.to_string()));
        assert!(err.contains(&body));
    }
}

#[test]
fn post_with_chunk_loop_follows_307_and_308_preserving_post_body_and_auth() {
    let mut client = HttpClient::new();

    for status in [307u16, 308] {
        let server = HttpTestServer::start(move |n, headers, body| {
            let lower = headers.to_ascii_lowercase();
            assert!(lower.starts_with("post "), "expected POST, got: {headers}");
            assert!(lower.contains("authorization: bearer secret-tok"));
            let parsed: Value = serde_json::from_slice(body).unwrap();
            assert_eq!(parsed.get("serverId").and_then(Value::as_str), Some("srv-redir"));
            if n == 1 {
                TestResponse::redirect(status, "/final")
            } else {
                TestResponse::with_status(200, r#"{"status":"ok"}"#)
            }
        });
        post_with_chunk_loop(
            &mut client,
            &server.url,
            "secret-tok",
            &empty_inventory_request("srv-redir"),
            0,
            Duration::from_millis(0),
        )
        .expect("redirect should succeed");
        assert_eq!(server.stop(), 2);
    }

    // Cross-origin redirect must strip Authorization header.
    let dest = HttpTestServer::start(|_, headers, body| {
        let lower = headers.to_ascii_lowercase();
        assert!(lower.starts_with("post "));
        assert!(
            !lower.contains("authorization:"),
            "auth header must be stripped on cross-origin redirect: {headers}"
        );
        let parsed: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(parsed.get("serverId").and_then(Value::as_str), Some("srv-xorigin"));
        TestResponse::with_status(200, r#"{"status":"ok"}"#)
    });
    let dest_url = dest.url.clone();
    let origin = HttpTestServer::start(move |_, _, _| TestResponse::redirect(307, dest_url.clone()));
    post_with_chunk_loop(
        &mut client,
        &origin.url,
        "secret-tok",
        &empty_inventory_request("srv-xorigin"),
        0,
        Duration::from_millis(0),
    )
    .expect("cross-origin redirect should succeed");
    assert_eq!(origin.stop(), 1);
    assert_eq!(dest.stop(), 1);
}

#[test]
fn proxy_url_for_respects_scheme_loopback_and_no_proxy() {
    let make_env = |vars: &'static [(&'static str, &'static str)]| {
        move |k: &str| {
            vars.iter()
                .find(|(key, _)| *key == k)
                .map(|(_, val)| (*val).to_string())
        }
    };

    let env = make_env(&[
        ("HTTP_PROXY", "http://http-proxy:8080"),
        ("HTTPS_PROXY", "http://https-proxy:8443"),
        ("NO_PROXY", "exact.test,port.test:8080,.suffix.test,10.0.0.0/8"),
    ]);

    assert_eq!(
        proxy_url_for(&Url::parse("http://example.com").unwrap(), env).as_deref(),
        Some("http://http-proxy:8080")
    );
    assert_eq!(
        proxy_url_for(&Url::parse("https://example.com").unwrap(), env).as_deref(),
        Some("http://https-proxy:8443")
    );
    assert_eq!(
        proxy_url_for(&Url::parse("http://localhost:8080").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("http://127.0.0.1:9000").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("http://[::1]:9000").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("https://exact.test/api").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("https://sub.exact.test/api").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("http://port.test:8080/api").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("http://port.test:9090/api").unwrap(), env).as_deref(),
        Some("http://http-proxy:8080")
    );
    assert_eq!(
        proxy_url_for(&Url::parse("https://a.suffix.test/api").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("https://suffix.test/api").unwrap(), env),
        None
    );
    assert_eq!(
        proxy_url_for(&Url::parse("http://10.2.3.4/api").unwrap(), env),
        None
    );

    let https_only = make_env(&[("HTTPS_PROXY", "http://https-proxy:8443")]);
    assert_eq!(
        proxy_url_for(&Url::parse("http://example.com").unwrap(), https_only),
        None
    );

    let wildcard = make_env(&[
        ("HTTPS_PROXY", "http://https-proxy:8443"),
        ("NO_PROXY", "*"),
    ]);
    assert_eq!(
        proxy_url_for(&Url::parse("https://example.com").unwrap(), wildcard),
        None
    );
}

#[test]
fn murmur2_curseforge_known_vectors_and_streaming() {
    assert_eq!(murmur2_curseforge(b""), 0x5bd15e36);
    assert_eq!(murmur2_curseforge(b"a"), 0x2550b18c);
    assert_eq!(murmur2_curseforge(b"hello"), 0xa631918e);
    assert_eq!(murmur2_curseforge(b"test"), 0x9ef9d837);
    assert_eq!(murmur2_curseforge(b"hello world"), 0xa85cbded);
    assert_eq!(murmur2_curseforge(b"helloworld"), 0xa85cbded);
    assert_eq!(murmur2_curseforge(b"he\tllo\r\n wor ld"), 0xa85cbded);
    assert_eq!(murmur2_curseforge(&[9, 10, 13, 32]), murmur2_curseforge(b""));

    let input = b"abc def\tghi\rjkl\nmno pqr stu vwxyz0123456789";
    let expected = murmur2_curseforge(input);
    let norm_len = input
        .iter()
        .filter(|&&b| !matches!(b, 9 | 10 | 13 | 32))
        .count() as u32;
    for chunk_size in [1usize, 2, 3, 4, 5, 7] {
        let mut streaming = Murmur2CurseForge::new(norm_len);
        for chunk in input.chunks(chunk_size) {
            streaming.update(chunk);
        }
        assert_eq!(streaming.finish(), expected, "chunk_size={chunk_size}");
    }
}

#[test]
fn hash_file_streaming_large_file_matches_in_memory() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("big.jar");
    let mut data = Vec::with_capacity(150 * 1024);
    for i in 0..(150 * 1024) {
        let b = match i % 29 {
            0 => b' ',
            5 => b'\n',
            11 => b'\r',
            17 => b'\t',
            _ => (i as u8).wrapping_mul(31).wrapping_add(7),
        };
        data.push(b);
    }
    fs::write(&path, &data).unwrap();

    let mut file = File::open(&path).unwrap();
    let mut buf = vec![0u8; 64 * 1024];
    let (sha, mm2) = hash_file(&mut file, &mut buf).unwrap();
    assert_eq!(sha, sha512_hex(&data));
    assert_eq!(mm2, murmur2_curseforge(&data));
}

#[test]
fn format_utc_rfc3339_known_dates() {
    assert_eq!(format_utc_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
    let leap = UNIX_EPOCH + Duration::from_secs(1_709_251_199);
    assert_eq!(format_utc_rfc3339(leap), "2024-02-29T23:59:59Z");
    let regular = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    assert_eq!(format_utc_rfc3339(regular), "2026-01-01T00:00:00Z");
}

#[test]
fn extract_jar_meta_fabric_and_whitespace_trim() {
    let tmp = tempdir().unwrap();

    let client_jar = tmp.path().join("fabric-client.jar");
    write_zip(
        &client_jar,
        &[(
            "fabric.mod.json",
            br#"{"id":"fabric-id","name":"  Fabric Name  ","version":" 1.2.3 ","description":"  Fabric Desc  ","environment":"client"}"#,
        )],
    );
    let meta = extract_jar_meta(&client_jar).expect("fabric client metadata");
    assert_eq!(meta.loader_hint, LoaderHint::Fabric);
    assert_eq!(meta.mod_id, "fabric-id");
    assert_eq!(meta.display_name.as_deref(), Some("Fabric Name"));
    assert_eq!(meta.version.as_deref(), Some("1.2.3"));
    assert_eq!(meta.description.as_deref(), Some("Fabric Desc"));
    assert_eq!(meta.side_hint, SideHint::ClientOnly);

    let server_jar = tmp.path().join("fabric-server.jar");
    write_zip(
        &server_jar,
        &[(
            "fabric.mod.json",
            br#"{"id":"fabric-server-id","name":"   ","version":null,"description":"\t","environment":"server"}"#,
        )],
    );
    let meta = extract_jar_meta(&server_jar).expect("fabric server metadata");
    assert_eq!(meta.loader_hint, LoaderHint::Fabric);
    assert!(meta.display_name.is_none());
    assert!(meta.version.is_none());
    assert!(meta.description.is_none());
    assert_eq!(meta.side_hint, SideHint::ServerOnly);
}

#[test]
fn extract_jar_meta_forge_neoforge_quilt_paper_and_invalid() {
    let tmp = tempdir().unwrap();

    let forge_jar = tmp.path().join("forge.jar");
    write_zip(
        &forge_jar,
        &[
            (
                "META-INF/mods.toml",
                br#"clientSideOnly = true
[[mods]]
modId = "forge-example"
displayName = "  Forge Example  "
version = "${file.jarVersion}"
description = "  Forge Desc  "
"#,
            ),
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nImplementation-Version:  4.5.6  \r\n",
            ),
        ],
    );
    let meta = extract_jar_meta(&forge_jar).expect("forge");
    assert_eq!(meta.loader_hint, LoaderHint::Forge);
    assert_eq!(meta.version.as_deref(), Some("4.5.6"));
    assert_eq!(meta.side_hint, SideHint::ClientOptional);

    let neo_jar = tmp.path().join("neo.jar");
    write_zip(
        &neo_jar,
        &[
            (
                "META-INF/neoforge.mods.toml",
                br#"[[mods]]
modId = "neo-1"
version = "1.0.0"
displayTest = "IGNORE_SERVER_VERSION"
"#,
            ),
            (
                "META-INF/mods.toml",
                br#"[[mods]]
modId = "wrong"
"#,
            ),
        ],
    );
    let meta = extract_jar_meta(&neo_jar).expect("neoforge");
    assert_eq!(meta.loader_hint, LoaderHint::NeoForge);
    assert_eq!(meta.mod_id, "neo-1");
    assert_eq!(meta.side_hint, SideHint::ClientOptional);

    let quilt_jar = tmp.path().join("quilt.jar");
    write_zip(
        &quilt_jar,
        &[(
            "quilt.mod.json",
            br#"{"quilt_loader":{"id":"quilt-id","version":" 2.3.4 ","metadata":{"name":" Quilt ","description":" Desc "}}}"#,
        )],
    );
    let meta = extract_jar_meta(&quilt_jar).expect("quilt");
    assert_eq!(meta.loader_hint, LoaderHint::Quilt);
    assert_eq!(meta.mod_id, "quilt-id");
    assert_eq!(meta.display_name.as_deref(), Some("Quilt"));

    let paper_jar = tmp.path().join("paper.jar");
    write_zip(
        &paper_jar,
        &[
            (
                "paper-plugin.yml",
                b"name: \"PaperPlugin\"\nversion: '1.2.3'\ndescription: \"  Paper Desc  \"\n",
            ),
            ("plugin.yml", b"name: Wrong\n"),
        ],
    );
    let meta = extract_jar_meta(&paper_jar).expect("paper");
    assert_eq!(meta.loader_hint, LoaderHint::Paper);
    assert_eq!(meta.mod_id, "paperplugin");
    assert_eq!(meta.side_hint, SideHint::ServerOnly);

    let plain = tmp.path().join("plain.jar");
    fs::write(&plain, b"not a zip").unwrap();
    assert!(extract_jar_meta(&plain).is_none());
    assert!(extract_jar_meta(&tmp.path().join("missing.jar")).is_none());
}

#[test]
fn scan_server_cache_key_lexical_clean_and_invalidation() {
    let tmp = tempdir().unwrap();
    let real_mods = tmp.path().join("mods");
    fs::create_dir_all(&real_mods).unwrap();
    let jar_path = real_mods.join("cached.jar");
    let data = b"cache-bytes";
    fs::write(&jar_path, data).unwrap();

    // Pass uncleaned dir path containing "." segment.
    let uncleaned_mods = tmp.path().join(".").join("mods");
    let target = ServerTarget {
        server_id: "Cache".to_string(),
        mods_dir: Some(uncleaned_mods),
        plugins_dir: None,
    };

    let metadata = fs::metadata(&jar_path).unwrap();
    let size = metadata.len() as i64;
    let mtime_unix = metadata
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64;

    let mut cache = BTreeMap::new();
    cache.insert(
        jar_path.clone(),
        LocalCacheEntry {
            size_bytes: size,
            mtime_unix,
            sha512: "cached-sha".to_string(),
            murmur2: 12345,
            jar_meta: Some(RawJarMeta {
                loader_hint: LoaderHint::Fabric,
                mod_id: "cached-mod".to_string(),
                display_name: None,
                version: None,
                description: None,
                side_hint: SideHint::Unknown,
            }),
        },
    );

    let mut seen = HashSet::new();
    let mut dirty = false;
    let inv = scan_server(&target, &mut cache, &mut seen, &mut dirty).unwrap();
    assert!(!dirty, "exact cache hit should keep cache clean");
    assert!(seen.contains(&jar_path), "cache key must be lexically cleaned");
    assert_eq!(inv.mods[0].sha512, "cached-sha");

    // Size mismatch invalidates and marks dirty.
    cache.insert(
        jar_path.clone(),
        LocalCacheEntry {
            size_bytes: size - 1,
            mtime_unix,
            sha512: "stale".to_string(),
            murmur2: 0,
            jar_meta: None,
        },
    );
    let inv = scan_server(&target, &mut cache, &mut seen, &mut dirty).unwrap();
    assert!(dirty, "cache miss must mark cache dirty");
    assert_eq!(inv.mods[0].sha512, sha512_hex(data));
}

#[test]
fn cache_load_skips_invalid_entry_and_save_is_atomic() {
    let tmp = tempdir().unwrap();
    let cache_path = tmp.path().join("cache.json");
    let raw = r#"{
        "/good.jar": {
            "sizeBytes": 10,
            "mtimeUnix": 20,
            "sha512": "abc",
            "murmur2": 7,
            "jarMeta": {
                "loaderHint": "fabric",
                "modId": "good",
                "sideHint": "unknown"
            }
        },
        "/legacy-bad.jar": {
            "sizeBytes": 10,
            "mtimeUnix": 20,
            "sha512": "def",
            "murmur2": 9,
            "jarMeta": {
                "loaderHint": "custom_unknown_loader",
                "modId": "bad",
                "sideHint": "unknown"
            }
        }
    }"#;
    fs::write(&cache_path, raw).unwrap();

    let (cache, dropped) = load_cache(&cache_path);
    assert!(dropped, "invalid entry should set dropped/dirty flag");
    assert_eq!(cache.len(), 1);
    assert!(cache.contains_key(Path::new("/good.jar")));

    save_cache(&cache_path, &cache);
    let dir_entries: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(dir_entries, vec!["cache.json"], "no temp file should remain");

    let (reloaded, dropped_after) = load_cache(&cache_path);
    assert!(!dropped_after);
    assert_eq!(reloaded, cache);
}

#[test]
fn compare_versions_orders_tags() {
    use std::cmp::Ordering;
    assert_eq!(compare_versions("v1.0.0", "1.0.0"), Ordering::Equal);
    assert_eq!(compare_versions("1.10.0", "1.9.0"), Ordering::Greater);
    assert_eq!(compare_versions("v1.0.1", "1.0.0"), Ordering::Greater);
    assert_eq!(compare_versions("v1.0.0", "1.0.1"), Ordering::Less);
    assert_eq!(compare_versions("1.0.0", "1.0.0-beta.1"), Ordering::Greater);
    assert_eq!(compare_versions("1.0.0-beta.2", "1.0.0-beta.1"), Ordering::Greater);
}

#[test]
fn expected_sha256_parses_checksum_lines() {
    let hash = "A".repeat(64);
    let checksums = format!("ignored line\n{hash} *mc-mod-metadata-exporter.exe\r\n");
    assert_eq!(
        expected_sha256(&checksums, "mc-mod-metadata-exporter.exe"),
        Some("a".repeat(64))
    );
    assert_eq!(expected_sha256(&checksums, "other.exe"), None);
    assert_eq!(expected_sha256("not-a-hash  mc-mod-metadata-exporter.exe", "mc-mod-metadata-exporter.exe"), None);
}

#[test]
fn update_output_formatting_and_colors() {
    assert_eq!(
        downloading_line(None),
        "Downloading mc-mod-metadata-exporter.exe…"
    );
    assert_eq!(
        downloading_line(Some(0)),
        "Downloading mc-mod-metadata-exporter.exe…"
    );
    assert_eq!(
        downloading_line(Some(1024 * 1024)),
        "Downloading mc-mod-metadata-exporter.exe (1.0MB)…"
    );
    assert_eq!(
        downloading_line(Some(3 * 1024 * 1024 / 2)),
        "Downloading mc-mod-metadata-exporter.exe (1.5MB)…"
    );
    assert_eq!(
        paint(true, "\x1b[1;33m", "New version available: 2.0.0"),
        "\x1b[1;33mNew version available: 2.0.0\x1b[0m"
    );
    assert_eq!(
        paint(true, "\x1b[1;32m", "✔ Updated to 2.0.0 at app.exe"),
        "\x1b[1;32m✔ Updated to 2.0.0 at app.exe\x1b[0m"
    );
    assert_eq!(paint(false, "\x1b[1;33m", "plain"), "plain");
}

#[test]
fn install_binary_replaces_target_without_leftovers() {
    let tmp = tempdir().unwrap();
    let target = tmp.path().join("app.exe");
    fs::write(&target, b"old").unwrap();
    install_binary(&target, b"new bytes").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new bytes");
    assert!(!tmp.path().join("app.exe.new").exists());
    assert!(!tmp.path().join("app.exe.old").exists());
}

#[test]
fn get_bytes_follows_redirects_and_preserves_headers() {
    let dest = HttpTestServer::start(|_, headers, _| {
        let lower = headers.to_ascii_lowercase();
        assert!(lower.starts_with("get "));
        assert!(lower.contains("x-test: 1"));
        "final-payload".to_string()
    });
    let dest_url = dest.url.clone();
    let origin =
        HttpTestServer::start(move |_, _, _| TestResponse::redirect(307, dest_url.clone()));
    let url = Url::parse(&format!("{}/latest", origin.url)).unwrap();
    let bytes = get_bytes(&mut HttpClient::new(), &url, &[("X-Test", "1")]).unwrap();
    assert_eq!(bytes, b"final-payload");
    assert_eq!(origin.stop(), 1);
    assert_eq!(dest.stop(), 1);
}

#[test]
fn run_update_with_downloads_verifies_and_installs() {
    let tmp = tempdir().unwrap();
    let target = tmp.path().join("mc-mod-metadata-exporter.exe");
    fs::write(&target, b"old-binary").unwrap();

    let payload = b"new-binary-payload";
    let checksum_body = format!("{}  mc-mod-metadata-exporter.exe\n", sha256_hex(payload));
    let payload_body = String::from_utf8(payload.to_vec()).unwrap();
    let asset_server = HttpTestServer::start(move |_, headers, _| {
        let lower = headers.to_ascii_lowercase();
        assert!(lower.starts_with("get "));
        assert!(lower.contains("user-agent: mc-mod-metadata-exporter/1.0.0"));
        if lower.starts_with("get /checksums.txt") {
            TestResponse::with_status(200, checksum_body.clone())
        } else {
            TestResponse::with_status(200, payload_body.clone())
        }
    });
    let asset_url = asset_server.url.clone();
    let api_server = HttpTestServer::start(move |_, headers, _| {
        let lower = headers.to_ascii_lowercase();
        assert!(lower.starts_with("get "));
        assert!(lower.contains("user-agent: mc-mod-metadata-exporter/1.0.0"));
        assert!(lower.contains("accept: application/vnd.github+json"));
        serde_json::json!({
            "tag_name": "v1.2.0",
            "assets": [
                {
                    "name": "checksums.txt",
                    "browser_download_url": format!("{asset_url}/checksums.txt")
                },
                {
                    "name": "mc-mod-metadata-exporter.exe",
                    "browser_download_url": format!("{asset_url}/mc-mod-metadata-exporter.exe")
                }
            ]
        })
        .to_string()
    });

    let outcome = run_update_with(&api_server.url, &target, "1.0.0").unwrap();
    assert_eq!(
        outcome,
        UpdateOutcome::Updated {
            from: "1.0.0".to_string(),
            to: "1.2.0".to_string()
        }
    );
    assert_eq!(fs::read(&target).unwrap(), payload.to_vec());
    assert_eq!(api_server.stop(), 1);
    assert_eq!(asset_server.stop(), 2);
    assert!(!tmp.path().join("mc-mod-metadata-exporter.exe.new").exists());
    assert!(!tmp.path().join("mc-mod-metadata-exporter.exe.old").exists());
}

#[test]
fn run_update_with_reports_up_to_date_without_downloads() {
    let tmp = tempdir().unwrap();
    let target = tmp.path().join("mc-mod-metadata-exporter.exe");
    fs::write(&target, b"old-binary").unwrap();
    let api_server = HttpTestServer::start(|_, _, _| {
        r#"{"tag_name":"v1.0.0","assets":[]}"#.to_string()
    });

    let outcome = run_update_with(&api_server.url, &target, "1.0.0").unwrap();
    assert_eq!(
        outcome,
        UpdateOutcome::UpToDate {
            current: "1.0.0".to_string()
        }
    );
    assert_eq!(fs::read(&target).unwrap(), b"old-binary");
    assert_eq!(api_server.stop(), 1);
}

#[test]
fn run_update_with_checksum_mismatch_keeps_existing_binary() {
    let tmp = tempdir().unwrap();
    let target = tmp.path().join("mc-mod-metadata-exporter.exe");
    fs::write(&target, b"old-binary").unwrap();
    let bad_checksums = format!("{}  mc-mod-metadata-exporter.exe\n", "0".repeat(64));
    let asset_server = HttpTestServer::start(move |_, headers, _| {
        let lower = headers.to_ascii_lowercase();
        if lower.starts_with("get /checksums.txt") {
            TestResponse::with_status(200, bad_checksums.clone())
        } else {
            TestResponse::with_status(200, "unexpected-binary".to_string())
        }
    });
    let asset_url = asset_server.url.clone();
    let api_server = HttpTestServer::start(move |_, _, _| {
        serde_json::json!({
            "tag_name": "v2.0.0",
            "assets": [
                {
                    "name": "checksums.txt",
                    "browser_download_url": format!("{asset_url}/checksums.txt")
                },
                {
                    "name": "mc-mod-metadata-exporter.exe",
                    "browser_download_url": format!("{asset_url}/mc-mod-metadata-exporter.exe")
                }
            ]
        })
        .to_string()
    });

    let err = run_update_with(&api_server.url, &target, "1.0.0").unwrap_err();
    assert!(err.contains("checksum mismatch"), "unexpected error: {err}");
    assert_eq!(fs::read(&target).unwrap(), b"old-binary");
    assert_eq!(api_server.stop(), 1);
    assert_eq!(asset_server.stop(), 2);
}

#[test]
fn wire_json_serialization() {
    let mod_without_meta = RawModFile {
        kind: ModKind::Plugin,
        filename: "plugin.jar".to_string(),
        size_bytes: 4,
        sha512: "sha".to_string(),
        murmur2: 7,
        jar_meta: None,
    };
    let req = RawInventoryRequest {
        server_id: "srv".to_string(),
        inventory_hash: "hash".to_string(),
        scanned_at: "2026-01-01T00:00:00Z".to_string(),
        mods: vec![mod_without_meta],
    };
    let json = serde_json::to_value(&req).unwrap();
    assert_eq!(json["serverId"], "srv");
    assert_eq!(json["mods"][0]["kind"], "plugin");
    assert!(json["mods"][0].get("jarMeta").is_none());

    let missing_loader = serde_json::from_str::<RawJarMeta>(r#"{"modId":"x"}"#);
    assert!(missing_loader.is_err(), "missing loaderHint must not default to fabric");
}
