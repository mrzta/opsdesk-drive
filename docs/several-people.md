# Several people on one server

**The guiding idea: a service like Filen, but on your own server.** The admin lets people in. Each person
has a drive of their own, with their own keys. Nobody sees anyone else's files, not even the admin. (In a browser, if the admin
allows that, [this is weaker](how-it-works.md#in-the-browser).)

## What people see

1. The admin opens **People and server** in the Windows app, or **People on this server** in the Android
   app, and invites somebody by name.
2. The app shows a link once, also as a QR code. The admin sends it, lets the server send it by email, or lets
   the person scan the code with their phone's camera. The code is the same link: whoever scans it has the
   invitation, so it is only drawn while the invitation is on the screen.
3. The person opens the link, and the app opens with everything filled in. They only choose a password of
   their own, and write down the recovery key that they get. From then on the invitation is worth nothing.
   On the way there is a page on the admin's own server. It opens the app by itself, or with one tap where
   the browser wants one. Without the app it shows where to get it, and then the link is opened once more.
4. In the Windows app the admin sees how much each person stores and when they were last active, sets a
   limit, pauses somebody, or removes them with all their files. The page also shows how the server is
   doing: its disk, backups, memory, and what went in and out during the last 30 days.

**Shared folders** are for files that several people use together. Whoever makes one owns it, and lets others on
the same server in with a link that works once and for a week. The owner chooses for each person whether they can
add and change files, or only look and download, and can change that or take them out again. Everybody finds the
folder under **Shared folders** in their app. Somebody who may change files can move them to the trash of that
folder and bring them back. Only the owner deletes for good.

**When somebody is taken out,** the folder gets a new key in the same step, and everybody who is still in it goes on as
before. Nothing that is added later opens with the old key. What that person downloaded or copied before stays with
them. If there are links that nobody has used yet, the app asks whether to end them too, as one of them may be for the
person who goes. If it does not work, such as without a connection, the app says so and the person is still in the
folder. While it is at work, others cannot change anything in the folder, which takes a moment, or some minutes at most.
If somebody leaves, or a link runs out or is taken back, the key is replaced too: at the latest when the owner opens the
shared folders the next time.

**Old versions and the trash** are kept in a shared folder for as long as in the drive of its owner at the time when it
was made. Changing that for your own drive later changes nothing in the folder, and only its owner can change it there,
for which the apps have no button yet. The trash of the folder says how long each item stays.

**A folder that is in your drive already** can be shared too, with **Share with people** in its menu. It moves to
**Shared folders** with everything in it, and leaves My Drive, Photos and the synced folder on your computers. Links to
anything in it stop working, and stars and albums do not come along. The old folder goes to the trash with the earlier
versions of its files, so until you empty the trash, the files use your space twice.

**On your computers,** each shared folder also has a folder of its own in `OpsDesk Drive Shared`, next to
`OpsDesk Drive`: in File Explorer on Windows, and on Ubuntu if you sync a folder there. Work with the files as with any
others.

- **You can only look?** Then nothing you do there reaches the others. What you delete, rename or move comes back. What
  you write stays on your computer, and the app tells you.
- **Many files deleted at once** from there come back, so that nobody empties a folder for everybody by accident. To
  delete that much, use the app.
- **You delete the shared folder's own folder?** Nobody loses anything, and it comes back. On Ubuntu, choose **Do Not
  Keep on This Computer** in the menu of the shared folder instead.
- **You leave, or are taken out?** The files go to the trash of your computer. What was never sent stays where it is.
- **A new name** for a shared folder shows in the apps. The folder on your computer keeps the name that it came with.

There is no public sign-up. Nobody can create an account without an invitation, and no app can get around
that, because the server decides.

## How it works

Each person has what amounts to a server of their own under one roof:

- **Tables of their own:** a PostgreSQL schema `person_<id>` with every table, sign-ins, devices and links
  included.
- **A folder of their own** for the encrypted files: `people/<id>` in the data folder.
- **Request handling of their own,** which knows nothing but these two.

A door in front (`crates/drive-server/src/people.rs`) finds out whose a request is: from the token, from the
username at sign-in, or from the id in a public link. It then passes the request on. A check that somebody
forgets behind the door can therefore not show anybody else's things. The admin's drive is the one that was
there before, in the schema `public`.

- **The admin manages, but cannot read** what people open with the apps. Names, files, photos and passwords of others stay sealed. The
  names and addresses that the admin types are sealed with the admin's own key, so the server does not know
  them either.
- **No resets.** If somebody loses both their password and their recovery key, their files are gone. The
  admin can only remove them and invite them again.
- **Invitations** are 78 random bits, work once and for 7 days. The server keeps only a hash. The link has
  the starting password behind the `#`, which browsers do not send to the server, and the first name as a
  suggested username. An invitation that the server sends by email comes without the name, which it does not know.
- **Removing somebody** needs the admin's password, not only an unlocked app.
- **Email** goes through the admin's own mail server, always encrypted. The server keeps its password sealed
  with a key that is not in the backups, and does not keep the addresses it sent to. It also carries the
  server's warnings to the admin: a backup that did not work or is older than two days, a disk that is nearly
  full, somebody at their limit. Each at most once a day, and nobody else sees them.
- **A shared folder** is one more drive, with a schema, a folder and a key of its own, so backups, versions, the
  trash and the clean-up work for it as for any other. Each request names it, and the door looks up every time
  whether whoever asks is still in it, and what they may do. See [How it works](how-it-works.md#shared-folders).
- **Limits** count everything that is stored, earlier versions and the trash too. What is in a shared folder counts
  for its owner, whoever put it there, and only the owner sees how high the limit is. When the owner is removed or
  deletes their account, their shared folders go with them, for everybody in them.
- **Backups** hold everybody's drive, each in `people/<id>` of the backup folder, and are made in one round each day.
  Somebody new, or a new shared folder, is in them from the next round on. That of a shared folder also has who is in
  it. After restoring one from before somebody was taken out, that person is in the folder again, so take them out once
  more. Open invitations are not in it and have to be made anew. Files of a shared folder that the restored server does
  not know stay on the computers that have them.
- **The admin's account** cannot be deleted while others are on the server.

## Not there yet

- **More than one admin.**
- An independent review of the door and the encryption.
