//! A very small web server with the latest report, for platforms that expect a web service.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::classify::Report;
use crate::read::Source;
use crate::report;
use crate::work::{measure, Work};

const MAX_REQUEST: usize = 16 * 1024;
/// Connections with no whole request yet, or already answered. A new one pushes out the oldest
/// answered one, or the oldest of all when none is answered.
const MAX_WAITING: usize = 16;
/// All connections, also those that are being answered.
const MAX_CONNECTIONS: usize = 64;
/// For reading the whole request, and again for writing the answer.
const CLIENT_TIME: Duration = Duration::from_secs(2);
/// For all that a client still sends after its answer.
const DRAIN_TIME: Duration = Duration::from_millis(500);

/// Opens the port. `::` stands for every address, IPv6 and IPv4. Some hosts have IPv6 turned off;
/// there it means every IPv4 address.
///
/// # Errors
/// When the port cannot be opened.
pub fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(address).or_else(|e| {
        if address.ip() == Ipv6Addr::UNSPECIFIED {
            TcpListener::bind((Ipv4Addr::UNSPECIFIED, address.port()))
        } else {
            Err(e)
        }
    })
}

/// Measures one window after another and answers requests with the last finished one.
///
/// # Errors
/// When the measuring thread cannot be started.
pub fn serve(listener: &TcpListener, source: Source, window: Duration) -> io::Result<()> {
    let latest = Arc::new(Mutex::new(None));
    let writer = Arc::clone(&latest);
    thread::Builder::new().name("measure".into()).spawn(move || {
        let work = Work::calibrate(&source);
        loop {
            let report = measure(&source, work, window);
            *writer.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
        }
    })?;

    let clients = Clients::default();
    loop {
        let Ok((stream, _)) = listener.accept() else {
            // For example out of file descriptors: wait for connections to close.
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        // Without a place, or a thread, the stream is dropped, which closes it.
        let Some(place) = clients.enter(&stream) else { continue };
        let latest = Arc::clone(&latest);
        drop(thread::Builder::new().name("client".into()).spawn(move || {
            let report = || latest.lock().unwrap_or_else(PoisonError::into_inner).clone();
            // A client that went away is not an error for the server.
            answer(&stream, &place, report).unwrap_or_default();
        }));
    }
}

/// The open connections. `Some` holds one that a new connection may push out.
type Open = BTreeMap<u64, Option<Waiting>>;

#[derive(Clone, Default)]
struct Clients(Arc<Mutex<Open>>);

struct Waiting {
    stream: TcpStream,
    /// Its answer is sent, so it loses nothing when it is pushed out.
    answered: bool,
}

/// The place of one connection. It is free again when this is dropped.
struct Place {
    clients: Clients,
    id: u64,
}

impl Clients {
    fn enter(&self, stream: &TcpStream) -> Option<Place> {
        let stream = stream.try_clone().ok()?;
        let mut open = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if open.len() >= MAX_CONNECTIONS {
            return None;
        }
        push_out_one(&mut open, true);
        let id = open.last_key_value().map_or(0, |(id, _)| id + 1);
        open.insert(id, Some(Waiting { stream, answered: false }));
        drop(open);
        Some(Place { clients: self.clone(), id })
    }
}

/// Makes room for one more connection that can be pushed out. An unfinished request is only lost
/// for a new connection, not for one that is already answered.
fn push_out_one(open: &mut Open, for_a_new_one: bool) {
    let mut waiting: Vec<_> = open.values_mut().filter(|c| c.is_some()).collect();
    if waiting.len() < MAX_WAITING {
        return;
    }
    let answered = waiting.iter().position(|c| c.as_ref().is_some_and(|c| c.answered));
    let which = answered.or(for_a_new_one.then_some(0));
    if let Some(oldest) = which.and_then(|i| waiting.get_mut(i)).and_then(|c| c.take()) {
        // Its thread then sees the end of the stream and stops.
        oldest.stream.shutdown(Shutdown::Both).unwrap_or_default();
    }
}

impl Place {
    /// A page will be sent, so this connection is not pushed out any more.
    fn keep(&self) {
        let mut open = self.clients.0.lock().unwrap_or_else(PoisonError::into_inner);
        open.insert(self.id, None);
    }

    /// The answer is sent, so a new connection may push this one out, before any unfinished one.
    fn release(&self, stream: &TcpStream) -> io::Result<()> {
        let stream = stream.try_clone()?;
        let mut open = self.clients.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A refused one has its place already, unless it was pushed out.
        open.insert(self.id, None);
        push_out_one(&mut open, false);
        open.insert(self.id, Some(Waiting { stream, answered: true }));
        Ok(())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.clients.0.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
    }
}

fn answer(
    mut stream: &TcpStream,
    place: &Place,
    latest: impl Fn() -> Option<Report>,
) -> io::Result<()> {
    let request = read_request(stream)?;
    let request = request.as_deref();
    let mut words = request.unwrap_or_default().lines().next().unwrap_or_default().split(' ');
    let (method, target) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    let path = target.split('?').next().unwrap_or_default();
    let accepted = matches!((request, method), (Ok(_), "GET" | "HEAD"));
    if accepted {
        place.keep();
    }
    let (status, body) = match (request, method, path) {
        (Err(refused), ..) => (*refused, format!("{refused}\n")),
        (_, "GET" | "HEAD", "/") => (
            "200 OK",
            latest().map_or_else(|| "Measuring the first window.\n".into(), |r| report::text(&r)),
        ),
        // No sample yet: an empty page is valid and claims nothing.
        (_, "GET" | "HEAD", "/metrics") => {
            ("200 OK", latest().map_or_else(String::new, |r| report::metrics(&r)))
        }
        (_, "GET" | "HEAD", _) => ("404 Not Found", "Only / and /metrics exist.\n".into()),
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
    // Closing with unread data can make the client lose the answer.
    stream.shutdown(Shutdown::Write)?;
    place.release(stream)?;
    drain(stream)
}

/// Reads and drops what the client still sends. The time is for all of it, not for each read.
fn drain(stream: &TcpStream) -> io::Result<()> {
    let start = Instant::now();
    let mut data = stream.take(256 * 1024);
    let mut chunk = [0; 1024];
    loop {
        let left = DRAIN_TIME.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(());
        }
        stream.set_read_timeout(Some(left))?;
        if data.read(&mut chunk)? == 0 {
            return Ok(());
        }
    }
}

/// Reads up to the empty line. The inner error is the status for a slow or oversized request.
fn read_request(mut stream: &TcpStream) -> io::Result<Result<String, &'static str>> {
    let start = Instant::now();
    let mut data = Vec::new();
    let mut chunk = [0; 1024];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        if data.len() > MAX_REQUEST {
            return Ok(Err("431 Request Header Fields Too Large"));
        }
        let left = CLIENT_TIME.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(Err("408 Request Timeout"));
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => data.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Ok(Err("408 Request Timeout"));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Ok(String::from_utf8_lossy(&data).into_owned()))
}
