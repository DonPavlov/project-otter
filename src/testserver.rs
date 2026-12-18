//! A small HTTP file server for tests: HEAD and Range GETs like the publishers' servers,
//! and on request a connection cut off partway through, as a flaky line or server would.
//! Also included by tests/cli.rs, so it uses std only.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct State {
    files: HashMap<String, (Vec<u8>, String)>,
    /// Path -> (GETs still to cut, bytes sent before cutting).
    cuts: HashMap<String, (usize, usize)>,
    /// Path -> gate that holds GET responses until released.
    holds: HashMap<String, Arc<(Mutex<bool>, Condvar)>>,
    /// Every GET: path and the first byte asked for.
    gets: Vec<(String, u64)>,
    body_bytes: u64,
}

pub struct Server {
    base: String,
    state: Arc<Mutex<State>>,
}

impl Server {
    pub fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let st = state.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let st = st.clone();
                std::thread::spawn(move || {
                    let _ = serve(conn, &st);
                });
            }
        });
        Server { base, state }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Serves `body` at `path`; a new body gets a new ETag, as a changed file would.
    pub fn put(&self, path: &str, body: &[u8]) {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        body.hash(&mut h);
        let etag = format!("\"{:x}\"", h.finish());
        self.state.lock().unwrap().files.insert(path.into(), (body.to_vec(), etag));
    }

    /// The next `times` GETs of `path` stop after `after` bytes of the body.
    pub fn cut(&self, path: &str, times: usize, after: usize) {
        self.state.lock().unwrap().cuts.insert(path.into(), (times, after));
    }

    /// Holds GET responses for `path` until `release(path)` is called (max 15 s).
    #[allow(dead_code)]
    pub fn hold(&self, path: &str) {
        self.state
            .lock()
            .unwrap()
            .holds
            .insert(path.into(), Arc::new((Mutex::new(false), Condvar::new())));
    }

    /// Releases GET responses previously held for `path`.
    #[allow(dead_code)]
    pub fn release(&self, path: &str) {
        let gate = self.state.lock().unwrap().holds.remove(path);
        if let Some(gate) = gate {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    /// First byte of every GET of `path` so far.
    pub fn gets(&self, path: &str) -> Vec<u64> {
        let st = self.state.lock().unwrap();
        st.gets.iter().filter(|(p, _)| p == path).map(|(_, s)| *s).collect()
    }

    /// Body bytes sent so far, over all GETs.
    pub fn body_bytes(&self) -> u64 {
        self.state.lock().unwrap().body_bytes
    }
}

fn serve(conn: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let mut range: Option<(u64, Option<u64>)> = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("range: bytes=") {
            let (a, b) = v.trim().split_once('-').unwrap_or((v.trim(), ""));
            range = Some((a.parse().unwrap_or(0), b.parse().ok()));
        }
    }
    let mut out = conn;
    let found = state.lock().unwrap().files.get(&path).cloned();
    let Some((body, etag)) = found else {
        return out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    };
    let len = body.len() as u64;
    if method == "HEAD" {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nETag: {etag}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
        );
        return out.write_all(head.as_bytes());
    }
    let (start, end) = match range {
        Some((a, b)) => (a.min(len), b.map(|b| b + 1).unwrap_or(len).min(len)),
        None => (0, len),
    };
    let slice = &body[start as usize..end as usize];
    let head = if range.is_some() {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{len}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
            slice.len(),
            end.saturating_sub(1)
        )
    } else {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nETag: {etag}\r\nConnection: close\r\n\r\n")
    };
    let (send, gate) = {
        let mut st = state.lock().unwrap();
        st.gets.push((path.clone(), start));
        let send = match st.cuts.get_mut(&path) {
            Some((n, after)) if *n > 0 => {
                *n -= 1;
                (*after).min(slice.len())
            }
            _ => slice.len(),
        };
        st.body_bytes += send as u64;
        (send, st.holds.get(&path).cloned())
    };
    if let Some(gate) = gate {
        let (lock, cv) = &*gate;
        let mut open = lock.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !*open {
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            let (guard, res) = cv.wait_timeout(open, left).unwrap();
            open = guard;
            if res.timed_out() {
                break;
            }
        }
    }
    out.write_all(head.as_bytes())?;
    out.write_all(&slice[..send])?;
    out.flush()?;
    // Dropping the stream here ends a cut response short of its Content-Length.
    Ok(())
}
