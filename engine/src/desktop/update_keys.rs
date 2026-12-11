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

/// The owner's main key: made in the Mac's Secure Enclave with tools/update-key on 2026-12-12, pasted from its
/// `public key: BIudohkV…` line. SHA-256 of these 65 bytes: `ee5497ea…ebd317`, pinned by
/// `update_manifest::tests::the_main_key_is_the_owners`, so a changed key fails the tests.
pub(super) const MAIN_KEY: TrustedKey = TrustedKey {
    name: "main",
    point: [
        0x04, 0x8b, 0x9d, 0xa2, 0x19, 0x15, 0xc7, 0xa8, 0x15, 0x36, 0x3d, 0xe3, 0xaf, 0x05, 0xfb,
        0x34, 0xc6, 0xef, 0x02, 0xc3, 0x35, 0x7c, 0xb0, 0x20, 0x1c, 0x33, 0xa0, 0x13, 0xdd, 0xa1,
        0x5a, 0x1e, 0xc0, 0x44, 0xab, 0xb4, 0x7b, 0x45, 0xa7, 0xca, 0x1d, 0x14, 0xbe, 0x63, 0x25,
        0xb7, 0x8f, 0x36, 0x48, 0xd0, 0x08, 0x98, 0x1a, 0xfc, 0x2b, 0xdc, 0x16, 0x71, 0x50, 0x70,
        0xfa, 0x94, 0x69, 0x96, 0x60,
    ],
};
/// The optional backup key (openssl, encrypted, kept off the Mac). None was made: these zeros are not a point on
/// the curve, so this slot verifies nothing. A real backup key can come later, in a release signed by the main
/// key (RELEASE.md, Self-update keys).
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

/// Is the main key the all-zero placeholder (a tree from before the owner's key)? A byte compare, nothing more:
/// `nomo --update-keys` says `placeholder` for it, and Nomo Desktop starts no update schedule. Whether a key that is not the placeholder
/// is a real point is `update_manifest::release_keys_configured`'s question.
pub fn main_key_is_placeholder() -> bool {
    MAIN_KEY.point == [0; 65]
}

/// The owner's keys alone, whatever the build: what `nomo update` trusts against the real hosts. A developer's
/// build never sends the test key there (its private half is in this repo).
pub fn release_keys() -> &'static [TrustedKey] {
    &[MAIN_KEY, BACKUP_KEY]
}
