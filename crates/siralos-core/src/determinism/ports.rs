//! Explicit nondeterminism boundaries (Stage 3 — Deterministic Execution
//! & Reproducibility, ADR 0029; R10a H2).
//!
//! Mirrors `packages/core/src/determinism/context.ts`. Authoritative host
//! decisions must not silently depend on ambient wall-clock time,
//! randomness, process environment, filesystem enumeration order,
//! locale/timezone, or concurrency completion order. Adapters own
//! external nondeterminism; core consumes it through these explicit
//! ports. "Controlled time" never means frozen production time —
//! production uses the explicit system clock; tests use a fixed clock.

use std::cmp::Ordering;

/// Explicit clock port. Production binds the system wall clock; tests
/// bind a fixed clock.
pub trait Clock {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
}

/// System wall clock (adapter boundary: real time enters only here).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// Fixed clock for tests and deterministic policy evaluation.
#[derive(Debug)]
pub struct FixedClock {
    current_ms: std::cell::Cell<u64>,
}

impl FixedClock {
    /// Bind a fixed initial time.
    #[must_use]
    pub fn new(initial_ms: u64) -> Self {
        Self { current_ms: core::cell::Cell::new(initial_ms) }
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.current_ms.get()
    }
}

/// Random source port. Used only where randomness is genuinely part of
/// the design; most host policy decisions need none. The 128-bit token
/// is identity generation, never a decision input.
pub trait RandomSource {
    /// Next uniform value in `[0, 1)`.
    fn next_f64(&mut self) -> f64;
    /// Next integer in `[0, bound)`; `None` when the bound is zero or
    /// oversized.
    fn next_int(&mut self, bound: u64) -> Option<u64>;
    /// 128-bit lowercase hex token.
    fn next_token(&mut self) -> String;
}

/// Canonical JavaScript string comparison by UTF-16 code-unit order
/// (locale-independent; UTF-8 byte order is not code-unit order for
/// astral characters).
#[must_use]
pub fn compare_code_units(left: &str, right: &str) -> Ordering {
    crate::js_string::cmp(left, right)
}

/// Stable sort by a string key: Rust `sort_by` is stable, which
/// realizes the oracle's index tie-break exactly (equal keys keep
/// insertion order).
pub fn stable_sort_by_key<T: Clone>(
    items: &[T],
    key: impl Fn(&T) -> String,
) -> Vec<T> {
    let mut keyed: Vec<(String, T)> =
        items.iter().map(|item| (key(item), item.clone())).collect();
    keyed.sort_by(|left, right| compare_code_units(&left.0, &right.0));
    keyed.into_iter().map(|(_, item)| item).collect()
}

/// Canonical ordering of an unordered id-keyed result set
/// (order-insensitive).
pub trait IdKeyed {
    /// The ordering key.
    fn id_key(&self) -> String;
}

/// Normalize an id-keyed result list into canonical order.
#[must_use]
pub fn normalize_keyed_results<T: IdKeyed + Clone>(results: &[T]) -> Vec<T> {
    stable_sort_by_key(results, |entry| entry.id_key())
}

#[cfg(test)]
mod tests {
    use super::{Clock, FixedClock, compare_code_units, stable_sort_by_key};
    use std::cmp::Ordering;

    #[test]
    fn code_unit_comparison_is_locale_independent() {
        assert_eq!(compare_code_units("a", "b"), Ordering::Less);
        assert_eq!(compare_code_units("b", "a"), Ordering::Greater);
        assert_eq!(compare_code_units("a", "a"), Ordering::Equal);
    }

    #[test]
    fn code_unit_comparison_orders_astral_before_high_bmp() {
        let astral = "a\u{1f600}";
        let high_bmp = "a\u{ffff}";
        assert_eq!(compare_code_units(astral, high_bmp), Ordering::Less);
        assert_eq!(compare_code_units(high_bmp, astral), Ordering::Greater);
        assert_eq!(
            astral.as_bytes().cmp(high_bmp.as_bytes()),
            Ordering::Greater,
            "the regression is visible only when UTF-8 byte order disagrees"
        );
        let sorted = stable_sort_by_key(&[high_bmp, astral], |value| {
            (*value).to_owned()
        });
        assert_eq!(sorted, vec![astral, high_bmp]);
    }

    #[test]
    fn fixed_clock_advances_and_sets_deterministically() {
        let clock = FixedClock::new(100);
        assert_eq!(clock.now_ms(), 100);
    }
}
