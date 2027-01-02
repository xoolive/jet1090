use std::collections::BTreeMap;
use std::hint::black_box;

use criterion::{
    criterion_group, criterion_main, Criterion, SamplingMode, Throughput,
};
use rayon::prelude::*;
use rs1090::decode::{bds::infer_bds, commb::MessageProcessor};
use rs1090::prelude::{DekuContainerRead, Message};

fn decode(frame: &[u8]) {
    let result = Message::from_bytes((frame, 0));
    black_box(&result);
}

fn long_flight(c: &mut Criterion) {
    let mut bytes = Vec::new();
    let mut ranges = Vec::new();
    for line in include_str!("../data/long_flight.csv").lines() {
        let (_, beast) = line.split_once(',').unwrap();
        let payload = &beast[18..];
        let start = bytes.len();
        let end = start + payload.len() / 2;
        bytes.resize(end, 0);
        hex::decode_to_slice(payload, &mut bytes[start..end]).unwrap();
        ranges.push(start..end);
    }
    let mixed: Vec<_> = ranges.into_iter().map(|r| &bytes[r]).collect();
    assert!(!mixed.is_empty());
    for &frame in &mixed {
        Message::from_bytes((frame, 0)).unwrap();
    }

    let mut group = c.benchmark_group("long_flight");
    group.sampling_mode(SamplingMode::Flat);
    group.sample_size(20);
    group.throughput(Throughput::Elements(mixed.len() as u64));
    group.bench_function("mixed", |b| {
        b.iter(|| mixed.iter().copied().for_each(decode))
    });
    group.bench_function("parallel", |b| {
        b.iter(|| mixed.par_iter().copied().for_each(decode))
    });

    for (name, formats) in [
        ("short", &[0, 4, 5, 11][..]),
        ("df16", &[16]),
        ("df17", &[17]),
        ("df18", &[18]),
    ] {
        let subset: Vec<_> = mixed
            .iter()
            .copied()
            .filter(|frame| formats.contains(&(frame[0] >> 3)))
            .collect();
        assert!(!subset.is_empty(), "empty long_flight subset {name}");
        group.throughput(Throughput::Elements(subset.len() as u64));
        group.bench_function(name, |b| {
            b.iter(|| subset.iter().copied().for_each(decode))
        });
    }

    let commb: Vec<_> = mixed
        .iter()
        .copied()
        .filter(|frame| matches!(frame[0] >> 3, 20 | 21))
        .collect();
    assert!(!commb.is_empty());
    group.throughput(Throughput::Elements(commb.len() as u64));
    group.bench_function("commb", |b| {
        b.iter(|| commb.iter().copied().for_each(decode))
    });
    let payloads: Vec<_> = commb.iter().map(|frame| &frame[4..11]).collect();
    group.bench_function("infer_bds", |b| {
        b.iter(|| {
            for &payload in &payloads {
                black_box(infer_bds(payload, None));
            }
        })
    });

    let mut aircraft = BTreeMap::new();
    group.bench_function("commb_decode_and_sanitize", |b| {
        b.iter(|| {
            for &frame in &commb {
                let (_, mut message) = Message::from_bytes((frame, 0)).unwrap();
                MessageProcessor::new(&mut message, &mut aircraft)
                    .sanitize_commb()
                    .finish();
                black_box(&message);
            }
        })
    });
    group.finish();
}

criterion_group!(benches, long_flight);
criterion_main!(benches);
