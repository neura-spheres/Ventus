# Account sync

Ventus on the desktop and [Ventus Mobile](https://github.com/neura-spheres/ventus_mobile) keep bookmarks, history, settings, open tabs and, if the user sets it up, passwords the same on every device of an account. Both apps read and write the same records, so a change to a format has to be made in both.

| Desktop | Mobile | Purpose |
| --- | --- | --- |
| `src/cloud/live.rs` | `VentusLive.kt` | The open connection that hears about changes |
| `src/cloud/engine.rs` | `VentusAccount.kt` | Decides when to save, and retries |
| `src/storage/cloud_merge.rs` | `CloudMerge.kt` | Record formats and merge rules |
| `src/storage/password_vault.rs` | `PasswordVault.kt` | The locked format for passwords |

## Records

Everything is in Firestore under `users/{uid}/sync/{name}`. Each record has `data`, a string of JSON, and `updated_at`, in milliseconds.

| Name | Content |
| --- | --- |
| `bookmarks` | Bookmarks, folders and the folders in them, their order, and markers for deleted ones |
| `history` | The newest 1,000 visits with the device each was made on, at most 600,000 bytes, and the newest 4,000 spans of time that were deleted (Ventus 1.0.48 and older, and the Ventus Mobile versions from before its numbers began again at 1.0.0, up to 1.0.3, keep 500) |
| `settings` | The app settings. Mobile changes only the theme, search engine and suggestions in it |
| `tabs` | One entry per device: its name, open tabs (at most 200, never private ones) and newest visits (at most 40) |
| `passwords` | The locked password list. See below |

Bookmarks and history merge item by item, and the newest edit wins. A deletion leaves a marker for a year, so an old copy on another device can't bring the item back.

A bookmark folder names the folder around it in `parent_id`, which never changes afterwards: Ventus 1.0.49 and older, and Ventus Mobile, would put an old value back. A folder that moves into another one is made again under a new ID with everything in it, and the old ID is marked as deleted. If the folder around it is gone, a folder is on the bookmarks bar.

Two devices that move the same folder before they hear of each other each make a new one. Both stay, one of them empty, and a bookmark that was added to the old folder in the meantime is on the bookmarks bar.

### Where a visit came from

The `device` on a history row is an installation ID. The first visit for each ID can also carry `device_name` and optionally `platform`. Clients cache these names separately from open tabs. A current tab record takes precedence over the cached history label. Only 64 names travel in one history snapshot, and changes to labels alone do not trigger uploads.

Visits attached to a device's tabs inherit the sender's ID. Include only that device's own visits there, even when a different account, a deletion or expired tabs make previously imported visits appear new. The full history still carries imported visits with their original IDs. A matching address and millisecond timestamp can restore an absent ID. A device name, the order of inserts and the set of devices currently online are insufficient evidence. An old row with no evidence stays unattributed.

When the desktop is updated from 1.0.48, a visit that waits for upload is placed on that computer only if it was added after a synced one. An upload marks every visit, and imports arrive marked, so nothing else can be in that position. Ventus 1.0.48 itself still sends every waiting visit with its tabs, imports included, and a receiver can't tell. Sources are only fully reliable once every computer of the account is updated.

Only the account limits the history. A computer keeps every visit until the user deletes it, about 25 MB for a year of 200 pages a day. The address bar looks at the newest 20,000 visits, and at all visits to a site that was picked there before. The History page looks at everything.

### When the account changes

The first account on a device gets the history that is already there. When a different one signs in later, visits from before that moment stay on the device and are never uploaded to it, neither with `history` nor with `tabs`. This also holds for visits made while nobody was signed in, and when the first account comes back. Each app remembers the last visit from before the change by its row ID, `sync_history_after` on the desktop and `historyAfter` on mobile, and uploads only what came later. IDs don't depend on a clock. Mobile can use an ID again after its history was cleared, so there a visit also counts as later when it was made after `historySince`. Visits that the account already has are still downloaded. Bookmarks and the open tabs do go to the new account.

A deletion that arrives from the account removes only the visits that came with or after it, never the ones from before the change, even after "clear all" elsewhere. When the first account comes back, its later deletions therefore don't reach its older visits on this device either. Deleting on the device itself removes everything that matches.

All windows of a computer share one history and one account. A window that is still signed in to the account before signs itself out at its next sync.

Two cases can't be told apart. A device that never stored its account treats the next sign-in as the first one. A device that changed accounts with an older version has no mark, so everything on it counts as the current account's until the next change.

## How a change travels

The main window holds one open connection and hears each change as it is saved. An edit made on this device is merged with the last copy heard and saved on the condition that the account still has exactly that copy. If another device was faster the save is refused, the newer copy is heard, and the merge runs again. Nothing is saved when the merge changes nothing.

After sign-in and at every start, each kind is compared once and whatever the account is missing is saved. Someone who already used Ventus before live sync therefore has nothing to do: opening the new version is enough.

## Staying inside the free plan

The free plan allows 50,000 reads and 20,000 writes a day, 1 GiB of storage and 10 GiB of downloads a month, for everyone together. A device that listens uses one read for each change, not one for each check.

- New visits travel with the `tabs` record. The large `history` record is saved only when more than 40 visits wait, after a deletion, or at sign-out.
- `tabs` is saved at most every 3 seconds for the first 20 saves in an hour, then once a minute, and after 50 every 3 minutes. An account with a single device saves every 10 minutes.
- A busy ten-hour day comes to fewer than 700 saves for one device. A test in `engine.rs` keeps it there.
- 20,000 writes a day is therefore enough for about 28 devices that are that busy at once, and for many more at normal use. Past the limit, saving stops until the next day and then catches up. More people than that need the pay-as-you-go plan.
- A full `history` record is about 200 to 350 KB, so 1 GiB holds about 3,000 to 5,000 accounts. That is why it stops at 1,000 visits.
- Downloads run out first, because every save sends the whole record to each device that listens. By estimate, not by measurement: two devices with 200 new pages a day together save `history` 5 times a day, which is about 60 to 100 MB a month, so 10 GiB is enough for about 100 to 170 such accounts, less what `tabs` needs. Raising the 1,000 or lowering the 40 makes this worse. Change either in both apps.

A record holds at most 1 MiB. Bookmarks have no limit of their own, so an account with more than about 3,000 of them (fewer with long addresses) can't save them any more. An import that would go past the limit is refused while bookmark sync is on. In every other case the engine keeps the bookmarks on the device, says so once, and tries again after the next edit. The other records are not affected.

## Passwords

Passwords are off until the user chooses a passphrase. They are locked on the device, so the database only holds text it can't read. The passphrase never leaves the device and can't be recovered.

`data` is JSON:

```json
{"v": 1, "id": "<uuid>", "salt": "<16 bytes>", "rounds": 600000, "key": "<locked key>", "list": "<locked list>"}
```

- Bytes are written as standard Base64.
- The passphrase is normalized to NFKC and trimmed, and has at least 12 characters. PBKDF2-HMAC-SHA256 with `salt` and `rounds` turns it into 32 bytes. The number of rounds follows the [OWASP password storage advice](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html). Fewer than 600,000 or more than 5,000,000 are refused, so a changed record can't weaken the lock or freeze the app.
- `key` is a random 32-byte key locked with those bytes. `list` is locked with that key. Both use AES-256-GCM and are stored as a 12-byte nonce, the text and a 16-byte tag.
- The additional data is `ventus-passwords/1/{uid}/{id}/key` and `ventus-passwords/1/{uid}/{id}/list`, so a part can't be moved to another account or place.
- The unlocked list is `{"items": [{"site", "user", "pass", "at"}], "deleted": [{"site", "user", "at"}]}`, padded with spaces to a multiple of 4,096 bytes so its size says little. It holds at most 2,000 deletions, and 500,000 bytes counted as the text of each entry plus 64. The oldest logins are left out first. Both apps have to count the same way, or they would answer each other for ever.
- For each site and username the newest `at` wins. On a tie a password wins over a deletion, and then the greater password in byte order.
- When the user removes password sync, the record becomes `{"v": 1, "id": "<uuid>", "off": true}`. Devices with that `id` then stop syncing.

- A list that can't be read is never replaced. The app says so and changes nothing.

Changing the passphrase makes a new `id` and key, and every other device asks for the new passphrase. The device that changes it first takes in what the old record holds. A phone whose record was replaced or removed keeps its own locked copy, because it may hold a password that never went up, and adds it to the next record it opens. On the desktop the unlocked key is kept with Windows data protection, on Android with Android Keystore.

Cookies, sign-in sessions and cached files are not synced. A copied session lets anyone who has it into the account without a password, and both are tied to the browser engine they came from.

## Access rules

The database must allow each account only its own records:

```text
match /users/{uid} {
  allow read, write: if request.auth != null && request.auth.uid == uid;
  match /sync/{name} {
    allow read, write: if request.auth != null && request.auth.uid == uid;
  }
}
```

## Testing

The merge and password rules are covered by `cargo test`. Each app also opens a password record made by the other: `src/storage/fixtures/password_vault_mobile.json` here, and `password_vault_desktop.json` in the mobile tests.

Tests marked "needs the database stand-in" use the Firebase emulators. Start them for the project `demo-ventus`, with accounts on port 9399 and Firestore on port 8380, then:

```powershell
$env:VENTUS_FIREBASE_API_KEY = "demo"
$env:VENTUS_FIREBASE_PROJECT_ID = "demo-ventus"
$env:VENTUS_TEST_AUTH = "http://127.0.0.1:9399"
$env:VENTUS_TEST_DATABASE = "http://127.0.0.1:8380"
cargo test --bin ventus cloud -- --ignored
```

The last two work in debug builds only. `cloud.env` wins over the first two when it exists: the tests still pass, but a phone on the same stand-in then uses another project and sees nothing. Add `VENTUS_DATA_DIR` to run the app itself with a separate profile.

### Desktop and Android history round trip

With those emulators and environment variables active, use an empty temporary directory for each run. The first desktop invocation writes 41 visits and one recent visit. The Android JVM test reads both records, adds another 42 visits and saves them. The second desktop invocation checks the source IDs, names, both arrival orders and repeat merges. The directory shares only a generated test email, project ID and synthetic desktop identity. Keep both emulators running for all three steps.

```powershell
$env:VENTUS_HISTORY_EXCHANGE = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString()))).FullName
$env:COMPUTERNAME = "Desktop Test"
cargo test --bin ventus android_history_round_trip -- --ignored --nocapture
gradle -p ../ventus-mobile/apps/android :app:testDebugUnitTest --tests "com.ardia.android.account.DesktopHistoryTest" --rerun
cargo test --bin ventus android_history_round_trip -- --ignored --nocapture
```
