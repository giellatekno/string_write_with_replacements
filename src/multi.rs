//! Several simultaneous replacements while writing a `&str` into a `String`.
//!
//! Semantics (all strategies except `naive_chain`): scan left to right; at
//! each position the first pair (in slice order) whose pattern matches wins,
//! its replacement is written, and scanning resumes after the match.
//! Replacements are never re-scanned. This is aho-corasick's `LeftmostFirst`.
//!
//! `naive_chain` (`s.replace(a, b).replace(c, d)...`) is *sequential*: the
//! output of one replacement can be matched by a later one. The two agree
//! whenever no replacement creates or destroys a match for a later pattern.
//!
//! Most strategies have a checked (asserts + bounds-checked slicing) and an
//! `_unchecked` flavour, sharing one implementation via `const CHECKED: bool`.
//!
//! Key fact used for soundness: the first byte of a valid UTF-8 pattern is
//! either ASCII or a UTF-8 *leading* byte, and neither can occur inside a
//! multi-byte char. So every byte-level match of a (valid UTF-8) pattern
//! starts and ends on char boundaries.

use aho_corasick::{AhoCorasick, MatchKind};
use memchr::{memchr_iter, memchr2_iter, memchr3_iter, memmem::Finder};

pub type Pairs<'a, const N: usize> = [(&'a str, &'a str); N];

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

#[inline(always)]
fn sub<const CHECKED: bool>(s: &str, a: usize, b: usize) -> &str {
    if CHECKED {
        &s[a..b]
    } else {
        // SAFETY: callers guarantee `a <= b <= s.len()` on char boundaries.
        unsafe { s.get_unchecked(a..b) }
    }
}

#[inline(always)]
fn tail<const CHECKED: bool>(h: &[u8], i: usize) -> &[u8] {
    if CHECKED {
        &h[i..]
    } else {
        // SAFETY: callers guarantee `i <= h.len()`.
        unsafe { h.get_unchecked(i..) }
    }
}

/// First byte of a pattern.
#[inline(always)]
fn first<const CHECKED: bool>(p: &str) -> u8 {
    if CHECKED {
        p.as_bytes()[0]
    } else {
        // SAFETY: callers guarantee non-empty patterns.
        unsafe { *p.as_bytes().get_unchecked(0) }
    }
}

/// Distinct first bytes of the patterns, and how many there are.
#[inline(always)]
fn first_bytes<const CHECKED: bool, const N: usize>(pairs: &Pairs<N>) -> ([u8; N], usize) {
    let mut fb = [0u8; N];
    let mut n = 0;
    for (p, _) in pairs {
        let b = first::<CHECKED>(p);
        if !fb[..n].contains(&b) {
            fb[n] = b;
            n += 1;
        }
    }
    (fb, n)
}

#[inline(always)]
fn assert_non_empty<const N: usize>(pairs: &Pairs<N>) {
    assert!(pairs.iter().all(|(p, _)| !p.is_empty()), "empty pattern");
}

/// A pattern of <= 8 bytes packed into a little-endian `u64` + mask, so a
/// candidate can be verified with one load + xor + and, instead of a call
/// to `bcmp` per pattern (which is what `starts_with` compiles to).
#[derive(Clone, Copy)]
struct Packed {
    word: u64,
    mask: u64,
    small: bool,
}

#[inline(always)]
fn pack<const N: usize>(pairs: &Pairs<N>) -> [Packed; N] {
    std::array::from_fn(|k| {
        let p = pairs[k].0.as_bytes();
        if p.len() <= 8 {
            let mask = if p.len() == 8 {
                u64::MAX
            } else {
                (1u64 << (8 * p.len())) - 1
            };
            Packed {
                word: le_word(p),
                mask,
                small: true,
            }
        } else {
            Packed {
                word: 0,
                mask: 0,
                small: false,
            }
        }
    })
}

/// Little-endian packing of up to 8 bytes. A shift loop rather than
/// `buf[..len].copy_from_slice(p)`, which is a `memcpy` call (runtime len).
#[inline(always)]
fn le_word(p: &[u8]) -> u64 {
    let mut w = 0u64;
    for (j, &b) in p.iter().take(8).enumerate() {
        w |= (b as u64) << (8 * j);
    }
    w
}

/// Pick the first pair whose pattern is a prefix of `rest`.
#[inline(always)]
fn which<const N: usize>(rest: &[u8], pairs: &Pairs<N>, packed: &[Packed; N]) -> Option<usize> {
    if let Some(w) = rest.first_chunk::<8>() {
        let w = u64::from_le_bytes(*w);
        (0..N).find(|&k| {
            let pk = packed[k];
            if pk.small {
                (w ^ pk.word) & pk.mask == 0
            } else {
                rest.starts_with(pairs[k].0.as_bytes())
            }
        })
    } else {
        // Last < 8 bytes of the input.
        (0..N).find(|&k| rest.starts_with(pairs[k].0.as_bytes()))
    }
}

/// The old verifier, kept to measure against: `starts_with` per pattern.
#[inline(always)]
fn which_bcmp<const N: usize>(rest: &[u8], pairs: &Pairs<N>) -> Option<usize> {
    (0..N).find(|&k| rest.starts_with(pairs[k].0.as_bytes()))
}

/// Core loop: for each candidate position (ascending), try the patterns in
/// order; on a match, flush the gap, write the replacement, skip the match.
#[inline(always)]
fn scan<const CHECKED: bool, const PACKED: bool, const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
    cands: impl Iterator<Item = usize>,
) {
    let h = s.as_bytes();
    let packed = pack(pairs);
    let mut last = 0;
    for i in cands {
        if i < last {
            continue; // inside the previous match
        }
        let rest = tail::<CHECKED>(h, i);
        let hit = if PACKED {
            which(rest, pairs, &packed)
        } else {
            which_bcmp(rest, pairs)
        };
        if let Some(k) = hit {
            // `i` is a candidate first byte => char boundary (see module docs);
            // `last` is the end of a valid UTF-8 match => char boundary.
            out.push_str(sub::<CHECKED>(s, last, i));
            out.push_str(pairs[k].1);
            last = i + pairs[k].0.len();
        }
    }
    out.push_str(sub::<CHECKED>(s, last, s.len()));
}

// ---------------------------------------------------------------------------
// Baselines
// ---------------------------------------------------------------------------

/// `s.replace(a, b).replace(c, d)...` then `push_str`. Sequential semantics!
pub fn naive_chain<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    let mut cur = std::borrow::Cow::Borrowed(s);
    for (p, r) in pairs {
        // `*p`: a `&&str` pattern misses std's ASCII fast path in `replace`.
        cur = cur.replace(*p, r).into();
    }
    out.push_str(&cur);
}

/// A prebuilt aho-corasick automaton: amortizes the build over many calls.
pub struct AhoReplacer {
    ac: AhoCorasick,
    reps: Vec<String>,
}

impl AhoReplacer {
    pub fn new(pairs: &[(&str, &str)]) -> Self {
        let ac = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostFirst)
            .build(pairs.iter().map(|(p, _)| p))
            .expect("valid patterns");
        let reps = pairs.iter().map(|(_, r)| r.to_string()).collect();
        Self { ac, reps }
    }

    pub fn write(&self, out: &mut String, s: &str) {
        self.ac.replace_all_with(s, out, |m, _, dst| {
            dst.push_str(&self.reps[m.pattern().as_usize()]);
            true
        });
    }
}

/// Build an aho-corasick automaton per call (the "setup used once" case).
pub fn aho_per_call<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    AhoReplacer::new(pairs).write(out, s)
}

// ---------------------------------------------------------------------------
// Strategy: memchr / memchr2 / memchr3 on the distinct first bytes, verify
// ---------------------------------------------------------------------------

#[inline(always)]
fn memchr_scan_impl<const CHECKED: bool, const PACKED: bool, const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    if CHECKED {
        assert_non_empty(pairs);
    }
    out.reserve(s.len());
    let (fb, n) = first_bytes::<CHECKED, N>(pairs);
    let h = s.as_bytes();
    match n {
        0 => out.push_str(s),
        1 => scan::<CHECKED, PACKED, N>(out, s, pairs, memchr_iter(fb[0], h)),
        2 => scan::<CHECKED, PACKED, N>(out, s, pairs, memchr2_iter(fb[0], fb[1], h)),
        3 => scan::<CHECKED, PACKED, N>(out, s, pairs, memchr3_iter(fb[0], fb[1], fb[2], h)),
        _ => lut_scan_impl::<CHECKED, PACKED, N>(out, s, pairs),
    }
}

/// memchr{,2,3} over the patterns' distinct first bytes (falls back to the
/// LUT scan when there are more than 3), then verify each candidate.
pub fn memchr_scan<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    memchr_scan_impl::<true, true, N>(out, s, pairs)
}

/// # Safety
/// Every pattern must be non-empty.
pub unsafe fn memchr_scan_unchecked<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    memchr_scan_impl::<false, true, N>(out, s, pairs)
}

/// Append `h[a..b]` to `v`. Gaps of <= 16 bytes are copied as one fixed-size
/// 16-byte block (two vector moves, no `memcpy` call) when 16 bytes are
/// readable from `h[a..]` and writable in `v`'s spare capacity; `set_len`
/// then keeps only the real bytes.
///
/// # Safety
/// `a <= b <= h.len()`.
#[inline(always)]
unsafe fn push_gap(v: &mut Vec<u8>, h: &[u8], a: usize, b: usize) {
    let n = b - a;
    let len = v.len();
    if n <= 16 && h.len() - a >= 16 && v.capacity() - len >= 16 {
        // SAFETY: 16 bytes readable at `h[a..]`, 16 writable at `v[len..]`.
        unsafe {
            std::ptr::copy_nonoverlapping(h.as_ptr().add(a), v.as_mut_ptr().add(len), 16);
            v.set_len(len + n);
        }
    } else {
        v.extend_from_slice(unsafe { h.get_unchecked(a..b) });
    }
}

/// Append a replacement; <= 8 bytes are written as one unaligned `u64` store.
#[inline(always)]
fn push_rep(v: &mut Vec<u8>, word: u64, r: &[u8]) {
    let len = v.len();
    if r.len() <= 8 && v.capacity() - len >= 8 {
        // SAFETY: 8 writable bytes in spare capacity; only `r.len()` kept.
        unsafe {
            v.as_mut_ptr()
                .add(len)
                .cast::<u64>()
                .write_unaligned(word.to_le());
            v.set_len(len + r.len());
        }
    } else {
        v.extend_from_slice(r);
    }
}

/// Like `scan::<false, true, N>`, but writes through `push_gap`/`push_rep`.
///
/// # Safety
/// Every pattern must be non-empty.
#[inline(always)]
unsafe fn scan_fastwrite<const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
    cands: impl Iterator<Item = usize>,
) {
    let h = s.as_bytes();
    let packed = pack(pairs);
    let reps: [u64; N] = std::array::from_fn(|k| le_word(pairs[k].1.as_bytes()));
    // SAFETY: we only append complete, char-aligned pieces of `s` and
    // complete replacement strings (see module docs), so `out` stays UTF-8.
    let v = unsafe { out.as_mut_vec() };
    v.reserve(s.len() + 16);
    let mut last = 0;
    for i in cands {
        if i < last {
            continue;
        }
        if let Some(k) = which(unsafe { h.get_unchecked(i..) }, pairs, &packed) {
            unsafe { push_gap(v, h, last, i) };
            push_rep(v, reps[k], pairs[k].1.as_bytes());
            last = i + pairs[k].0.len();
        }
    }
    v.extend_from_slice(unsafe { h.get_unchecked(last..) });
}

/// [`memchr_scan_unchecked`] plus "fast writes": short gaps and short
/// replacements are stored with fixed-size (over-)writes into spare
/// capacity instead of `memcpy` calls.
///
/// # Safety
/// Every pattern must be non-empty.
pub unsafe fn memchr_scan_fastwrite_unchecked<const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    let (fb, n) = first_bytes::<false, N>(pairs);
    let h = s.as_bytes();
    unsafe {
        match n {
            0 => out.push_str(s),
            1 => scan_fastwrite(out, s, pairs, memchr_iter(fb[0], h)),
            2 => scan_fastwrite(out, s, pairs, memchr2_iter(fb[0], fb[1], h)),
            3 => scan_fastwrite(out, s, pairs, memchr3_iter(fb[0], fb[1], fb[2], h)),
            _ => {
                let mut lut = [false; 256];
                for (p, _) in pairs {
                    lut[first::<false>(p) as usize] = true;
                }
                let cands = h
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| lut[**b as usize])
                    .map(|(i, _)| i);
                scan_fastwrite(out, s, pairs, cands)
            }
        }
    }
}

/// [`memchr_scan_unchecked`], but verifying candidates with `starts_with`
/// (a `bcmp` call per pattern) instead of the packed-word compare.
///
/// # Safety
/// Every pattern must be non-empty.
pub unsafe fn memchr_scan_bcmp_unchecked<const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    memchr_scan_impl::<false, false, N>(out, s, pairs)
}

// ---------------------------------------------------------------------------
// Strategy: 256-entry first-byte lookup table, scalar scan, verify
// ---------------------------------------------------------------------------

#[inline(always)]
fn lut_scan_impl<const CHECKED: bool, const PACKED: bool, const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    if CHECKED {
        assert_non_empty(pairs);
    }
    out.reserve(s.len());
    let mut lut = [false; 256];
    for (p, _) in pairs {
        lut[first::<CHECKED>(p) as usize] = true;
    }
    let cands = s
        .as_bytes()
        .iter()
        .enumerate()
        .filter(|(_, b)| lut[**b as usize])
        .map(|(i, _)| i);
    scan::<CHECKED, PACKED, N>(out, s, pairs, cands)
}

/// Byte-at-a-time scan with a first-byte lookup table, then verify.
/// Works for any number of distinct first bytes.
pub fn lut_scan<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    lut_scan_impl::<true, true, N>(out, s, pairs)
}

/// # Safety
/// Every pattern must be non-empty.
pub unsafe fn lut_scan_unchecked<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    lut_scan_impl::<false, true, N>(out, s, pairs)
}

// ---------------------------------------------------------------------------
// Strategy: one memmem Finder per pattern, merge the match streams
// ---------------------------------------------------------------------------

#[inline(always)]
fn memmem_merge_impl<const CHECKED: bool, const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    if CHECKED {
        assert_non_empty(pairs);
    }
    if N == 0 {
        return out.push_str(s);
    }
    out.reserve(s.len());
    let h = s.as_bytes();
    let finders: [Finder; N] = std::array::from_fn(|k| Finder::new(pairs[k].0.as_bytes()));
    let find_from = |k: usize, from: usize| -> usize {
        finders[k]
            .find(tail::<CHECKED>(h, from))
            .map_or(usize::MAX, |x| x + from)
    };
    let mut next: [usize; N] = std::array::from_fn(|k| find_from(k, 0));
    let mut last = 0;
    loop {
        // Leftmost match; ties go to the earliest pair.
        let mut k = 0;
        for j in 1..N {
            if next[j] < next[k] {
                k = j;
            }
        }
        let i = next[k];
        if i == usize::MAX {
            break;
        }
        out.push_str(sub::<CHECKED>(s, last, i));
        out.push_str(pairs[k].1);
        last = i + pairs[k].0.len();
        // Re-search (from `last`) every stream whose next match was consumed
        // or overlapped. Re-searching, not iterating, keeps self-overlapping
        // patterns correct (e.g. "aa" in "aaa" after a match at 0..1).
        for (j, n) in next.iter_mut().enumerate() {
            if *n < last {
                *n = find_from(j, last);
            }
        }
    }
    out.push_str(sub::<CHECKED>(s, last, s.len()));
}

/// One SIMD `memmem::Finder` per pattern, merging their match streams.
pub fn memmem_merge<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    memmem_merge_impl::<true, N>(out, s, pairs)
}

/// # Safety
/// Every pattern must be non-empty.
pub unsafe fn memmem_merge_unchecked<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    memmem_merge_impl::<false, N>(out, s, pairs)
}

// ---------------------------------------------------------------------------
// Strategy: same-length replacements -> memcpy everything, patch in place
// ---------------------------------------------------------------------------

#[inline(always)]
fn patch<const CHECKED: bool, const N: usize>(
    dst: &mut [u8],
    h: &[u8],
    pairs: &Pairs<N>,
    cands: impl Iterator<Item = usize>,
) {
    let packed = pack(pairs);
    let reps: [u64; N] = std::array::from_fn(|k| le_word(pairs[k].1.as_bytes()));
    let mut last = 0;
    for i in cands {
        if i < last {
            continue;
        }
        if let Some(k) = which(tail::<CHECKED>(h, i), pairs, &packed) {
            let r = pairs[k].1.as_bytes();
            let pk = packed[k];
            // Fast path: read-modify-write the 8 bytes at `i`, blending the
            // replacement in under the pattern's mask (same length!). A
            // fixed-size access, so no `memcpy` call.
            if pk.small && dst.len() - i >= 8 {
                let w8: &mut [u8; 8] = if CHECKED {
                    dst[i..].first_chunk_mut::<8>().unwrap()
                } else {
                    // SAFETY: `i + 8 <= dst.len()` checked just above.
                    unsafe { &mut *dst.as_mut_ptr().add(i).cast::<[u8; 8]>() }
                };
                let w = u64::from_le_bytes(*w8);
                *w8 = ((w & !pk.mask) | reps[k]).to_le_bytes();
            } else if CHECKED {
                dst[i..i + r.len()].copy_from_slice(r);
            } else {
                // SAFETY: the pattern (same length as `r`) matched at `i`, so
                // `i + r.len() <= h.len() == dst.len()`.
                unsafe {
                    std::ptr::copy_nonoverlapping(r.as_ptr(), dst.as_mut_ptr().add(i), r.len())
                };
            }
            last = i + r.len();
        }
    }
}

#[inline(always)]
fn patch_same_len_impl<const CHECKED: bool, const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    if CHECKED {
        assert_non_empty(pairs);
        assert!(
            pairs.iter().all(|(p, r)| p.len() == r.len()),
            "lengths differ"
        );
    }
    let start = out.len();
    out.push_str(s);
    let (fb, n) = first_bytes::<CHECKED, N>(pairs);
    let h = s.as_bytes();
    // SAFETY: each patch overwrites a complete, char-aligned match with a
    // valid UTF-8 replacement of the same length, so `out` stays UTF-8.
    let v = unsafe { out.as_mut_vec() };
    let dst = if CHECKED {
        &mut v[start..]
    } else {
        unsafe { v.get_unchecked_mut(start..) }
    };
    match n {
        0 => {}
        1 => patch::<CHECKED, N>(dst, h, pairs, memchr_iter(fb[0], h)),
        2 => patch::<CHECKED, N>(dst, h, pairs, memchr2_iter(fb[0], fb[1], h)),
        3 => patch::<CHECKED, N>(dst, h, pairs, memchr3_iter(fb[0], fb[1], fb[2], h)),
        _ => {
            let mut lut = [false; 256];
            for (p, _) in pairs {
                lut[first::<CHECKED>(p) as usize] = true;
            }
            let cands = h
                .iter()
                .enumerate()
                .filter(|(_, b)| lut[**b as usize])
                .map(|(i, _)| i);
            patch::<CHECKED, N>(dst, h, pairs, cands)
        }
    }
}

/// For pairs where `pattern.len() == replacement.len()` (e.g. `"<<"` ->
/// `"«"`, both 2 bytes): `push_str` the whole input (memcpy), then
/// overwrite only the matches in place.
pub fn patch_same_len<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    patch_same_len_impl::<true, N>(out, s, pairs)
}

/// # Safety
/// Every pattern must be non-empty and as long (in bytes) as its replacement.
pub unsafe fn patch_same_len_unchecked<const N: usize>(
    out: &mut String,
    s: &str,
    pairs: &Pairs<N>,
) {
    patch_same_len_impl::<false, N>(out, s, pairs)
}

// ---------------------------------------------------------------------------
// Strategy: several ASCII byte -> ASCII byte at once
// ---------------------------------------------------------------------------

/// Branchless select chain per byte; with `N` known at compile time this
/// unrolls and vectorizes (N compares + blends per 16/32 bytes).
pub fn ascii_map_many<const N: usize>(out: &mut String, s: &str, from: [u8; N], to: [u8; N]) {
    assert!(from.iter().chain(&to).all(u8::is_ascii));
    // SAFETY: just asserted.
    unsafe { ascii_map_many_unchecked(out, s, from, to) }
}

/// # Safety
/// All bytes in `from` and `to` must be ASCII.
pub unsafe fn ascii_map_many_unchecked<const N: usize>(
    out: &mut String,
    s: &str,
    from: [u8; N],
    to: [u8; N],
) {
    // SAFETY: ASCII -> ASCII byte swaps of valid UTF-8 stay valid UTF-8.
    let v = unsafe { out.as_mut_vec() };
    // `move`: capture the arrays by value. Captured by reference, an
    // out-of-line `spec_extend` sees only pointers, must assume writes to
    // `v` may alias them, reloads them per byte and doesn't vectorize.
    v.extend(s.as_bytes().iter().map(move |&b| {
        let mut o = b;
        // Reverse, so that the earliest pair wins if `from` has duplicates.
        for k in (0..N).rev() {
            o = if b == from[k] { to[k] } else { o };
        }
        o
    }));
}

/// 256-entry translation table (any number of pairs, but a table lookup
/// per byte is a gather, which doesn't vectorize well).
pub fn ascii_lut_map(out: &mut String, s: &str, from: &[u8], to: &[u8]) {
    assert!(from.len() == to.len() && from.iter().chain(to).all(u8::is_ascii));
    let mut t: [u8; 256] = std::array::from_fn(|i| i as u8);
    for (&f, &r) in from.iter().zip(to).rev() {
        t[f as usize] = r;
    }
    // SAFETY: ASCII -> ASCII byte swaps of valid UTF-8 stay valid UTF-8.
    let v = unsafe { out.as_mut_vec() };
    v.extend(s.as_bytes().iter().map(move |&b| t[b as usize]));
}

// ---------------------------------------------------------------------------
// Dispatcher
// ---------------------------------------------------------------------------

/// Pick the fastest strategy for the shapes of `pairs`:
/// - every pair 1 ASCII byte -> 1 ASCII byte: vectorized select chain
/// - every pair same length: memcpy the input, patch matches in place
/// - otherwise: memchr{,2,3} (or LUT) candidates + packed verify + fast writes
///
/// Input length doesn't change the choice: the winners above were also the
/// winners (or within noise) at every size measured, 16 B .. 64 KiB.
///
/// Panics if a pattern is empty.
pub fn replace_many_into<const N: usize>(out: &mut String, s: &str, pairs: &Pairs<N>) {
    assert_non_empty(pairs);
    let ascii_1to1 = pairs.iter().all(|(p, r)| {
        p.len() == 1 && r.len() == 1 && p.as_bytes()[0].is_ascii() && r.as_bytes()[0].is_ascii()
    });
    // SAFETY (all arms): preconditions checked above / in the arm condition.
    unsafe {
        if ascii_1to1 {
            let from: [u8; N] = std::array::from_fn(|k| pairs[k].0.as_bytes()[0]);
            let to: [u8; N] = std::array::from_fn(|k| pairs[k].1.as_bytes()[0]);
            ascii_map_many_unchecked(out, s, from, to)
        } else if pairs.iter().all(|(p, r)| p.len() == r.len()) {
            patch_same_len_unchecked(out, s, pairs)
        } else {
            memchr_scan_fastwrite_unchecked(out, s, pairs)
        }
    }
}

// ---------------------------------------------------------------------------
// Concrete N = 2 instances, so `cargo asm` has something to show.
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub mod probes {
    use super::*;
    #[inline(never)]
    pub fn memchr_scan_2(o: &mut String, s: &str, p: &Pairs<2>) {
        memchr_scan(o, s, p)
    }
    #[inline(never)]
    pub fn memchr_scan_unchecked_2(o: &mut String, s: &str, p: &Pairs<2>) {
        unsafe { memchr_scan_unchecked(o, s, p) }
    }
    #[inline(never)]
    pub fn memchr_scan_fastwrite_unchecked_2(o: &mut String, s: &str, p: &Pairs<2>) {
        unsafe { memchr_scan_fastwrite_unchecked(o, s, p) }
    }
    #[inline(never)]
    pub fn patch_same_len_2(o: &mut String, s: &str, p: &Pairs<2>) {
        patch_same_len(o, s, p)
    }
    #[inline(never)]
    pub fn patch_same_len_unchecked_2(o: &mut String, s: &str, p: &Pairs<2>) {
        unsafe { patch_same_len_unchecked(o, s, p) }
    }
    #[inline(never)]
    pub fn memmem_merge_2(o: &mut String, s: &str, p: &Pairs<2>) {
        memmem_merge(o, s, p)
    }
    #[inline(never)]
    pub fn memmem_merge_unchecked_2(o: &mut String, s: &str, p: &Pairs<2>) {
        unsafe { memmem_merge_unchecked(o, s, p) }
    }
    #[inline(never)]
    pub fn replace_many_into_2(o: &mut String, s: &str, p: &Pairs<2>) {
        replace_many_into(o, s, p)
    }
    #[inline(never)]
    pub fn ascii_map_many_2(o: &mut String, s: &str, f: [u8; 2], t: [u8; 2]) {
        ascii_map_many(o, s, f, t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Slow, obviously-correct leftmost-first simultaneous replacement.
    fn reference(s: &str, pairs: &[(&str, &str)]) -> String {
        let mut out = String::new();
        let mut i = 0;
        'outer: while i < s.len() {
            for (p, r) in pairs {
                if s[i..].starts_with(p) {
                    out.push_str(r);
                    i += p.len();
                    continue 'outer;
                }
            }
            let c = s[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
        out
    }

    const INPUTS: &[&str] = &[
        "",
        "plain text, nothing to see",
        "a <- b -> c",
        "<->",
        "-<-->>--<<-",
        "<<>><<<>>>«»",
        "<=> => <= <- -> ==> <<=",
        "XQ-XXQQ-éX-Qé",
        "aaaa",
        "é<-é->é ←→ ✓",
        "-",
        "<",
        "x arrow-left-long y arrow-left-lon 12345678 1234567 _12345678",
        "padding padding <- padding -> padding padding ->",
    ];

    fn check<const N: usize>(
        name: &str,
        pairs: &Pairs<N>,
        f: impl Fn(&mut String, &str, &Pairs<N>),
    ) {
        for s in INPUTS {
            let mut out = String::from("p:");
            f(&mut out, s, pairs);
            assert_eq!(
                out,
                format!("p:{}", reference(s, pairs)),
                "{name} {pairs:?} on {s:?}"
            );
        }
    }

    fn check_general<const N: usize>(pairs: &Pairs<N>) {
        check("memchr_scan", pairs, memchr_scan);
        check("memchr_scan_unchecked", pairs, |o, s, p| unsafe {
            memchr_scan_unchecked(o, s, p)
        });
        check("memchr_scan_bcmp_unchecked", pairs, |o, s, p| unsafe {
            memchr_scan_bcmp_unchecked(o, s, p)
        });
        check("memchr_scan_fastwrite_unchecked", pairs, |o, s, p| unsafe {
            memchr_scan_fastwrite_unchecked(o, s, p)
        });
        check("lut_scan", pairs, lut_scan);
        check("lut_scan_unchecked", pairs, |o, s, p| unsafe {
            lut_scan_unchecked(o, s, p)
        });
        check("memmem_merge", pairs, memmem_merge);
        check("memmem_merge_unchecked", pairs, |o, s, p| unsafe {
            memmem_merge_unchecked(o, s, p)
        });
        check("aho_per_call", pairs, aho_per_call);
        check("replace_many_into", pairs, replace_many_into);
    }

    #[test]
    fn arrows() {
        check_general(&[("<-", "←"), ("->", "→")]);
    }

    #[test]
    fn four_arrows_shared_first_byte() {
        check_general(&[("<-", "←"), ("->", "→"), ("<=", "⇐"), ("=>", "⇒")]);
    }

    #[test]
    fn priority_and_overlap() {
        // "aa" before "a": leftmost-first picks by order, not by length.
        check_general(&[("aa", "1"), ("a", "2")]);
        check_general(&[("a", "2"), ("aa", "1")]);
        check_general(&[("<", "LT"), ("<-", "←")]);
        // Five distinct first bytes -> memchr_scan falls back to LUT.
        check_general(&[("a", "A"), ("b", "B"), ("<", "["), ("-", "_"), ("é", "e")]);
        // > 8 bytes (starts_with fallback), exactly 8 bytes (full mask).
        check_general(&[
            ("arrow-left-long", "←"),
            ("12345678", "#"),
            ("1234567", "%"),
        ]);
        check_general(&[("1234567", "%"), ("12345678", "#")]);
        // Non-ASCII patterns.
        check_general(&[("é", "e"), ("←", "<-")]);
    }

    #[test]
    fn same_len() {
        let pairs = [("<<", "«"), (">>", "»")];
        check("patch_same_len", &pairs, patch_same_len);
        check("patch_same_len_unchecked", &pairs, |o, s, p| unsafe {
            patch_same_len_unchecked(o, s, p)
        });
        check_general(&pairs);
        let pairs = [("X", "Y"), ("Q", "Z"), ("é", "è"), ("-", "+")];
        check("patch_same_len 4", &pairs, patch_same_len);
        check_general(&pairs);
    }

    #[test]
    fn ascii_many() {
        let pairs = [("X", "Y"), ("Q", "Z")];
        check("ascii_map_many", &pairs, |o, s, _| {
            ascii_map_many(o, s, *b"XQ", *b"YZ")
        });
        check("ascii_lut_map", &pairs, |o, s, _| {
            ascii_lut_map(o, s, b"XQ", b"YZ")
        });
        check("patch_same_len", &pairs, patch_same_len);
        check_general(&pairs);
        // Duplicate source byte: the first pair wins.
        let dup = [("X", "1"), ("X", "2")];
        check("ascii_map_many dup", &dup, |o, s, _| {
            ascii_map_many(o, s, *b"XX", *b"12")
        });
        check("ascii_lut_map dup", &dup, |o, s, _| {
            ascii_lut_map(o, s, b"XX", b"12")
        });
    }

    #[test]
    fn naive_chain_differs_when_replacements_cascade() {
        let mut out = String::new();
        naive_chain(&mut out, "a", &[("a", "b"), ("b", "c")]);
        assert_eq!(out, "c");
        assert_eq!(reference("a", &[("a", "b"), ("b", "c")]), "b");
    }

    #[test]
    #[should_panic(expected = "lengths differ")]
    fn patch_same_len_rejects_mismatch() {
        patch_same_len(&mut String::new(), "<-", &[("<-", "←"), ("->", "→")]);
    }
}
