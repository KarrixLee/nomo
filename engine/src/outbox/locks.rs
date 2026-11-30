//! Per-session send locks (`core/session-lock.ts`): `outbox-locks/<sha1(id)[0:24]>.lock`, complete on
//! appear (temp + hard link), broken when the owner is dead or the lock is 30 s old. M6 IN PROGRESS.
