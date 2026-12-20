use crate::model::{RawInventoryRequest, SyncResponse};
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use url::Url;

const MAX_REDIRECTS: usize = 10;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct HttpClient {
    direct: ureq::Agent,
    proxied: HashMap<String, ureq::Agent>,
}

impl HttpClient {
    pub(crate) fn new() -> Self {
        let direct = ureq::AgentBuilder::new()
            .timeout(REQUEST_TIMEOUT)
            .redirects(0)
            .build();
        Self {
            direct,
            proxied: HashMap::new(),
        }
    }

    fn agent_for(&mut self, url: &Url) -> Result<&ureq::Agent, String> {
        let proxy_url = proxy_url_for(url, |name| std::env::var(name).ok());
        match proxy_url {
            None => Ok(&self.direct),
            Some(proxy_str) => {
                if !self.proxied.contains_key(&proxy_str) {
                    let proxy = ureq::Proxy::new(&proxy_str)
                        .map_err(|e| format!("invalid proxy {proxy_str:?}: {e}"))?;
                    let agent = ureq::AgentBuilder::new()
                        .timeout(REQUEST_TIMEOUT)
                        .redirects(0)
                        .proxy(proxy)
                        .build();
                    self.proxied.insert(proxy_str.clone(), agent);
                }
                Ok(&self.proxied[&proxy_str])
            }
        }
    }
}

fn non_empty_env(get_env: &impl Fn(&str) -> Option<String>, upper: &str, lower: &str) -> Option<String> {
    for key in [upper, lower] {
        if let Some(val) = get_env(key) {
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

fn effective_port(url: &Url) -> u16 {
    url.port_or_known_default().unwrap_or(0)
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = strip_ipv6_brackets(host);
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn ip_in_cidr(ip: IpAddr, cidr: &str) -> bool {
    let Some((addr_str, prefix_str)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_str.parse::<u8>() else {
        return false;
    };
    match (ip, addr_str.parse::<IpAddr>()) {
        (IpAddr::V4(target), Ok(IpAddr::V4(net))) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0u32
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(target) & mask) == (u32::from(net) & mask)
        }
        (IpAddr::V6(target), Ok(IpAddr::V6(net))) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0u128
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(target) & mask) == (u128::from(net) & mask)
        }
        _ => false,
    }
}

fn split_host_port(pattern: &str) -> (&str, Option<u16>) {
    if let Some(rest) = pattern.strip_prefix('[') {
        if let Some((ip, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (ip, port);
        }
    }
    if let Some((host, port_str)) = pattern.rsplit_once(':') {
        if !host.contains(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                return (host, Some(port));
            }
        }
    }
    (pattern, None)
}

fn host_matches_no_proxy(host: &str, port: u16, no_proxy: &str) -> bool {
    let bare_host = strip_ipv6_brackets(host).to_ascii_lowercase();
    let parsed_ip: Option<IpAddr> = bare_host.parse::<Ipv4Addr>().map(IpAddr::V4).ok().or_else(|| {
        bare_host.parse::<Ipv6Addr>().map(IpAddr::V6).ok()
    });

    for raw in no_proxy.split(',') {
        let pat = raw.trim();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" {
            return true;
        }
        if let Some(ip) = parsed_ip {
            if pat.contains('/') && ip_in_cidr(ip, pat) {
                return true;
            }
        }
        let (pat_host_raw, pat_port) = split_host_port(pat);
        if let Some(pp) = pat_port {
            if pp != port {
                continue;
            }
        }
        let pat_host = pat_host_raw.to_ascii_lowercase();
        if pat_host.is_empty() {
            continue;
        }
        if let Some(ip) = parsed_ip {
            if pat_host.parse::<IpAddr>().is_ok_and(|p| p == ip) {
                return true;
            }
            continue;
        }
        if let Some(suffix) = pat_host.strip_prefix('.') {
            if bare_host == suffix || bare_host.ends_with(&pat_host) {
                return true;
            }
        } else if bare_host == pat_host
            || (bare_host.len() > pat_host.len()
                && bare_host.ends_with(&pat_host)
                && bare_host.as_bytes()[bare_host.len() - pat_host.len() - 1] == b'.')
        {
            return true;
        }
    }
    false
}

pub(crate) fn proxy_url_for(target: &Url, get_env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let host = target.host_str()?;
    if is_loopback_host(host) {
        return None;
    }
    if let Some(no_proxy) = non_empty_env(&get_env, "NO_PROXY", "no_proxy") {
        if host_matches_no_proxy(host, effective_port(target), &no_proxy) {
            return None;
        }
    }
    match target.scheme() {
        "https" => non_empty_env(&get_env, "HTTPS_PROXY", "https_proxy"),
        "http" => non_empty_env(&get_env, "HTTP_PROXY", "http_proxy"),
        _ => None,
    }
}

fn same_origin_for_auth(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(|h| h.to_ascii_lowercase())
            == b.host_str().map(|h| h.to_ascii_lowercase())
        && effective_port(a) == effective_port(b)
}

fn read_response_body(resp: ureq::Response) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    resp.into_reader()
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    Ok(body)
}

pub(crate) fn get_bytes(
    client: &mut HttpClient,
    initial_url: &Url,
    headers: &[(&str, &str)],
) -> Result<Vec<u8>, String> {
    let mut current_url = initial_url.clone();

    for redirect_count in 0..=MAX_REDIRECTS {
        let agent = client.agent_for(&current_url)?;
        let mut req = agent.get(current_url.as_str());
        for (name, value) in headers {
            req = req.set(name, value);
        }

        let response = match req.call() {
            Ok(response) => response,
            Err(ureq::Error::Status(code, response)) => {
                let body = read_response_body(response)?;
                return Err(format!("HTTP {code}: {}", String::from_utf8_lossy(&body)));
            }
            Err(e) => return Err(e.to_string()),
        };

        let status = response.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = response.header("location") else {
                return read_response_body(response);
            };
            if redirect_count == MAX_REDIRECTS {
                return Err(format!("reached max redirects ({MAX_REDIRECTS})"));
            }
            current_url = current_url
                .join(location)
                .map_err(|e| format!("bad redirect location {location:?}: {e}"))?;
            continue;
        }

        return read_response_body(response);
    }

    Err(format!("reached max redirects ({MAX_REDIRECTS})"))
}

fn send_with_redirects(
    client: &mut HttpClient,
    initial_url: &Url,
    auth: &str,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    let mut current_url = initial_url.clone();
    let mut is_post = true;

    for redirect_count in 0..=MAX_REDIRECTS {
        let agent = client.agent_for(&current_url)?;
        let send_auth = redirect_count == 0 || same_origin_for_auth(initial_url, &current_url);

        let result = if is_post {
            let mut req = agent
                .post(current_url.as_str())
                .set("Content-Type", "application/json");
            if send_auth {
                req = req.set("Authorization", auth);
            }
            req.send_bytes(payload)
        } else {
            let mut req = agent.get(current_url.as_str());
            if send_auth {
                req = req.set("Authorization", auth);
            }
            req.call()
        };

        let response = match result {
            Ok(r) => r,
            Err(ureq::Error::Status(code, resp)) => {
                let body = read_response_body(resp)?;
                return Err(format!("sync HTTP {code}: {}", String::from_utf8_lossy(&body)));
            }
            Err(e) => return Err(e.to_string()),
        };

        let status = response.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = response.header("location") else {
                return read_response_body(response);
            };
            if redirect_count == MAX_REDIRECTS {
                return Err(format!("reached max redirects ({MAX_REDIRECTS})"));
            }
            current_url = current_url
                .join(location)
                .map_err(|e| format!("bad redirect location {location:?}: {e}"))?;
            if matches!(status, 301..=303) {
                is_post = false;
            }
            continue;
        }

        return read_response_body(response);
    }

    Err(format!("reached max redirects ({MAX_REDIRECTS})"))
}

pub(crate) fn post_with_chunk_loop(
    client: &mut HttpClient,
    endpoint: &str,
    token: &str,
    req_body: &RawInventoryRequest,
    max_batches: usize,
    retry_delay: Duration,
) -> Result<(), String> {
    let initial_url = Url::parse(endpoint).map_err(|e| format!("invalid endpoint {endpoint:?}: {e}"))?;
    let payload = serde_json::to_vec(req_body).map_err(|e| e.to_string())?;
    let auth = format!("Bearer {token}");
    let mut prev_remaining: Option<i64> = None;
    let mut attempt: usize = 1;

    loop {
        if max_batches > 0 && attempt > max_batches {
            break;
        }

        let raw_resp = send_with_redirects(client, &initial_url, &auth, &payload)?;
        let out: SyncResponse = serde_json::from_slice(&raw_resp).map_err(|e| e.to_string())?;

        if out.status != "partial" {
            println!(
                "[{}] status={} mods={}",
                req_body.server_id,
                out.status,
                req_body.mods.len()
            );
            return Ok(());
        }
        if out.remaining <= 0 {
            return Err(format!(
                "[{}] partial sync returned non-positive remaining={}",
                req_body.server_id, out.remaining
            ));
        }
        if let Some(prev) = prev_remaining {
            if out.remaining >= prev {
                return Err(format!(
                    "[{}] partial sync stalled at remaining={} (previous={})",
                    req_body.server_id, out.remaining, prev
                ));
            }
        }
        prev_remaining = Some(out.remaining);
        println!(
            "[{}] partial batch {} complete, remaining={}",
            req_body.server_id, attempt, out.remaining
        );
        if max_batches > 0 && attempt >= max_batches {
            break;
        }
        if !retry_delay.is_zero() {
            std::thread::sleep(retry_delay);
        }
        attempt += 1;
    }

    Err(format!(
        "[{}] exceeded max partial sync iterations ({})",
        req_body.server_id, max_batches
    ))
}
