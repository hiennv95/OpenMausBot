use super::*;
use serde_json::Value;
use std::sync::LazyLock;

static VECTORS: LazyLock<Value> = LazyLock::new(|| {
    let path = crate::test_upstream::root().join("companion/src/e2e/vectors/v1.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
});

fn hex(value: &Value) -> Vec<u8> {
    let value = value.as_str().unwrap();
    value
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn pinned_valid_and_invalid_frames() {
    for row in VECTORS["V5"].as_array().unwrap() {
        let fixture = hex(&row["hex"]);
        assert!(Frame::decode(&fixture).is_ok(), "{}", row["name"]);
    }
    for row in VECTORS["V6"]["frames"].as_array().unwrap() {
        let fixture = hex(&row["hex"]);
        let mut mux = Mux::default();
        let Err(ProtocolError(reason)) = mux.receive(&fixture) else {
            panic!("accepted {}", row["name"]);
        };
        assert_eq!(reason, row["reason"]);
        assert!(matches!(
            mux.receive(&header(PING, SYN, 0, 0)),
            Err(ProtocolError("closed"))
        ));
    }
}

#[test]
fn pinned_computer_sessions_match_frame_sequences() {
    for row in VECTORS["V6"]["sessions"].as_array().unwrap() {
        if row["role"] != "computer" {
            continue;
        }
        let mut mux = Mux::default();
        let mut sent = Vec::new();
        let mut error_at = None;
        for (index, step) in row["steps"].as_array().unwrap().iter().enumerate() {
            if let Some(length) = step["consume"]["bytes"].as_u64() {
                let id = StreamId(
                    NonZeroU32::new(step["consume"]["stream"].as_u64().unwrap() as u32).unwrap(),
                );
                sent.extend(mux.consumed(id, length as u32));
                continue;
            }
            let frame = &step["in"];
            let mut bytes = hex(&frame["header"]);
            if let Some(fill) = frame["fill"].as_u64() {
                let length = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
                bytes.resize(HEADER_BYTES + length as usize, fill as u8);
            }
            if frame["payload"].is_string() {
                bytes.extend(hex(&frame["payload"]));
            }
            match mux.receive(&bytes) {
                Ok(Incoming::Opened(id)) if row["accept"] == "immediate" => {
                    sent.push(mux.accept(id).unwrap());
                }
                Ok(Incoming::Send(frame)) => sent.push(frame),
                Ok(_) => {}
                Err(_) => {
                    error_at = Some(index as u64);
                    break;
                }
            }
        }
        assert_eq!(
            error_at,
            row["expect"]["errorAt"].as_u64(),
            "{}",
            row["name"]
        );
        if let Some(expected) = row["expect"]["sent"].as_array() {
            assert_eq!(
                sent.iter().map(|frame| frame.to_vec()).collect::<Vec<_>>(),
                expected.iter().map(hex).collect::<Vec<_>>(),
                "{}",
                row["name"]
            );
        }
    }
}

#[test]
fn write_credit_and_half_closes_are_independent_per_stream() {
    let mut mux = Mux::default();
    let open = |id| header(WINDOW, SYN, id, 0);
    let id = match mux.receive(&open(1)).unwrap() {
        Incoming::Opened(id) => id,
        _ => panic!("stream 1 did not open"),
    };
    let other = match mux.receive(&open(3)).unwrap() {
        Incoming::Opened(id) => id,
        _ => panic!("stream 3 did not open"),
    };
    let data = vec![b'a'; MAX_DATA + 1];
    let mut encoded = Vec::new();
    assert_eq!(mux.write(id, &data, &mut encoded), 0);
    assert_eq!(mux.accept(id), Some(window(id, ACK, OPEN_DELTA)));
    assert_eq!(mux.accept(id), None);
    assert_eq!(mux.accept(other), Some(window(other, ACK, OPEN_DELTA)));
    let mut written = 0;
    while written < INITIAL_WINDOW as usize {
        let size = mux.write(id, &data, &mut encoded);
        assert_ne!(size, 0);
        assert_eq!(encoded[..HEADER_BYTES], header(DATA, 0, 1, size as u32));
        assert_eq!(&encoded[HEADER_BYTES..], &data[..size]);
        written += size;
    }
    assert_eq!(written, INITIAL_WINDOW as usize);
    assert_eq!(mux.write(id, &data, &mut encoded), 0);
    assert!(matches!(
        mux.receive(&window(id, 0, 5)),
        Ok(Incoming::Stream { writable: true, .. })
    ));
    assert_eq!(mux.write(id, &data, &mut encoded), 5);
    assert_eq!(mux.finish(id), Some(window(id, FIN, 0)));
    assert_eq!(mux.finish(id), None);
    assert!(matches!(
        mux.receive(&window(id, FIN, 0)),
        Ok(Incoming::Stream { ended: true, .. })
    ));
    assert!(matches!(
        mux.receive(&window(id, RST, 0)),
        Ok(Incoming::Ignored)
    ));
    assert_eq!(mux.write(other, &data, &mut encoded), MAX_DATA);
    assert_eq!(mux.reset(other), Some(window(other, RST, 0)));
}

#[test]
fn draining_refuses_new_streams_and_consuming_cannot_mint_credit() {
    let mut mux = Mux::default();
    let Incoming::Opened(id) = mux.receive(&header(WINDOW, SYN, 1, OPEN_DELTA)).unwrap() else {
        panic!("stream did not open");
    };
    assert_eq!(mux.accept(id), Some(window(id, ACK, OPEN_DELTA)));
    assert_eq!(mux.consumed(id, GRANT_THRESHOLD), None);
    assert_eq!(mux.go_away(GoAway::Normal), header(GO_AWAY, 0, 0, 0));
    assert!(matches!(
        mux.receive(&header(WINDOW, SYN, 3, OPEN_DELTA)),
        Ok(Incoming::Send(frame)) if frame == header(WINDOW, RST, 3, 0)
    ));
    assert_eq!(mux.finish(id), Some(window(id, FIN, 0)));
}

#[test]
fn control_frames_and_bad_opens_are_refused() {
    let mut mux = Mux::default();
    assert!(matches!(
        mux.receive(&Mux::ping(7)),
        Ok(Incoming::Send(frame)) if frame == header(PING, ACK, 0, 7)
    ));
    let pong = header(PING, ACK, 0, 7);
    assert!(matches!(mux.receive(&pong), Ok(Incoming::Pong(7))));
    assert!(matches!(
        mux.receive(&header(GO_AWAY, 0, 0, 1)),
        Ok(Incoming::GoAway(code)) if code == 1
    ));

    let mut data_open = header(DATA, SYN, 1, 3).to_vec();
    data_open.extend_from_slice(b"abc");
    assert!(matches!(
        mux.receive(&data_open),
        Err(ProtocolError("open_flags"))
    ));

    let mut mux = Mux::default();
    assert!(matches!(
        mux.receive(&header(WINDOW, SYN | FIN, 1, OPEN_DELTA)),
        Err(ProtocolError("open_flags"))
    ));
    let mut mux = Mux::default();
    assert!(matches!(
        mux.receive(&header(WINDOW, ACK, 1, OPEN_DELTA)),
        Err(ProtocolError("phone_ack"))
    ));

    let unknown = StreamId(NonZeroU32::new(99).unwrap());
    let mut out = Vec::new();
    assert_eq!(mux.write(unknown, b"abc", &mut out), 0);
    assert_eq!(mux.consumed(unknown, 1), None);
    assert_eq!(mux.reset(unknown), None);
    assert_eq!(mux.accept(unknown), None);
    assert_eq!(mux.finish(unknown), None);
}
