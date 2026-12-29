# OpsDesk Drive next to Google Drive and Google Photos

Written on 28 December 2026. Our side comes from reading the code in this folder, including work that is not committed yet. Nothing was built or run for this. Google's side comes from Google's own pages, linked in the tables.

## Summary

**Where we are ahead**

- The server cannot read files, names or photos. Google offers this only to [work and school accounts](https://support.google.com/docs/answer/10519333?hl=en&co=GENIE.Platform%3DDesktop) that turn it on.
- Links can have a password. Google's [sharing page](https://support.google.com/drive/answer/2494822?hl=en&co=GENIE.Platform%3DDesktop) lists no password, and end dates only for work and school accounts.
- People without an account can send you files.
- Old versions and Trash can be kept for longer than Google's 30 days, or always.
- A lost device can be locked out with new keys.

**Where we are behind**

- Photos. There are no albums, no search, no editing, and no photo page on Windows. Photo backup skips everything that was on the phone before it was turned on.
- Other people. One server holds one account. A family cannot use it together without sharing one password.
- Other devices. There is no iPhone app, no Mac app and no way in from a browser.
- Someone has to own and look after a server.

**The five additions that matter most to someone leaving Google, in order**

1. **Bring the whole photo library over, with the right dates.** Nobody switches if their old photos stay behind or all land on today's date.
2. **More than one person: family accounts, then shared folders and albums.** Sharing with family is a daily habit, and today a server has room for one person only.
3. **Photo search on the device.** Finding "Mum at the beach" is what people would miss most, and Ente shows it can be done without the server seeing anything.
4. **Everyday photo tools: share from the photo, albums, free up phone space, and a photo page on Windows.** These are small things that people use every day and notice at once when they are gone.
5. **A way in from iPhone, Mac and any browser.** One iPhone in the family is enough to stop a switch.

Some faults were found on the way and are fixed. They are listed under [Problems for ordinary people](#problems-for-ordinary-people).

## How to read the tables

- **Have it**, **Partly** and **Missing** describe our apps today.
- **Not possible** means not possible without the server seeing content.
- Codes such as F1 and P1 lead to the size of the work further down.

## Files

| Feature | Google | Ours on Android | Ours on Windows | Verdict |
|---|---|---|---|---|
| Upload and download | Any file, [up to 5 TB](https://support.google.com/drive/answer/37603?hl=en) | Files, several at once. No whole folders | Files and folders, also by dragging | Partly (F1) |
| Drive as a folder on the computer | [Windows and Mac](https://support.google.com/drive/answer/13401938?hl=en), online-only or full copy | Shows up in Android's Files app | In File Explorer, online-only or kept, with a choice of folders | Have it |
| Back up other folders of a PC | [Yes](https://support.google.com/drive/answer/13401938?hl=en) | Copies can be seen under "Computers" | Yes, under Backup | Have it |
| Send only the changed parts of a big file | [Yes, on computers, since October 2024](https://knowledge.workspace.google.com/admin/drive/google-drive-for-desktop-release-notes?hl=en) | No | No, the whole file is sent again | Missing, agreed (F2) |
| Works on every device | Android, iPhone, Windows, Mac, any browser | Android 8 and newer | Windows 10 and 11 | Missing for iPhone, Mac and browser (F3) |
| Room for a family | Everyone has an account. Storage can be [shared with five others](https://one.google.com/faq/plan-sharing) | One account per server | One account per server | Missing (F4) |
| Share a folder with a person | [As viewer, commenter or editor](https://support.google.com/drive/answer/2494822?hl=en&co=GENIE.Platform%3DDesktop) | No | No | Missing, agreed (F5) |
| Share by link | Yes. Others can also edit | Yes, with end date and password. To look and download only | The same | Partly (F6) |
| Receive files from people without an account | No built-in way, say [Google's community answers](https://support.google.com/drive/thread/289005253/upload-files-without-a-google-account?hl=en) | Yes | Yes | Have it |
| Write documents together, with comments | Google Docs, Sheets and Slides | No | No. Files open in your own programs | Missing (F7) |
| Change a stored file on the phone | [Yes, also offline](https://support.google.com/drive/answer/2375012?hl=en&co=GENIE.Platform%3DAndroid) for Google's own formats | No. Stored files are read-only for other apps | Yes, and changes are saved back | Partly (F8) |
| Find a file by name, kind or date | [Yes, with filters](https://support.google.com/drive/answer/2375114?hl=en&co=GENIE.Platform%3DDesktop) | By name only | By name only | Partly (F9) |
| Find words inside files | [Yes](https://support.google.com/drive/answer/2375114?hl=en&co=GENIE.Platform%3DDesktop) | No | No | Missing. The server cannot do it, but the device can (F10) |
| Ask questions about all your files | [Gemini in Drive](https://workspaceupdates.googleblog.com/2026/04/ask-gemini-in-drive-now-generally-available.html), on some plans | No | No | Not possible on a server, because it would have to read the files. Nearest: a small assistant on a strong phone or PC that reads one file at a time |
| Look at files without another app | [PDF, Office, pictures, video](https://support.google.com/drive/answer/37603?hl=en) | Pictures, video, short texts | Common pictures and texts up to 50 MB. No PDF, video or HEIC photos | Partly (F11) |
| Scan paper with the camera | [Yes](https://support.google.com/drive/answer/3145835?hl=en&co=GENIE.Platform%3DAndroid) | No | Not needed | Missing (F12) |
| Use files without internet | [Yes](https://support.google.com/drive/answer/2375012?hl=en&co=GENIE.Platform%3DAndroid) | Single files, not folders | Yes | Have it |
| Trash | [30 days](https://support.google.com/drive/answer/2375102?hl=en&co=GENIE.Platform%3DDesktop) | 30 or 90 days, or always | The same, but deleting a folder goes wrong | Partly (F13) |
| Earlier versions | [30 days or 100 versions](https://support.google.com/drive/answer/2409045?hl=en&co=GENIE.Platform%3DDesktop), or kept forever one by one | 30, 90 or 365 days, or always | The same | Have it |
| Stars, recent files, activity | [Activity](https://support.google.com/drive/answer/2409045?hl=en&co=GENIE.Platform%3DDesktop) and [stars](https://support.google.com/drive/answer/2375114?hl=en&co=GENIE.Platform%3DDesktop). Recent files not checked | Stars and activity. No list of recent files | All three | Partly (F14) |
| See what takes up space, find doubles | [Sort by size](https://support.google.com/drive/answer/2375114?hl=en&co=GENIE.Platform%3DDesktop) | Total only | Yes, under Clean up | Partly (F15) |
| Notice changes at once | Not checked on a Google page | Only when you open the app or pull down. No message when files arrive | The File Explorer folder follows at once | Partly (F16) |
| Protection against ransomware | [Stops syncing when files look attacked](https://knowledge.workspace.google.com/admin/drive/detect-ransomware-and-recover-files-in-drive-for-desktop), described for work accounts | Earlier versions | Earlier versions. Asks first when many files are deleted, not when many are changed | Partly (F17) |
| Safe sign-in | Password, second step, [passkeys](https://support.google.com/accounts/answer/13548313?hl=en) | Password, code from an app, app lock, device list | The same, without app lock | Partly (F18) |
| Get back in after forgetting the password | [Google checks who you are](https://support.google.com/accounts/answer/7682439?hl=en) and lets you choose a new one | Only with your recovery key | Only with your recovery key | Not possible, because a server that can let you in can also open your files. Nearest: give a copy of the recovery key to someone you trust |
| Someone else looks after the disks | Yes | Shows when the server was last backed up | The same | Partly. You run the server. Daily backups to a second disk are built in (F19) |

## Photos

Android is the only place with a real photo view. On Windows, photos are ordinary files in a grid with small pictures.

| Feature | Google | Ours on Android | Ours on Windows | Verdict |
|---|---|---|---|---|
| Back up new photos by itself | [Yes](https://support.google.com/photos/answer/6193313?hl=en&co=GENIE.Platform%3DAndroid) | Yes, on Wi-Fi or also on mobile data | Only as an ordinary folder backup | Have it |
| Back up photos already on the phone | Yes. Google's pages say that [chosen folders are backed up](https://support.google.com/photos/answer/6193313?hl=en&co=GENIE.Platform%3DAndroid), but do not mention older photos by name | No. Only what is added after you turn it on | Not needed | Missing (P1) |
| Bring a library over from Google Photos | Not needed. [Takeout](https://support.google.com/accounts/answer/3024190?hl=en) exports it | No | Copies the files. Ignores Google's separate date files, and skips the second copy of a photo that is in two albums | Partly (P2) |
| Timeline by date | Yes | Yes, but the date comes from the file name, or else the last change in the drive. The date inside the photo is not read | No | Partly (P3) |
| Photos from the PC also on the phone | Yes | Often not. See the first faults below | Not needed | Partly (P4) |
| Choose which phone folders | [Yes](https://support.google.com/photos/answer/6193313?hl=en&co=GENIE.Platform%3DAndroid) | No. Screenshots and chat pictures go in too, all into one "Camera" folder | Not needed | Missing (P5) |
| Smaller copies to save space | [Storage saver](https://support.google.com/photos/answer/6220791?hl=en&co=GENIE.Platform%3DAndroid) | Always the original | Always the original | Missing (P6) |
| Free up space on the phone | [Yes](https://support.google.com/photos/answer/6128843?hl=en&co=GENIE.Platform%3DAndroid) | No | Not needed. File Explorer can do this for files | Missing (P7) |
| Full screen, zoom, swipe, video | Yes | Yes. Video plays while it arrives | Pictures one by one. No video, no HEIC, no zoom | Partly (P8) |
| Share, star, save or delete from the open photo | [Share](https://support.google.com/photos/answer/6131416?hl=en&co=GENIE.Platform%3DAndroid). The rest not checked | Only "Open in another app". Move and Trash work after a long press in the grid | Share and star in the file list | Partly (P9) |
| Photo page on a computer | In the browser | Not needed | No | Missing (P10) |
| Albums | [Yes, some fill themselves](https://support.google.com/photos/answer/6128849?hl=en&co=GENIE.Platform%3DAndroid) | No, only folders | No, only folders | Missing (P11) |
| Shared albums with comments | [Yes](https://support.google.com/photos/answer/6131416?hl=en&co=GENIE.Platform%3DAndroid) | No | No | Missing (P12) |
| Share everything with a partner | [Yes](https://support.google.com/photos/answer/7378858?hl=en&co=GENIE.Platform%3DDesktop) | No | No | Missing (P12) |
| Search by person, pet, thing, place or text | [Yes](https://support.google.com/photos/answer/15235862?hl=en&co=GENIE.Platform%3DAndroid) | No. The Photos tab has no search at all | No | Missing, agreed. The server cannot do it, but the device can (P13) |
| Talk to your library | [Ask Photos](https://support.google.com/photos/answer/15318661?hl=en&co=GENIE.Platform%3DAndroid), in some countries | No | No | Not possible on a server, because it would have to see the photos. Nearest: describing a photo in your own words, matched on the device (P13) |
| Map of places | [Yes](https://support.google.com/photos/answer/6153599?hl=en&co=GENIE.Platform%3DAndroid) | No. The place is kept inside the photo if you allow it | No | Missing (P14) |
| Memories and collages | [Yes](https://support.google.com/photos/answer/9454489?hl=en&co=GENIE.Platform%3DAndroid) | No | No | Missing (P15) |
| Edit photos | [Crop, light, filters, eraser and more](https://support.google.com/photos/answer/6128850?hl=en&co=GENIE.Platform%3DAndroid) | No | No | Missing (P16) |
| Group near-identical shots | [Yes](https://support.google.com/photos/answer/14169846?hl=en&co=GENIE.Platform%3DAndroid) | No | Finds files with the same name and size only | Partly (P17) |
| Hide private photos | [Locked Folder](https://support.google.com/photos/answer/10694388?hl=en&co=GENIE.Platform%3DAndroid) | The whole app can be locked, not one folder | No | Partly (P18) |
| Moving photos | Yes, says [Ente's comparison](https://ente.com/compare/ente-vs-google-photos/). Not checked with Google | Kept as they are, shown as still pictures | The same | Partly (P19) |
| Take everything out again | [Takeout](https://support.google.com/accounts/answer/3024190?hl=en), in archive files | One file at a time | Yes, as ordinary files and folders | Have it |

## How big the work is

Small is days, medium is weeks, large is months for one experienced person. These are rough guesses. "Encryption" means that something new goes inside the sealed details or that keys are handed out in a new way.

Short names used below: **android/** is `android/app/src/main/java/com/opsdesk/drive/`, **windows/** is `windows/OpsDeskDrive/`.

### Files

| Code | Work | Size | Needs | Where it stands in the code |
|---|---|---|---|---|
| F1 | Upload and download whole folders on Android | Small | App | `android/DriveModel.kt` (`upload`, `saveTo`) |
| F2 | Send only changed parts | Medium to large | Encryption, sync program, perhaps server | `crates/drive-core/src/chunker.rs` (pieces of 1 MiB tied to one version of a file), `crates/drive-sync/src/vault.rs` |
| F3 | iPhone app, Mac app, browser | Large, each | iPhone and Mac: app only. Browser: server too | Not there. `crates/drive-ffi` could be reused. Only `share.html` and `request.html` in `crates/drive-server/static` are web pages |
| F4 | Several accounts on one server | Large | Server | `crates/drive-server/src/routes.rs` (`auth_register` refuses a second account), `migrations/0001_init.sql` (files have no owner), `delete_account.rs` (empties the whole server) |
| F5 | Shared folders | Large, after F4 | Server, encryption, apps | Only the plan in `docs/feature-recommendations.md`. The keys used in `crates/drive-ffi/src/requests.rs` are a good start |
| F6 | Folder links that follow changes, and links that allow adding | Medium | Server, encryption, app | `crates/drive-ffi/src/lib.rs` (`share_node` stores the list of files at that moment) |
| F7 | Writing together | Large | Server, encryption, apps | Not there. [Proton](https://proton.me/drive) has encrypted documents and sheets, so it can be done |
| F8 | Save changes to stored files on Android | Medium | App | `android/DriveDocuments.kt` (`openDocument` refuses) |
| F9 | Filters by kind and date | Small | App | `android/ui/DriveScreens.kt` (`Files`), `windows/MainWindow.Files.cs` (`ShowFolder`) |
| F10 | Search inside files, on the device | Large | App, and a sealed index that devices share | Not there |
| F11 | PDF, video and HEIC in the Windows preview, PDF on Android | Medium | App | `windows/Views/PreviewDialog.xaml.cs`, `android/ui/PreviewScreen.kt` |
| F12 | Scan paper | Small to medium | App | Not there. Android phones offer a ready-made scanner that works on the phone. Not checked for this app |
| F13 | Trash a folder together with its contents on Windows | Small | App, better also server | `windows/MainWindow.Files.cs` (`OnDeleteClick`), `crates/drive-server/src/routes.rs` (`delete_node`) |
| F14 | Recent files on Android | Small | App | `windows/Views/RecentPage.xaml.cs` has it |
| F15 | Clean up on Android | Small to medium | App | `windows/Views/CleanUpPage.xaml.cs` has it |
| F16 | Follow changes and tell about received files on Android | Medium | App. The server already offers it | `crates/drive-server/src/live.rs`, used only by `crates/drive-sync` |
| F17 | Pause when many files change strangely | Medium | Sync program | `crates/drive-sync/src/delete_guard.rs` looks at deleting only |
| F18 | Passkeys as a second step | Medium | Server and app | `crates/drive-server/src/two_step.rs` knows only app codes and backup codes |
| F19 | Easier server set-up and care | Medium | Installer | `deploy/install.sh`, `crates/drive-server/src/backup.rs` |

### Photos

| Code | Work | Size | Needs | Where it stands in the code |
|---|---|---|---|---|
| P1 | Also back up older photos | Small | App | `android/PhotoBackup.kt` (`since` is the moment of turning on) |
| P2 | Read a Google Takeout: dates, places, albums | Medium | App, encryption for the date | `windows/Services/ImportService.cs` |
| P3 | Read the real date from the photo and store it | Medium | App, encryption | `android/Photos.kt` (`dayOf`), `crates/drive-core/src/metadata.rs` (no date field) |
| P4 | Recognise photos put in from a PC | Small | App and sync program | `crates/drive-sync/src/vault.rs` (every file is stored as an unknown kind), `crates/drive-ffi/src/lib.rs` (`guess_mime_type` knows few kinds), `android/DriveModel.kt` (`isPicture`) |
| P5 | Choose phone folders | Small | App | `android/PhotoBackup.kt` (`COLLECTIONS`, `FOLDER`) |
| P6 | Smaller copies | Small to medium | App | `android/PhotoBackup.kt` (`run`) |
| P7 | Free up phone space | Small to medium | App | Not there. `android/PhotoBackup.kt` already records what is stored. Check the server copy first |
| P8 | Video, HEIC and zoom on Windows | Medium | App | `windows/Views/PreviewDialog.xaml.cs`, `windows/Services/ThumbnailRules.cs` |
| P9 | Share, star, save and delete from the open photo | Small | App | `android/ui/PhotoScreens.kt` (`GalleryScreen`) |
| P10 | Photo page on Windows | Medium | App | Not there. `windows/MainWindow.xaml` lists the pages |
| P11 | Albums | Medium | Encryption, app | Not there. `crates/drive-core/src/metadata.rs` knows files and folders only |
| P12 | Shared albums, partner sharing | Large, after F4, F5 and P11 | Server, encryption, app | Not there |
| P13 | Search by person, thing and text, on the device | Large | App, and a sealed index that devices share | Not there. The Windows app is built for x64 only, so on Snapdragon PCs it would probably not reach the AI chip directly. Not tested |
| P14 | Map | Medium | App | Not there. Map pictures from a map company would tell that company where you look |
| P15 | "On this day" | Small after P3. Collages: medium | App | Not there |
| P16 | Crop, rotate, light | Medium. AI tools: large | App | Not there |
| P17 | Group near-identical shots | Medium | App | `windows/Services/CleanUpPlanner.cs` |
| P18 | Locked folder | Small to medium | App | `android/AppLock.kt` locks the whole app |
| P19 | Play moving photos | Small to medium | App | `android/ui/PhotoScreens.kt` (`PicturePage`) |

## Problems for ordinary people

### Faults that were found and are now fixed

These were found by reading the code, and fixed on the same day. Photo backup can also include what was on the phone before, and photos are now sorted by the day they were taken.

1. **Deleting a folder in the Windows app spills its files.** Only the folder goes to Trash. Its files stay, and then show up at the top of the drive. Android and File Explorer do this properly.
2. **Photos added through File Explorer or PC backup do not show in Photos on Android.** They are stored without saying that they are photos. HEIC photos and MOV videos uploaded in the Windows app have the same problem. JPG, PNG and MP4 files uploaded there are fine.
3. **After restoring the server from a backup, Windows seems to be stuck.** It tells you to "choose to accept the older copy", but no button for that was found. Android has one.
4. **With Trash set to "Always", Android shows about 107 trillion days left.** Windows shows "Never".

### Confusing or missing

- Photo backup does not say that older photos stay behind.
- "Create an account" is offered on a server that already has its one account. It then fails, with a message that does not explain why.
- Links made on Windows never end unless you choose otherwise. On Android they end after 7 days. "Copy share link" in File Explorer makes one that never ends, without asking.
- A shared folder shows what was in it when the link was made. The apps do not say so.
- File Explorer says "Folders cannot be shared yet." The Windows app can share them.
- Sent files wait until you press "Collect files". Nothing tells you that they arrived.
- The page for sending files talks about bytes, chunks and a "vault fingerprint".
- The same thing has different names: "My Drive" and "Files", "Version history" and "Earlier versions".
- Windows says "Scan or enter the setup key", but there is no code to scan.
- Search results on Android do not say which folder a file is in.
- The Android app blocks screenshots, also of your own photos. Nothing explains why.
- Setting up a server needs a domain name and a command line. Most people cannot do that.

## What the README says and the code does not

- The README suggests inviting "another OpsDesk account" as the next step. The server can hold only one account, so F4 has to come first. The plan in `docs/feature-recommendations.md` does not mention this.
- The README says that there is no way to recover from a lost password. That is out of date. Both apps make a recovery key.
- The README says that server backups show "how many accounts" there are. There is never more than one.
- The README explains how to restore a server, but not what Windows then does (fault 3).
- "Android 8 to 17" is right, but only for phones with a 64-bit processor.
- The draft Store text (`store/listing.md`) names "ignore patterns" as a feature. There is no screen for it, only a settings file.

The other features in the README were found in the code. Not checked: the published downloads, the installer on a real machine, and the test results.

## What the closest rivals do well

- **Ente** (encrypted photos): [people and "describe it" search on the device](https://ente.com/help/photos/features/search-and-discovery/machine-learning), with a sealed index shared between devices, so a PC can do the heavy work for the phone. It also [reads Google Takeout](https://ente.com/help/photos/migration/from-google-photos/) with dates and albums. Both are worth copying first.
- **Proton Drive** (encrypted files): apps for iPhone, Mac and the browser, [documents and sheets](https://proton.me/drive), and [shared albums](https://proton.me/blog/proton-drive-photo-albums) for people you invite.
- **Immich** (own server, but the server sees the photos): [many people on one server](https://docs.immich.app/overview/introduction), and [map, memories, albums, stacks and doubles](https://immich.app/features).
- **Nextcloud** (own server): a warning more than an example. Its encrypted folders [cannot be changed or shared in the browser](https://docs.nextcloud.com/server/stable/user_manual/en/files/using_e2ee.html).

## What could not be confirmed

- Google's offers differ by country, plan and phone. Prices were not compared.
- The statement about receiving files without an account rests on community answers, not on a Google help page.
- Where a cell says "not checked", no Google page was read for it. A "Yes" without a link is common knowledge, not something looked up for this document.
- Google and rival pages were read through a tool that summarises them, so small details may be off.
