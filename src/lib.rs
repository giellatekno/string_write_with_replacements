//! Write `s` into `out` while replacing occurrences of `search` with `replace`,
//! without allocating a temporary `String`.
//!
//! Each strategy comes in two flavours:
//! - a checked one (safe API, asserts preconditions, bounds-checked slicing)
//! - an `_unchecked` one (no asserts, `get_unchecked` slicing)
//!
//! [`replace_into`] inspects the shapes of `search`/`replace` and picks the
//! fastest strategy, calling the `_unchecked` variant since it has already
//! verified the preconditions itself.
//!
//! [`multi::replace_many_into`] does the same for several `(search,
//! replace)` pairs at once, and [`ReplaceWriter`] wraps a `String` as a
//! [`std::fmt::Write`] that runs everything written to it through
//! [`replace_into`] (handy for `write!`-ing a `Display` value).

pub mod multi;

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

use std::fmt::Write;

// ---------------------------------------------------------------------------
// Baselines
// ---------------------------------------------------------------------------

/// The naive approach: `str::replace` into a temporary, then `write!` it.
pub fn naive(out: &mut String, s: &str, search: &str, replace: &str) {
    let _ = write!(out, "{}", s.replace(search, replace));
}

/// Like `naive`, but skips the `fmt` machinery.
pub fn naive_push(out: &mut String, s: &str, search: &str, replace: &str) {
    out.push_str(&s.replace(search, replace));
}

// ---------------------------------------------------------------------------
// Dispatcher
// ---------------------------------------------------------------------------

/// Below this input length, std's `match_indices` beats `memmem` for
/// multi-byte needles (`memmem` pays for building its SIMD prefilter).
/// Measured crossover: ~64 bytes (32B: 34 vs 41 ns, 64B: a tie within
/// noise, 96B: 72 vs 59 ns, 256B: 116 vs 75 ns).
pub const MEMMEM_MIN_LEN: usize = 64;

/// Pick the fastest strategy for the given shapes and run it.
pub fn replace_into(out: &mut String, s: &str, search: &str, replace: &str) {
    match (search.as_bytes(), replace.as_bytes()) {
        // SAFETY (all arms): each arm checks the callee's preconditions.
        (&[sb], &[rb]) if sb.is_ascii() && rb.is_ascii() => unsafe {
            ascii_map_unchecked(out, s, sb, rb)
        },
        (&[sb], _) if sb.is_ascii() => unsafe { memchr_byte_unchecked(out, s, sb, replace) },
        ([], _) => match_indices(out, s, search, replace),
        _ if s.len() < MEMMEM_MIN_LEN => match_indices_unchecked(out, s, search, replace),
        _ => unsafe { memmem_unchecked(out, s, search, replace) },
    }
}

// ---------------------------------------------------------------------------
// `fmt::Write` adapter
// ---------------------------------------------------------------------------

/// A [`std::fmt::Write`] that appends everything written to it to `out`,
/// with `search` replaced by `replace` (via [`replace_into`]).
///
/// Each `write_str` call is handled on its own, so a match that is split
/// across two calls is not replaced. That can't happen for a single-char
/// `search` (a `&str` never splits a char), but can for longer ones,
/// depending on how the `Display` impl writes its pieces.
///
/// ```
/// use std::fmt::Write;
/// use string_write_with_replacements::ReplaceWriter;
///
/// let mut out = String::from("msd: ");
/// let mut w = ReplaceWriter::new(&mut out, "/", "_");
/// write!(w, "{}.{}", "Der/PassL", 42).unwrap();
/// assert_eq!(out, "msd: Der_PassL.42");
/// ```
pub struct ReplaceWriter<'a> {
    out: &'a mut String,
    search: &'a str,
    replace: &'a str,
}

impl<'a> ReplaceWriter<'a> {
    pub fn new(out: &'a mut String, search: &'a str, replace: &'a str) -> Self {
        Self {
            out,
            search,
            replace,
        }
    }
}

impl Write for ReplaceWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        replace_into(self.out, s, self.search, self.replace);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// General `&str -> &str` with std's searcher
// ---------------------------------------------------------------------------

/// One `StrSearcher` for the whole input (what std's `replace` does
/// internally), writing straight into `out`, with a reserve.
pub fn match_indices(out: &mut String, s: &str, search: &str, replace: &str) {
    if search.len() <= replace.len() {
        out.reserve(s.len());
    }
    let mut last = 0;
    for (i, _) in s.match_indices(search) {
        out.push_str(&s[last..i]);
        out.push_str(replace);
        last = i + search.len();
    }
    out.push_str(&s[last..]);
}

/// [`match_indices`] with unchecked slicing. Safe to call: `match_indices`
/// only yields in-bounds, char-boundary-aligned matches.
pub fn match_indices_unchecked(out: &mut String, s: &str, search: &str, replace: &str) {
    if search.len() <= replace.len() {
        out.reserve(s.len());
    }
    let mut last = 0;
    for (i, _) in s.match_indices(search) {
        // SAFETY: `last <= i <= s.len()`, both on char boundaries.
        out.push_str(unsafe { s.get_unchecked(last..i) });
        out.push_str(replace);
        last = i + search.len();
    }
    // SAFETY: `last <= s.len()`, on a char boundary.
    out.push_str(unsafe { s.get_unchecked(last..) });
}

// ---------------------------------------------------------------------------
// General `&str -> &str` with memchr::memmem
// ---------------------------------------------------------------------------

/// `memchr::memmem` (SIMD substring search).
pub fn memmem(out: &mut String, s: &str, search: &str, replace: &str) {
    if search.is_empty() {
        // memmem yields a match at every byte, including inside chars;
        // fall back to std semantics for this edge case.
        return match_indices(out, s, search, replace);
    }
    if search.len() <= replace.len() {
        out.reserve(s.len());
    }
    let mut last = 0;
    for i in memchr::memmem::find_iter(s.as_bytes(), search.as_bytes()) {
        // `search` is valid UTF-8, so match boundaries are char boundaries.
        out.push_str(&s[last..i]);
        out.push_str(replace);
        last = i + search.len();
    }
    out.push_str(&s[last..]);
}

/// [`memmem`] without the empty-needle guard and with unchecked slicing.
///
/// # Safety
/// `search` must be non-empty (an empty needle matches inside multi-byte
/// chars, which would produce invalid UTF-8 in `out`).
pub unsafe fn memmem_unchecked(out: &mut String, s: &str, search: &str, replace: &str) {
    if search.len() <= replace.len() {
        out.reserve(s.len());
    }
    let mut last = 0;
    for i in memchr::memmem::find_iter(s.as_bytes(), search.as_bytes()) {
        // SAFETY: a non-empty valid-UTF-8 needle only matches on char
        // boundaries, and matches never overlap, so `last <= i <= s.len()`.
        out.push_str(unsafe { s.get_unchecked(last..i) });
        out.push_str(replace);
        last = i + search.len();
    }
    // SAFETY: as above.
    out.push_str(unsafe { s.get_unchecked(last..) });
}

// ---------------------------------------------------------------------------
// Single ASCII byte -> arbitrary `&str`
// ---------------------------------------------------------------------------

/// `memchr` (SIMD byte search) for a single ASCII byte.
pub fn memchr_byte(out: &mut String, s: &str, search: u8, replace: &str) {
    assert!(search.is_ascii());
    if !replace.is_empty() {
        out.reserve(s.len());
    }
    let mut last = 0;
    for i in memchr::memchr_iter(search, s.as_bytes()) {
        // `search` is ASCII, so `i` and `i + 1` are char boundaries.
        out.push_str(&s[last..i]);
        out.push_str(replace);
        last = i + 1;
    }
    out.push_str(&s[last..]);
}

/// [`memchr_byte`] without the assert and with unchecked slicing.
///
/// # Safety
/// `search` must be ASCII (a non-ASCII byte could match in the middle of a
/// multi-byte char and split it, producing invalid UTF-8 in `out`).
pub unsafe fn memchr_byte_unchecked(out: &mut String, s: &str, search: u8, replace: &str) {
    if !replace.is_empty() {
        out.reserve(s.len());
    }
    let mut last = 0;
    for i in memchr::memchr_iter(search, s.as_bytes()) {
        // SAFETY: `search` is ASCII, so `i` and `i + 1` are char boundaries,
        // and `last <= i < s.len()`.
        out.push_str(unsafe { s.get_unchecked(last..i) });
        out.push_str(replace);
        last = i + 1;
    }
    // SAFETY: as above.
    out.push_str(unsafe { s.get_unchecked(last..) });
}

// ---------------------------------------------------------------------------
// Single ASCII byte -> single ASCII byte
// ---------------------------------------------------------------------------

/// One pass, no temporary. Same vectorized map that std's `replace` fast
/// path uses, but it extends `out` directly instead of collecting into a
/// new `String`.
pub fn ascii_map(out: &mut String, s: &str, search: u8, replace: u8) {
    assert!(search.is_ascii() && replace.is_ascii());
    // SAFETY: just asserted.
    unsafe { ascii_map_unchecked(out, s, search, replace) }
}

/// [`ascii_map`] without the assert.
///
/// # Safety
/// `search` and `replace` must both be ASCII.
pub unsafe fn ascii_map_unchecked(out: &mut String, s: &str, search: u8, replace: u8) {
    // SAFETY: we only append bytes of a valid UTF-8 string, where ASCII
    // bytes are swapped for other ASCII bytes, so the result stays UTF-8.
    let v = unsafe { out.as_mut_vec() };
    // `move`: see `multi::ascii_map_many_unchecked` for why this matters.
    v.extend(
        s.as_bytes()
            .iter()
            .map(move |&b| if b == search { replace } else { b }),
    );
}

/// Two passes: `push_str` (memcpy), then patch the appended tail in place.
pub fn ascii_copy_then_patch(out: &mut String, s: &str, search: u8, replace: u8) {
    assert!(search.is_ascii() && replace.is_ascii());
    let start = out.len();
    out.push_str(s);
    // SAFETY: ASCII -> ASCII byte swaps keep the string valid UTF-8.
    for b in unsafe { out[start..].as_bytes_mut() } {
        // Unconditional store: `if *b == search { *b = replace }` does
        // NOT vectorize (LLVM won't invent stores), this does.
        *b = if *b == search { replace } else { *b };
    }
}

/// [`ascii_copy_then_patch`] without the assert and with unchecked slicing.
///
/// # Safety
/// `search` and `replace` must both be ASCII.
pub unsafe fn ascii_copy_then_patch_unchecked(out: &mut String, s: &str, search: u8, replace: u8) {
    let start = out.len();
    out.push_str(s);
    // SAFETY: `start <= out.len()`; ASCII swaps keep the string valid UTF-8.
    for b in unsafe { out.as_mut_vec().get_unchecked_mut(start..) } {
        *b = if *b == search { replace } else { *b };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: &[(&str, &str, &str)] = &[
        ("X--XXX-X-X---XX", "X", "Y"),
        ("X--XXX-X-X---XX", "X", ""),
        ("X--XXX-X-X---XX", "X", "abc"),
        ("X--XXX-X-X---XX", "XX", "-"),
        ("héllo wörld é", "é", "e"),
        ("héllo wörld é", "o", "ö"),
        ("aaaa", "aa", "b"),
        ("abc", "", "-"),
        ("", "X", "Y"),
        ("", "", "Y"),
        ("no match here", "Z", "Y"),
        (
            "a longer input string, beyond the memmem threshold: XX éé XX",
            "XX",
            "y",
        ),
        (
            "a longer input string, beyond the memmem threshold: XX éé XX",
            "é",
            "e",
        ),
    ];

    fn check(name: &str, f: impl Fn(&mut String, &str, &str, &str)) {
        for &(s, a, b) in CASES {
            let mut out = String::from("prefix:");
            f(&mut out, s, a, b);
            assert_eq!(
                out,
                format!("prefix:{}", s.replace(a, b)),
                "{name}: {s:?} {a:?} {b:?}"
            );
        }
    }

    #[test]
    fn general_impls_agree_with_std() {
        check("naive", naive);
        check("naive_push", naive_push);
        check("match_indices", match_indices);
        check("match_indices_unchecked", match_indices_unchecked);
        check("memmem", memmem);
        check("replace_into", replace_into);
        check("memmem_unchecked", |o, s, a, b| {
            if a.is_empty() {
                memmem(o, s, a, b)
            } else {
                unsafe { memmem_unchecked(o, s, a, b) }
            }
        });
    }

    #[test]
    fn byte_impls_agree_with_std() {
        let s = "X--XXX-X-X---XX é Xé";
        type ByteFn = fn(&mut String, &str, u8, u8);
        let byte_fns: [(&str, ByteFn); 4] = [
            ("ascii_map", ascii_map),
            ("ascii_copy_then_patch", ascii_copy_then_patch),
            ("ascii_map_unchecked", |o, s, a, b| unsafe {
                ascii_map_unchecked(o, s, a, b)
            }),
            ("ascii_copy_then_patch_unchecked", |o, s, a, b| unsafe {
                ascii_copy_then_patch_unchecked(o, s, a, b)
            }),
        ];
        for (name, f) in byte_fns {
            let mut out = String::from("p");
            f(&mut out, s, b'X', b'Y');
            assert_eq!(out, format!("p{}", s.replace('X', "Y")), "{name}");
        }
        for r in ["", "Y", "abc", "é"] {
            let want = format!("p{}", s.replace('X', r));
            let mut out = String::from("p");
            memchr_byte(&mut out, s, b'X', r);
            assert_eq!(out, want, "memchr_byte {r:?}");
            let mut out = String::from("p");
            unsafe { memchr_byte_unchecked(&mut out, s, b'X', r) };
            assert_eq!(out, want, "memchr_byte_unchecked {r:?}");
        }
    }

    #[test]
    fn replace_writer() {
        let mut out = String::from("p");
        let mut w = ReplaceWriter::new(&mut out, "/", "_");
        let (a, b, c) = ("Ex/V", "a/b/c", "/");
        write!(w, "{a}|{b}|{c:>5}").unwrap();
        assert_eq!(out, "pEx_V|a_b_c|    _");
    }

    #[test]
    #[should_panic]
    fn ascii_map_rejects_non_ascii() {
        ascii_map(&mut String::new(), "x", 0xC3, b'a');
    }
}
