//! WP29 Ref harness: decodes a `bazel query` output streamed on stdin the way the daemon's T1 reader does (1 MiB
//! chunks as they arrive) and prints one JSON line of statistics. Used by `tests/data/proto/t1-ref.sh`.
//!
//! ```text
//! bazel query … --output=streamed_proto     | t1_sink proto [--owned | --items]
//! bazel query … --output=streamed_jsonproto | t1_sink json
//! ```
//! `proto`: borrowed views (`StreamedProtoReader::feed_views`, every attribute iterated, no allocation); `--owned`
//! additionally builds each `QueryTarget`; `--items` is exactly the daemon's T1 path (`StreamedProtoReader::feed` into
//! owned `ProtoItem`s, `gd_daemon::index::records`). `json`: `query_out::parse_streamed_jsonproto_line` per line
//! (owned). `decode_ms` is the time spent inside the decoder (the rest of `wall_ms` is waiting for Bazel); `cpu_ms`
//! is this process's CPU time (`ps -o time=`, 10 ms resolution; decoding plus reading the pipe), the WP29 row "T1
//! decoding CPU" when summed over the shards (`daemon-e2e bench tax --decoder`).

use std::io::Read;
use std::time::{Duration, Instant};

use gd_bazel_cli::query_out::{AttrValue, parse_streamed_jsonproto_line};
use gd_bazel_cli::query_proto::{ProtoItem, ProtoRecord, StreamedProtoReader};

#[derive(Default)]
struct Stats {
    bytes: u64,
    targets: u64,
    invalid: u64,
    too_large: u64,
    attrs: u64,
    strings: u64,
    decode: Duration,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let format = args.first().map(String::as_str).unwrap_or("proto");
    let owned = args.iter().any(|a| a == "--owned");
    let items = args.iter().any(|a| a == "--items");
    let wall = Instant::now();
    let mut st = Stats::default();
    let mut stdin = std::io::stdin().lock();
    let mut chunk = vec![0u8; 1 << 20];
    match format {
        "proto" => {
            let mut r = StreamedProtoReader::native();
            let sink = |rec: ProtoRecord<'_>, st: &mut Stats| match rec {
                ProtoRecord::Target(v) => {
                    st.targets += 1;
                    if owned {
                        match v.to_target() {
                            Ok(t) => count_owned(&t.attrs, st),
                            Err(_) => st.invalid += 1,
                        }
                    } else {
                        for a in v.attrs() {
                            let Ok(a) = a else {
                                st.invalid += 1;
                                break;
                            };
                            st.attrs += 1;
                            st.strings += a.strings().filter(Result::is_ok).count() as u64;
                        }
                    }
                }
                ProtoRecord::Invalid { .. } => st.invalid += 1,
                ProtoRecord::TooLarge { .. } => st.too_large += 1,
            };
            loop {
                let n = match stdin.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        eprintln!("t1_sink: {e}");
                        std::process::exit(1);
                    }
                };
                st.bytes += n as u64;
                let t = Instant::now();
                let mut local = Stats::default();
                if items {
                    let mut out = Vec::new();
                    r.feed(chunk.get(..n).unwrap_or(&[]), &mut out);
                    count_items(&out, &mut local);
                } else {
                    r.feed_views(chunk.get(..n).unwrap_or(&[]), &mut |rec| sink(rec, &mut local));
                }
                st.decode += t.elapsed();
                merge(&mut st, &local);
            }
            let mut local = Stats::default();
            if items {
                let mut out = Vec::new();
                r.finish(&mut out);
                count_items(&out, &mut local);
            } else {
                r.finish_views(&mut |rec| sink(rec, &mut local));
            }
            merge(&mut st, &local);
        }
        "json" => {
            let mut pending: Vec<u8> = Vec::new();
            loop {
                let n = match stdin.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        eprintln!("t1_sink: {e}");
                        std::process::exit(1);
                    }
                };
                st.bytes += n as u64;
                let t = Instant::now();
                pending.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
                let end = pending.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
                for line in pending.get(..end).unwrap_or(&[]).split(|&b| b == b'\n') {
                    json_line(line, &mut st);
                }
                pending.drain(..end);
                st.decode += t.elapsed();
            }
            let t = Instant::now();
            json_line(&pending, &mut st);
            st.decode += t.elapsed();
        }
        other => {
            eprintln!("t1_sink: unknown format {other} (proto | json)");
            std::process::exit(2);
        }
    }
    let wall = wall.elapsed();
    let mbps = st.bytes as f64 / 1e6 / st.decode.as_secs_f64().max(1e-9);
    let cpu_ms = own_cpu_ms().map_or("null".to_string(), |c| format!("{c:.0}"));
    println!(
        "{{\"format\":\"{format}\",\"owned\":{},\"bytes\":{},\"targets\":{},\"invalid\":{},\"too_large\":{},\"attrs\":{},\"strings\":{},\"decode_ms\":{:.1},\"wall_ms\":{:.1},\"decode_mb_per_s\":{:.0},\"cpu_ms\":{cpu_ms}}}",
        owned || items || format == "json",
        st.bytes,
        st.targets,
        st.invalid,
        st.too_large,
        st.attrs,
        st.strings,
        st.decode.as_secs_f64() * 1e3,
        wall.as_secs_f64() * 1e3,
        mbps
    );
}

/// CPU time of this process in ms (`ps -o time=`: `[[dd-]hh:]mm:ss.ff`).
fn own_cpu_ms() -> Option<f64> {
    let out =
        std::process::Command::new("ps").args(["-o", "time=", "-p", &std::process::id().to_string()]).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r.to_string()),
        None => (0.0, s),
    };
    let mut secs = 0.0;
    for part in rest.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some((days * 86_400.0 + secs) * 1000.0)
}

/// The daemon's path: owned items (`records.rs` turns each `Target` into a `TargetRecord`).
fn count_items(items: &[ProtoItem], st: &mut Stats) {
    for i in items {
        match i {
            ProtoItem::Target(t) => {
                st.targets += 1;
                count_owned(&t.attrs, st);
            }
            ProtoItem::Invalid { .. } => st.invalid += 1,
            ProtoItem::TooLarge { .. } => st.too_large += 1,
        }
    }
}

fn merge(st: &mut Stats, l: &Stats) {
    st.targets += l.targets;
    st.invalid += l.invalid;
    st.too_large += l.too_large;
    st.attrs += l.attrs;
    st.strings += l.strings;
}

fn count_owned(attrs: &std::collections::BTreeMap<String, AttrValue>, st: &mut Stats) {
    st.attrs += attrs.len() as u64;
    for v in attrs.values() {
        if let AttrValue::Labels(l) | AttrValue::Strings(l) = v {
            st.strings += l.len() as u64;
        }
    }
}

fn json_line(line: &[u8], st: &mut Stats) {
    if line.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    match std::str::from_utf8(line).ok().map(parse_streamed_jsonproto_line) {
        Some(Ok(t)) => {
            st.targets += 1;
            count_owned(&t.attrs, st);
        }
        _ => st.invalid += 1,
    }
}
