//! The web server over real sockets on the loopback address.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use slowdown_probe::read::Source;
use slowdown_probe::serve::serve;

fn start(window: Duration) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    // No files there: every number is missing, which must still give a valid page.
    let source = Source { proc: "/nonexistent".into(), cgroup: "/nonexistent".into() };
    thread::spawn(move || serve(&listener, source, window));
    address
}

fn ask(address: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

#[test]
fn pages_before_and_after_the_first_window() {
    let address = start(Duration::from_secs(1));
    let page = ask(address, "GET / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n") && page.contains("Measuring"), "{page}");
    assert!(ask(address, "GET /metrics HTTP/1.1\r\n\r\n").ends_with("\r\n\r\n"));

    let deadline = Instant::now() + Duration::from_secs(10);
    let page = loop {
        let page = ask(address, "GET /?x=1 HTTP/1.1\r\n\r\n");
        if !page.contains("Measuring") {
            break page;
        }
        assert!(Instant::now() < deadline, "no report");
        thread::sleep(Duration::from_millis(50));
    };
    assert!(page.contains("VERDICT: cannot tell"), "{page}");

    let metrics = ask(address, "GET /metrics HTTP/1.1\r\n\r\n");
    assert!(metrics.contains("\nslowdown_probe_verdict{verdict=\"cannot_tell\"} 1\n"), "{metrics}");
    assert!(!metrics.contains("host_steal_seconds"), "a missing number must be left out");
}

#[test]
fn other_requests_are_refused() {
    let address = start(Duration::from_secs(60));
    assert!(ask(address, "GET /etc/passwd HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404 "));
    assert!(ask(address, "POST / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 405 "));
    let head = ask(address, "HEAD / HTTP/1.1\r\n\r\n");
    assert!(head.starts_with("HTTP/1.1 200 ") && head.ends_with("\r\n\r\n"), "{head}");
}

#[test]
fn a_silent_client_is_dropped_and_blocks_nobody() {
    let address = start(Duration::from_secs(60));
    let mut silent = TcpStream::connect(address).unwrap();
    silent.write_all(b"GET /").unwrap();
    let started = Instant::now();
    assert!(ask(address, "GET / HTTP/1.1\r\n\r\n").contains("200 OK"));
    assert!(started.elapsed() < Duration::from_secs(1));

    silent.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    assert_eq!(silent.read(&mut [0; 8]).unwrap(), 0, "closed without an answer");
    assert!(started.elapsed() < Duration::from_secs(5));
}
