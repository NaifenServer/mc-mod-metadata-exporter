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
