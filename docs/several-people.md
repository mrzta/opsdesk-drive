# Several people on one server

**The guiding idea: a service like Filen, but on your own server.** The admin lets people in. Each person
has a drive of their own, with their own keys. Nobody sees anyone else's files, not even the admin.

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
5. In the Windows app the admin sees how much each person stores and when they were last active, sets a
   limit, pauses somebody, or removes them with all their files. The page also shows how the server is
   doing: its disk, backups, memory, and what went in and out during the last 30 days.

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

- **The admin manages, but cannot read.** Names, files, photos and passwords of others stay sealed. The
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
- **Limits** count everything that is stored, earlier versions and the trash too.
- **Backups** hold everybody's drive, each in `people/<id>` of the backup folder.
- **The admin's account** cannot be deleted while others are on the server.

## Not there yet

- **Shared folders** between people. Their keys would be passed on sealed for the other person.
- **More than one admin.**
- An independent review of the door and the encryption. See `encryption-review-brief.md`.
