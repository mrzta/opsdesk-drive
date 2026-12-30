# Delete your OpsDesk Drive account

OpsDesk Drive has no central service. Your account is on the server that you, or someone you know,
runs. Nobody else has a copy, so nobody else can delete it for you.

## In the app

1. Open OpsDesk Drive and sign in.
2. On Android, open **Account** and tap **Delete my account**. On Windows, open **Settings** and
   choose **Delete account**. On Ubuntu, open **Preferences** and choose **Delete My Account**.
3. Enter your password and confirm.

This works from any device that is signed in, also after the app was removed from another one.

## What is deleted

Right away: your account, your encrypted keys, all files and photos, earlier versions, the trash,
shared links, file requests, and the list of your devices. It cannot be undone.

Later: if the server makes backups, encrypted copies stay in them until they get too old, which is
30 days unless whoever runs the server chose another number. They can only be opened with your
password or recovery key.

Not deleted: photos in your phone's own gallery, files you saved outside OpsDesk Drive, and what is in the
**OpsDesk Drive** folder on a PC at that moment, as these are the last copies then.

## If you cannot sign in

Use **Forgot password?** with your recovery key, then delete the account as above. Without a
password or recovery key, ask whoever runs the server to delete its data. If that is you, delete the
server's database and its folder with files, and its backups.

Problems? [Open an issue](https://github.com/mrzta/opsdesk-drive/issues) without any private
details.
