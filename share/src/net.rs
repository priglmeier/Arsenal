//! Encrypted lines of text over a TCP connection.
//!
//! The encryption is the Noise protocol. A server joins with its one-time code (`XXpsk0`): only
//! two sides with the same code can finish that handshake, and in it they learn each other's
//! public keys. After that a member connects with the keys alone (`IK`), so both sides know who
//! the other one is.
//!
//! On the wire everything is a frame: a length of two bytes, then the data. The first frame says
//! which handshake follows. An answer to a handshake starts with 0, or with 1 and a refusal.
//!
//! The lines after the handshake have fields separated by tabs:
//!
//! - `GROUP  record`: who is the master, see `group.rs`
//! - `HAVE  server  number`: the highest change of that server this side has
//! - `SUM  server  number  sum`: a check sum of its changes up to that number
//! - `CLOCK  seconds`: the group's time, from the master
//! - `CHECK`: after new `HAVE` and `SUM` lines, asks the other side for its own
//! - `CHECKED`: the end of that answer
//! - `READY`: the end of the opening lines
//! - `CHANGE  change-line`, in both directions
//! - `ROSTER  list`: the allowed servers, from the master to the Backup Master only
//! - `MOVED`: this server is not the master any more, see the `GROUP` before it
//! - `DENIED  reason`, `JOINED  record`, and `PING`

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use snow::{Builder, HandshakeState, TransportState};

use crate::allowed::normalize_code;
use crate::identity::{from_hex, to_hex, Identity};

pub const JOIN_PATTERN: &str = "Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s";
const SESSION_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const HELLO_JOIN: &str = "ARSENAL-SHARE 2 JOIN ";
const HELLO_SESSION: &str = "ARSENAL-SHARE 2 SESSION";
const MAX_LINE: usize = 1_000_000;
/// The largest frame, and how much text fits into one.
const MAX_FRAME: usize = 65_535;
const MAX_TEXT: usize = MAX_FRAME - 16;
const ANSWER_TIME: Duration = Duration::from_secs(10);

pub fn noise_error<E: std::fmt::Display>(err: E) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("Encryption failed: {err}"))
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_string())
}

/// Plain frames, before the encryption starts.
struct Wire {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Wire {
    fn new(stream: TcpStream) -> io::Result<Self> {
        // On Windows an accepted connection takes this setting over from its listener.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_millis(300)))?;
        stream.set_write_timeout(Some(ANSWER_TIME))?;
        let _ = stream.set_nodelay(true);
        Ok(Self { stream, buf: Vec::new() })
    }

    fn send(&mut self, data: &[u8]) -> io::Result<()> {
        let length = u16::try_from(data.len()).map_err(|_| invalid("frame too long"))?;
        let mut bytes = Vec::with_capacity(data.len() + 2);
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(data);
        self.stream.write_all(&bytes)
    }

    /// The next frame, or `None` when none is complete within the read timeout.
    /// A closed connection is an error.
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if self.buf.len() >= 2 {
                let length = u16::from_be_bytes([self.buf[0], self.buf[1]]) as usize;
                if self.buf.len() >= length + 2 {
                    let frame = self.buf[2..length + 2].to_vec();
                    self.buf.drain(..length + 2);
                    return Ok(Some(frame));
                }
            }
            let mut chunk = [0u8; 16_384];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed"))
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(err)
                    if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
                {
                    return Ok(None)
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
    }

    fn wait(&mut self) -> io::Result<Vec<u8>> {
        let started = Instant::now();
        while started.elapsed() < ANSWER_TIME {
            if let Some(frame) = self.recv()? {
                return Ok(frame);
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "The other server did not answer"))
    }

    /// The other side's part of a handshake, or its refusal.
    fn wait_answer(&mut self) -> io::Result<Vec<u8>> {
        let frame = self.wait()?;
        match frame.split_first() {
            Some((0, rest)) => Ok(rest.to_vec()),
            Some((1, why)) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                String::from_utf8_lossy(why).into_owned(),
            )),
            _ => Err(invalid("Unexpected answer")),
        }
    }

    fn write_step(&mut self, noise: &mut HandshakeState, answer: bool) -> io::Result<()> {
        let mut out = vec![0u8; 1024];
        let n = noise.write_message(&[], &mut out[1..]).map_err(noise_error)?;
        // `out[0]` is the 0 of an answer.
        self.send(&out[if answer { 0 } else { 1 }..=n])
    }
}

fn read_step(noise: &mut HandshakeState, frame: &[u8]) -> io::Result<()> {
    let mut out = vec![0u8; MAX_FRAME];
    noise.read_message(frame, &mut out).map(|_| ()).map_err(noise_error)
}

/// The shared key for joining. Noise mixes it into its own keys, so it only has to be 32 bytes.
fn join_psk(code: &str) -> [u8; 32] {
    let mut psk = [b'-'; 32];
    let code = normalize_code(code);
    for (slot, byte) in psk.iter_mut().zip(b"ARSENAL-JOIN-2-".iter().chain(code.as_bytes())) {
        *slot = *byte;
    }
    psk
}

fn builder<'a>(pattern: &str, me: &'a Identity, prologue: &'a [u8]) -> io::Result<Builder<'a>> {
    Builder::new(pattern.parse().map_err(noise_error)?)
        .local_private_key(&me.private)
        .and_then(|b| b.prologue(prologue))
        .map_err(noise_error)
}

pub struct SecureConn {
    wire: Wire,
    noise: TransportState,
    text: Vec<u8>,
    /// The other side's public key.
    pub peer: String,
    last_sent: Instant,
    last_heard: Instant,
}

impl SecureConn {
    fn start(wire: Wire, noise: HandshakeState) -> io::Result<Self> {
        let peer = to_hex(noise.get_remote_static().ok_or_else(|| invalid("No key"))?);
        Ok(Self {
            wire,
            noise: noise.into_transport_mode().map_err(noise_error)?,
            text: Vec::new(),
            peer,
            last_sent: Instant::now(),
            last_heard: Instant::now(),
        })
    }

    /// Joins with a one-time code.
    pub fn join(address: &str, me: &Identity, name: &str, code: &str) -> io::Result<Self> {
        let mut wire = Wire::new(connect(address)?)?;
        let hello = format!("{HELLO_JOIN}{name}");
        let psk = join_psk(code);
        let mut noise = builder(JOIN_PATTERN, me, hello.as_bytes())?
            .psk(0, &psk)
            .and_then(|b| b.build_initiator())
            .map_err(noise_error)?;
        wire.send(hello.as_bytes())?;
        wire.write_step(&mut noise, false)?;
        let answer = wire.wait_answer()?;
        read_step(&mut noise, &answer)?;
        wire.write_step(&mut noise, false)?;
        Self::start(wire, noise)
    }

    /// Connects to the server with this public key. Any other server fails the handshake.
    pub fn dial(address: &str, me: &Identity, peer: &str) -> io::Result<Self> {
        let key = from_hex(peer).ok_or_else(|| invalid("Damaged key"))?;
        let mut wire = Wire::new(connect(address)?)?;
        let hello = HELLO_SESSION.as_bytes();
        let mut noise = builder(SESSION_PATTERN, me, hello)?
            .remote_public_key(&key)
            .and_then(|b| b.build_initiator())
            .map_err(noise_error)?;
        wire.send(hello)?;
        wire.write_step(&mut noise, false)?;
        let answer = wire.wait_answer()?;
        read_step(&mut noise, &answer)?;
        Self::start(wire, noise)
    }

    pub fn send(&mut self, line: &str) -> io::Result<()> {
        let mut text = Vec::with_capacity(line.len() + 1);
        text.extend_from_slice(line.as_bytes());
        text.push(b'\n');
        let mut out = vec![0u8; MAX_FRAME.min(text.len() + 16)];
        for part in text.chunks(MAX_TEXT) {
            let n = self.noise.write_message(part, &mut out).map_err(noise_error)?;
            self.wire.send(&out[..n])?;
        }
        self.last_sent = Instant::now();
        Ok(())
    }

    /// The next full line, or `None` when nothing has arrived within the read timeout.
    /// A closed connection is an error, and so is anything that was changed on the way.
    pub fn recv(&mut self) -> io::Result<Option<String>> {
        loop {
            if let Some(pos) = self.text.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.text.drain(..=pos).collect();
                return Ok(Some(String::from_utf8_lossy(&line[..pos]).into_owned()));
            }
            if self.text.len() > MAX_LINE {
                return Err(invalid("line too long"));
            }
            let Some(frame) = self.wire.recv()? else {
                return Ok(None);
            };
            let mut out = vec![0u8; frame.len()];
            let n = self.noise.read_message(&frame, &mut out).map_err(noise_error)?;
            self.text.extend_from_slice(&out[..n]);
            self.last_heard = Instant::now();
        }
    }

    /// The next line. No line within a few seconds is an error.
    pub fn wait(&mut self) -> io::Result<String> {
        let started = Instant::now();
        while started.elapsed() < ANSWER_TIME {
            if let Some(line) = self.recv()? {
                return Ok(line);
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "The other server did not answer"))
    }

    /// Notices a computer that is gone without closing the connection. Called all the time.
    pub fn keep_alive(&mut self, silence: Duration) -> io::Result<()> {
        if self.last_heard.elapsed() > silence {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "The other server is silent"));
        }
        if self.last_sent.elapsed() > silence / 4 {
            self.send("PING")?;
        }
        Ok(())
    }

    /// After a last message: lets the other side read it and close first.
    pub fn finish(mut self) {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) && self.recv().is_ok() {}
    }

    pub fn address(&self) -> String {
        self.wire.stream.peer_addr().map_or(String::new(), |a| a.ip().to_string())
    }
}

/// What a new connection asks for, on the side that listens.
pub enum Incoming {
    Join(Pending),
    Session(Pending),
}

pub struct Pending {
    wire: Wire,
    hello: String,
}

impl Incoming {
    pub fn read(stream: TcpStream) -> io::Result<Incoming> {
        let mut wire = Wire::new(stream)?;
        let hello = String::from_utf8(wire.wait()?).map_err(|_| invalid("Unknown greeting"))?;
        if hello == HELLO_SESSION {
            Ok(Incoming::Session(Pending { wire, hello }))
        } else if hello.starts_with(HELLO_JOIN) {
            Ok(Incoming::Join(Pending { wire, hello }))
        } else {
            Err(invalid("Unknown greeting"))
        }
    }
}

impl Pending {
    pub fn address(&self) -> String {
        self.wire.stream.peer_addr().map_or(String::new(), |a| a.ip().to_string())
    }

    /// The name a joining server gives itself.
    pub fn name(&self) -> &str {
        self.hello.strip_prefix(HELLO_JOIN).unwrap_or("")
    }

    pub fn refuse(mut self, why: &str) -> io::Result<()> {
        // Its part of the handshake is read first, so that closing does not cost the answer.
        let _ = self.wire.wait();
        self.deny(why)
    }

    fn deny(&mut self, why: &str) -> io::Result<()> {
        let mut frame = vec![1u8];
        frame.extend_from_slice(why.as_bytes());
        self.wire.send(&frame)
    }

    /// Accepts a join with any of these codes, and returns the one that was used. A wrong code is
    /// refused with the `PermissionDenied` error.
    pub fn accept_join(mut self, me: &Identity, codes: &[String]) -> io::Result<(SecureConn, String)> {
        let hello = self.hello.clone();
        let first = self.wire.wait()?;
        for code in codes {
            let psk = join_psk(code);
            let mut noise = builder(JOIN_PATTERN, me, hello.as_bytes())?
                .psk(0, &psk)
                .and_then(|b| b.build_responder())
                .map_err(noise_error)?;
            if read_step(&mut noise, &first).is_err() {
                continue;
            }
            self.wire.write_step(&mut noise, true)?;
            let last = self.wire.wait()?;
            read_step(&mut noise, &last)?;
            return Ok((SecureConn::start(self.wire, noise)?, code.clone()));
        }
        self.deny(BAD_CODE)?;
        Err(io::Error::new(io::ErrorKind::PermissionDenied, BAD_CODE))
    }

    pub fn accept_session(mut self, me: &Identity) -> io::Result<SecureConn> {
        let hello = self.hello.clone();
        let mut noise = builder(SESSION_PATTERN, me, hello.as_bytes())?
            .build_responder()
            .map_err(noise_error)?;
        let first = self.wire.wait()?;
        if let Err(err) = read_step(&mut noise, &first) {
            self.deny("This is a different server than expected")?;
            return Err(err);
        }
        self.wire.write_step(&mut noise, true)?;
        SecureConn::start(self.wire, noise)
    }
}

pub const BAD_CODE: &str = "The join code is wrong. Compare it with the one on the master";

pub const NO_CODE: &str = "The master has no active join code. Create one there with Add Server";
pub const TOO_MANY: &str = "Too many wrong codes. Wait a minute";

fn connect(address: &str) -> io::Result<TcpStream> {
    let found = address.to_socket_addrs().map_err(|err| {
        io::Error::new(err.kind(), format!("{address} is not a valid address"))
    })?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "Address not found");
    for addr in found {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = io::Error::new(err.kind(), explain(&err, addr.port())),
        }
    }
    Err(last)
}

/// What a failed connection means, and what to check.
fn explain(err: &io::Error, port: u16) -> String {
    match err.kind() {
        io::ErrorKind::ConnectionRefused => format!(
            "That computer refused port {port}. Check that its sharing is started and uses this port"
        ),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => format!(
            "No answer on port {port}. Check the address, and allow TCP port {port} in the firewall there"
        ),
        _ => format!("Port {port} cannot be reached: {err}"),
    }
}
