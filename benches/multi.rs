use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box as B;
use std::time::Duration;
use string_write_with_replacements::multi::*;

/// Deterministic text: lowercase letters and spaces, with one pattern token
/// roughly every `every` bytes, and as many *decoys* (a lone first byte of
/// some pattern, e.g. a bare `-` or `<`, which real text has plenty of).
fn make_input(len: usize, every: u32, pats: &[&str]) -> String {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as u32
    };
    let mut s = String::with_capacity(len + 8);
    while s.len() < len {
        let r = next();
        let k = (r / every) as usize % pats.len();
        match r % every {
            0 => s.push_str(pats[k]),
            1 => s.push(pats[k].chars().next().unwrap()),
            _ if r % 7 == 0 => s.push(' '),
            _ => s.push((b'a' + (r % 26) as u8) as char),
        }
    }
    while !s.is_char_boundary(len) {
        s.pop();
    }
    s.truncate(len.min(s.len()));
    s
}

const SIZES: &[(&str, usize, u32)] = &[
    ("16B", 16, 8),
    ("64B", 64, 16),
    ("256B", 256, 16),
    ("1KiB", 1024, 16),
    ("64KiB_dense", 64 * 1024, 16),
    ("64KiB_sparse", 64 * 1024, 2000),
];

type Cand<'a> = (&'static str, Box<dyn Fn(&mut String, &str) + 'a>);

fn general<'a, const N: usize>(p: &'a Pairs<'a, N>, aho: &'a AhoReplacer) -> Vec<Cand<'a>> {
    vec![
        ("naive_chain", Box::new(move |o, s| naive_chain(o, s, p))),
        ("DISPATCH", Box::new(move |o, s| replace_many_into(o, s, p))),
        ("memchr_scan", Box::new(move |o, s| memchr_scan(o, s, p))),
        (
            "memchr_scan_unchk",
            Box::new(move |o, s| unsafe { memchr_scan_unchecked(o, s, p) }),
        ),
        (
            "memchr_scan_bcmp_unchk",
            Box::new(move |o, s| unsafe { memchr_scan_bcmp_unchecked(o, s, p) }),
        ),
        (
            "memchr_scan_fastwrite_unchk",
            Box::new(move |o, s| unsafe { memchr_scan_fastwrite_unchecked(o, s, p) }),
        ),
        ("lut_scan", Box::new(move |o, s| lut_scan(o, s, p))),
        (
            "lut_scan_unchk",
            Box::new(move |o, s| unsafe { lut_scan_unchecked(o, s, p) }),
        ),
        ("memmem_merge", Box::new(move |o, s| memmem_merge(o, s, p))),
        (
            "memmem_merge_unchk",
            Box::new(move |o, s| unsafe { memmem_merge_unchecked(o, s, p) }),
        ),
        ("aho_per_call", Box::new(move |o, s| aho_per_call(o, s, p))),
        ("aho_prebuilt", Box::new(move |o, s| aho.write(o, s))),
    ]
}

fn same_len<'a, const N: usize>(p: &'a Pairs<'a, N>) -> Vec<Cand<'a>> {
    vec![
        (
            "patch_same_len",
            Box::new(move |o, s| patch_same_len(o, s, p)),
        ),
        (
            "patch_same_len_unchk",
            Box::new(move |o, s| unsafe { patch_same_len_unchecked(o, s, p) }),
        ),
    ]
}

fn ascii<'a, const N: usize>(p: &'a Pairs<'a, N>) -> Vec<Cand<'a>> {
    let from: [u8; N] = std::array::from_fn(|k| p[k].0.as_bytes()[0]);
    let to: [u8; N] = std::array::from_fn(|k| p[k].1.as_bytes()[0]);
    vec![
        (
            "ascii_map_many",
            Box::new(move |o, s| ascii_map_many(o, s, B(from), B(to))),
        ),
        (
            "ascii_map_many_unchk",
            Box::new(move |o, s| unsafe { ascii_map_many_unchecked(o, s, B(from), B(to)) }),
        ),
        (
            "ascii_lut_map",
            Box::new(move |o, s| ascii_lut_map(o, s, B(&from), B(&to))),
        ),
    ]
}

fn run_case<const N: usize>(c: &mut Criterion, case: &str, pairs: &Pairs<N>, extra: Vec<Cand<'_>>) {
    let aho = AhoReplacer::new(pairs);
    // Pairs go through black_box so nothing is const-folded per call site.
    let p: &Pairs<N> = B(pairs);
    let mut cands = general(p, &aho);
    cands.extend(extra);
    let pats: Vec<&str> = pairs.iter().map(|(p, _)| *p).collect();

    let mut g = c.benchmark_group(case);
    for &(size_name, len, every) in SIZES {
        let input = make_input(len, every, &pats);
        g.throughput(Throughput::Bytes(input.len() as u64));
        let mut out = String::with_capacity(input.len() * 4);
        for (label, f) in &cands {
            g.bench_with_input(
                BenchmarkId::new(*label, size_name),
                input.as_str(),
                |b, s| {
                    b.iter(|| {
                        out.clear();
                        f(&mut out, B(s));
                        B(&out);
                    })
                },
            );
        }
    }
    g.finish();
}

fn benches(c: &mut Criterion) {
    let a: Pairs<2> = [("X", "Y"), ("Q", "Z")];
    run_case(
        c,
        "A_ascii1to1_x2",
        &a,
        same_len(&a).into_iter().chain(ascii(&a)).collect(),
    );

    let b: Pairs<2> = [("<<", "«"), (">>", "»")];
    run_case(c, "B_samelen_guillemets", &b, same_len(&b));

    let arrows: Pairs<2> = [("<-", "←"), ("->", "→")];
    run_case(c, "C_arrows_x2", &arrows, vec![]);

    let arrows4: Pairs<4> = [("<-", "←"), ("->", "→"), ("<=", "⇐"), ("=>", "⇒")];
    run_case(c, "D_arrows_x4", &arrows4, vec![]);
}

criterion_group! {
    name = multi;
    config = Criterion::default()
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_millis(1000))
        .sample_size(30);
    targets = benches
}
criterion_main!(multi);
