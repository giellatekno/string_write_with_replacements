use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box as B;
use std::time::Duration;
use string_write_with_replacements::*;

const SHORT_STR_ONE_REPL: &str = "X-XX--XXX---X-X-XX--";

/// Deterministic ASCII input of `len` bytes with roughly one 'X' every
/// `every` bytes (simple LCG, so there's no dependency on `rand`).
fn make_input(len: usize, every: u32) -> String {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let r = (state >> 33) as u32;
            if r.is_multiple_of(every) {
                'X'
            } else {
                (b'a' + (r % 26) as u8) as char
            }
        })
        .collect()
}

fn inputs() -> Vec<(&'static str, String)> {
    let mut v = vec![("short20_dense", SHORT_STR_ONE_REPL.to_string())];
    for (name, len, every) in [
        ("16B_1in4", 16, 4),
        ("32B_1in4", 32, 4),
        ("64B_1in4", 64, 4),
        ("128B_1in8", 128, 8),
        ("96B_1in8", 96, 8),
        ("256B_1in8", 256, 8),
        ("1KiB_1in8", 1024, 8),
        ("64KiB_1in8", 64 * 1024, 8),
        ("64KiB_1in1000", 64 * 1024, 1000),
    ] {
        v.push((name, make_input(len, every)));
    }
    v
}

type StrFn = fn(&mut String, &str, &str, &str);

fn b(x: &str) -> u8 {
    x.as_bytes()[0]
}

/// Every candidate is called with `&str` search/replace so the benchmark
/// loop is identical; the byte-based ones extract their bytes inside the
/// closure (a couple of loads, same as what the dispatcher must do).
fn candidates(case: &str) -> Vec<(&'static str, StrFn)> {
    let mut v: Vec<(&'static str, StrFn)> = vec![
        ("naive_push", naive_push),
        ("replace_into (dispatch)", replace_into),
    ];
    match case {
        "X_to_Y" => v.extend([
            (
                "ascii_map",
                (|o, s, a, r| ascii_map(o, s, b(a), b(r))) as StrFn,
            ),
            ("ascii_map_unchecked", |o, s, a, r| unsafe {
                ascii_map_unchecked(o, s, b(a), b(r))
            }),
            ("ascii_copy_then_patch", |o, s, a, r| {
                ascii_copy_then_patch(o, s, b(a), b(r))
            }),
            ("ascii_copy_then_patch_unchecked", |o, s, a, r| unsafe {
                ascii_copy_then_patch_unchecked(o, s, b(a), b(r))
            }),
        ]),
        "X_to_abc" => v.extend([
            (
                "memchr_byte",
                (|o, s, a, r| memchr_byte(o, s, b(a), r)) as StrFn,
            ),
            ("memchr_byte_unchecked", |o, s, a, r| unsafe {
                memchr_byte_unchecked(o, s, b(a), r)
            }),
        ]),
        "XX_to_dash" => v.extend([
            ("match_indices", match_indices as StrFn),
            ("match_indices_unchecked", match_indices_unchecked),
            ("memmem", memmem),
            ("memmem_unchecked", |o, s, a, r| unsafe {
                memmem_unchecked(o, s, a, r)
            }),
        ]),
        _ => unreachable!(),
    }
    v
}

fn criterion_benchmark(c: &mut Criterion) {
    let inputs = inputs();
    for (case, search, replace) in [
        ("X_to_Y", "X", "Y"),      // 1 ASCII byte -> 1 ASCII byte
        ("X_to_abc", "X", "abc"),  // 1 ASCII byte -> anything
        ("XX_to_dash", "XX", "-"), // multi-byte needle
    ] {
        let mut g = c.benchmark_group(case);
        for (name, input) in &inputs {
            g.throughput(Throughput::Bytes(input.len() as u64));
            let mut out = String::with_capacity(input.len() * 4);
            for (label, f) in candidates(case) {
                g.bench_with_input(BenchmarkId::new(label, name), input.as_str(), |bch, s| {
                    bch.iter(|| {
                        out.clear();
                        f(&mut out, B(s), B(search), B(replace));
                        B(&out);
                    })
                });
            }
        }
        g.finish();
    }
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_millis(1500))
        .sample_size(40);
    targets = criterion_benchmark
}
criterion_main!(benches);
