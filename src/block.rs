//! Word-parallel multibyte validation: 32 bytes per iteration, no table.
//!
//! The shift-DFA in [`verify_multibyte`](crate::verify_multibyte) consumes one
//! byte per variable shift, and each shift waits for the previous one. This
//! module checks eight bytes at a time instead, with plain `u64` arithmetic:
//! whether a byte is acceptable depends only on itself and the three bytes
//! before it, so all positions can be checked independently.
//!
//! For consecutive bytes `b3 b2 b1 b0` (`b0` is the current one), `b0` is
//! acceptable iff both of these hold:
//!
//! - *structure* ([`structure_errors`]): `b0` is a continuation byte exactly
//!   when one is owed, that is when `b1 >= C0`, `b2 >= E0` or `b3 >= F0`; and
//!   `b1` is not one of the always-overlong leads `C0`, `C1`.
//! - *second byte* ([`second_byte_errors`]): if `b1` leads a three- or
//!   four-byte sequence, `b0` is in the range Table 3-7 allows after it.
//!
//! The spec counterparts are `spec::ok_structure` and `spec::ok_second`;
//! `spec::lemma_scan_step` ties them to the same automaton the DFA path is
//! proved against, so this path is inside the functional-correctness proof.

#[cfg(feature = "verus")]
use crate::spec::*;
use crate::{ascii_skip, load64, load8, or32, step_chunk, DFA_ACCEPT, DFA_REJECT, SIGN_BITS};
#[cfg(feature = "verus")]
use verus_builtin_macros::{proof, verus_spec, verus_verify};
#[cfg(feature = "verus")]
#[allow(unused_imports)]
use vstd::prelude::*;

/// Bytes checked per iteration.
#[cfg_attr(feature = "verus", verus_verify)]
const BLOCK: usize = 32;

/// Shortest input [`verify_blocks`] takes: eight bytes for the DFA to start
/// on, plus one block.
#[cfg_attr(feature = "verus", verus_verify)]
pub const MIN_LEN: usize = 40;
const _: [(); 0] = [(); (MIN_LEN != 8 + BLOCK) as usize];

/// Sign bit of byte `j` is set iff byte `j` of `w` breaks the *structure*
/// rule. `p1`, `p2` and `p3` are the input one, two and three bytes back.
/// The other bits are unspecified.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    ensures ret == spec_structure_errors(w, p1, p2, p3),
))]
#[inline(always)]
#[allow(clippy::unreadable_literal)]
const fn structure_errors(w: u64, p1: u64, p2: u64, p3: u64) -> u64 {
    // Shifting left by k brings bit `7 - k` of every byte to its sign bit.
    let lead2 = p1 & (p1 << 1); // >= C0
    let lead3 = p2 & (p2 << 1) & (p2 << 2); // >= E0
    let lead4 = p3 & (p3 << 1) & (p3 << 2) & (p3 << 3); // >= F0
    let cont = w & !(w << 1);
    #[cfg(feature = "verus")]
    proof! { lemma_no_overflow(p1); }
    // `low7 + 0x3E` carries into the sign bit iff `low7 >= 0x42`.
    let ge_c2 = (p1 & 0x7F7F_7F7F_7F7F_7F7F) + 0x3E3E_3E3E_3E3E_3E3E;
    ((lead2 | lead3 | lead4) ^ cont) | (lead2 & !ge_c2)
}

/// Sign bit of byte `j` is set iff byte `j` of `p1` is `>= E0`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    ensures ret == spec_long_leads(p1),
))]
#[inline(always)]
const fn long_leads(p1: u64) -> u64 {
    p1 & (p1 << 1) & (p1 << 2)
}

/// Sign bit of byte `j` is set iff byte `j` of `p1` is `>= E0` and byte `j`
/// of `w`, taken as a continuation byte, is not allowed after it (or `p1` is
/// `>= F5`). The other bits are unspecified.
///
/// Each lane packs the low five bits of the lead and bits 5 and 4 of the
/// second byte into a seven-bit key. The disallowed keys are
///
/// - `00..=01`: `E0 80..9F`, overlong
/// - `36..=37`: `ED A0..BF`, surrogates
/// - `40`: `F0 80..8F`, overlong
/// - `51..=7F`: `F4 90..BF` and `F5..`, above U+10FFFF
#[cfg_attr(feature = "verus", verus_spec(ret =>
    ensures ret == spec_second_byte_errors(w, p1),
))]
#[inline(always)]
#[allow(clippy::unreadable_literal)]
const fn second_byte_errors(w: u64, p1: u64) -> u64 {
    let key = ((p1 & 0x1F1F_1F1F_1F1F_1F1F) << 2) | ((w >> 4) & 0x0303_0303_0303_0303);
    #[cfg(feature = "verus")]
    proof! { lemma_key_no_overflow(w, p1); }
    let not_e0 = key + 0x7E7E_7E7E_7E7E_7E7E;
    let not_ed = (key ^ 0x3636_3636_3636_3636) + 0x7E7E_7E7E_7E7E_7E7E;
    let not_f0 = (key ^ 0x4040_4040_4040_4040) + 0x7F7F_7F7F_7F7F_7F7F;
    let above = key + 0x2F2F_2F2F_2F2F_2F2F;
    long_leads(p1) & !(not_e0 & not_ed & not_f0 & !above)
}

/// [`structure_errors`] and [`long_leads`] for the word at `buf[at..at + 8]`.
///
/// # Safety
/// `at >= 3` and `at + 8 <= buf.len()`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    requires at >= 3, at + 8 <= buf@.len(),
    ensures
        ret.0 & SIGN_BITS == 0 <==> structure_range(buf@, at as int, at + 8),
        ret.1 & SIGN_BITS == 0 ==> no_long_range(buf@, at as int, at + 8),
))]
#[inline(always)]
unsafe fn check_structure(buf: &[u8], at: usize) -> (u64, u64) {
    da!(at >= 3 && at + 8 <= buf.len());
    // SAFETY: all four loads lie inside `buf[at - 3..at + 8]`.
    let (w, p1, p2, p3) = unsafe {
        (
            load64(buf, at),
            load64(buf, at - 1),
            load64(buf, at - 2),
            load64(buf, at - 3),
        )
    };
    #[cfg(feature = "verus")]
    proof! {
        lemma_structure_word(buf@, at as int);
        lemma_long_word(buf@, at as int);
    }
    (structure_errors(w, p1, p2, p3), long_leads(p1))
}

/// [`second_byte_errors`] for the word at `buf[at..at + 8]`.
///
/// # Safety
/// `at >= 3` and `at + 8 <= buf.len()`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    requires
        at >= 3, at + 8 <= buf@.len(),
        structure_range(buf@, at as int, at + 8),
    ensures ret & SIGN_BITS == 0 <==> second_range(buf@, at as int, at + 8),
))]
#[inline(always)]
unsafe fn check_second(buf: &[u8], at: usize) -> u64 {
    da!(at >= 3 && at + 8 <= buf.len());
    // SAFETY: both loads lie inside `buf[at - 1..at + 8]`.
    let (w, p1) = unsafe { (load64(buf, at), load64(buf, at - 1)) };
    #[cfg(feature = "verus")]
    proof! { lemma_second_word(buf@, at as int); }
    second_byte_errors(w, p1)
}

/// Returns `true` iff every byte of `buf[p..p + BLOCK]` is acceptable after
/// the three bytes before it.
///
/// The four words are written out rather than looped over: size-optimized
/// builds do not unroll, and the loop overhead would eat the gain.
///
/// # Safety
/// `p >= 3` and `p + BLOCK <= buf.len()`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    requires p >= 3, p + BLOCK <= buf@.len(), p + BLOCK <= usize::MAX,
    ensures ret == ok_range(buf@, p as int, p + BLOCK),
))]
#[inline(always)]
unsafe fn block_ok(buf: &[u8], p: usize) -> bool {
    da!(p >= 3 && p + BLOCK <= buf.len());
    // SAFETY: `p >= 3`, and the four words are `buf[p..p + BLOCK]`.
    let (a, b, c, d) = unsafe {
        (
            check_structure(buf, p),
            check_structure(buf, p + 8),
            check_structure(buf, p + 16),
            check_structure(buf, p + 24),
        )
    };
    #[cfg(feature = "verus")]
    proof! {
        lemma_or4_sign(a.0, b.0, c.0, d.0);
        lemma_or4_sign(a.1, b.1, c.1, d.1);
    }
    if ((a.0 | b.0) | (c.0 | d.0)) & SIGN_BITS != 0 {
        return false;
    }
    // Two-byte scripts (Latin, Cyrillic, Greek, Arabic, Hebrew) stop here.
    if ((a.1 | b.1) | (c.1 | d.1)) & SIGN_BITS == 0 {
        return true;
    }
    // SAFETY: as above.
    let (a, b, c, d) = unsafe {
        (
            check_second(buf, p),
            check_second(buf, p + 8),
            check_second(buf, p + 16),
            check_second(buf, p + 24),
        )
    };
    #[cfg(feature = "verus")]
    proof! { lemma_or4_sign(a, b, c, d); }
    ((a | b) | (c | d)) & SIGN_BITS == 0
}

/// Returns `true` iff `buf[at..at + BLOCK]` is all ASCII.
///
/// # Safety
/// `at + BLOCK <= buf.len()`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    requires at + BLOCK <= buf@.len(), at + BLOCK <= usize::MAX,
    ensures ret == all_ascii(buf@, at as int, at + BLOCK),
))]
#[inline(always)]
unsafe fn block_ascii(buf: &[u8], at: usize) -> bool {
    // SAFETY: this function's own contract, and `BLOCK == 32`.
    unsafe { or32(buf, at) & SIGN_BITS == 0 }
}

/// Returns `true` iff no multibyte sequence is left open just before `p`,
/// going by the last three bytes.
///
/// # Safety
/// `p >= 3` and `p <= buf.len()`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    requires p >= 3, p <= buf@.len(),
    ensures ret == closed_at(buf@, p as int),
))]
#[inline(always)]
unsafe fn closed(buf: &[u8], p: usize) -> bool {
    da!(p >= 3 && p <= buf.len());
    // SAFETY: `p - 3`, `p - 2` and `p - 1` are all `< p <= buf.len()`.
    let (b3, b2, b1) = unsafe { (load8(buf, p - 3), load8(buf, p - 2), load8(buf, p - 1)) };
    b1 < 0xC0 && b2 < 0xE0 && b3 < 0xF0
}

/// Validates `buf[start..end]`, which must be at least [`MIN_LEN`] bytes long.
///
/// # Safety
/// `start + MIN_LEN <= end` and `end <= buf.len()`.
#[cfg_attr(feature = "verus", verus_spec(ret =>
    requires start + MIN_LEN <= end, end <= buf@.len(),
    ensures ret == is_valid_utf8(buf@.subrange(start as int, end as int)),
))]
#[inline(never)]
pub unsafe fn verify_blocks(buf: &[u8], start: usize, end: usize) -> bool {
    da!(start <= end && end - start >= MIN_LEN && end <= buf.len());
    // The first eight bytes go through the DFA, so that every block has three
    // bytes of the same input to look back on.
    // SAFETY: `start + 8 <= start + MIN_LEN <= end <= buf.len()`.
    let w = unsafe { load64(buf, start) };
    #[cfg(feature = "verus")]
    proof! {
        assert(buf@.subrange(start as int, start as int).len() == 0);
        lemma_chunk_run(buf@, start as int, start as int, w, DFA_ACCEPT);
    }
    if step_chunk(DFA_ACCEPT, w) == DFA_REJECT {
        #[cfg(feature = "verus")]
        proof! { lemma_reject_prefix(buf@, start as int, start + 8, end as int); }
        return false;
    }

    let mut p = start + 8;
    #[cfg_attr(feature = "verus", verus_spec(
        invariant
            start + 8 <= p, p <= end, start + MIN_LEN <= end, end <= buf@.len(),
            run(ST_ACCEPT, buf@.subrange(start as int, start + 8)) != ST_REJECT,
            ok_range(buf@, start + 8, p as int),
        decreases end - p
    ))]
    while end - p >= BLOCK {
        // SAFETY: `p >= start + 8 >= 3` and `p + BLOCK <= end <= buf.len()`.
        if unsafe { block_ascii(buf, p) && closed(buf, p) } {
            // SAFETY: `p + BLOCK <= end <= buf.len()`.
            let q = unsafe { ascii_skip::skip(buf, p + BLOCK, end) };
            #[cfg(feature = "verus")]
            proof! {
                lemma_ascii_extend(buf@, p as int, p + BLOCK, q as int);
                lemma_ascii_ok(buf@, p as int, q as int);
            }
            p = q;
            continue;
        }
        // SAFETY: as for the ASCII test above.
        if !unsafe { block_ok(buf, p) } {
            #[cfg(feature = "verus")]
            proof! { lemma_scan(buf@, start as int, start + 8, p + BLOCK, end as int); }
            return false;
        }
        p += BLOCK;
    }

    // Last 1..=31 bytes: one block that ends at `end`. Checking some bytes
    // twice is harmless, and `end - BLOCK >= start + 8` keeps the look-back
    // inside the input.
    if p < end {
        // SAFETY: `end - BLOCK >= start + 8 >= 3`, `p >= 3` and
        // `p <= end <= buf.len()`.
        if unsafe { block_ascii(buf, end - BLOCK) && closed(buf, p) } {
            #[cfg(feature = "verus")]
            proof! {
                lemma_ascii_ok(buf@, p as int, end as int);
                lemma_scan(buf@, start as int, start + 8, end as int, end as int);
            }
            return true;
        }
        // SAFETY: as above.
        if !unsafe { block_ok(buf, end - BLOCK) } {
            #[cfg(feature = "verus")]
            proof! { lemma_scan(buf@, start as int, start + 8, end as int, end as int); }
            return false;
        }
    }
    #[cfg(feature = "verus")]
    proof! { lemma_scan(buf@, start as int, start + 8, end as int, end as int); }
    // SAFETY: `end >= 3` and `end <= buf.len()`.
    unsafe { closed(buf, end) }
}
