# string_write_with_replacements

A small helper for writing a `&str` into a `String` (or through
`std::fmt::Write`) while replacing characters or substrings, without
allocating an intermediate `String` the way
`write!(out, "{}", s.replace(..))` or `out.push_str(&s.replace(..))` does.

## Usage

```rust
use std::fmt::Write;
use string_write_with_replacements::{multi::replace_many_into, replace_into, ReplaceWriter};

let mut out = String::new();

// instead of: out.push_str(&"Der/PassL".replace("/", "_"));
replace_into(&mut out, "Der/PassL", "/", "_");
assert_eq!(out, "Der_PassL");

// several pairs at once, instead of: s.replace('>', "→").replace('<', "←")
out.clear();
replace_many_into(&mut out, "<-x->", &[(">", "→"), ("<", "←")]);
assert_eq!(out, "←-x-→");

// write!() a Display value with replacements
out.clear();
write!(ReplaceWriter::new(&mut out, "/", "_"), "{}.{}", "Ex/V", "TV").unwrap();
assert_eq!(out, "Ex_V.TV");
```

`replace_into` and `replace_many_into` look at the shape of the patterns
(single ASCII byte, same length, …) and pick a strategy accordingly. The
individual strategies are public too, mostly so that the benchmarks in
`benches/` can compare them (`cargo bench`).

Note that `replace_many_into` replaces all pairs in one pass (at each
position, the first pair that matches wins, and replacements are never
re-scanned), whereas chained `.replace(a, b).replace(c, d)` is sequential.
The two give the same result unless a replacement creates or destroys a
match for a later pattern.

## Status

This is a tiny crate, made for
[korp-mono-rs](https://github.com/giellatekno/korp-mono-rs). It is not
published on crates.io; use it as a git dependency.

## License

ISC, see [LICENSE](LICENSE).
