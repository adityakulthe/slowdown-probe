//! A very small web server with the latest report, for platforms that expect a web service.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::classify::Report;
use crate::read::Source;
use crate::report;
use crate::work::{measure, Work};

const MAX_REQUEST: usize = 4096;
const MAX_CONNECTIONS: usize = 16;
/// For reading the whole request, and again for writing the answer.
const CLIENT_TIME: Duration = Duration::from_secs(2);

/// Listens on every address, IPv6 and IPv4. Some hosts have IPv6 turned off.
///
/// # Errors
/// When the port cannot be opened.
pub fn listen(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv6Addr::UNSPECIFIED, port))
        .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)))
}

/// Measures one window after another and answers requests with the last finished one.
///
/// # Errors
/// When the measuring thread cannot be started.
pub fn serve(listener: &TcpListener, source: Source, window: Duration) -> io::Result<()> {
    let latest = Arc::new(Mutex::new(None));
    let writer = Arc::clone(&latest);
    thread::Builder::new().name("measure".into()).spawn(move || {
        let work = Work::calibrate();
        loop {
            let report = measure(&source, work, window);
            *writer.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
        }
    })?;

    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let Ok((stream, _)) = listener.accept() else {
            // For example out of file descriptors: wait for connections to close.
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        if open.load(Ordering::Acquire) >= MAX_CONNECTIONS {
            continue; // Dropping the stream closes it.
        }
        open.fetch_add(1, Ordering::AcqRel);
        let guard = Slot(Arc::clone(&open));
        let latest = Arc::clone(&latest);
        // When no thread can be started, the closure is dropped, which closes the stream.
        drop(thread::Builder::new().name("client".into()).spawn(move || {
            let _slot = guard;
            let report = || latest.lock().unwrap_or_else(PoisonError::into_inner).clone();
            // A client that went away is not an error for the server.
            answer(&stream, report).unwrap_or_default();
        }));
    }
}

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn answer(mut stream: &TcpStream, latest: impl Fn() -> Option<Report>) -> io::Result<()> {
    let request = read_request(stream)?;
    let mut words = request.lines().next().unwrap_or_default().split(' ');
    let (method, target) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    let path = target.split('?').next().unwrap_or_default();
    let (status, body) = match (method, path) {
        ("GET" | "HEAD", "/") => (
            "200 OK",
            latest().map_or_else(|| "Measuring the first window.\n".into(), |r| report::text(&r)),
        ),
        // No sample yet: an empty page is valid and claims nothing.
        ("GET" | "HEAD", "/metrics") => {
            ("200 OK", latest().map_or_else(String::new, |r| report::metrics(&r)))
        }
        ("GET" | "HEAD", _) => ("404 Not Found", "Only / and /metrics exist.\n".into()),
        _ => ("405 Method Not Allowed", "Only GET works here.\n".into()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nAllow: GET, HEAD\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.set_write_timeout(Some(CLIENT_TIME))?;
    stream.write_all(head.as_bytes())?;
    if method != "HEAD" {
        stream.write_all(body.as_bytes())?;
    }
    Ok(())
}

/// Reads up to the empty line. A slow or oversized request ends with an error.
fn read_request(mut stream: &TcpStream) -> io::Result<String> {
    let start = Instant::now();
    let mut data = Vec::new();
    let mut chunk = [0; 1024];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        let left = CLIENT_TIME.saturating_sub(start.elapsed());
        if left.is_zero() || data.len() > MAX_REQUEST {
            return Err(io::ErrorKind::InvalidData.into());
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut chunk)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => data.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}
