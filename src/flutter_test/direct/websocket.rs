use super::process;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::digest::{self, SHA1_FOR_LEGACY_USE_ONLY};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub(super) struct Socket {
    io: BufReader<Wire>,
    message: Vec<u8>,
}

impl Socket {
    pub(super) fn upgrade(stream: TcpStream, token: &str, deadline: Instant) -> Result<Self> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_millis(100)))?;
        stream.set_write_timeout(Some(Duration::from_millis(100)))?;
        let mut io = BufReader::new(Wire {
            stream,
            deadline: Some(deadline),
        });
        let mut headers = (&mut io).take(16 * 1024);
        let mut line = String::new();
        headers.read_line(&mut line)?;
        ensure!(
            line == format!("GET /{token} HTTP/1.1\r\n"),
            "unexpected WebSocket request"
        );
        let (mut upgrade, mut connection, mut version, mut accept) = (false, false, false, None);
        loop {
            line.clear();
            headers.read_line(&mut line)?;
            let header = line
                .strip_suffix("\r\n")
                .context("incomplete WebSocket headers")?;
            if header.is_empty() {
                break;
            }
            let (name, value) = header
                .split_once(':')
                .context("malformed WebSocket header")?;
            let value = value.trim();
            let has = |token| {
                value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
            };
            if name.eq_ignore_ascii_case("Upgrade") {
                upgrade |= has("websocket");
            }
            if name.eq_ignore_ascii_case("Connection") {
                connection |= has("upgrade");
            }
            if name.eq_ignore_ascii_case("Sec-WebSocket-Version") {
                version = value == "13";
            }
            if name.eq_ignore_ascii_case("Sec-WebSocket-Key") {
                ensure!(
                    accept.is_none() && STANDARD.decode_slice(value, &mut [0; 18])? == 16,
                    "invalid WebSocket key"
                );
                // RFC 6455 defines this public handshake digest; it is not authentication.
                let mut digest = digest::Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
                digest.update(value.as_bytes());
                digest.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                accept = Some(STANDARD.encode(digest.finish().as_ref()));
            }
        }
        ensure!(
            upgrade && connection && version,
            "invalid WebSocket upgrade"
        );
        let accept = accept.context("missing WebSocket key")?;
        write!(
            io.get_mut(),
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )?;
        Ok(Self {
            io,
            message: Vec::new(),
        })
    }

    pub(super) fn deadline(&mut self, deadline: Option<Instant>) {
        self.io.get_mut().deadline = deadline;
    }

    fn frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let mut header = [0; 10];
        header[0] = 0x80 | opcode;
        let end = match payload.len() {
            len @ 0..=125 => {
                header[1] = len as u8;
                2
            }
            len @ 126..=65535 => {
                header[1] = 126;
                header[2..4].copy_from_slice(&(len as u16).to_be_bytes());
                4
            }
            len => {
                header[1] = 127;
                header[2..10].copy_from_slice(&(len as u64).to_be_bytes());
                10
            }
        };
        self.io.get_mut().write_all(&header[..end])?;
        self.io.get_mut().write_all(payload)
    }

    pub(super) fn send(&mut self, message: Value) -> Result<()> {
        Ok(self.frame(1, &serde_json::to_vec(&message)?)?)
    }

    /// `None` is a normal WebSocket close; a one-element MultiChannel envelope closes a virtual channel.
    pub(super) fn receive(&mut self) -> Result<Option<(usize, Option<Value>)>> {
        self.message.clear();
        let mut fragmented = false;
        loop {
            let mut header = [0; 2];
            self.io
                .read_exact(&mut header)
                .context("reading WebSocket frame")?;
            let fin = header[0] & 0x80 != 0;
            let opcode = header[0] & 0x0f;
            let len = header[1] & 0x7f;
            ensure!(
                header[0] & 0x70 == 0 && header[1] & 0x80 != 0,
                "invalid WebSocket frame flags"
            );
            if opcode >= 8 {
                ensure!(fin && len <= 125, "invalid WebSocket control frame");
                let mut bytes = [0; 125];
                let bytes = &mut bytes[..usize::from(len)];
                read_masked(&mut self.io, bytes)?;
                match opcode {
                    8 => {
                        self.frame(8, bytes)?;
                        ensure!(
                            bytes.is_empty() || bytes.starts_with(&1000u16.to_be_bytes()),
                            "abnormal WebSocket close: {bytes:?}"
                        );
                        return Ok(None);
                    }
                    9 => self.frame(10, bytes)?,
                    10 => (),
                    _ => bail!("unknown WebSocket control opcode {opcode}"),
                }
                continue;
            }
            ensure!(
                matches!((opcode, fragmented), (1, false) | (0, true)),
                "unexpected WebSocket opcode {opcode}"
            );
            let len = match len {
                126 => {
                    let mut bytes = [0; 2];
                    self.io.read_exact(&mut bytes)?;
                    let len = u16::from_be_bytes(bytes);
                    ensure!(len >= 126, "noncanonical WebSocket size");
                    u64::from(len)
                }
                127 => {
                    let mut bytes = [0; 8];
                    self.io.read_exact(&mut bytes)?;
                    let len = u64::from_be_bytes(bytes);
                    ensure!(len > 65535, "noncanonical WebSocket size");
                    len
                }
                len => u64::from(len),
            };
            let offset = self.message.len();
            ensure!(
                len <= 8 * 1024 * 1024 - offset as u64,
                "WebSocket message exceeds 8 MiB"
            );
            self.message.resize(offset + len as usize, 0);
            read_masked(&mut self.io, &mut self.message[offset..])?;
            if fin {
                let mut envelope: Vec<Value> = serde_json::from_slice(&self.message)
                    .context("invalid MultiChannel envelope")?;
                ensure!(
                    matches!(envelope.len(), 1 | 2),
                    "invalid MultiChannel envelope length"
                );
                let body = (envelope.len() == 2).then(|| envelope.pop()).flatten();
                let id = usize::try_from(envelope[0].as_u64().context("invalid MultiChannel ID")?)?;
                return Ok(Some((id, body)));
            }
            fragmented = true;
        }
    }
}

fn read_masked(io: &mut impl Read, payload: &mut [u8]) -> io::Result<()> {
    let mut mask = [0; 4];
    io.read_exact(&mut mask)?;
    io.read_exact(payload)?;
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % 4];
    }
    Ok(())
}

struct Wire {
    stream: TcpStream,
    deadline: Option<Instant>,
}

impl Wire {
    fn poll<T>(
        &mut self,
        mut operation: impl FnMut(&mut TcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        loop {
            process::check(self.deadline).map_err(io::Error::other)?;
            match operation(&mut self.stream) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) => {}
                result => return result,
            }
        }
    }
}

impl Read for Wire {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.poll(|stream| stream.read(bytes))
    }
}

impl Write for Wire {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.poll(|stream| stream.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
