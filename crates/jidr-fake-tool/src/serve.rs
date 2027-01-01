//! A `serve` rule: the call goes to a handler in the test process.
//!
//! The wire format, shared with `jidr_testkit::install_fake_fn`:
//! - the fake sends one JSON line, `{"args": [...], "env": {...}}`;
//! - the handler answers with frames: one byte for the kind, a big-endian
//!   `u32` length, then the payload. `o` is stdout, `e` is stderr and `x`
//!   is the exit code (a big-endian `i32`), the last frame.

use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

/// Connects to `addr`, on this machine. A busy Windows CI runner sometimes
/// loses the first packets, and the OS then gives up after 21 s. So each try is
/// short, and there are several.
fn connect(addr: &str) -> io::Result<TcpStream> {
    let addr: SocketAddr = addr.parse().map_err(io::Error::other)?;
    let mut tries = 0;
    loop {
        tries += 1;
        match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            Err(e) if e.kind() == io::ErrorKind::TimedOut && tries < 10 => {}
            other => return other,
        }
    }
}

/// Proxies one call to `addr` and returns its exit code. A handler that
/// goes away without an exit code exits 1.
pub fn call(addr: &str, args: &[String]) -> Result<i32, String> {
    let mut stream = connect(addr).map_err(|e| format!("connecting to {addr}: {e}"))?;
    let env: serde_json::Map<String, Value> = std::env::vars()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    let mut line = json!({ "args": args, "env": env }).to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("sending the call: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    loop {
        let mut head = [0u8; 5];
        if reader.read_exact(&mut head).is_err() {
            return Ok(1);
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut payload = vec![0u8; len];
        reader
            .read_exact(&mut payload)
            .map_err(|e| format!("reading a frame: {e}"))?;
        match head[0] {
            b'o' => {
                let _ = out.write_all(&payload);
                let _ = out.flush();
            }
            b'e' => {
                let _ = err.write_all(&payload);
                let _ = err.flush();
            }
            b'x' => {
                let code: [u8; 4] = payload
                    .get(..4)
                    .and_then(|b| b.try_into().ok())
                    .ok_or("a short exit frame")?;
                return Ok(i32::from_be_bytes(code));
            }
            k => return Err(format!("unknown frame kind {k}")),
        }
    }
}
