# OpsDesk Drive, the simple guide

Your own private cloud for files and photos, like Google Drive and Google Photos, but nobody else can look inside. You need no technical knowledge. Take the steps in order.

## What it is, in one minute

- **The server** is a computer that keeps your files and is always on. It only ever holds scrambled data.
- **The apps** are on your Windows PC, your Ubuntu computer and your Android phone. They scramble everything before it leaves the device, and unscramble it when you open it.
- **Your password** is the key. Only you have it.

### What "end-to-end encrypted" means for you

| | Who can read it |
|---|---|
| Your files and photos | Only you |
| Their names and your folder names | Only you |
| What you search for | Only you |
| Your password | Only you. It never leaves your device |

Whoever runs the server, or steals it, sees scrambled data, how big it is, and when it was sent. That is all. The scrambling is also made to withstand the quantum computers of the future.

**This has a price: nobody can reset your password for you.** If you lose both your password and your recovery key, your files are gone for good. Step 3 takes care of that.

---

## Step 1: Set up the server

Skip this step if someone gave you a server address.

You need two things:

1. **A server with Ubuntu, used for nothing else.** You can rent one from many companies, often called a "VPS". Choose the newest Ubuntu, and enough disk space for your photos.
2. **A domain of your own,** such as `yourname.com`. You can buy one from any domain company for a few euros or pounds a year.

Now do this:

1. On your PC, open the Start menu, type `terminal` and press Enter.
2. Connect to the server. Use its number in place of `1.2.3.4`:

   ```
   ssh root@1.2.3.4
   ```

   Type the password that the company gave you. You see nothing while you type. That is normal.
3. Copy this line and press Enter:

   ```
   curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash
   ```

4. Answer the questions. There are only a few, and nothing is changed before you agree:

   - **Which name should your drive have?** Your domain with a word in front, such as `drive.yourname.com`.
   - **Shall it share with your web server?** You only see this if something like Caddy or nginx runs there already. Type `y`, and both work side by side.
   - **Does the name point to your server?** It shows both, one below the other, and says whether they match. If not, it tells you exactly what to type in at your domain company. Leave the window open, do that, and press Enter to look again.
   - **Where shall your files be kept?** Press Enter for the place it suggests. If you have a large disk in the server, you can type a folder on it instead, such as `/mnt/data/opsdesk-drive`.
   - **Do you accept Docker's terms?** Docker is the free program that runs your drive. Type `y` for yes. You only see this if it is not there yet.

5. Wait a few minutes. It gets the certificate for the lock in the address bar by itself. At the end it shows **your admin login**: the server's address, a username and a starting password. You need it in the next step. Nobody can get into your server without it.

**Rather click than type?** This line does the same, but asks its questions on a page in your browser. It gets everything that it needs by itself:

```
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- --browser
```

It shows an address, a long code called "fingerprint", and a password. Open the address on your PC. The browser warns you first, which is normal here. Look at the certificate in the warning, and go on if it shows the same long code. [More about it](server.md#in-the-browser)

**It stops with an error?** It says what is wrong. Run the same line again when that is solved. Nothing breaks if you run it twice.

**Only for use at home?** You can use an old PC with Ubuntu instead, without a domain. Add its number in your home network to the end of the line, like this: `| sudo bash -s -- 192.168.1.20 --self-signed`. The apps then show a long code once. Say yes only if it is the same code that the installer showed. It works only while you are at home.

## Step 2: Install the app on your PC

1. Open [OpsDesk Drive in the Microsoft Store](https://apps.microsoft.com/detail/9NJK8L97RDM1).
2. Click **Get** or **Install**, and open it.
3. Click **Server** and type the address from step 1.
4. Type the username and the starting password from step 1, and click **Sign in**.
5. Now choose **your own password**: a long one that you use nowhere else. Four or five random words are good. From then on only this one works, and only you know it.
6. The app shows your recovery key. **Write it on paper** (see step 3).

Use the same username and your own password on all your devices.

**Lost the starting password before you used it?** Run the line from step 1 again. It shows a new one.

You now have a folder called **OpsDesk Drive** in File Explorer. Whatever you put there is on all your devices.

### If your computer runs Ubuntu

This needs Ubuntu 24.04 or newer. Open **App Center**, search for **OpsDesk Drive** and install it. It then keeps itself up to date. Go on with step 3 below.

If it is not there, as on a computer with an ARM processor:

1. Open **Terminal**, copy this line into it and press Enter:

   ```
   wget -O /tmp/opsdesk-drive.deb "https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-ubuntu-$(dpkg --print-architecture).deb" && sudo apt install /tmp/opsdesk-drive.deb
   ```

2. Type the password of your computer, and press Enter when it asks whether to go on.
3. Open **OpsDesk Drive** and sign in, as in steps 3 to 6 above.

If you want a folder that is always the same as your drive, turn it on in the app's **Preferences**, under **Folder**. Unlike on Windows, all files are on your disk then, so it needs as much space as your drive has. You can leave folders out.

## Step 3: Save your recovery key. Do not skip this

The recovery key is the only way back in if you forget your password.

1. In the app, open **Settings**.
2. Next to **Recovery key**, click **New recovery key**.
3. **Write it on paper** and keep it somewhere safe, like your passport. Do not keep it only on the same PC.

Anyone who has this key and your server address can get in, so treat it like a house key.

## Step 4: Install the app on your phone

1. On the phone, open your server's address in the browser and tap **Get it for Android**. Or use [this link](https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-android.apk).
2. Android asks whether your browser may install apps. Allow it, and install.
3. On your PC, open **Devices** and choose **Add a device**.
4. On the phone, open the app and choose **Scan a code instead**. Hold it up to the PC.
5. Both show the same six digits. On the PC, type your password and choose **Yes, let it in**.
6. The phone asks **Is this your account?** Check the name and choose **Yes, sign in**.

Without a PC, open the app, type the server address, your username and your own password, and tap **Sign in**. If the phone is your first device, use the admin login from step 1 instead, and choose your own password there.

**A new PC works the other way round:** type the server address there and choose **Sign in with your phone**. On your phone, open **Account**, **Devices**, choose **Add a computer**, and hold it up to the code. Compare the digits, type your password on the phone and choose **Yes, let it in**. Then say yes on the PC. **Only ever say yes to a device in front of you:** it sees all of your files.

Now turn on three useful things. All are under **Account**:

- **Photo backup:** new photos and videos go to your drive by themselves, the newest first. Under **Folders on this phone** you choose which ones, and **Free up space** removes photos from the phone that are safe in your drive.
- **App lock:** opens the app with your fingerprint or face.
- **Find photos by what they show:** your phone looks at the photos itself while it is charging. Nobody else sees them, and nobody sees what you search for.

## Step 5: Make a second copy of everything

If the server's disk breaks, everything on it is gone, unless there is a copy on another disk. Connect a second disk to the server, or ask whoever set it up to do so. Then run this line, with your own name and the folder of that disk:

```
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.yourname.com --backup-to /mnt/backup/opsdesk
```

From then on it copies everything once a day. The copies are scrambled too.

No second disk? A bucket in "S3 storage" works as well, which many providers rent out for little money. It is even better, as it is in another place. [How to set it up](server.md#backups-to-a-bucket)

---

## Everyday use

**My Drive** (on the phone **Files**) shows your folders. **Photos** shows the same pictures and videos by day, wherever they are. An album is only a list: deleting it keeps the photos. Update the app on all your devices before you make albums, as an old app can lose them.

| I want to | On the PC | On the phone |
|---|---|---|
| Add a file | Put it into the **OpsDesk Drive** folder | Tap **+**, then **Upload files** |
| See my photos | **Photos**, on the left | Tap **Photos** |
| Make an album | Click **Select**, choose photos, then **Add to album** | Hold a photo, slide over more, then tap the album button |
| See photos larger or smaller | Ctrl and the mouse wheel | Two fingers |
| Jump to another year | The years on the right | The handle on the right |
| See when and where a photo was taken | Open it, then press **I** | Open it, then swipe up |
| Find a photo by what it shows | Type it in the search box, such as "dog on a beach" | **Photos**, then the magnifying glass |
| Share something | Right-click the file, **Copy share link** | Tap the dots next to it |
| Use a folder together with others | **Shared folders**, then **New shared folder** and **Share** | **Shared folders** at the top of **Files** |
| Share a folder that you have already | Right-click it, then **Share with people** | The three dots beside it, then **Share with people** |
| Send a link again, or change it | **Shared links**, then **Copy link** or **More** | **Account**, then **Links and requests** |
| Let someone send me files | **File requests** | The dots next to a folder |
| Get back something I deleted | **Trash** | **Trash** |
| Get back an older version | Right-click the file, **Version history** | The dots, then **Earlier versions** |
| Open a file without internet | Files that you opened before stay on the PC | The dots, then **Keep on this phone** |

A share link opens for anyone who has it. Send it only to people you trust, and set a password for private things.

## If something goes wrong

**I forgot my password.** Tap **Forgot password?** on the sign-in page and type your recovery key.

**I give a phone or PC away.** Sign out in the app first. It removes everything of the drive from that device, also the **OpsDesk Drive** folder and what you deleted from it. Your files stay in your drive. If something is only on that device, the app tells you before.

**I lost my phone or PC.** Use another device: **I lost a device** on the phone, or **Settings** and **Lost a device?** on the PC. It signs the lost device out and changes the locks. Afterwards save a new recovery key, as the old one stops working.

**The app can't reach the server.** Check your internet first. Then check that the server is on. Files that are already on the PC still open.

**The app says that the server went back in time.** The server shows an older copy than your device has seen. If you just restored a backup, go on: files that are newer on your PC, or kept on your phone, stay. If not, choose nothing and find out first what happened to the server.

**I uploaded a file and the old one is gone.** A file with the same name in the same folder takes the place of the old one, and the app tells you. The old one is under **Earlier versions**, for 30 days unless you chose otherwise.

**The phone says "Not in your drive yet".** You saved a file from another app while the server could not be reached. The phone keeps it encrypted and sends it by itself.

**How do I get new versions?** They come by themselves. The server looks for one every night. If it does not work there, the old version goes on, and your apps tell you. The Microsoft Store and the Snap Store update your computers. On the phone, tap **Update** the first time and allow it. From then on, a phone with Android 12 or newer does it overnight on Wi-Fi.

Two things need the line once more: a server that you set up before version 1.1.5 (the line from step 1), and Ubuntu if you used the line there instead of the Snap Store.

**I want my family or friends to use it too.** In the Windows app, choose **People and server**, then **Invite someone**. On the phone, tap **Account**, then **People on this server**. Send them the link that you get, or let them scan the QR code next to it with their phone's camera. It opens the app with everything filled in, or shows them where to get it. It works once, and for 7 days. They choose their own password, and their files are as private from you as yours are from them. You only see how much they store.

**I want my files on another disk of the server.** Run this line, with your own name and a new folder on that disk. The drive is off while it copies them. The old copy stays, and the line tells you how to delete it later:

```
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.yourname.com --data-dir /mnt/data/opsdesk-drive
```

**I want to take it off my server, or start again from nothing.** Run this line on the server. It asks whether to keep your files:

```
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/uninstall.sh | sudo bash
```

**I want to leave.** Save your files somewhere else first. Then choose **Delete my account** on the phone, or **Settings** and **Delete account** on the PC. [What is deleted and when](delete-account.md).

## Five rules to stay safe

1. A long password that you use nowhere else.
2. The recovery key on paper, not only on your PC.
3. A second copy on another disk (step 5).
4. App lock on the phone.
5. If an app asks you to update, do it.

---

*With checklists, and for who is invited: [Onboarding](onboarding.md). More about [the server](server.md) and [how it works](how-it-works.md).*
