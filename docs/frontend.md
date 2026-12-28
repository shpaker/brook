# Desktop frontend

Brook has one download queue. The tray panel and the regular window are two ways to display it. The Library, Settings and About windows can stay open alongside either one. Closing a view releases its GPUI resources. The application session keeps transfers running even when there are no windows.

## Ownership

```text
App
└── Shell
    ├── Tray (optional) ── events ──► Shell
    ├── Session ◄── snapshots ── DownloadManager
    │           └── commands ───► DownloadManager
    ├── Queue slot     ── DownloadsView (Panel or Main) ──┐
    ├── History slot   ── DownloadsView (History) ────────┴── observe the same Session
    ├── Settings slot  ── PreferencesView (Settings)
    └── About slot     ── PreferencesView (About)
```

| Module | Responsibility |
| --- | --- |
| [main.rs](../src/main.rs) | Start GPUI in explicit quit mode, bind application shortcuts and show a startup error if the profile cannot open. |
| [shell.rs](../src/ui/shell.rs) | Own the tray, the session entity and four window slots. Route application actions, position the panel and switch to a regular window if needed. |
| [session.rs](../src/ui/session.rs) | Own the manager, one snapshot subscription, the queue summary, one draft, update state and exit coordination. |
| [ui.rs](../src/ui.rs) | Handle input and row actions. Each view owns its selection, scroll position, focus, search query and local menus. |
| [render.rs](../src/ui/render.rs) and [input.rs](../src/ui/input.rs) | Draw shared controls, rows, menus and sheets. Keep GPUI text fields and cursor state in their window. |
| [library.rs](../src/ui/library.rs) and [render/library.rs](../src/ui/render/library.rs) | Filter downloads by status, navigate between filters and draw visible rows in a uniform list. |
| [preferences.rs](../src/ui/preferences.rs) and [settings.rs](../src/ui/settings.rs) | Present the default folder, notification and update preferences, current version and repository link. Store the two switches independently in the profile. |
| [notifications.rs](../src/ui/notifications.rs) | Format download results for the system notification center and recover the download ID on activation. |
| [presentation.rs](../src/ui/presentation.rs) | Derive the tray status and header speed from the same snapshot. Format row labels, sizes, dates and progress. |
| [tray.rs](../src/ui/tray.rs) | Define events, menu commands, status and icon artwork shared by both adapters. |
| [desktop.rs](../src/desktop.rs) and [update.rs](../src/ui/update.rs) | Reveal files in the system file manager, supply assets and handle platform-specific update operations. |

## From a click to a window

A tray click, a menu choice or a shortcut enters the shell through the same event path. Native callbacks enqueue events. GPUI defers dispatch until the originating view releases its borrow. Each slot moves through closed, opening and open. Repeated requests reuse the existing window or wait for the pending open. Close callbacks check the window ID so a delayed callback cannot clear its replacement.

| Surface | Content | On close |
| --- | --- | --- |
| Panel | Compact queue and five recent results | Hide the panel and keep the session. Losing focus also hides it, except during folder selection. |
| Main | The same queue in a regular, resizable window | Request a safe exit. Offer to minimize while downloading so the queue stays accessible without a tray. |
| Library | Files and Podcasts with separate lists and a collapsible inspector | Release this window only. Keep the saved Main dimensions. |
| Settings | Default folder, download notifications and update controls | Keep saved preferences and any open draft. |
| About Brook | Version and repository link | Release this window only. |

The [macOS and Windows adapter](../src/ui/tray/native.rs) converts the tray icon position to logical coordinates on its display. The shell fits the panel to the visible area and centers it when the host supplies no anchor. The [Linux adapter](../src/ui/tray/linux.rs) registers a StatusNotifierItem on a worker thread. Wayland controls final placement. Missing or timed-out registration, lost tray service or a panel creation error opens Main with the existing session.

## Library and settings

The [Library](../src/ui/render/library.rs) sidebar switches between Files and Podcasts. Both sections have a searchable list and a collapsible inspector. Search and status changes invalidate hidden selections. The list draws only the visible rows. In Files, Back and Forward keep the query while changing the status filter.

The [podcast view](../src/ui/podcasts.rs) tracks the selected show and episode key across updates. It sends subscription changes to the manager. The tray includes active episode transfers. Files history and Clear Downloads exclude them. Automatic episode successes are silent. A notification for an episode opens Podcasts.

**Clear Downloads** captures the IDs of matching completed and canceled downloads before showing the count. The manager rechecks those IDs and excludes unsaved jobs and partial files. It removes the eligible records in one SQLite transaction before changing the snapshot. No downloaded files are deleted. Individual removals that could discard progress still require their own confirmation.

Following the [macOS settings guidelines](https://developer.apple.com/design/human-interface-guidelines/settings), Settings opens from the application menu or Command-Comma. Choosing a folder submits SetFolder through the manager. This window has its own picker and error state. About links to the repository in the default browser.

## Shared state and local interaction

The [manager](../src/manager.rs) serializes commands and publishes snapshots. Views read the latest snapshot to render rows and validate actions by download ID. A change from another window can invalidate a row menu, details sheet or confirmation. The view dismisses it on refresh. History keeps its own query and selection when the queue selects a new download.

**New Download** always targets the queue. The session reads a valid clipboard link on creation of a fresh draft. Edits update the draft in memory. Reopening the panel rebuilds the fields from that draft. A folder picker or submission result applies only to its originating draft ID. Canceling the form or successfully adding a download clears it. Setting a default folder keeps it open.

The form starts with one URL field. A recognized file address offers **Download**. An unknown address offers **Download file** and **Analyze media** with equal priority. Pressing Enter in the URL field moves focus to the actions. Neither action runs until selected. A deliberate paste of a recognized media address analyzes the link if the media tools are installed. A suggestion prefilled from the clipboard waits for the user to request analysis. On first use, the user confirms the media tools installation before running analysis.

The session performs analysis off the UI thread and discards results for replaced addresses. The result shows the available video and audio choices, with additional combinations under **Advanced**. A thumbnail is optional and loads separately. The user can expand the folder control, choose a directory and set the default with the same controls used for files. Downloading again from history preserves the chosen media format.

The watch channel can skip intermediate snapshots. For Add, AddMedia and SetFolder, `send_form` puts the command on the normal queue and returns a one-shot reply after snapshot publication. The form uses that reply to show an error or accept the result, even if its window closed in the meantime.

## Download notifications

The session calls `DownloadManager::subscribe_outcomes` once at startup. This stream delivers each new completed, failed or interrupted attempt, including media downloads and explicit retries. It never replays recovered history. Successful publication includes the database commit. Waiting, automatic fallback, pause and cancellation do not produce notifications.

The shell checks whether the queue or Library has focus. With neither active and notifications enabled, the session posts the result and file name through GPUI. Each attempt has a distinct tag containing the download ID. A click flushes pending manager commands before opening or reusing the Library. The Library clears only filters and queries that hide the target, then selects it and scrolls it into view. If the download has been removed, a new Library opens without a selection. An existing Library keeps its selection and any open dialog.

## Quit and installation

Before deciding whether to quit, the session locks new actions and calls `flush_commands`. The manager publishes the effect of earlier commands, including a resume sent immediately before quit. Active downloads and unsaved changes require confirmation. Before a confirmed quit or update, the session checks again for newly active downloads. It sends PauseAll and waits for a snapshot with pause acknowledged, no active transfers and no unsaved changes. Application shutdown drops the tray and joins the manager.

The same automatic update setting controls Brook and installed media tools. The session installs and updates the tools in the background. The update dialog can also check the installed tools on demand.

After an unsuccessful Brook update check, the dialog displays the reason, **Retry** and **Open releases**. A successful installation restarts Brook and opens the queue in its regular window, including when a tray is available. If installation fails, the session stays open and shows the error.

## Interface review and regression checks

Use [WCAG 2.2](https://www.w3.org/TR/WCAG22/) as a reference for contrast, keyboard focus and control size. Check both appearances, a narrow window and a long file name.

| Area | Regression to check |
| --- | --- |
| Tray and queue | Open the menu with the keyboard. Move between commands with the arrows. The information icon opens About and an available update has its own action. |
| New download and media | The **×** button and Esc clear the draft. Back returns to the address. Tab to an option in the quality or format picker. Esc returns focus to the picker and a second Esc clears the draft. Hiding the tray panel keeps the draft. |
| Library | Select a row, search for a different file and move focus out of the field. The hidden file must never respond to a shortcut. Open the menu of an active item, then pause it from the queue. The menu must close when its actions change. Clear a filtered result and verify that the other records and all files remain. |
| Podcasts | Subscribe to a local RSS fixture with three episodes. Check that only the latest downloads by default. Download an older episode and hide and reopen the inspector. Double-click a downloaded episode and verify that the file manager reveals it. Verify that both files appear in Podcasts, stay out of Files and survive clearing file history. Reduce the limit, cancel the confirmation and verify all files remain. |
| Keyboard and accessibility | Press Space and Enter on the automatic update switch. Each press must toggle it once. Activate a missing file in the Library with a screen reader and verify that Details opens. |
| Details and confirmation | Read long paths at the minimum width. Check the status appears once and destructive buttons have legible white labels in both themes. |
| Settings and About | Reopen both windows twice. Cancel folder selection, then save a valid change and restart. Check that the same preferences appear and the version matches the installed build. |
| Notifications | Start a slow local download and close every window. Click the system alert and verify the selected Library row. Repeat with a hidden result. Click an alert for a removed result while the clear history prompt is open and verify the prompt stays open. Check that focusing either download window or turning off **Download notifications** suppresses new alerts. Restart to verify the preference and silent history. |
| Updates and quit | Check the automatic update setting across windows. Cancel a quit prompt and verify the active queue and open draft remain available. |

Test a failed update check with a disposable profile. Confirm the dialog reports the reason, waits for **Retry** and checks again when you click it. Test installation between two packaged builds with the same temporary profile and a separate download directory. Choose **Later** first and confirm Brook stays open. With an active resumable download, choose **Pause all and update**. Confirm that the old process has exited, one queue window opens even when the tray is available, **About Brook** shows the new version and the saved progress is available. With a separate copy in an unwritable installation directory, confirm an installation error leaves Brook open.

## Extending the frontend

Add a cross-window action to the shell event path. Put shared state in the session and window-local interaction in the view. Add queue behavior to the manager and expose it through commands and snapshots. Keep platform callbacks independent of download logic.

For manual checks, use a temporary `BROOK_APP_DIR`, a separate download directory and a local HTTP fixture. Open history twice, return to a draft after hiding the panel, remove a row while its menu is open in the other window, and quit immediately after Resume. Verify that a download completes byte for byte with every window closed. Repeat startup without a tray and verify the queue remains reachable.

Test notifications from the packaged app on each platform. On macOS use `just app` and launch `Brook.app` since GPUI skips notifications outside an application bundle. On Windows run the extracted executable. On Linux use a desktop session with a notification service. Check that blocking notifications in the OS leaves downloads and the tray usable.

Check the top-right **×** button in **New download** with an empty field, an invalid address, a file link, a media link and an unknown link. For the media case, copy a local `.m3u8` URL before opening the form and expand the folder control. Clear the clipboard before clicking **×**. Verify that the queue stays unchanged and reopening the form shows an empty field.
