#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use omb_backend::companion::yamux::{Incoming, Mux, StreamId};
use std::collections::BTreeMap;

const INITIAL_WINDOW: u64 = 256 * 1024;

#[derive(Arbitrary, Debug)]
enum Op {
    Raw(Vec<u8>),
    Frame {
        kind: u8,
        flags: u16,
        id: u32,
        length: Option<u32>,
        data: Vec<u8>,
    },
    Accept(u8),
    Consumed(u8, u32),
    Write(u8, u16),
    Finish(u8),
    Reset(u8),
    GoAway,
}

#[derive(Default)]
struct Shadow {
    granted: u64,
    received: u64,
}

fn delta(header: &[u8; 12]) -> u64 {
    u64::from(u32::from_be_bytes(header[8..12].try_into().unwrap()))
}

fuzz_target!(|ops: Vec<Op>| {
    let mut mux = Mux::default();
    let mut ids: Vec<StreamId> = Vec::new();
    let mut shadow: BTreeMap<StreamId, Shadow> = BTreeMap::new();
    let mut failed = false;
    let pick =
        |ids: &Vec<StreamId>, index: u8| ids.get(usize::from(index) % ids.len().max(1)).copied();
    let mut output = Vec::new();

    for op in ops.into_iter().take(256) {
        let frame;
        let bytes: &[u8] = match &op {
            Op::Raw(bytes) => bytes,
            Op::Frame {
                kind,
                flags,
                id,
                length,
                data,
            } => {
                let mut bytes = vec![0, *kind % 5];
                bytes.extend_from_slice(&(flags & 0x1f).to_be_bytes());
                bytes.extend_from_slice(&id.to_be_bytes());
                let length = length.unwrap_or(data.len() as u32);
                bytes.extend_from_slice(&length.to_be_bytes());
                bytes.extend_from_slice(data);
                frame = bytes;
                &frame
            }
            Op::Accept(index) => {
                if let Some(id) = pick(&ids, *index)
                    && let Some(header) = mux.accept(id)
                {
                    shadow.entry(id).or_default().granted += delta(&header);
                }
                continue;
            }
            Op::Consumed(index, length) => {
                if let Some(id) = pick(&ids, *index)
                    && let Some(header) = mux.consumed(id, *length)
                {
                    shadow.entry(id).or_default().granted += delta(&header);
                }
                continue;
            }
            Op::Write(index, length) => {
                if let Some(id) = pick(&ids, *index) {
                    let data = vec![0x5a; usize::from(*length)];
                    let written = mux.write(id, &data, &mut output);
                    assert!(written <= data.len());
                    assert_eq!(output.len(), if written == 0 { 0 } else { 12 + written });
                }
                continue;
            }
            Op::Finish(index) => {
                if let Some(id) = pick(&ids, *index) {
                    let _ = mux.finish(id);
                }
                continue;
            }
            Op::Reset(index) => {
                if let Some(id) = pick(&ids, *index) {
                    let _ = mux.reset(id);
                }
                continue;
            }
            Op::GoAway => {
                let _ = mux.go_away(omb_backend::companion::yamux::GoAway::Normal);
                continue;
            }
        };

        match mux.receive(bytes) {
            Err(_) => failed = true,
            Ok(_) if failed => panic!("a failed session accepted another frame"),
            Ok(Incoming::Opened(id)) => {
                ids.push(id);
                shadow.insert(
                    id,
                    Shadow {
                        granted: INITIAL_WINDOW,
                        received: 0,
                    },
                );
            }
            Ok(Incoming::Stream { id, data, .. }) => {
                let stream = shadow
                    .get_mut(&id)
                    .expect("data only reaches an opened stream");
                stream.received += data.len() as u64;
                assert!(
                    stream.received <= stream.granted,
                    "peer sent {} bytes past a {} byte window",
                    stream.received,
                    stream.granted
                );
            }
            Ok(Incoming::Send(header)) => assert_eq!(header[0], 0),
            Ok(_) => {}
        }
    }
});
