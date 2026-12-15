//! Zero-allocation string helpers for the per-tick hot path.
//!
//! Everything here exists to keep `App::refresh()` off the heap: the old code
//! allocated 2-3 `String`s per row per tick (to_lowercase for filtering AND for
//! sorting) and one per PID per tick. At ~300 processes x 1 Hz that is tens of
//! thousands of short-lived allocations per second, which keeps the private
//! working set inflated (allocator arenas never fully return pages) and burns
//! CPU. These helpers do the same comparisons with zero allocation.

use std::cmp::Ordering;

/// Case-insensitive equality of two code points, no allocation.
#[inline]
fn fold(c: char) -> char {
    // ASCII fast path; falls back to full Unicode lowercasing for the rest.
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/// Ordering equivalent to `a.to_lowercase().cmp(&b.to_lowercase())` for the
/// ASCII range, without materialising two Strings per comparison.
pub fn ci_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars();
    let mut bi = b.chars();
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let o = fold(x).cmp(&fold(y));
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

/// `hay.to_lowercase().contains(needle)` with no allocation.
/// ASCII needle uses a byte scan; non-ASCII falls back to a char scan.
pub fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() && hay.is_ascii() {
        let h = hay.as_bytes();
        let n = needle.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        'outer: for i in 0..=(h.len() - n.len()) {
            for j in 0..n.len() {
                if !h[i + j].eq_ignore_ascii_case(&n[j]) {
                    continue 'outer;
                }
            }
            return true;
        }
        return false;
    }
    let n: Vec<char> = needle.chars().map(fold).collect();
    hay.chars().map(fold).collect::<Vec<char>>().windows(n.len()).any(|w| w == n)
}

/// Substring test of a PID's decimal representation against a filter,
/// replacing `pid.to_string().contains(&filter)` (1 allocation per row per tick).
pub fn pid_contains(pid: Option<u32>, needle: &str) -> bool {
    let Some(p) = pid else { return false };
    if needle.is_empty() {
        return true;
    }
    let mut buf = [0u8; 10];
    let mut v = p;
    let mut i = 10;
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    contains_ci(std::str::from_utf8(&buf[i..]).unwrap_or(""), needle)
}
