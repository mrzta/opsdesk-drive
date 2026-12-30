# Brief for an independent review of the encryption

Give this to a reviewer who has not worked on the code: another model, or a person. It asks for
faults, not for praise.

## What this is

OpsDesk Drive is an end-to-end encrypted, self-hosted cloud drive with apps for Android and
Windows, a File Explorer sync, a command line and a server. One server can hold several people, each with tables, a folder
and keys of their own (see `several-people.md`). Please look hard at the door in front of them,
`crates/drive-server/src/people.rs`.

## What has to hold

The server, its database, its backups and the network are not trusted.

1. The server never learns names, contents, keys or the password.
2. Whatever the server changes, swaps, repeats or leaves out is noticed before anyone acts on it.
   What cannot be noticed is written down below.
3. After "I lost a device", someone who has that device cannot open what is stored from then on,
   and cannot pass anything off as the owner's, not even together with the server.
4. Someone with a link can open what was shared, and no later version of it.
5. No crash, retry, old app or change on two devices at once makes a stored file unreadable.

Known and accepted: the server sees sizes, times, the folder structure without names, and which
1 MiB pieces of a file stay the same between versions. With the lost device's keys it could show an
older state of something that existed before the lock-out. The pages of links and file requests come
from the server, so whoever opens one trusts it at that moment.

## Where to look

| Subject | Code |
|---|---|
| Keys, sealing, chunks | `crates/drive-core/src/crypto.rs`, `chunker.rs`, `metadata.rs`, `pq.rs` |
| Proof that details are the owner's | `crates/drive-core/src/node_auth.rs` |
| Replaced keys and what they still count for | `crates/drive-core/src/older_keys.rs`, `crates/drive-ffi/src/account.rs`, `crates/drive-server/src/recovery.rs` |
| Sending only changed pieces | `crates/drive-sync/src/vault.rs` (`Reuse`, `pieces_before`), `metadata.rs` (`EarlierPieces`) |
| Checking a part by itself | `crates/drive-core/src/piece_hashes.rs` |
| Noticing an older copy | `crates/drive-core/src/freshness.rs`, `crates/drive-ffi/src/names.rs`, `crates/drive-sync/src/windows/runner.rs` |
| Links and file requests | `crates/drive-core/src/share.rs`, `request.rs`, `crates/drive-server/static/` |
| Photo search results | `crates/drive-core/src/photo_index.rs`, `crates/drive-ffi/src/photo_index.rs`, `crates/drive-server/src/photo_search.rs` |
| Small pictures of photos | `crates/drive-core/src/photo_preview.rs`, `crates/drive-ffi/src/photo_previews.rs`, `crates/drive-server/src/photo_previews.rs` |
| Recovery key | `crates/drive-core/src/recovery.rs` |
| Deleting the account, backups | `crates/drive-server/src/delete_account.rs`, `backup.rs` |
| What stays on the phone | `Session.kt`, `SealedFile.kt`, `Photos.kt`, `PhotoBackup.kt` in the Android app |

## Questions to answer first

1. Can a piece, a version or details from one place, file or time pass for another? Try partial
   reads (video, previews, File Explorer) as well as whole downloads.
2. Can any client still make something new with replaced keys? Think of uploads that were under
   way, other parts of the same app, and a server that keeps old sessions alive.
3. In changed-piece uploads: can a stale note on the device, a changed file or a dishonest server
   lead to a stored version that does not match its hash, or that nobody can open?
4. Can the older-copy warning be avoided, or be made to show without a reason?
5. Is a random nonce safe for the number of pieces that one key can encrypt here?
6. Are the post-quantum and classical parts combined so that breaking one is not enough?
7. What does an attacker gain who has one backup of the server from before a lock-out?

## How to report

For each fault: file and line, the steps that lead to it, what an attacker gains or what is lost,
how sure you are, and the smallest fix. Try it out in a copy where you can. Rank by harm. List what
you checked and found sound, and what you did not get to. Leave out style.

Do not change the code, push anything, or contact any server of the owner.
