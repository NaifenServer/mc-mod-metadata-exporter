#![allow(dead_code)]

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub struct TestResponse {
    pub status: u16,
    pub body: String,
}

impl TestResponse {
    pub fn ok(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into(),
        }
    }

    pub fn with_status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }
}

impl From<String> for TestResponse {
    fn from(body: String) -> Self {
        Self::ok(body)
    }
}

impl From<&str> for TestResponse {
    fn from(body: &str) -> Self {
        Self::ok(body)
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

pub fn read_http_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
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

pub struct HttpTestServer {
    pub url: String,
    calls: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HttpTestServer {
    pub fn start<F, R>(handler: F) -> Self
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
                        let payload = format!(
                            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            response.status,
                            reason_phrase(response.status),
                            response.body.len(),
                            response.body
                        );
                        stream.write_all(payload.as_bytes()).unwrap();
                        stream.flush().unwrap();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("accept failed: {}", e),
                }
            }
        });
        Self {
            url: format!("http://{}", addr),
            calls,
            shutdown,
            handle: Some(handle),
        }
    }

    pub fn stop(mut self) -> usize {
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
