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

**This holds for the apps.** In a browser it holds only as long as the server hands out its page unchanged, see [In the browser](#in-the-browser).

It also can't change a file unnoticed. The details of each file are authenticated together with its place and version, so a server cannot forge a file, move it or mix up its pieces. A server that shows an older copy than a device has seen is noticed, and the apps ask before they go on.

## Encryption

- **Your password** becomes a key with Argon2id (64 MiB, 3 rounds). It opens your master key, which was made on your device.
- **Each file** has a key of its own. Its contents are sealed in pieces of 1 MiB with AES-256-GCM, and checked with BLAKE3 when they are opened.
- **Its key and its details**, such as the name, are sealed with a hybrid of ML-KEM-1024 (NIST FIPS 203) and X25519, so both would have to be broken: today's method, and the one made to withstand quantum computers. Their size is rounded up.
- **File requests** seal what others send you in the same way, in their browser.
- **Keys in memory** are wiped when they are no longer needed.

The code is in [`crates/drive-core`](../crates/drive-core).

## In the browser

The admin can let people open their drive in a browser, at `https://ADDRESS/drive`. It is off until then. The page uses the same encryption as the apps, compiled for the browser, and follows the same rules about what to believe. Passwords, names and contents are only readable in the browser, and the server gets what it gets from the apps.

**It is weaker than the apps all the same.** An app is on your device once, and stays as it is. The page comes from the server each time. Whoever controls the server could change it, for everybody or once for one person, and leave no trace. Such a page gets the password and the keys. They open everything that is stored for that person, also from years before, and every shared folder that the person is in. Nothing in the page can prevent that, so the page says it above the button. Whoever only uses the apps, and shares no folder with somebody who signs in there, loses nothing.

What limits the rest:

- **Nothing is kept in the browser**: no cookies, no storage. Reloading the page means signing in again.
- **The session ends** after an hour without use, and after 12 hours at the latest. The server lets it do less than an app: it cannot delete anything for good, sign out other devices, change the password or get the sealed keys.
- **The page runs only its own program.** The browser refuses any other (`web.rs`), names and texts are only ever shown as text, and files that could carry a program are saved and never opened.
- **An older copy** of the drive is noticed while the page is open, but not between two visits, as the page remembers nothing.

If you think that a false page was handed out, changing the password is not enough, as the keys stay the same. Use **I lost a device** in an app, which makes new keys. What was stored before counts as seen. Shared folders keep their keys: their owners have to take that person out and invite them again.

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

Signing out removes everything of the drive from that device: the sign-in, the keys, small pictures, files kept on it, the synced folder, and on a computer also what was deleted from that folder and still lies in the trash. The files stay in the drive. If something is only on that device, or the server can't be asked, the app says so first and does nothing until you decide. A file that you save or change after that question stays, and the app names it. What stays is the server's address, your settings, a sealed note about how new the server's copy was, and for each shared folder a hash of its newest key. The last two protect the next sign-in.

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

## Signing in a device with a QR code

A device that is signed in lets a new one in, without typing the password there. It works two ways round, as it is always a phone that scans:

- **The signed-in device shows the code,** for a new phone.
- **The new device shows the code,** for a phone that is signed in. A new computer does it like this.

Either way the code has a random secret, made by the device that shows it. It goes from that screen into the camera of the other device, and **only the app reads it**. The code is not a link: a page that opens one comes from the server, which would then know the secret. Everything hangs on it:

- The new device makes a pair of keys for this one time (ML-KEM-1024 with X25519), and proves with the secret (a keyed BLAKE3 hash) that the public key is its own. So the server cannot put another in its place.
- Both devices show the same six digits, which come from the secret and the public key. The signed-in one has to say yes, and there you type your password, which the server checks. So a session that somebody stole is not enough to let in another device.
- It then seals the key that opens the vault, and the username, for that public key together with the secret. So the new device knows that they come from whoever has the code, and not from a server with a vault of its own.
- The server passes this on once and makes a session for the new device. That one checks that the key really opens the vault and that the username is the one of this account, and asks **Is this your account?** before it keeps anything. After a no, it signs itself out again.

A code works once and for five minutes, and a new code ends the one before. If the device that said yes is signed out before the new one is in, its yes counts for nothing.

- If the new device shows the code, that also has the BLAKE3 hash of its public key. So even somebody who runs the server and has seen the code cannot put another key in its place.
- **What this cannot prevent:** somebody who knows your password and has your device, or who talks you into scanning their code and saying yes, sees your files. And if the signed-in device shows the code, do not show it to anybody, least of all to whoever runs the server: together with the server, the digits alone do not keep them out. So the app always asks and says what it means. Every device is in the list and can be signed out.
- With two-step sign-in, no code of the authenticator is asked for, as the device that says yes has been through that.

## Shared folders

A shared folder is a drive of its own with a key of its own, made at random on the owner's device. Each member also shares a key with the owner that nobody else has. The folder's key is sealed with that one, so the owner's device can hand out another later, and each of the two keeps it sealed with their own master key. All of this is bound to the id of the folder. The names of the folder and of its members are sealed with the key of the folder.

- **Invitations.** The link has a random secret behind the `#`, which browsers do not send. The device gets two things from it that say nothing about each other: the key that the new member will share with the owner, and a proof for the server. The server keeps a hash of the proof, and gives the sealed key only to somebody who is signed in and has the proof. It works once and for seven days, and the owner can take it back. As somebody may have looked at it by then, the folder gets new keys when a link is taken back or runs out.
- **The owner's own list.** From the first key on, the owner's device keeps a list of whom it let in, by the key that each of them shares with the owner. It is sealed with the owner's master key and bound to the key that the folder has now, so the server can neither read it nor change it nor show one from another key. New keys are made only for who is on that list. Whomever else the server names gets nothing, and the owner is told. The people that the owner's app shows come from this list too, with the names that they gave themselves and sealed for the owner alone. If the list is missing or does not open, that is an error and never an empty list.
- **Who may do what is up to the server.** It looks up the role with every request. Everybody in a folder has the same key, so an app that somebody changed could still not write as one who may only look, because the server refuses it. It is no protection against somebody who controls the server and is in the folder too.
- **Sharing a folder that is there already.** Each file has a key of its own, and its pieces are bound to that key and to the id of the file, not to the drive. So the device only seals the details of each item anew, with the key of the shared folder and without stars and albums, and the server hands the encrypted pieces over by itself. The members get the keys of these files, and no key of the drive that they came from. Small files that were changed in part are first stored anew with one key, so that the keys of their earlier contents stay with the owner. In files over 256 MB, those keys come along. Nobody sees the new folder until everything is in it. Then it appears and the old one goes to the trash, both in one step or neither.
- **Taking somebody out** is one step: who goes, the links that end, the new keys for everybody who stays, and the new list. The server takes all of it or nothing, and if it does not work, the app says so and the person is still in the folder. The keys are made at random. What is stored with them does not open with anything that the other person had, not even with a copy of the server's disk. The device does not take the server's word for it: it fetches the folder again, and accepts it only with exactly the keys that it made. Each device that has seen them notes a hash of them under the id of the folder. From then on it refuses any keys that do not have these among the replaced ones, whether the server goes back to those from before or somebody who knows them has made new ones. The app offers to end the open links as well, as one of them may be for the same person. If somebody leaves, or is removed from the server, nobody is there to make new keys. The server gives that person nothing more at once, and the new keys come when the owner opens the shared folders the next time, as the device sees that somebody on its list is missing. Two things stay as they were. Files from before keep their keys until their contents change, as the person could have copied them anyway. And the replaced keys are kept in the folder, sealed with the new ones, with a list of what they still count for, as after [a lost device](#a-lost-device).
- **While the keys are replaced,** nothing is lost. The server takes the new ones only if nobody joined, left or stored something since the owner's device looked, and only from the newest list, in case the owner has two devices at it. Otherwise that device looks again. From the second time on, it asks the server to hold the folder: until the new keys are there, and for five minutes at most, nobody can change anything in it, and their apps wait. So somebody who adds files without a break cannot keep the owner from taking them out. An app that still has the replaced keys is refused, gets the new ones and goes on.
- **What this does not cover.** Somebody who controls the server can still do this:
  - Keep giving somebody who was taken out everything that they could open before, and refuse to take new keys at all. The owner's app then says that it did not work.
  - Show the other members a wrong list of who is in the folder, or a wrong role. Only the owner's app has a list of its own.
  - Keep a device on the old keys that never saw the new ones. What that device stores then opens for whoever was taken out. This goes for the devices of other members, and for one of the owner's that was not used since.
  - Not say that somebody left or that a link ran out, or show the owner the list from before an invitation. Then the folder gets no new key until the owner takes somebody out or takes a link back. Nobody gets a new key through it.
  - Pretend that it was restored from a backup. Whoever then chooses to go on with the older copy goes on with the keys that the server gives. So say yes to that only if the server really was restored.
  - Let a used link work again. It gives the same key as the member has who came in with it. So whoever finds one can open the folder as long as that member is in it, with the help of the server or with a copy of its disk. Send links in a way that others do not read.
  - **I lost a device** does not give shared folders new keys. It seals the ones that a member has anew with their new one, and the replaced master keys open only the shared folders that there were at that time. If that was done with an app from before version 2, it is not known which those were, and the replaced keys open all of them.
- **On computers,** each shared folder is synced as a drive of its own, with its own folder, key and notes, beside that of the person's drive (`crates/drive-sync/src/shared.rs`). A file that is moved from one of these folders to another is a new one there. For somebody who may only look, the sync engine sends nothing: it puts back what was deleted, renamed or moved, and leaves alone what was written, and what is newer than on a server that was restored from a backup. (That goes by version numbers. If others have changed such a file more often since the restore than it had been changed in the time that was lost, the one from the server takes its place.) Whoever deletes the folder itself deletes nothing of anybody else: it comes back. What somebody is not in any more goes to the trash of the computer, except for what was never sent. That is decided only while the server is known not to show an older copy.
- **After the server was restored from a backup,** every folder opens. All drives are backed up in one round: first the admin's, which says who is in which folder, then the shared folders, and then the people. So everybody's own keys are at least as new as what was sealed with them, and they still open what was sealed before. (Only if the admin replaces their own keys and a folder gets new ones too, both in the minutes that one round takes, a folder of the admin may not open from that one backup.) The backup of a folder also has the list of its members, from the same moment as its contents. Who was taken out after the backup was made is in the folder again, with the key that they know: take them out once more. If only the folder itself was restored from before that, they stay out and the owner's app makes new keys. Invitations are not in backups, so a used one does not work again, and somebody who came in just before may have to be invited anew. If their computer has files of a folder that the restored server does not know, these stay there, and the app says so.
- **What the server knows:** which people are in which folder, what each may do, since when, and how much is in it. Not what it is called or what is in it.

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
- **One server** works on a database. What matters is in there and not only in its memory, such as who is paused, how much somebody stores, or how many wrong passwords came from an address (kept for 15 minutes, as a keyed hash). So it can stop at any moment and go on afterwards. Backups and the clean-up need a lock in the database, in case a second server is there for a moment, as during an update.
- **S3 storage** can take the place of the folder. The database then says which pieces there are and under which name, so the S3 server only has to store, read and delete. Each upload gets a new random name and none is ever replaced. A piece counts only once it is stored and its row is there. When one goes, its row goes first and the object two days later. An S3 server that does not answer, or a bucket that is not there, never looks like a lost piece: the answer is `503`, and the apps try again. `move-to-s3` copies everything while the server runs, and takes the lock that all changes need for the last pieces only.
