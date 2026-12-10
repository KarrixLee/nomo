//! The public keys Nomo Desktop's self-update trusts (NOM-368), and the one question Nomo Desktop itself asks
//! about them: is a key there at all? No crypto here, on purpose (NOM-371).
//!
//! WHY A MODULE OF ITS OWN: Nomo Desktop's update schedule (`update_schedule`) only needs to know whether a check
//! could ever succeed, and links whatever it calls. When that question went through `update_manifest`'s on-curve
//! check (aws-lc-rs `ParsedPublicKey`), AWS-LC's key parser came along with every key type it knows, and the
//! Windows companion grew by 662 KB. So the keys and the plain "placeholder or not" compare live here, and only
//! `nomo update` (`update_manifest`, `self_update`) does the real checks. Release CI's `update keys` step runs the
//! strict one (`nomo --update-keys`) and fails a key that is not a P-256 point, so a schedule started on a key
//! that is merely "not the placeholder" never ships with a bad key.

/// A public key the client trusts: a P-256 point, uncompressed (`0x04 || X || Y`), as `update-key` prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedKey {
    /// For the trace and `status` ("signed by main").
    pub name: &'static str,
    pub point: [u8; 65],
}

// TODO(NOM-368): the owner's real public keys. He makes them with tools/update-key (main, Secure Enclave) and
// openssl (backup, optional) and pastes the base64 here as bytes. Until then these are all zeros, which is not a
// point on the curve: nothing verifies, so the updater fails closed. PR 4's release check refuses a release
// that still carries them.
pub(super) const MAIN_KEY: TrustedKey = TrustedKey {
    name: "main",
    point: [0; 65],
};
pub(super) const BACKUP_KEY: TrustedKey = TrustedKey {
    name: "backup",
    point: [0; 65],
};

/// Developer builds only (`self_update::Source`, with `NOMO_UPDATE_MANIFEST_URL`): the public half of
/// `tests/fixtures/update-test-key.pem`, so the specs and a staging device pass can sign files. Release CI fails a binary that carries these bytes (L8).
pub const DEV_TEST_KEY: TrustedKey = TrustedKey {
    name: "dev-test",
    point: [
        0x04, 0xde, 0x66, 0x48, 0xed, 0x72, 0xdd, 0xd1, 0xf3, 0x8d, 0xc2, 0xd7, 0xbb, 0x38, 0x3b,
        0xb8, 0xbc, 0x8e, 0x01, 0xda, 0xcf, 0x6e, 0x4b, 0xcd, 0x49, 0xee, 0x6b, 0xfc, 0x8c, 0x02,
        0x39, 0xf7, 0x5d, 0xe0, 0xe3, 0xa5, 0xea, 0x3a, 0xbc, 0x2c, 0xa7, 0x3c, 0xbf, 0x0b, 0xd5,
        0x5c, 0xaa, 0xe2, 0xdf, 0x2f, 0xef, 0xdf, 0xc2, 0x39, 0x5f, 0xc2, 0x31, 0x6b, 0xe0, 0xf2,
        0x23, 0x4c, 0x8a, 0xf1, 0xe8,
    ],
};

/// Is the main key still the all-zero placeholder? A byte compare, nothing more: `nomo --update-keys` says
/// `placeholder` for it, and Nomo Desktop starts no update schedule. Whether a key that is not the placeholder
/// is a real point is `update_manifest::release_keys_configured`'s question.
pub fn main_key_is_placeholder() -> bool {
    MAIN_KEY.point == [0; 65]
}

/// The owner's keys alone, whatever the build: what `nomo update` trusts against the real hosts. A developer's
/// build never sends the test key there (its private half is in this repo).
pub fn release_keys() -> &'static [TrustedKey] {
    &[MAIN_KEY, BACKUP_KEY]
}
