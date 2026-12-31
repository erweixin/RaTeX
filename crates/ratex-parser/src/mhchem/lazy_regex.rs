//! Regexes compiled on first use.

use std::fmt::Debug;
use std::ops::Deref;
use std::str::FromStr;
use std::sync::OnceLock;

/// A `regex::Regex` or `fancy_regex::Regex` compiled from its pattern on first use.
///
/// Unlike `LazyLock`, the static holds no pointer to an initializer function. LLVM may
/// merge statics of unrelated code into one symbol (it does on Apple platforms), which a
/// linker keeps or drops as a whole: with a `LazyLock`, an app that never parses a formula
/// could keep both regex engines because of these pointers.
pub(super) struct LazyRegex<R> {
    pattern: &'static str,
    compiled: OnceLock<R>,
}

impl<R> LazyRegex<R> {
    pub(super) const fn new(pattern: &'static str) -> Self {
        Self {
            pattern,
            compiled: OnceLock::new(),
        }
    }
}

impl<R: FromStr<Err: Debug>> Deref for LazyRegex<R> {
    type Target = R;

    fn deref(&self) -> &R {
        self.compiled
            .get_or_init(|| self.pattern.parse().expect("valid pattern"))
    }
}
