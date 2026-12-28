# Brook

Brook is a desktop download manager for macOS, Windows and Linux. It starts in the menu bar or system tray. Click the download icon to see the queue, speed, time remaining and five recent results. Choose **Open Library** to search files and podcast episodes.

<img src="docs/brook.png" alt="Brook showing an active archive download, a paused disk image and three recent files" width="510">

## Getting started

Choose the archive for your platform from [GitHub Releases](https://github.com/shpaker/brook/releases). Archive names include the version number.

| Platform | Archive suffix | Installation |
| --- | --- | --- |
| macOS 15 or later, Apple silicon | `macos-arm64.zip` | Extract Brook.app and move it to Applications. |
| Windows x64 | `windows-x64.zip` | Extract the archive and run brook.exe. |
| Linux x64 | `linux-x64.tar.gz` | Extract with `tar -xzf` and run `./brook`. |

The macOS bundle has an ad hoc signature and no Developer ID notarization. Windows builds lack Authenticode signatures. Gatekeeper or SmartScreen may warn or block launch. Linux builds target Ubuntu 24.04 with X11 or Wayland, XCB, xkbcommon, Fontconfig, ALSA and a compatible graphics driver. Use `ldd ./brook` to check shared libraries.

## Using the tray

Click the icon again, press Esc on the queue or switch to another app to hide the panel. Downloads continue with all windows closed. The icon shows whether the queue is idle, active, paused or needs attention. Right-click the icon or use **⋯** in the header to see the active count, total speed and shortcuts.

On Linux, Brook uses StatusNotifierItem. If clicking the icon opens a menu, choose **Show Brook**. On Wayland the compositor places the panel. If the tray is unavailable, Brook opens the same queue in a regular window.

## Download notifications

When neither the queue nor the Library has focus, Brook sends a system notification for downloads that finish, fail or need your attention. Successful automatic podcast downloads, pauses, cancellations and automatic retries are silent. Click a notification to select the file or episode in the Library. Brook clears any search or filter that hides it.

Notifications are on by default and include the file name, which may appear on the lock screen. Turn them off in **Settings → Downloads → Download notifications**. Delivery and click support depend on your desktop and system settings. On macOS, launch **Brook.app** and allow notifications when prompted. The first alert may be missed while you respond.

## Settings and About

Open **Settings…** from the tray or **⋯** to choose a default folder and manage automatic updates for Brook and installed media tools. Changes take effect immediately. The folder applies to new downloads and leaves an existing draft alone. Choose **About Brook** or click the information icon in the queue for the installed version and a link to the [GitHub repository](https://github.com/shpaker/brook).

## Downloads

Press **+** and enter an HTTP or HTTPS link. For a direct file, check the folder and choose **Download**. Expand the folder to change it or choose **Set as default**. When the type is unclear, choose **Download file** or **Analyze media**. Brook waits for your choice before contacting the site. Ordinary file downloads block HTTPS to HTTP redirects.

Brook keeps one draft in memory. Hiding the panel preserves the link and folder. Opening **New Download** from history or the tray returns to that draft, even if the clipboard has changed. Click **×** in the top-right corner of **New download** or press Esc to discard the draft. If a media picker is open, Esc closes it first. Adding the download or quitting Brook also clears the draft.

When a server supports ranges and a strong version validator, Brook downloads parts in parallel. Pausing discards unconfirmed bytes from the progress counter. **Resume** continues from verified parts after a pause or restart. If a server rejects the first range before any progress was saved, Brook can switch to one stream. If the source changed after a checkpoint or a single stream was interrupted, Brook asks before starting over.

In the queue, click a completed download to show it in Finder or your system file manager. Use **⋯** for details, copying a link, cancellation or removing a history entry. Removing a completed entry keeps the file. Links can contain credentials. Brook retains links locally for resuming and copying.

Use **Quit Brook** to exit. If downloads are active, **Pause all and quit** saves progress and exits. Resume manually after reopening. When the tray is unavailable, closing the regular queue window also offers **Keep downloading** to minimize it.

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Add download | ⌘N | Ctrl+N |
| Open Library | ⌘J | Ctrl+J |
| Settings | ⌘, | Ctrl+, |
| Search history | ⌘F | Ctrl+F |
| Copy link | ⌘C | Ctrl+C |
| Details | ⌘I | Ctrl+I |

Use the arrow keys to select, Space to pause or resume, Enter to activate, Shift+F10 to open the menu and Esc to go back.

### Library

Choose **Open Library** and select **Files** or **Podcasts**. Select a row to see its details in the inspector on the right. Hide the inspector from the toolbar to give the list more room. Both sections share the active queue in the tray and keep separate histories.

In **Files**, filter by status and search by file name or site. Back and Forward revisit status filters. Press Esc to clear the search, then Esc again to close the Library.

Click a row to select it. Double-click or press Enter to show a completed file in its folder or see details for an unfinished download. Right-click a row or press Shift+F10 for more actions.

**Clear Downloads** asks for confirmation before removing completed and canceled entries that match the current view. It keeps files on disk and preserves active, paused, interrupted and failed downloads.

### Podcasts

Open **Library → Podcasts → +** and paste a public RSS feed or an Apple Podcasts show link. For Apple links, Brook looks up the publisher's public feed and checks it directly from then on. Shows need downloadable audio enclosures. Subscriptions work without media tools.

By default Brook downloads the latest episode and adds new releases until it has five. It checks feeds on startup and every hour while running, even with the windows closed. Use **Refresh subscriptions** to check now. If more than five episodes arrive between checks, Brook downloads the newest five. Change the interval, automatic downloads and storage limit under **Podcast defaults**. Each show can override the download and storage settings.

Choose **Nothing**, **Latest**, **Several** or **All episodes** when subscribing. **All episodes** selects unlimited storage for that show. Each subscription has its own folder under `Podcasts` in the download folder used when subscribing. Search by show or episode title, select an older episode to download it, or reveal a saved episode in its folder.

Brook removes an older automatic download only after saving its replacement. Manual downloads and episodes marked **Keep episode** stay outside the limit. Reducing the limit shows how many files would be removed and asks for confirmation. Brook marks unavailable downloads as kept when you reduce the limit, so reconnecting a drive cannot trigger an unexpected deletion. Finish or cancel pending downloads before unsubscribing. Unsubscribing keeps files by default and offers to remove automatic downloads.

Saving podcast settings or adding a subscription upgrades the local profile to version 7. Earlier versions of Brook cannot open the upgraded profile.

### Public video and audio

Paste a link to a single public post. Brook recognizes common media links locally. On first use, choose **Install media tools** to download the [optional components](docs/media-tools.md). Once installed, pasting a recognized link starts analysis. If Brook suggested a link from the clipboard, choose **Analyze media** to start.

Choose **Video** for the best available quality or select a resolution. **Audio** offers the original audio, MP3 or M4A. **Advanced** shows available variants for the current choice. Choose **Download** to add one file to the queue. Site support depends on yt-dlp and can change. Brook does not import browser cookies. Sign-in, live streams, photo galleries and playlist downloads are outside this feature.

One media download runs at a time. **Resume** checks the original link and saved bytes. Some sites require retransmitting the saved prefix to check it. A separate audio track and final assembly may need to run again. Allow room for the source tracks and the assembled file. The first media job requires profile version 6 or later. Brook upgrades older profiles automatically.

### Rate limits for file downloads

On HTTP 429 Brook shows **Rate limited** with a countdown. Downloads from that origin wait together. Brook preserves Retry-After deadlines across restarts. Without a usable deadline, the delay starts at 30 seconds and doubles up to five minutes. Requests resume one at a time and concurrency increases after confirmed progress. After ten consecutive refusals without progress, use **Resume** on the interrupted download.

### Updates

Install the first version with update support manually. Release builds check GitHub for newer stable versions and download updates in the background. Choose **Check for Updates…** from the menu to check manually or open **Settings…** to disable automatic checks. If a background check fails, choose **Updates** in the queue to see the reason. Choose **Retry** to check again. **Open releases** opens the downloads page.

Choose **Update and restart** or **Pause all and update** to install, or **Later** to postpone. After a successful installation, Brook restarts and opens the download queue. Installation requires a writable application directory. If you update from an older version that asks you to reopen Brook, open it manually after it closes.

The same automatic update setting covers installed media components. You can also check them manually in **Brook updates**.

Brook verifies the Ed25519 signature on SHA256SUMS and checks the archive digest before installation. To verify a signed release manually, use a trusted copy of [update.pub](assets/update.pub) with OpenSSL 3 and compare your archive's SHA-256 with the corresponding line.

```sh
openssl pkeyutl -verify -pubin -inkey update.pub -rawin -in SHA256SUMS -sigfile SHA256SUMS.sig
```

## Building

Use Rust 1.101 with rustup. Install Command Line Tools on macOS, MSVC and Windows SDK on Windows or the [CI packages](.github/workflows/ci.yml) on Linux.

```sh
cargo run --locked
cargo build --release --locked
target/release/brook --version
cargo test --locked --no-default-features
```

On macOS, `just app` builds a locally signed `target/release/Brook.app`. Run `just check` for formatting, Clippy and tests. Set `BROOK_APP_DIR` to isolate a test profile. Only one instance can own each profile. Brook backs up supported v1 profiles before importing them.

Read the [architecture](docs/architecture.md), [desktop frontend](docs/frontend.md), [chunking rules](docs/chunking.md), [recovery model](docs/resume.md), [audit](docs/audit.md) and [contribution guide](CONTRIBUTING.md).

[Lucide](https://lucide.dev/) icons use the [bundled license](assets/LICENSE). The text input derives from the [GPUI example](https://docs.rs/crate/gpui/0.3.0/source/examples/input.rs) under [Apache 2.0](assets/GPUI-LICENSE).
