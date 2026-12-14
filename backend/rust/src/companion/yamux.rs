use std::{collections::BTreeMap, num::NonZeroU32};

const HEADER_BYTES: usize = 12;
const MAX_DATA: usize = super::MAX_RECORD_BYTES - super::TAG_BYTES - HEADER_BYTES;
const INITIAL_WINDOW: u32 = 256 * 1024;
const OPEN_DELTA: u32 = 1792 * 1024;
const GRANT_THRESHOLD: u32 = 1024 * 1024;
const MAX_STREAMS: usize = 64;

const DATA: u8 = 0;
const WINDOW: u8 = 1;
const PING: u8 = 2;
const GO_AWAY: u8 = 3;
const SYN: u16 = 1;
const ACK: u16 = 2;
const FIN: u16 = 4;
const RST: u16 = 8;

type Header = [u8; HEADER_BYTES];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StreamId(NonZeroU32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtocolError(&'static str);

pub enum Incoming<'a> {
    Opened(StreamId),
    Reset(StreamId),
    Stream {
        id: StreamId,
        data: &'a [u8],
        writable: bool,
        ended: bool,
    },
    Send(Header),
    Pong(u32),
    GoAway(u32),
    Ignored,
}

enum Frame<'a> {
    Stream {
        id: StreamId,
        flags: u16,
        body: Body<'a>,
    },
    Ping(u32),
    Pong(u32),
    GoAway(u32),
}

enum Body<'a> {
    Data(&'a [u8]),
    Window(u32),
}

impl<'a> Frame<'a> {
    fn decode(bytes: &'a [u8]) -> Result<Self, ProtocolError> {
        let Some((header, payload)) = bytes.split_at_checked(HEADER_BYTES) else {
            return Err(ProtocolError("short_frame"));
        };
        let [version, kind, f1, f2, i1, i2, i3, i4, l1, l2, l3, l4] =
            <Header>::try_from(header).expect("fixed header length");
        if version != 0 {
            return Err(ProtocolError("version"));
        }
        if kind > GO_AWAY {
            return Err(ProtocolError("type"));
        }
        let flags = u16::from_be_bytes([f1, f2]);
        if flags & !(SYN | ACK | FIN | RST) != 0 {
            return Err(ProtocolError("flags"));
        }
        let id = u32::from_be_bytes([i1, i2, i3, i4]);
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        let body = if kind == DATA {
            if length as usize > MAX_DATA {
                return Err(ProtocolError("data_too_large"));
            }
            if length as usize != payload.len() {
                return Err(ProtocolError("data_length"));
            }
            Body::Data(payload)
        } else {
            if !payload.is_empty() {
                return Err(ProtocolError("trailing_bytes"));
            }
            Body::Window(length)
        };
        if kind <= WINDOW {
            let id = StreamId(NonZeroU32::new(id).ok_or(ProtocolError("stream_zero"))?);
            return Ok(Self::Stream { id, flags, body });
        }
        if id != 0 {
            return Err(ProtocolError("session_frame_stream"));
        }
        match (kind, flags) {
            (PING, SYN) => Ok(Self::Ping(length)),
            (PING, ACK) => Ok(Self::Pong(length)),
            (GO_AWAY, 0) => Ok(Self::GoAway(length)),
            (PING, _) => Err(ProtocolError("ping_flags")),
            _ => Err(ProtocolError("goaway_flags")),
        }
    }
}

fn header(kind: u8, flags: u16, id: u32, length: u32) -> Header {
    let mut output = [0; HEADER_BYTES];
    output[1] = kind;
    output[2..4].copy_from_slice(&flags.to_be_bytes());
    output[4..8].copy_from_slice(&id.to_be_bytes());
    output[8..12].copy_from_slice(&length.to_be_bytes());
    output
}

fn window(id: StreamId, flags: u16, length: u32) -> Header {
    header(WINDOW, flags, id.0.get(), length)
}

pub enum GoAway {
    Normal = 0,
    Protocol = 1,
    Internal = 2,
    Removed = 3,
}

#[derive(Default)]
enum Phase {
    #[default]
    Active,
    Draining,
    Failed,
}

struct Stream {
    accepted: bool,
    credit: u32,
    send_window: u64,
    delivered: u32,
    uncredited: u32,
    local_fin: bool,
    remote_fin: bool,
}

#[derive(Default)]
pub struct Mux {
    streams: BTreeMap<StreamId, Stream>,
    highest_id: u32,
    phase: Phase,
}

impl Mux {
    pub fn receive<'a>(&mut self, bytes: &'a [u8]) -> Result<Incoming<'a>, ProtocolError> {
        if matches!(self.phase, Phase::Failed) {
            return Err(ProtocolError("closed"));
        }
        let result = Frame::decode(bytes).and_then(|frame| self.apply(frame));
        if result.is_err() {
            self.phase = Phase::Failed;
            self.streams.clear();
        }
        result
    }

    fn apply<'a>(&mut self, frame: Frame<'a>) -> Result<Incoming<'a>, ProtocolError> {
        let (id, flags, body) = match frame {
            Frame::Ping(value) => return Ok(Incoming::Send(header(PING, ACK, 0, value))),
            Frame::Pong(value) => return Ok(Incoming::Pong(value)),
            Frame::GoAway(code) => return Ok(Incoming::GoAway(code)),
            Frame::Stream { id, flags, body } => (id, flags, body),
        };
        if flags & SYN != 0 {
            let Body::Window(delta) = body else {
                return Err(ProtocolError("open_flags"));
            };
            if flags != SYN {
                return Err(ProtocolError("open_flags"));
            }
            return self.open(id, delta);
        }
        if flags & ACK != 0 {
            return Err(ProtocolError("phone_ack"));
        }
        if id.0.get().is_multiple_of(2) || id.0.get() > self.highest_id {
            return Err(ProtocolError("unknown_stream"));
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(Incoming::Ignored);
        };
        if flags & RST != 0 {
            self.streams.remove(&id);
            return Ok(Incoming::Reset(id));
        }

        let ended = flags & FIN != 0;
        let (data, grant) = match body {
            Body::Data(data) => (data, 0),
            Body::Window(delta) => (&[][..], delta),
        };
        if stream.remote_fin && (ended || !data.is_empty()) {
            return Err(ProtocolError("data_after_fin"));
        }
        let length = data.len() as u32;
        stream.credit = stream
            .credit
            .checked_sub(length)
            .ok_or(ProtocolError("window_exceeded"))?;
        stream.delivered += length;
        stream.send_window = stream
            .send_window
            .checked_add(grant.into())
            .ok_or(ProtocolError("window_overflow"))?;
        if ended {
            stream.remote_fin = true;
            if stream.local_fin {
                self.streams.remove(&id);
            }
        }
        Ok(Incoming::Stream {
            id,
            data,
            writable: grant != 0,
            ended,
        })
    }

    fn open(&mut self, id: StreamId, delta: u32) -> Result<Incoming<'static>, ProtocolError> {
        let value = id.0.get();
        if value.is_multiple_of(2) {
            return Err(ProtocolError("even_stream"));
        }
        if value <= self.highest_id {
            return Err(ProtocolError("stream_reused"));
        }
        self.highest_id = value;
        if matches!(self.phase, Phase::Draining) || self.streams.len() >= MAX_STREAMS {
            return Ok(Incoming::Send(window(id, RST, 0)));
        }
        self.streams.insert(
            id,
            Stream {
                accepted: false,
                credit: INITIAL_WINDOW,
                send_window: u64::from(INITIAL_WINDOW) + u64::from(delta),
                delivered: 0,
                uncredited: 0,
                local_fin: false,
                remote_fin: false,
            },
        );
        Ok(Incoming::Opened(id))
    }

    pub fn accept(&mut self, id: StreamId) -> Option<Header> {
        let stream = self.streams.get_mut(&id)?;
        if stream.accepted {
            return None;
        }
        stream.accepted = true;
        stream.credit += OPEN_DELTA;
        Some(window(id, ACK, OPEN_DELTA))
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn writable(&self, id: StreamId) -> usize {
        self.streams
            .get(&id)
            .filter(|stream| stream.accepted && !stream.local_fin)
            .map_or(0, |stream| stream.send_window.min(MAX_DATA as u64) as usize)
    }

    pub fn write(&mut self, id: StreamId, data: &[u8], output: &mut Vec<u8>) -> usize {
        output.clear();
        let Some(stream) = self.streams.get_mut(&id) else {
            return 0;
        };
        if !stream.accepted || stream.local_fin {
            return 0;
        }
        let length = data
            .len()
            .min(MAX_DATA)
            .min(stream.send_window.min(MAX_DATA as u64) as usize);
        if length != 0 {
            stream.send_window -= length as u64;
            output.extend_from_slice(&header(DATA, 0, id.0.get(), length as u32));
            output.extend_from_slice(&data[..length]);
        }
        length
    }

    pub fn consumed(&mut self, id: StreamId, length: u32) -> Option<Header> {
        let stream = self.streams.get_mut(&id)?;
        if stream.remote_fin {
            return None;
        }
        // A WindowUpdate may only replenish bytes received and drained from this stream.
        stream.delivered = stream.delivered.checked_sub(length)?;
        stream.uncredited += length;
        if stream.uncredited < GRANT_THRESHOLD {
            return None;
        }
        let delta = std::mem::take(&mut stream.uncredited);
        stream.credit += delta;
        Some(window(id, 0, delta))
    }

    pub fn finish(&mut self, id: StreamId) -> Option<Header> {
        let stream = self.streams.get_mut(&id)?;
        if stream.local_fin {
            return None;
        }
        stream.local_fin = true;
        if stream.remote_fin {
            self.streams.remove(&id);
        }
        Some(window(id, FIN, 0))
    }

    pub fn reset(&mut self, id: StreamId) -> Option<Header> {
        self.streams.remove(&id)?;
        Some(window(id, RST, 0))
    }

    pub fn ping(value: u32) -> Header {
        header(PING, SYN, 0, value)
    }

    pub fn go_away(&mut self, code: GoAway) -> Header {
        if matches!(self.phase, Phase::Active) {
            self.phase = Phase::Draining;
        }
        header(GO_AWAY, 0, 0, code as u32)
    }
}

#[cfg(test)]
mod tests;
