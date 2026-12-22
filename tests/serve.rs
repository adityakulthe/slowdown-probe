//! The web server over real sockets on the loopback address.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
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
    let mut answer = String::new();
    silent.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn idle_connections_do_not_lock_others_out() {
    let address = start(Duration::from_secs(60));
    let idle: Vec<_> = (0..40).map(|_| TcpStream::connect(address).unwrap()).collect();
    let started = Instant::now();
    assert!(ask(address, "GET / HTTP/1.1\r\n\r\n").contains("200 OK"));
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    drop(idle);
}

#[test]
fn large_headers_are_served_or_refused_with_an_answer() {
    let address = start(Duration::from_secs(60));
    let with = |n: usize| format!("GET / HTTP/1.1\r\nCookie: {}\r\n\r\n", "x".repeat(n));
    assert!(ask(address, &with(8_000)).starts_with("HTTP/1.1 200 "));
    assert!(ask(address, &with(40_000)).starts_with("HTTP/1.1 431 "));
}

/// Sends one byte to every client each 100 ms, for as long as `run` takes.
fn while_trickling<T>(clients: &[TcpStream], run: impl FnOnce() -> T) -> T {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                for mut client in clients {
                    // The server may have closed it, which is what it should do.
                    client.write_all(b"x").unwrap_or_default();
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        // Also stops the other thread when `run` panics.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        done.store(true, Ordering::Relaxed);
        result.unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

#[test]
fn refused_clients_that_keep_sending_do_not_lock_others_out() {
    let large = format!("GET / HTTP/1.1\r\nCookie: {}", "x".repeat(17_000));
    for start_of_request in [large.as_str(), "POST / HTTP/1.1\r\nContent-Length: 99999\r\n\r\n"] {
        let address = start(Duration::from_secs(60));
        let connect = |_| {
            let mut client = TcpStream::connect(address).unwrap();
            client.write_all(start_of_request.as_bytes()).unwrap_or_default();
            client
        };
        let clients: Vec<_> = (0..80).map(connect).collect();
        while_trickling(&clients, || {
            for _ in 0..12 {
                let started = Instant::now();
                assert!(ask(address, "GET / HTTP/1.1\r\n\r\n").contains("200 OK"));
                assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
                thread::sleep(Duration::from_millis(200));
            }
        });
    }
}

#[test]
fn a_refused_client_that_keeps_sending_is_dropped() {
    let large = format!("GET / HTTP/1.1\r\nCookie: {}", "x".repeat(17_000));
    let post = "POST / HTTP/1.1\r\nContent-Length: 99999\r\n\r\n";
    for (request, status) in [(large.as_str(), "431"), ("GET /", "408"), (post, "405")] {
        let mut client = TcpStream::connect(start(Duration::from_secs(60))).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{answer}");
        // Writing fails once the server has closed its side completely.
        let started = Instant::now();
        while client.write_all(b"x").is_ok() {
            assert!(started.elapsed() < Duration::from_secs(2), "{status}: still open");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn the_answer_to_a_request_with_a_body_is_not_lost() {
    let address = start(Duration::from_secs(60));
    let request =
        format!("POST / HTTP/1.1\r\nContent-Length: 200000\r\n\r\n{}", "x".repeat(200_000));
    for _ in 0..20 {
        let answer = ask(address, &request);
        assert!(answer.ends_with("Only GET works here.\n"), "{answer}");
    }
}

#[test]
fn the_page_is_complete_when_the_request_has_a_body() {
    let address = start(Duration::from_secs(60));
    let with_body =
        |n: usize| format!("GET / HTTP/1.1\r\nContent-Length: {n}\r\n\r\n{}", "x".repeat(n));
    let pipelined = "GET / HTTP/1.1\r\nHost: x\r\n\r\n".repeat(100);
    for request in [with_body(2_000), with_body(200_000), pipelined] {
        for _ in 0..20 {
            let page = ask(address, &request);
            assert!(page.ends_with("Measuring the first window.\n"), "{page}");
        }
    }
}

#[test]
fn accepted_clients_that_keep_sending_do_not_lock_others_out() {
    let address = start(Duration::from_secs(60));
    let connect = |_| {
        let mut client = TcpStream::connect(address).unwrap();
        client.write_all(b"GET / HTTP/1.1\r\nContent-Length: 99999\r\n\r\n").unwrap_or_default();
        client
    };
    let clients: Vec<_> = (0..80).map(connect).collect();
    while_trickling(&clients, || {
        for _ in 0..12 {
            let started = Instant::now();
            assert!(ask(address, "GET / HTTP/1.1\r\n\r\n").contains("200 OK"));
            assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
            thread::sleep(Duration::from_millis(200));
        }
    });
}

#[test]
fn answered_clients_that_close_late_do_not_push_out_an_unfinished_request() {
    for answered in [16, 20, 40] {
        let address = start(Duration::from_secs(60));
        let mut slow = TcpStream::connect(address).unwrap();
        slow.write_all(b"GET / HTTP/1.1\r\n").unwrap();
        thread::sleep(Duration::from_millis(50));
        // Half of them are refused, which is an answer too.
        let late: Vec<_> = (0..answered)
            .map(|i| {
                let mut client = TcpStream::connect(address).unwrap();
                let method = if i % 2 == 0 { "GET" } else { "POST" };
                write!(client, "{method} /metrics HTTP/1.1\r\n\r\n").unwrap();
                client.read_to_string(&mut String::new()).unwrap();
                client
            })
            .collect();
        slow.write_all(b"\r\n").unwrap();
        let mut page = String::new();
        slow.read_to_string(&mut page).unwrap();
        assert!(page.contains("200 OK"), "{answered}: {page}");
        drop(late);
    }
}
