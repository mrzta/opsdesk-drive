# Windows Event Viewer Logging

OpsDesk Drive for Windows writes privacy-safe operational and error records to the standard Windows **Application** event log under the event source **`OpsDeskDrive`**.

Both the desktop app (`OpsDeskDrive.exe`, `component=app`) and the background sync program (`OpsDeskDriveSync.exe`, `component=sync`) write to this source. The File Explorer shell menu library (`OpsDeskDriveMenu.dll`) does not write directly to Event Viewer so it cannot slow down or destabilize File Explorer.

## Viewing Events

1. Open **Event Viewer** (`eventvwr.msc`).
2. Go to **Windows Logs -> Application**.
3. Choose **Filter Current Log...**, open the **XML** tab, tick **Edit query manually** and paste:

```xml
<QueryList><Query Path="Application"><Select>*[System[Provider[@Name='OpsDeskDrive']]]</Select></Query></QueryList>
```

`OpsDeskDrive` is not in the list of event sources, because adding it there needs administrator rights. For the same reason `Get-WinEvent` cannot find it by `ProviderName`. From PowerShell:

```powershell
Get-WinEvent -LogName Application -FilterXPath "*[System[Provider[@Name='OpsDeskDrive']]]" -MaxEvents 50 |
    ForEach-Object { "$($_.TimeCreated)`n$($_.Properties[0].Value)`n" }
```

## Privacy Guarantees

Other Windows users on the same PC can read the Windows Application log, and users may share entries with support. The event logger enforces zero-knowledge privacy in its API: callers can only pass fixed event IDs, enums, numeric counts/durations, sanitized exception metadata, or a Rust panic's source file basename and line number. No method accepts free-form text or raw exception/panic messages.

Never logged (not even truncated, hashed, or in debug builds):

- File or folder names, paths, extensions, contents, exact file sizes, or search queries
- Emails, user names, Windows account names/SIDs, device names, server addresses, or IP addresses
- Passwords, recovery keys, encryption keys, tokens, two-step codes, or share/file-request links
- File, folder, share, request, or account IDs
- Raw exception messages, panic messages, server response bodies, or stack traces containing file paths

Allowed fields only:

- Fixed event ID and fixed message text written in source code
- App version (`vX.Y.Z`), component (`app` or `sync`), and a fresh random per-run ID (`run`)
- Exception CLR type name, HRESULT, HTTP status code, OS error code, and OpsDesk Drive's own method names (no paths)
- Rust panic source file basename (e.g. `main.rs`) and line number
- Counts and durations (`duration_ms`, `uptime_ms`)

Nothing is ever sent over the network.

## Non-Admin and Microsoft Store (MSIX) Behavior

- OpsDesk Drive runs without administrator rights and never requests elevation.
- Both components call Win32 `RegisterEventSourceW(NULL, L"OpsDeskDrive")` and `ReportEventW(...)` directly with `lpUserSid = NULL`. Per Microsoft documentation, when a source name is not registered in `HKLM\SYSTEM\CurrentControlSet\Services\EventLog`, the Windows Event Log service routes events to the **Application** log without requiring admin privileges or registry writes.
- Because no `EventMessageFile` DLL is registered in `HKLM` (and MSIX's `windows.customDesktopEventLog` extension requires Windows 11 22H2+, machine-wide scope, and the restricted `microsoft.classicAppCompatElevated` capability), Event Viewer displays a standard Windows header (*"The description for Event ID ... from source OpsDeskDrive cannot be found..."*) above *"The following information was included with the event:"*, followed by the complete readable OpsDesk Drive event text.
- If the Event Log service is unavailable or refuses a write, the logger silently continues without blocking or crashing the app.
- Repeated high-frequency events (uploads, downloads, retries, offline detections, conflicts, skipped files, and identical failures) are grouped within a 5-second window so syncing thousands of files does not flood the log.

## Common Envelope Fields

Every event entry includes:

| Field | Description |
| --- | --- |
| `event` | Event name and numeric Event ID, e.g. `AppStarted (1001)` |
| `level` | `Information`, `Warning`, or `Error` |
| `component` | `app` (`OpsDeskDrive.exe`) or `sync` (`OpsDeskDriveSync.exe`) |
| `version` | App or sync version (e.g. `v0.1.9`) |
| `run` | Random 16-hex-character ID generated fresh on each process start |
| `message` | Fixed summary sentence |

## Event Catalog

### Information

| Event ID | Name | Component | Meaning | Fields |
| --- | --- | --- | --- | --- |
| `1001` | `AppStarted` | `app` | Desktop app started | `packaged` (`store` \| `standalone`), `mode` (`normal` \| `background_update` \| `smoke_test` \| `sample`) |
| `1002` | `AppStopped` | `app` | Desktop app exited cleanly | `uptime_ms` |
| `1003` | `SyncStarted` | `sync` | Background sync daemon started | `packaged` (`store` \| `standalone`) |
| `1004` | `SyncStopped` | `sync` | Background sync daemon stopped | `uptime_ms`, `reason` (`normal` \| `sign_out` \| `error`) |
| `1101` | `SignInResult` | `app`, `sync` | Sign-in, registration, session restore, or account recovery finished (logged as `Error` on failure) | `outcome` (`succeeded` \| `failed` \| `unauthorized` \| `two_step_required` \| `canceled`), `flow` (`password` \| `register` \| `restore_session` \| `recovery` \| `sync_daemon`), optional `error_kind`, `exception_type`, `hresult`, `http_status`, `os_error` |
| `1102` | `SignOutResult` | `app`, `sync` | Sign-out or session expiration completed | `outcome` (`succeeded` \| `session_expired` \| `partial` \| `failed`), optional `error_kind`, `exception_type`, `hresult`, `http_status`, `os_error` |
| `1201` | `SyncCycleStarted` | `sync` | A sync cycle began | `trigger` (`initial` \| `local_change` \| `remote_change` \| `manual` \| `periodic` \| `retry`) |
| `1202` | `SyncCycleFinished` | `sync` | A sync cycle finished (`Warning` on partial/needs attention, `Error` on failure) | `outcome` (`up_to_date` \| `needs_attention` \| `partial` \| `failed`), `duration_ms`, `uploaded`, `downloaded`, `deleted`, `conflicts`, `skipped`, `errors` |
| `1203` | `SyncPaused` | `sync` | Background syncing paused | `reason` (`user` \| `metered_connection` \| `battery_saver`) |
| `1204` | `SyncResumed` | `sync` | Background syncing resumed | `reason` (`user` \| `conditions_cleared`) |
| `1301` | `UploadsFinished` | `app`, `sync` | Grouped summary of completed uploads (counts only) | `succeeded`, `failed`, `canceled`, `duration_ms` |
| `1302` | `DownloadsFinished` | `app`, `sync` | Grouped summary of completed downloads (counts only) | `succeeded`, `failed`, `canceled`, `duration_ms` |
| `1401` | `ShareChanged` | `app`, `sync` | A share link was created or removed | `action` (`created` \| `removed`), `target` (`file` \| `folder`), `has_expiry` (`true` \| `false`), `has_password` (`true` \| `false`) |
| `1402` | `FileRequestChanged` | `app` | A file request was created, removed, or had uploads collected | `action` (`created` \| `removed` \| `collected`), `count` |
| `1501` | `ItemRestored` | `app`, `sync` | Items were restored from trash, version history, undo, or delete guard | `source` (`trash` \| `version` \| `undo` \| `delete_guard`), `count` |
| `1502` | `ItemDeleted` | `app`, `sync` | Items were moved to trash, permanently deleted, or deleted during sync | `kind` (`trash` \| `permanent` \| `sync`), `count` |
| `1601` | `SettingChanged` | `app` | A preference or security setting was changed (setting name only, never its value) | `setting` (`auto_download_updates` \| `update_source` \| `speed_and_battery` \| `free_up_space` \| `hidden_folders` \| `retention` \| `two_step_auth` \| `password` \| `recovery_key` \| `server_address` \| `files_view_mode`) |
| `1701` | `BackupStateChanged` | `sync` | Folder backup configuration changed | `action` (`enabled` \| `disabled` \| `removed_missing` \| `kept_missing`), `active_folders` |
| `1801` | `UpdateInstalled` | `app` | Update installer launched or updated version detected on launch | `stage` (`launched` \| `detected_on_start`), `previous_recorded` (`true` \| `false`) |

### Warning

| Event ID | Name | Component | Meaning | Fields |
| --- | --- | --- | --- | --- |
| `2001` | `OperationRetried` | `app`, `sync` | Grouped retry of a transient failure or user-triggered transfer retry | `operation` (`sync` \| `backup` \| `http_request` \| `transfer` \| `connect` \| `update` \| `sync_command` \| `other`), `reason` (`user_requested` \| `network` \| `timeout` \| `server_error` \| `conflict` \| `in_use` \| `other`), optional `http_status`, `count` |
| `2002` | `OfflineDetected` | `app`, `sync` | Grouped network unreachable / timeout warning | `operation` (`sync` \| `backup` \| `http_request` \| `download` \| `auth` \| `load_files` \| `transfer` \| `update_check` \| `vault_request`), `count` |
| `2003` | `SyncConflict` | `sync` | Grouped sync conflict warning | `resolution` (`newest_wins_version_kept` \| `retry_needed`), `count` |
| `2004` | `FileSkipped` | `app`, `sync` | Grouped count of skipped files (reason code only) | `reason` (`ignored_pattern` \| `in_use` \| `reparse_point` \| `online_only` \| `different_vault` \| `damaged_metadata` \| `unreadable` \| `other`), `count` |

### Error

| Event ID | Name | Component | Meaning | Fields |
| --- | --- | --- | --- | --- |
| `3001` | `ActionFailed` | `app`, `sync` | Grouped error for a failed user or background action | `action`, `error_kind`, optional `exception_type`, `hresult`, `http_status`, `os_error`, `methods`, `inner_count`, `inner_types`, `count` |
| `3002` | `UnhandledException` | `app` | Unhandled .NET/WinUI exception (deduplicated per exception instance; nested exceptions combined into one entry) | `source` (`win_ui_thread` \| `app_domain` \| `unobserved_task` \| `startup`), `exception_type`, `hresult`, optional `http_status`, `methods`, `inner_count`, and per-inner `innerN_type`, `innerN_hresult`, `innerN_http_status`, `innerN_methods` |
| `3003` | `RustPanic` | `sync` | Unhandled panic in `OpsDeskDriveSync.exe` (in addition to local `sync.log`) | `file` (source file basename only, e.g. `main.rs`), `line` |
