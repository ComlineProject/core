//! The IR migration engine (core#268, `docs/proposals/ir-migrations/proof.md`,
//! "A fuzz target"), in two forms picked by the first byte of the input,
//! whose low bits pick the kind of blob (`store::ROLES`).
//!
//! - **Arbitrary bytes** as that blob of a version, through the format's
//!   codec. They must never panic; they are refused by the format's decoder
//!   exactly when the codec refuses them; and when they decode, the version
//!   goes through the engine's chain, which must neither refuse it nor
//!   panic, and its result must encode, decode, verify, and satisfy the
//!   witness (the engine refuses a migration that doesn't). With no step
//!   yet (format 3 is the first), the result must be the same bytes.
//! - **A value of the frozen types**, drawn with `Arbitrary` from the rest
//!   of the input: what no real build produces, so totality is tested over
//!   the whole format and not over the versions a build happens to make. A
//!   configuration value is drawn only up to `MAX_VALUE_DEPTH` dictionaries
//!   (core#312): past it a value is refused by both parsers and by the
//!   encoders, so it is not part of the format, and the input is dropped. So
//!   is a value of any type nested past the codec's `MAX_DECODE_DEPTH` arrays
//!   and maps (core#327), which the encoder refuses: it could be written and
//!   never read back.
//!   The bytes form has no such bound: it must refuse what doesn't decode,
//!   whatever it is.
//!
//! Only the real formats are reachable (format 3 now). The formats that
//! exist in the test tree only (core#268, step 1.4) are not, and are
//! proved by the harness in `tests/migrations/proof`. A finding is a
//! version the engine refuses or mangles: the input is the blob, and
//! `store::through_the_chain` is what to run it through.

#![no_main]

use comline_core_fuzz::store::{self, ROLES};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, rest)) = data.split_first() else {
        return;
    };
    let role = ROLES[(first & 0x7f) as usize % ROLES.len()];
    if first & 0x80 == 0 {
        store::bytes(role, rest);
    } else {
        store::values(role, rest);
    }
});
