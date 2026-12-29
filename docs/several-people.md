# Plan: several people on one server

**The guiding idea: a service like Filen, but on your own server.** The admin lets people in. Each person
has a drive of their own, with their own keys. Nobody sees anyone else's files, not even the admin.

Not built yet. A server holds one account today, the admin's.

## What people see

1. The admin opens the app, chooses **People**, and taps **Add a person**. They type a name, and a limit
   for the space if they want one.
2. The app shows a username and a starting password once, also as a QR code to scan. The admin passes
   them on.
3. The new person signs in with them in the app, chooses a password of their own, and writes down their
   recovery key. The starting password then stops working. This is the same first sign-in that the admin
   has today.
4. The admin sees who is there, how much space each one uses, and when they were last active. They can
   remove somebody, or make a new starting password for somebody who lost it before using it.

There is no public sign-up. Nobody can create an account without a starting password from the admin, and
no app can get around that, because the server decides.

## What has to hold

- **The admin manages, but cannot read.** Names, files, photos and passwords of others stay sealed. An
  admin who forgets this is not a danger, and nor is somebody who takes over the admin's phone.
- **No resets.** If somebody loses both their password and their recovery key, their files are gone. The
  admin can only delete the account and let them start again.
- **Separate on the server.** Each request is checked against the person who makes it, in one place, so
  that a forgotten check cannot show somebody else's file.
- **Starting passwords run out** after a few days without use.
- Limits on guessing count per person and per address, so that one person cannot lock out another.

## Steps

1. **An owner for everything on the server.** Files, trash, versions, links, file requests, devices,
   activity, photo search results and settings each belong to an account. The existing account becomes
   the admin and keeps everything. This is the biggest step, and it needs a test for each request that
   somebody else's things stay out of reach.
2. **People:** the admin's list, adding, removing, limits for the space. In the Android and Windows apps.
3. **Starting passwords for others,** with the QR code and an end date. The first sign-in is built.
4. **Backups and deletion per person.** Deleting one account must not touch another.
5. **Shared folders** between people, afterwards. Their keys are passed on sealed for the other person.

An independent review should look at step 1 before anyone lets others onto their server.
