# How it works

For the curious, and for who wants to check it. Everything is encrypted and decrypted on your devices, by one shared core in Rust. The server stores what it cannot read.

## What the server can and can't see

| It never learns | It does see |
|---|---|
| Names of files, folders, albums and devices | How many people there are, and which of them manages the server |
| Contents, dates and places of photos | How many files there are, their size, and when they change |
| Your password and your keys | When and from where your devices connect |
| Your username. It gets a code made from it, so who runs the server can only check a guess | What you did, such as adding or deleting, without the names |
| What you search for | How folders are nested, and which files are photos or videos, as those have a small picture |

It also can't change a file unnoticed. The details of each file are authenticated together with its place and version, so a server cannot forge a file, move it or mix up its pieces. A server that shows an older copy than a device has seen is noticed, and the apps ask before they go on.

## Encryption

- **Your password** becomes a key with Argon2id (64 MiB, 3 rounds). It opens your master key, which was made on your device.
- **Each file** has a key of its own. Its contents are sealed in pieces of 1 MiB with AES-256-GCM, and checked with BLAKE3 when they are opened.
- **Its key and its details**, such as the name, are sealed with a hybrid of ML-KEM-1024 (NIST FIPS 203) and X25519, so both would have to be broken: today's method, and the one made to withstand quantum computers. Their size is rounded up.
- **File requests** seal what others send you in the same way, in their browser.
- **Keys in memory** are wiped when they are no longer needed.

The code is in [`crates/drive-core`](../crates/drive-core).

## Your keys

Every file is unreadable without the key bundle in the `key_store` table **and** your password. If you forget the password, the recovery key that the apps make is the only way back in: without both, nobody can open the files.

With the command line, the sealed keys can also be kept as a file:

- **Back up:** `drive-cli backup-key --out <FILE>` saves the bundle after checking that your password opens it. The file is encrypted with your password, so a weak password makes a stolen backup dangerous. Keep it off the server.
- **Restore:** `drive-cli restore-key --in <FILE>`. It refuses to replace a different keystore unless you add `--force`.
- **Accidentally replaced keys:** the server copies any key bundle it replaces to `key_store_archive`. To turn the latest one into a backup file for `restore-key --force`, using the password it had at the time:

```bash
docker compose exec -T postgres psql -U drive -d opsdesk_drive -Atc "
  SELECT json_build_object('format', 'opsdesk-drive-keystore-v1', 'keystore', json_build_object(
    'cipher_suite', cipher_suite,
    'salt_b64', translate(encode(salt, 'base64'), E'\\n', ''),
    'wrapped_master_key_b64', translate(encode(wrapped_master_key, 'base64'), E'\\n', ''),
    'pq_public_key_b64', translate(encode(pq_public_key, 'base64'), E'\\n', ''),
    'wrapped_pq_secret_key_b64', translate(encode(wrapped_pq_secret_key, 'base64'), E'\\n', ''),
    'wrapped_older_keys_b64', translate(encode(wrapped_older_keys, 'base64'), E'\\n', '')))
  FROM key_store_archive WHERE keystore_id = 'default' ORDER BY archive_id DESC LIMIT 1" > recovered-keystore.json
```

## A lost device

Signing a device out stops it from asking the server for anything, but it still knows the vault's keys. **I lost a device** in the apps goes further: it makes a new master key, a new post-quantum key pair and a new password, and ends every session. The replaced keys are sealed under the new master key, because what was stored before still needs them; everything stored or changed from then on uses the new ones only.

A list of what existed at that moment is sealed with them: every item with its version and a digest of its details, and the same for each earlier version that is kept. The replaced keys count for exactly that and nothing else. So even someone who has the lost device and controls the server cannot pass off new or changed files as yours; the apps show those as unreadable. They could still show you an older state of something that existed before, which the warning about older copies is for.

- The recovery key and any file made with `drive-cli backup-key` hold the replaced keys, so make both again.
- Links of file requests carry a fingerprint of the old key and have to be shared again. What was already sent through them still opens.
- Share links keep working, and the apps can still show them. Whoever has the lost device may have copied them, so turn off the ones that matter and share anew.
- Apps and command lines from before this feature are told to update instead of showing older files as damaged.
- The server's own `API_TOKEN` keeps working. If a lost machine had it, for example in a script, change it in the server's settings too.
- After restoring the server from a backup that was made before the lock-out, lock the device out again.
- A device that is switched off hears of the lock-out when it next reaches the server. Until then it knows only the replaced keys.

## Signing out

Signing out removes everything of the drive from that device: the sign-in, the keys, small pictures, files kept on it, the synced folder, and on a computer also what was deleted from that folder and still lies in the trash. The files stay in the drive. If something is only on that device, or the server can't be asked, the app says so first and does nothing until you decide. A file that you save or change after that question stays, and the app names it. What stays is the server's address, your settings, and a sealed note about how new the server's copy was, which protects the next sign-in.

A session that ran out, or that was ended from another device, only asks for the password again. The files stay, as nobody at that device chose to leave.

## Links and file requests

A link opens in any browser, so its page has to come from your server. The key is in the part of the link after `#`, which browsers do not send, and the page opens the file itself. So the server sees neither the key nor the contents, as long as it hands out the page as it is. Somebody who has taken over the server could hand out another page to whoever opens a link then. This concerns only what is opened or sent through links and file requests, not the apps.

The apps can show a link again, as text or as a QR code. For that, the part after `#` is kept with the link on the server, sealed on the device with the vault's key and bound to that link and what it is for, so the server cannot open it or pass it off as another link's. When **I lost a device** gives the vault new keys, these records are sealed again with the new one, and what the replaced key sealed no longer counts. Links from earlier versions of the apps, or made while the server was older, work as before but cannot be shown again.

When a link ends can be changed. Its password cannot: the password is part of how the link is sealed, so **Change password** makes a new link to the same thing as it is now and ends the old one.

A request that was turned off or has run out stays in the list while files that were sent through it wait to be collected. Files that turn out to be damaged can be removed after **Collect files**.

## Sending only what changed

Files are stored in pieces of 1 MiB. When a file larger than that changes on a PC, the sync program sends only the pieces that are different from the version before, at the same place in the file: a disk image or a mail archive where a few parts change goes quickly, while inserting something at the start of a file changes every piece. New pieces always get a new key, so whoever could open the earlier version, through a link or on a device lost since, cannot open what is new. A file is sent whole the first time a device changes it, and by the phone app and the command line.

The server can see which pieces a new version shares with the one before, and so roughly where in a file something changed. It still learns nothing about the contents.

Apps from before this feature show such files as unreadable until they are updated. They never change or damage them.

The sealed details of a file hold the hashes of its pieces from version 1.0.1 on, up to 1 GiB one for each piece and above that one for each group of pieces. So a part that is read by itself, as a video or File Explorer does, is checked as strictly as a whole download. Files that were stored before get them when they next change.

## Two devices change the same file

It stays one file: the newest save is shown and the other becomes a kept version. Uploading a name that is already in the folder also makes a new version, and the app says so. Files of the same name that are uploaded together get a number each instead.

## The photo gallery

The apps show the pictures and videos of the drive by month and day, with albums, memories of the same day in earlier years, stars and a viewer. All of it is worked out on the device:

- **Dates** of photos come from the photo itself, then from the phone, then from the name (`IMG_20261227_181500.jpg`), then from the file. A video only says in UTC when it was recorded, so there the phone comes first, and a name with a time counts more if it fits. A date that somebody sets by hand stays, whatever the file says later. They are part of the sealed details, like the names of the albums that a photo is in. Items that were stored without a date get it later, from the phone that has the original or from the first piece of the file.
- **Small pictures** save every new device from fetching whole files. The device that has the original makes one of at most 480 pixels, and seals it with AES-256-GCM under a key derived from the file's own key and the hash of its contents, bound to the file's ID (`crates/drive-core/src/photo_preview.rs`). So it opens for exactly these contents. The server keeps them beside the files (`/api/v1/photo-previews`), where they count towards a person's limit, and gives out up to 120 in one answer. A small picture goes when its file gets other contents.
- **What the server learns:** which files have a small picture, so which are photos or videos, and its size rounded up to 4 KiB. It also sees which small pictures a device asks for together, such as one screen or one album, and which files change at the same moment, such as when an album is made. So it can guess which photos belong together, and roughly when those were taken that a phone backs up right away. It cannot see dates, places or what an album is called.
- **Update all devices together.** An app from before the gallery shows these photos as usual, but if it renames, moves, stars or changes one, the photo leaves its albums. From this version on, apps keep what a newer one noted.
- **Backups leave the small pictures out.** The devices make them again.
- **Free up space** on Android reads each original again and offers only those whose BLAKE3 hash is in the drive, and not in its trash, and of which the server still has every piece. Android itself asks before it removes them, and keeps them in its own trash for 30 days.

## Searching photos by what they show

The apps can find "dog on a beach". A recognition model ([SigLIP 2](https://huggingface.co/google/siglip2-base-patch16-224) by Google, Apache License 2.0, converted to 8 bits) runs on the device and turns each photo into a list of 768 numbers, and the words of a search into another. The closest lists are the results.

- **What the server gets:** the lists, in packs sealed with AES-256-GCM under a key derived from the current master key, and bound to their ID. It sees the number and rounded size of the packs, and when they arrive. It sees neither photos nor words nor results.
- **Several devices share the work.** Packs never change; devices add new ones and now and then join them (`/api/v1/photo-search/packs`). After a lost device was locked out, packs sealed with the replaced keys no longer count, and a device that has its own copies seals those again.
- **The model's files** come from the server, where `install.sh` puts them (`photo-model` in the data folder). The apps accept only files with the BLAKE3 hashes that are built into them.
- **The engine** that runs the model is Microsoft's ONNX Runtime (MIT). It can report how it is used, so the apps switch that off, and on Android the part that could connect is taken out.

## Rules of the server

- **Storing** (`POST /api/v1/nodes`) returns `409 Conflict` and changes nothing unless every chunk is on disk with the declared size, and the node is either new or live at exactly `version - 1`. Deleted nodes cannot be overwritten. Repeating an already stored commit returns the stored node.
- **Restoring from the trash** (`POST /api/v1/trash/{id}/restore`) keeps the node's ID and version, and also restores any folders above it that are in the trash. `?contents=true` restores everything in the trash below a folder. Each restored node gets an `UPSERT` sync event: a client that saw it deleted must treat it as live again.
- **Deleting for good** (`DELETE /api/v1/trash/{id}`) includes everything below a folder, and is refused with `409` while something in it is not in the trash. The server keeps only the fact that the node was deleted, so `GET /api/v1/nodes/{id}` still returns `deleted_at` to devices that were offline.
- **Restoring a version** is done by the client, because metadata is only valid under its own version number: it seals new metadata for the old chunks and commits that as the next version. `content_version` in the metadata records which version the chunks were encrypted under. Clients older than this field cannot download such files.
- **Cleaning up** checks each piece again under a lock that is shared with storing, so a piece that is just being stored cannot be deleted.
- **Several copies** of the server can run on the same database and the same data folder or S3 storage, behind one proxy. Each of them asks the database about everything that another one may have changed, such as who is paused, how much somebody stores, or how many wrong passwords came from an address (kept for 15 minutes, as a keyed hash). One of them has the duty to make backups and to clean up, which is a lock in PostgreSQL. When it is gone, another one takes over. Each copy tries out its machine when it starts, and the strongest one gets the duty. `GET /livez` says whether a copy runs, and `GET /healthz` whether it reaches the database. `TRUST_PROXY` is `true` for one proxy in front, or the number of them.
- **S3 storage** can take the place of the folder. The database then says which pieces there are and under which name, so the S3 server only has to store, read and delete. Each upload gets a new random name and none is ever replaced. A piece counts only once it is stored and its row is there. When one goes, its row goes first and the object two days later. An S3 server that does not answer, or a bucket that is not there, never looks like a lost piece: the answer is `503`, and the apps try again. `move-to-s3` copies everything while the server runs, and takes the lock that all changes need for the last pieces only.
