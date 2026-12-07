//! Frame codec and `FrameDecoder` (§4.1): header bytes, errors, `need`, `take_id` + stash, split-point property test.

use crate::frame::*;
use gd_core::testutil::Lcg;

fn frame(kind: FrameKind, flags: u8, id: u64, payload: &[u8]) -> Frame {
    Frame { header: Header { kind, flags, len: payload.len() as u32, id }, payload: payload.to_vec() }
}

fn bytes_of(frames: &[Frame]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in frames {
        encode(f.header.kind, f.header.flags, f.header.id, &f.payload, &mut out).unwrap();
    }
    out
}

fn drain(d: &mut FrameDecoder) -> Vec<Frame> {
    let mut out = Vec::new();
    while let Some(f) = d.next_frame().unwrap() {
        out.push(f);
    }
    out
}

#[test]
fn header_bytes_are_frozen() {
    let mut out = Vec::new();
    encode(FrameKind::Request, 0, 0x0102_0304_0506_0708, b"{}", &mut out).unwrap();
    assert_eq!(out, [b'G', b'D', 1, 0, 2, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1, b'{', b'}']);
    let mut ack = Vec::new();
    encode_ack(0x1234, &mut ack);
    assert_eq!(ack, [b'G', b'D', 4, 0, 0, 0, 0, 0, 0x34, 0x12, 0, 0, 0, 0, 0, 0]);
    let h = Header { kind: FrameKind::Event, flags: FLAG_EDITOR, len: 0x0a0b_0c0d, id: u64::MAX };
    let b = h.to_bytes();
    assert_eq!(Header::parse(&b, u32::MAX as usize).unwrap(), Some(h));
    assert_eq!(MAX_PAYLOAD, (1 << 20) - 16);
    const { assert!(STASH_MAX >= MAX_FRAME + MAX_FRAME / 4) };
}

#[test]
fn encode_rejects_oversize_and_leaves_out_unchanged() {
    let mut out = vec![9u8];
    assert_eq!(encode(FrameKind::Response, 0, 1, &vec![0; MAX_PAYLOAD], &mut out), Ok(()));
    assert_eq!(out.len(), 1 + MAX_FRAME);
    let mut out = vec![9u8];
    assert_eq!(
        encode(FrameKind::Response, 0, 1, &vec![0; MAX_PAYLOAD + 1], &mut out),
        Err(FrameError::TooLarge((MAX_PAYLOAD + 1) as u32))
    );
    assert_eq!(out, [9]);
}

#[test]
fn decoder_rejects_bad_magic_kind_and_oversize() {
    let mut d = FrameDecoder::default();
    d.push(b"X");
    assert_eq!(d.next_frame(), Err(FrameError::BadMagic));
    let mut d = FrameDecoder::default();
    d.push(b"GX");
    assert_eq!(d.next_frame(), Err(FrameError::BadMagic));
    for k in [0u8, 5, 255] {
        let mut d = FrameDecoder::default();
        d.push(&[b'G', b'D', k]);
        assert_eq!(d.next_frame(), Err(FrameError::BadKind(k)));
        assert_eq!(d.take_id(1), Err(FrameError::BadKind(k)));
    }
    // Oversize length: reported as soon as the header is complete, before any payload arrives.
    let mut hdr = Header { kind: FrameKind::Response, flags: 0, len: (MAX_PAYLOAD + 1) as u32, id: 1 }.to_bytes();
    let mut d = FrameDecoder::default();
    d.push(&hdr);
    assert_eq!(d.next_frame(), Err(FrameError::TooLarge((MAX_PAYLOAD + 1) as u32)));
    // A decoder with a smaller limit.
    hdr = Header { kind: FrameKind::Response, flags: 0, len: 100, id: 1 }.to_bytes();
    let mut d = FrameDecoder::new(HEADER_LEN + 99);
    d.push(&hdr);
    assert_eq!(d.next_frame(), Err(FrameError::TooLarge(100)));
    let mut d = FrameDecoder::new(HEADER_LEN + 100);
    d.push(&hdr);
    assert_eq!(d.next_frame(), Ok(None));
    // A valid frame followed by garbage: the frame comes out, then the error.
    let mut d = FrameDecoder::default();
    let mut b = bytes_of(&[frame(FrameKind::Response, 0, 1, b"x")]);
    b.extend_from_slice(b"garbage-garbage-");
    d.push(&b);
    assert_eq!(d.next_frame().unwrap().unwrap().payload, b"x");
    assert_eq!(d.next_frame(), Err(FrameError::BadMagic));
}

#[test]
fn need_counts_the_missing_bytes_of_the_frame_being_received() {
    let mut d = FrameDecoder::default();
    assert_eq!(d.need(), HEADER_LEN);
    let b = bytes_of(&[frame(FrameKind::Response, 0, 7, &[1; 100]), frame(FrameKind::Response, 0, 8, &[2; 30])]);
    d.push(&b[..5]);
    assert_eq!(d.need(), 11);
    d.push(&b[5..16]);
    assert_eq!(d.need(), 100);
    d.push(&b[16..60]);
    assert_eq!(d.need(), 56);
    d.push(&b[60..116 + 3]);
    // First frame complete (not yet taken): the second needs 13 header bytes.
    assert_eq!(d.need(), 13);
    d.push(&b[119..]);
    assert_eq!(d.need(), HEADER_LEN);
    assert_eq!(d.buffered(), b.len());
    assert_eq!(drain(&mut d).len(), 2);
    assert_eq!(d.buffered(), 0);
    // A malformed header: need() still answers something readable; next_frame reports the error.
    d.push(b"ZZ");
    assert_eq!(d.need(), HEADER_LEN);
}

#[test]
fn take_id_stashes_other_frames_in_order_without_decoding() {
    let frames = vec![
        frame(FrameKind::Response, 0, 1, b"not json at all"),
        frame(FrameKind::Ack, 0, 100, b""),
        frame(FrameKind::Event, 0, 2, b"{}"),
        frame(FrameKind::Ack, 0, 200, b""),
        frame(FrameKind::Response, FLAG_EDITOR, 2, br#"{"r":1}"#),
        frame(FrameKind::Request, 0, 2, b"{}"),
    ];
    let mut d = FrameDecoder::default();
    d.push(&bytes_of(&frames));
    // id 2: the Event and Request with id 2 are not responses and are stashed.
    let got = d.take_id(2).unwrap().unwrap();
    assert_eq!(got, frames[4]);
    assert_eq!(d.last_ack(), Some(200));
    // Only the newest Ack stays stashed (acks are cumulative).
    let rest = drain(&mut d);
    assert_eq!(rest, vec![frames[0].clone(), frames[2].clone(), frames[3].clone(), frames[5].clone()]);
    // A frame with the id that arrived before is found in the stash.
    let mut d = FrameDecoder::default();
    d.push(&bytes_of(&frames[..1]));
    assert_eq!(d.take_id(9).unwrap(), None);
    assert_eq!(d.stashed(), HEADER_LEN + frames[0].payload.len());
    assert_eq!(d.take_id(1).unwrap(), Some(frames[0].clone()));
    assert_eq!(d.buffered(), 0);
    // An incomplete frame with the id is not returned.
    let b = bytes_of(&[frame(FrameKind::Response, 0, 5, &[0; 50])]);
    d.push(&b[..40]);
    assert_eq!(d.take_id(5).unwrap(), None);
    d.push(&b[40..]);
    assert_eq!(d.take_id(5).unwrap().unwrap().payload.len(), 50);
}

#[test]
fn stash_is_bounded() {
    let big = vec![b'x'; 300 * 1024];
    let frames: Vec<Frame> = (1..=6).map(|i| frame(FrameKind::Response, 0, i, &big)).collect();
    let mut d = FrameDecoder::default();
    d.push(&bytes_of(&frames));
    // Looking for id 6 behind 5 × 300 KiB: at most STASH_MAX is stashed, the rest stays buffered, answer None.
    assert_eq!(d.take_id(6).unwrap(), None);
    assert!(d.stashed() <= STASH_MAX, "{}", d.stashed());
    assert_eq!(d.stashed(), 4 * (HEADER_LEN + big.len()));
    // Draining in order gives every frame back.
    let all = drain(&mut d);
    assert_eq!(all, frames);
}

#[test]
fn clear_and_compaction() {
    let mut d = FrameDecoder::default();
    let f = frame(FrameKind::Response, 0, 1, &[3; 40_000]);
    for _ in 0..10 {
        d.push(&bytes_of(&[f.clone(), f.clone()]));
        d.push(&bytes_of(std::slice::from_ref(&f))[..10]);
        assert_eq!(drain(&mut d).len(), 2);
        assert_eq!(d.buffered(), 10);
        d.clear();
        assert_eq!(d.buffered(), 0);
    }
    // Many complete frames consumed one by one from a large buffer (compaction keeps the result correct).
    let many: Vec<Frame> = (0..200).map(|i| frame(FrameKind::Response, 0, i, &[i as u8; 1000])).collect();
    d.push(&bytes_of(&many));
    assert_eq!(drain(&mut d), many);
}

fn random_frames(rng: &mut Lcg) -> Vec<Frame> {
    let n = 1 + rng.below(8);
    (0..n)
        .map(|_| {
            let kind = [FrameKind::Request, FrameKind::Response, FrameKind::Event, FrameKind::Ack][rng.below(4)];
            let len = if kind == FrameKind::Ack { 0 } else { [0, 1, 2, 15, 16, 17, 40, 200][rng.below(8)] };
            let payload: Vec<u8> = (0..len).map(|_| rng.below(256) as u8).collect();
            let id = u64::from(rng.next_u32()) << rng.below(32);
            frame(kind, rng.below(4) as u8, id, &payload)
        })
        .collect()
}

/// Acceptance (WP20): every split point of 1 000 random frame sequences decodes to the same frames; additionally a
/// random multi-piece split per sequence, and `take_id` at the split point keeps all other frames in order.
#[test]
fn split_point_property_1000_sequences() {
    let mut rng = Lcg::new(20);
    let mut checked = 0usize;
    for _ in 0..1000 {
        let frames = random_frames(&mut rng);
        let bytes = bytes_of(&frames);
        for k in 0..=bytes.len() {
            let mut d = FrameDecoder::default();
            d.push(&bytes[..k]);
            let mut got = drain(&mut d);
            let need = d.need();
            assert!(need >= 1 && (k == bytes.len() || need <= bytes.len() - k), "need {need} at {k}/{}", bytes.len());
            d.push(&bytes[k..]);
            got.extend(drain(&mut d));
            assert_eq!(got, frames, "split at {k}");
            assert_eq!(d.buffered(), 0);
            checked += 1;
        }
        // Many pieces, reading exactly `need()` bytes at a time (what the plugin does).
        let mut d = FrameDecoder::default();
        let mut pos = 0;
        let mut got = Vec::new();
        while pos < bytes.len() {
            let n = d.need().min(bytes.len() - pos).min(1 + rng.below(64));
            d.push(&bytes[pos..pos + n]);
            pos += n;
            got.extend(drain(&mut d));
        }
        assert_eq!(got, frames);
        // take_id of a random response id at a random split point.
        let responses: Vec<&Frame> = frames.iter().filter(|f| f.header.kind == FrameKind::Response).collect();
        if let Some(target) = responses.first().map(|f| f.header.id) {
            let k = rng.below(bytes.len() + 1);
            let mut d = FrameDecoder::default();
            d.push(&bytes[..k]);
            let mut taken = d.take_id(target).unwrap();
            d.push(&bytes[k..]);
            if taken.is_none() {
                taken = d.take_id(target).unwrap();
            }
            let taken = taken.expect("complete response is found");
            assert_eq!(taken.header.id, target);
            let rest = drain(&mut d);
            // All other frames are kept in order; acks may be coalesced into the newest one when stashed.
            let pos = frames.iter().position(|f| *f == taken).unwrap();
            let mut expected: Vec<Frame> = frames.clone();
            expected.remove(pos);
            let non_ack =
                |v: &[Frame]| v.iter().filter(|f| f.header.kind != FrameKind::Ack).cloned().collect::<Vec<_>>();
            assert_eq!(non_ack(&rest), non_ack(&expected));
            let max_ack = |v: &[Frame]| v.iter().filter(|f| f.header.kind == FrameKind::Ack).map(|f| f.header.id).max();
            assert_eq!(d.last_ack(), max_ack(&frames));
        }
    }
    assert!(checked > 100_000, "{checked}");
}

/// Random garbage never panics and never yields a frame that was not encoded.
#[test]
fn garbage_never_panics() {
    let mut rng = Lcg::new(7);
    for _ in 0..20_000 {
        let n = rng.below(64);
        let mut b: Vec<u8> = (0..n).map(|_| rng.below(256) as u8).collect();
        if rng.below(2) == 0 && b.len() >= 3 {
            b[0] = b'G';
            b[1] = b'D';
            b[2] = 1 + rng.below(4) as u8;
        }
        let mut d = FrameDecoder::new(HEADER_LEN + rng.below(64));
        d.push(&b);
        let _ = d.need();
        for _ in 0..4 {
            match d.next_frame() {
                Ok(Some(f)) => assert!(f.payload.len() <= 64),
                Ok(None) | Err(_) => break,
            }
        }
        let _ = d.take_id(rng.below(4) as u64);
    }
}

/// `FrameDecoder::default()` accepts frames up to [`MAX_FRAME`] (a decoder limit of 0 would reject every payload).
#[test]
fn default_decoder_accepts_max_frames() {
    let payload = vec![b'x'; MAX_PAYLOAD];
    let mut d = FrameDecoder::default();
    d.push(&bytes_of(&[frame(FrameKind::Response, 0, 7, &payload)]));
    let f = d.next_frame().unwrap().unwrap();
    assert_eq!((f.header.id, f.payload.len()), (7, MAX_PAYLOAD));
    let mut big = Vec::new();
    big.extend_from_slice(
        &Header { kind: FrameKind::Response, flags: 0, len: MAX_PAYLOAD as u32 + 1, id: 8 }.to_bytes(),
    );
    d.push(&big);
    assert!(d.next_frame().is_err());
}

/// `WireLimits` defaults (also for a `hello` reply that omits them) are the §4.6 values, never 0; the client credit
/// is clamped to `[ACK_EVERY, MAX_UNACKED]` with 0 meaning the default.
#[test]
fn wire_limits_default_and_credit_clamp() {
    use crate::types::WireLimits;
    let d = WireLimits::default();
    assert_eq!(d, WireLimits::PROTOCOL);
    assert_eq!((d.max_frame, d.max_inflight, d.max_files_changed, d.max_unacked), (1 << 20, 16, 2000, 4096));
    let omitted: WireLimits = serde_json::from_str(r#"{"max_frame": 1048576}"#).unwrap();
    assert_eq!(omitted.max_unacked, MAX_UNACKED);
    let credit = |n| WireLimits { max_unacked: n, ..WireLimits::PROTOCOL }.effective_max_unacked();
    assert_eq!(credit(0), MAX_UNACKED);
    assert_eq!(credit(1), ACK_EVERY);
    assert_eq!(credit(3000), 3000);
    assert_eq!(credit(1 << 20), MAX_UNACKED);
}
