# Changelog

All notable changes to Ventus should be documented here.

This project uses simple version sections. Dates use `YYYY-MM-DD`.

## Unreleased

- Added bookmark folders inside folders. Importing keeps the folders as they were in the other browser. Before, "Trading Tools" in "Coll" became a folder "Coll / Trading Tools" on the bar. Import the same bookmarks again to put those right. Exporting and account sync keep the folders too.
- Folders on the bookmarks bar open as menus, and folders in them open next to them when you point at them. Drag anything into, out of or between folders, and hold it over a folder to open that one. Drop on the edge of a folder on the bar to put something next to it. The arrow keys, Enter, F2 and Delete work on the bar too.
- Right-click a bookmark or folder to open everything in it, sort by name, move, rename, edit the address or add a folder. Deleting a folder now deletes what is in it. "Undo" brings back what you deleted or moved.
- Bookmarks in Settings is a folder tree with search and selection of several items. It opens with Ctrl+Shift+O.
- Right-click a video, picture or audio player to download it, also inside embedded frames. For streams you can choose the quality. On sites with their own menu, such as YouTube, right-click twice.
- Right-click follows the same rule as other browsers now. The menu also opens on sites that stop the click without having a menu of their own, and a site can no longer open it by itself. Pictures inside embedded frames get "Copy image", "Save image as" and the rest too.
- The media download arrow is off by default now, because it could cover the buttons of a site. Turn it on with "Show media download button" in Settings, General.
- The media download arrow now works on pictures too, and on videos and audio inside embedded frames. Icons, avatars, game pieces, backgrounds and small thumbnails do not get it. Downloads, Page media lists what the page and its frames have loaded.
- Ventus picks the right video more often on pages with several players. When it cannot tell, it opens Page media instead of saving the wrong one. Saved media is named after the site and the time.
- Added "Detect page media" in Settings, General. Turn it off to stop looking for media. If you had turned the download button off before, detection stays off as well.
- Redesigned History in Settings. Filter by date, your own dates, device and site, sort by newest, oldest or most visited, and select several pages to open, copy or remove. The filters open with the button next to the search box and stay after restarts and updates.
- History now remembers which device a page was opened on. Older visits without a known device show as "Source not recorded" instead of a guess. Devices with the same name stay apart, and names stay after a device has not been used for a while.
- Fixed history following into another account. When you sign in with a different account, what was visited before stays on this computer and is not uploaded. What the new account deleted elsewhere does not remove it either.
- Fixed Today, 7 days and 30 days in History leaving out pages that were not loaded yet.
- Fixed account sync shortening the history of this computer to 1,000 pages. The account still carries the newest 1,000.
- Made the address bar and the History page fast with a history of many years. This computer keeps every page, and the window no longer waits while History loads. The address bar suggests from the newest 20,000 visits and from sites you picked there before. History in Settings finds everything.
- Made the history in the account smaller, so syncing it downloads less.
- Made the sound icon on tabs bigger.
- Fixed updates turning settings back to their defaults, such as Developer mode, beta updates, AI apps, privacy and downloads. One setting that cannot be read no longer resets the others.
- With transparent glass on, the new tab search box is glass too, like the menus.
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

