//! Timing tests (`#[ignore]`d `perf_*`, run by `scripts/perf.sh` in release; each asserts 3× its budget, CI kind).

use crate::frame::FrameDecoder;
use crate::methods as m;
use crate::*;
use gd_core::testutil::Lcg;
use std::time::Instant;

/// A `target.search` page of ≈ 64 KiB (the Search class maximum) with 50-byte labels.
fn search_page_payload() -> (Vec<u8>, usize) {
    let mut items = Vec::new();
    let mut i = 0;
    loop {
        let label = format!("//services/payments/ledger/internal/impl{:04}:server_{:05}", i % 997, i);
        items.push(SearchHitWire {
            target: TargetBriefWire {
                label: label.clone(),
                kind: if i % 5 == 0 { "java_test".into() } else { "java_binary".into() },
                flags: 2 | 64,
                build_file: Some(format!("{}/BUILD.bazel", label.trim_start_matches("//").split(':').next().unwrap())),
                line: Some(10 + i as u32),
            },
            score: (i % 5) as u32,
            matched: vec![(40, 46)],
        });
        let page =
            Page { items: items.clone(), next: Some("c:42:x".into()), total: Some(100_000), ..Default::default() };
        let mut out = Vec::new();
        match encode_reply::<m::TargetSearch>(1, ReplyMeta { g: 42, ag: 7, e: 118 }, 0, &page, &mut out) {
            Ok(_) => {}
            Err(ProtoError::TooLarge { .. }) => {
                items.pop();
                let page = Page {
                    items: items.clone(),
                    next: Some("c:42:x".into()),
                    total: Some(100_000),
                    ..Default::default()
                };
                let mut out = Vec::new();
                encode_reply::<m::TargetSearch>(1, ReplyMeta { g: 42, ag: 7, e: 118 }, 0, &page, &mut out).unwrap();
                return (out, items.len());
            }
            Err(e) => panic!("{e:?}"),
        }
        i += 1;
    }
}

/// WP20 acceptance: decoding a 64 KiB `Page<SearchHit>` takes ≤ 1 ms native (asserted at 3×).
#[test]
#[ignore]
fn perf_decode_search_page() {
    let (frame_bytes, n) = search_page_payload();
    assert!(frame_bytes.len() > 60 * 1024, "{}", frame_bytes.len());
    let iters = 300;
    // Warm-up.
    let mut d = FrameDecoder::default();
    d.push(&frame_bytes);
    let f = d.next_frame().unwrap().unwrap();
    let (_, page) = decode_reply_payload::<m::TargetSearch>(&f.payload).unwrap();
    assert_eq!(page.unwrap().items.len(), n);
    let mut best = u128::MAX;
    let mut total = 0u128;
    for _ in 0..iters {
        let t = Instant::now();
        let mut d = FrameDecoder::default();
        d.push(&frame_bytes);
        let f = d.next_frame().unwrap().unwrap();
        let (_, page) = decode_reply_payload::<m::TargetSearch>(&f.payload).unwrap();
        let page = page.unwrap();
        // The plugin converts the wire copy to the gd-index type (part of the client-side cost).
        let page: gd_index::Page<gd_index::SearchHit> = page.into();
        std::hint::black_box(page);
        let us = t.elapsed().as_micros();
        best = best.min(us);
        total += us;
    }
    let mean = total / iters;
    println!(
        "perf_decode_search_page: {} B, {n} hits: mean {mean} µs, best {best} µs (budget 1000 µs, asserted 3000 µs)",
        frame_bytes.len()
    );
    assert!(mean <= 3000, "mean {mean} µs");
}

/// Encoding the same page on the daemon side (for the record; budget shared with the request overhead of WP22).
#[test]
#[ignore]
fn perf_encode_search_page() {
    let (frame_bytes, _) = search_page_payload();
    let mut d = FrameDecoder::default();
    d.push(&frame_bytes);
    let f = d.next_frame().unwrap().unwrap();
    let page = decode_reply_payload::<m::TargetSearch>(&f.payload).unwrap().1.unwrap();
    let iters = 300;
    let t = Instant::now();
    let mut out = Vec::with_capacity(frame_bytes.len());
    for _ in 0..iters {
        out.clear();
        encode_reply::<m::TargetSearch>(1, ReplyMeta::default(), 0, &page, &mut out).unwrap();
    }
    let mean = t.elapsed().as_micros() / iters;
    println!("perf_encode_search_page: {} B: mean {mean} µs", out.len());
    assert!(mean <= 3000, "mean {mean} µs");
}

/// §13.1: decoder fuzzing with a deterministic rng, 10⁶ cases (random bytes, valid frames with corrupted bytes, and
/// random splits). Never panics; valid prefixes decode.
#[test]
#[ignore]
fn perf_decoder_fuzz_1m() {
    let mut rng = Lcg::new(0x6764);
    let t = Instant::now();
    let mut frames_seen = 0u64;
    let mut errors = 0u64;
    for case in 0..1_000_000u32 {
        let mut b = Vec::new();
        match case % 3 {
            0 => b.extend((0..rng.below(48)).map(|_| rng.below(256) as u8)),
            _ => {
                let len = rng.below(40);
                let payload: Vec<u8> = (0..len).map(|_| rng.below(256) as u8).collect();
                let kind = [FrameKind::Request, FrameKind::Response, FrameKind::Event, FrameKind::Ack][rng.below(4)];
                frame::encode(kind, 0, u64::from(rng.next_u32()), &payload, &mut b).unwrap();
                if case % 3 == 2 && !b.is_empty() {
                    let i = rng.below(b.len());
                    b[i] = rng.below(256) as u8;
                }
            }
        }
        let mut d = FrameDecoder::new(16 + 64);
        let cut = rng.below(b.len() + 1);
        d.push(&b[..cut]);
        let _ = d.need();
        let mut res = d.next_frame();
        d.push(&b[cut..]);
        if let Ok(None) = res {
            res = d.next_frame();
        }
        match res {
            Ok(Some(_)) => frames_seen += 1,
            Ok(None) => {}
            Err(_) => errors += 1,
        }
        let _ = d.take_id(1);
        let _ = d.buffered();
    }
    let ms = t.elapsed().as_millis();
    println!("perf_decoder_fuzz_1m: 10^6 cases in {ms} ms ({frames_seen} frames, {errors} errors)");
    assert!(frames_seen > 500_000);
}
