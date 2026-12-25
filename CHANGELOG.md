# Changelog

All notable changes to Ventus should be documented here.

This project uses simple version sections. Dates use `YYYY-MM-DD`.

## Unreleased

- Added bookmark import, under Settings, Bookmarks. Ventus finds Chrome, Edge, Brave, Vivaldi, Opera, Firefox, Zen and other browsers on this computer, and reads the HTML file that any browser can export. If you are signed in, imported bookmarks sync to your other devices right away. The welcome screen offers it too.
- Added bookmark export, next to Import. It saves an HTML file that Chrome, Edge, Firefox and other browsers can import.
- Ventus now says so when there are more bookmarks than an account can hold, instead of failing to sync without a word.
- Fixed the eighth quick link on the new tab page moving to a second line.
- Fixed bookmarks after the 20th on the bookmarks bar being hidden. They are in the menu at the end of the bar now.
- Rebuilt account sync. A change on one device now shows on the others within seconds, instead of the next time Ventus starts. Existing accounts need nothing: everything already on this computer is saved the first time the new version opens.
- Added open tabs from other devices to the History menu.
- Added password sync, off until you set it up. Passwords are locked with your own passphrase before they leave the computer. You can change it, start over, or remove the passwords from your account, which asks first.
- Added switches for what this computer syncs, under Settings, Account.
- Fixed bookmarks saved without `https://`, which neither opened nor synced.
- Fixed only the newest 150 history pages being synced. Up to 1,000 are now.
- Prepared open-source project documentation.
- Added contributor, collaborator, security, support, and community guidance.

## 0.1.0 - Initial Development

- Rust, Tao, Wry, and WebView2 desktop browser shell.
- Custom chrome UI with toolbar, sidebar, settings, and new tab page.
- Tabs, workspaces, bookmarks, history, downloads, search engines, and AI provider wiring.

