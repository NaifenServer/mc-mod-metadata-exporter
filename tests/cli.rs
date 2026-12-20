use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::tempdir;

mod common;
use common::{HttpTestServer, TestResponse};

const BIN: &str = env!("CARGO_BIN_EXE_mc-mod-metadata-exporter");

fn run_cli(config_path: &Path, cwd: &Path) -> Output {
    Command::new(BIN)
        .arg("-config")
        .arg(config_path)
        .current_dir(cwd)
        .output()
        .expect("run exporter binary")
}

fn write_config(path: &Path, config: &Value) {
    fs::write(path, serde_json::to_vec_pretty(config).unwrap()).unwrap();
}

fn assert_failed(output: &Output, context: &str) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}: expected exit code 1, got {:?}; stderr: {}",
        context,
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stderr.is_empty(),
        "{}: expected diagnostic on stderr",
        context
    );
}

#[test]
fn cli_custom_config_path_scan_upload_and_cache_write() {
    let tmp = tempdir().unwrap();
    let run_dir = tmp.path().join("run");
    let config_dir = tmp.path().join("config");
    fs::create_dir_all(&run_dir).unwrap();
    fs::create_dir_all(&config_dir).unwrap();

    let mods_dir = tmp.path().join("server-one").join("mods");
    fs::create_dir_all(&mods_dir).unwrap();
    let jar_bytes = b"cli-sample-jar-bytes";
    fs::write(mods_dir.join("sample.jar"), jar_bytes).unwrap();

    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_capture = Arc::clone(&requests);
    let server = HttpTestServer::start(move |_, headers, body| {
        requests_capture
            .lock()
            .unwrap()
            .push((headers.to_string(), body.to_vec()));
        r#"{"status":"ok"}"#.to_string()
    });

    let cache_path = tmp.path().join("cache.json");
    let config_path = config_dir.join("custom-config.json");
    write_config(
        &config_path,
        &json!({
            "endpoint": server.url,
            "token": "config-token",
            "cachePath": cache_path,
            "servers": [{
                "serverId": "srv-1",
                "modsDir": mods_dir,
            }],
        }),
    );

    let output = run_cli(&config_path, &run_dir);
    let calls = server.stop();
    assert!(
        output.status.success(),
        "custom config run failed: status={:?}; stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(calls, 1, "expected one upload request");

    let captured = requests.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let (headers, body) = &captured[0];
    let lower_headers = headers.to_ascii_lowercase();
    assert!(
        lower_headers.contains("authorization: bearer config-token"),
        "unexpected authorization header: {}",
        headers
    );
    assert!(
        lower_headers.contains("content-type: application/json"),
        "unexpected content type header: {}",
        headers
    );
    let payload: Value = serde_json::from_slice(body).expect("request body should be JSON");
    assert_eq!(payload["serverId"].as_str(), Some("srv-1"));
    let mods = payload["mods"].as_array().expect("mods array");
    assert_eq!(mods.len(), 1);
    assert_eq!(mods[0]["filename"].as_str(), Some("sample.jar"));
    assert_eq!(mods[0]["sizeBytes"].as_i64(), Some(jar_bytes.len() as i64));
    let payload_sha = mods[0]["sha512"].as_str().expect("payload sha512");
    assert!(!payload_sha.is_empty());
    let payload_murmur2 = mods[0]["murmur2"].as_u64().expect("payload murmur2");

    let cache_raw = fs::read(&cache_path).expect("cache file should be written");
    let cache: Value = serde_json::from_slice(&cache_raw).expect("cache file should be JSON");
    let cache_entries = cache.as_object().expect("cache should be a JSON object");
    assert_eq!(
        cache_entries.len(),
        1,
        "expected one cache entry: {}",
        cache
    );
    let (key, entry) = cache_entries.iter().next().unwrap();
    assert!(
        key.ends_with("sample.jar"),
        "cache key should refer to the scanned jar, got {}",
        key
    );
    assert_eq!(entry["sizeBytes"].as_i64(), Some(jar_bytes.len() as i64));
    assert_eq!(entry["sha512"].as_str(), Some(payload_sha));
    assert_eq!(entry["murmur2"].as_u64(), Some(payload_murmur2));
}

#[test]
fn cli_token_env_nonempty_overrides_config_token() {
    let tmp = tempdir().unwrap();
    let mods_dir = tmp.path().join("server-env").join("mods");
    fs::create_dir_all(&mods_dir).unwrap();

    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_capture = Arc::clone(&requests);
    let server = HttpTestServer::start(move |_, headers, _| {
        requests_capture.lock().unwrap().push(headers.to_string());
        let lower_headers = headers.to_ascii_lowercase();
        if lower_headers.contains("authorization: bearer env-token") {
            TestResponse::ok(r#"{"status":"ok"}"#)
        } else {
            TestResponse::with_status(401, r#"{"error":"wrong token"}"#)
        }
    });

    let token_env = "MC_MOD_METADATA_EXPORTER_CLI_OVERRIDE_TOKEN";
    let config_path = tmp.path().join("exporter.json");
    write_config(
        &config_path,
        &json!({
            "endpoint": server.url,
            "token": "config-token",
            "tokenEnv": token_env,
            "servers": [{
                "serverId": "env-srv",
                "modsDir": mods_dir,
            }],
        }),
    );

    let output = Command::new(BIN)
        .arg("-config")
        .arg(&config_path)
        .current_dir(tmp.path())
        .env(token_env, "env-token")
        .output()
        .expect("run exporter binary");
    let calls = server.stop();
    assert!(
        output.status.success(),
        "tokenEnv override run failed: status={:?}; stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(calls, 1, "expected one upload request");
    let captured = requests.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let lower = captured[0].to_ascii_lowercase();
    assert!(
        lower.contains("authorization: bearer env-token"),
        "expected env token authorization, got: {}",
        captured[0]
    );
    assert!(
        !lower.contains("bearer config-token"),
        "config token should not be used when tokenEnv is non-empty: {}",
        captured[0]
    );
}

#[test]
fn cli_config_token_used_when_token_env_unset_or_empty() {
    let token_env = "MC_MOD_METADATA_EXPORTER_CLI_FALLBACK_TOKEN";
    let cases: &[(Option<&str>, Option<&str>)] = &[
        (None, None),
        (Some(""), None),
        (Some(token_env), None),
        (Some(token_env), Some("")),
    ];

    for (idx, (config_token_env, process_env_value)) in cases.iter().enumerate() {
        let tmp = tempdir().unwrap();
        let mods_dir = tmp.path().join("server-fallback").join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_capture = Arc::clone(&requests);
        let server = HttpTestServer::start(move |_, headers, _| {
            requests_capture.lock().unwrap().push(headers.to_string());
            let lower_headers = headers.to_ascii_lowercase();
            if lower_headers.contains("authorization: bearer config-token") {
                TestResponse::ok(r#"{"status":"ok"}"#)
            } else {
                TestResponse::with_status(401, r#"{"error":"wrong token"}"#)
            }
        });

        let mut config = json!({
            "endpoint": server.url,
            "token": "config-token",
            "servers": [{
                "serverId": format!("fallback-{}", idx),
                "modsDir": mods_dir,
            }],
        });
        if let Some(token_env_name) = config_token_env {
            config["tokenEnv"] = json!(*token_env_name);
        }
        let config_path = tmp.path().join("fallback-config.json");
        write_config(&config_path, &config);

        let mut command = Command::new(BIN);
        command
            .arg("-config")
            .arg(&config_path)
            .current_dir(tmp.path())
            .env_remove(token_env);
        if let Some(value) = process_env_value {
            command.env(token_env, *value);
        }
        let output = command.output().expect("run exporter binary");
        let calls = server.stop();
        assert!(
            output.status.success(),
            "case {} (tokenEnv={:?}, env={:?}) failed: status={:?}; stderr={}",
            idx,
            config_token_env,
            process_env_value,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(calls, 1, "case {}: expected one upload request", idx);
        let captured = requests.lock().unwrap();
        assert_eq!(captured.len(), 1, "case {}", idx);
        let lower = captured[0].to_ascii_lowercase();
        assert!(
            lower.contains("authorization: bearer config-token"),
            "case {}: expected config token authorization, got: {}",
            idx,
            captured[0]
        );
    }
}

#[test]
fn cli_missing_config_exits_1() {
    let tmp = tempdir().unwrap();
    let missing = tmp.path().join("does-not-exist.json");
    let output = run_cli(&missing, tmp.path());
    assert_failed(&output, "missing config");
}

#[test]
fn cli_missing_token_exits_1() {
    let tmp = tempdir().unwrap();
    let scan_dir = tmp.path().join("scan");
    fs::create_dir_all(&scan_dir).unwrap();
    let config_path = tmp.path().join("exporter.json");
    write_config(
        &config_path,
        &json!({
            "endpoint": "http://127.0.0.1:9/sync",
            "scanDirs": [scan_dir],
        }),
    );

    let output = run_cli(&config_path, tmp.path());
    assert_failed(&output, "missing token");
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("token"),
        "expected missing token diagnostic, got: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_no_servers_or_scan_dirs_exits_1() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("exporter.json");
    write_config(
        &config_path,
        &json!({
            "endpoint": "http://127.0.0.1:9/sync",
            "token": "tok",
        }),
    );

    let output = run_cli(&config_path, tmp.path());
    assert_failed(&output, "no servers or scanDirs");
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("scan") && stderr.contains("server"),
        "expected no-work diagnostic, got: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_http_upload_failure_exits_1() {
    let tmp = tempdir().unwrap();
    let mods_dir = tmp.path().join("server-fail").join("mods");
    fs::create_dir_all(&mods_dir).unwrap();

    let server = HttpTestServer::start(|_, _, _| {
        TestResponse::with_status(500, r#"{"error":"upload boom"}"#)
    });
    let config_path = tmp.path().join("exporter.json");
    write_config(
        &config_path,
        &json!({
            "endpoint": server.url,
            "token": "tok",
            "servers": [{
                "serverId": "fail-srv",
                "modsDir": mods_dir,
            }],
        }),
    );

    let output = run_cli(&config_path, tmp.path());
    let calls = server.stop();
    assert_failed(&output, "HTTP upload failure");
    assert_eq!(calls, 1, "expected one failed upload request");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("500") && stderr.contains("upload boom"),
        "expected HTTP failure details on stderr, got: {}",
        stderr
    );
}

#[test]
fn cli_null_config_fails_parse() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("null-config.json");
    fs::write(&config_path, b"null").unwrap();

    let output = run_cli(&config_path, tmp.path());
    assert_failed(&output, "null config");
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("parse config"),
        "null config should fail parsing, got: {stderr}"
    );
}

fn copy_cli_binary(dir: &Path) -> std::path::PathBuf {
    let name = if cfg!(windows) {
        "mc-mod-metadata-exporter.exe"
    } else {
        "mc-mod-metadata-exporter"
    };
    let dest = dir.join(name);
    fs::copy(BIN, &dest).unwrap();
    dest
}

fn test_sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn cli_update_downloads_verifies_and_replaces_executable() {
    let tmp = tempdir().unwrap();
    let exe = copy_cli_binary(tmp.path());

    let new_bytes = b"updated-test-binary-payload";
    let checksums = format!(
        "{}  mc-mod-metadata-exporter.exe\n",
        test_sha256_hex(new_bytes)
    );
    let new_body = String::from_utf8(new_bytes.to_vec()).unwrap();
    let asset_server = HttpTestServer::start(move |_, headers, _| {
        let first = headers.lines().next().unwrap_or("");
        if first.contains("/checksums.txt") {
            TestResponse::ok(checksums.clone())
        } else if first.contains("/mc-mod-metadata-exporter.exe") {
            TestResponse::ok(new_body.clone())
        } else {
            TestResponse::with_status(404, "not found")
        }
    });
    let asset_url = asset_server.url.clone();
    let api_server = HttpTestServer::start(move |_, _, _| {
        json!({
            "tag_name": "v9.9.9",
            "assets": [
                {
                    "name": "checksums.txt",
                    "browser_download_url": format!("{asset_url}/checksums.txt")
                },
                {
                    "name": "mc-mod-metadata-exporter.exe",
                    "browser_download_url": format!("{asset_url}/mc-mod-metadata-exporter.exe"),
                    "size": 2 * 1024 * 1024
                }
            ]
        })
        .to_string()
    });

    let output = Command::new(&exe)
        .arg("update")
        .current_dir(tmp.path())
        .env(
            "MC_MOD_METADATA_EXPORTER_UPDATE_URL",
            format!("{}/releases/latest", api_server.url),
        )
        .output()
        .expect("run update command");
    assert!(
        output.status.success(),
        "update failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("Current version: {}", env!("CARGO_PKG_VERSION"))),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("New version available: 9.9.9"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("Downloading mc-mod-metadata-exporter.exe (2.0MB)…"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "Verified sha256:{}",
            test_sha256_hex(new_bytes)
        )),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("Installing update..."),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("✔ Updated to 9.9.9 at "),
        "unexpected stdout: {stdout}"
    );
    assert!(
        !stdout.contains('\x1b'),
        "piped output should not contain ANSI codes: {stdout}"
    );
    assert_eq!(fs::read(&exe).unwrap(), new_bytes.to_vec());
    assert_eq!(api_server.stop(), 1);
    assert_eq!(asset_server.stop(), 2);
}

#[test]
fn cli_update_reports_up_to_date_without_config() {
    let tmp = tempdir().unwrap();
    let exe = copy_cli_binary(tmp.path());
    let original = fs::read(&exe).unwrap();
    let tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let api_server = HttpTestServer::start(move |_, _, _| {
        json!({"tag_name": tag, "assets": []}).to_string()
    });

    let output = Command::new(&exe)
        .arg("update")
        .current_dir(tmp.path())
        .env("MC_MOD_METADATA_EXPORTER_UPDATE_URL", &api_server.url)
        .output()
        .expect("run update command");
    assert!(
        output.status.success(),
        "update failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("Current version: {}", env!("CARGO_PKG_VERSION"))),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("Already up to date."),
        "unexpected stdout: {stdout}"
    );
    assert_eq!(fs::read(&exe).unwrap(), original);
    assert_eq!(api_server.stop(), 1);
}

#[test]
fn cli_update_checksum_mismatch_exits_1_and_keeps_existing_binary() {
    let tmp = tempdir().unwrap();
    let exe = copy_cli_binary(tmp.path());
    let original = fs::read(&exe).unwrap();

    let bad_checksums = format!("{}  mc-mod-metadata-exporter.exe\n", "0".repeat(64));
    let asset_server = HttpTestServer::start(move |_, headers, _| {
        let first = headers.lines().next().unwrap_or("");
        if first.contains("/checksums.txt") {
            TestResponse::ok(bad_checksums.clone())
        } else {
            TestResponse::ok("unexpected-binary")
        }
    });
    let asset_url = asset_server.url.clone();
    let api_server = HttpTestServer::start(move |_, _, _| {
        json!({
            "tag_name": "v9.9.9",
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

    let output = Command::new(&exe)
        .arg("update")
        .current_dir(tmp.path())
        .env("MC_MOD_METADATA_EXPORTER_UPDATE_URL", &api_server.url)
        .output()
        .expect("run update command");
    assert_failed(&output, "checksum mismatch");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("checksum mismatch"),
        "expected checksum diagnostic, got: {stderr}"
    );
    assert_eq!(fs::read(&exe).unwrap(), original);
    assert_eq!(api_server.stop(), 1);
    assert_eq!(asset_server.stop(), 2);
}
