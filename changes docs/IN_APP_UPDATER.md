# In-App Update Notification & Check-Now Service Architecture

Developer reference for OpenSense's unified **Update Notification Service**, which combines a lightweight background conditional `ETag` (`If-None-Match`) monitor (surfacing an **Update available** card on the **Dashboard** when CI/CD ships a release) with an on-demand **Check now** button in **Settings → Updates**—while eliminating the legacy daily update timer and periodic settings disk writes.

---

## 1. Architecture & Component Ownership

| Component | File | Responsibilities |
|---|---|---|
| Repo & Version Source | [`Directory.Build.props`](../Directory.Build.props) | Defines `<Version>` (`Major.Minor.Patch`) and `<RepositoryUrl>`, embedded into `OpenSense.dll` as `AssemblyMetadataAttribute("RepositoryUrl")`. |
| Conditional Release Client | [`src/OpenSense.Core/Updates/GitHubUpdater.cs`](../src/OpenSense.Core/Updates/GitHubUpdater.cs) | Sends `GET /releases/latest` with optional `If-None-Match` (`304 Not Modified` = 0-byte body, 0 GitHub rate-limit points), filters drafts/prereleases, selects `-Setup-{arch}.exe` / `-Portable-{arch}.zip`, streams downloads (`80 KB`), and enforces mandatory SHA-256 verification. |
| Release Monitor | [`src/OpenSense.Core/Updates/UpdateMonitor.cs`](../src/OpenSense.Core/Updates/UpdateMonitor.cs) | WinUI-free monitor (`DefaultInitialDelay = 5 s`, `DefaultPollInterval = 15 min`) caching only `_etag` and `_latest`. Provides `CheckOnceAsync` (conditional background ETag poll respecting declined tags) and `ForceCheckAsync` (uncached on-demand check for Settings that ignores declined tags and surfaces network errors). |
| Portable File Swapper | [`src/OpenSense.Core/Updates/PortableUpdate.cs`](../src/OpenSense.Core/Updates/PortableUpdate.cs) | Copies unpacked files over the portable folder, backing up replaced files and rolling back both replaced and newly added files on `IOException` / `UnauthorizedAccessException`. |
| Backend Notification Service | [`src/OpenSense.App/Services/UpdateNotificationService.cs`](../src/OpenSense.App/Services/UpdateNotificationService.cs) | Singleton service started at app launch (`App.xaml.cs`), hooks `SystemEvents.PowerModeChanged` (`Resume`), raises Windows toasts via `ToastService` when hidden, exposes Dashboard notification state (`HasUpdate`, `IsDownloading`, `DownloadProgress`), handles Settings manual checks (`CheckNowCommand`, `IsChecking`, `Status`, `CurrentVersionText`), and executes Yes (install) / No (decline) decisions. |
| Host & OS Integration | [`src/OpenSense.App/Services/UpdateInstaller.cs`](../src/OpenSense.App/Services/UpdateInstaller.cs) | Detects `InstallKind` (`Installer` vs. `Portable`) via 64-bit HKLM registry, runs silent NSIS `/S /Relaunch`, or extracts and launches two-step portable updates. |
| Dashboard Notification UI | [`src/OpenSense.App/Views/DashboardPage.xaml`](../src/OpenSense.App/Views/DashboardPage.xaml), [`DashboardPage.xaml.cs`](../src/OpenSense.App/Views/DashboardPage.xaml.cs) | Displays a clickable **Update available** card at the top of Dashboard (collapsed with zero footprint when up to date) + inline download progress bar while updating. |
| Settings Check-Now UI | [`src/OpenSense.App/Views/SettingsPage.xaml`](../src/OpenSense.App/Views/SettingsPage.xaml), [`SettingsPage.xaml.cs`](../src/OpenSense.App/Views/SettingsPage.xaml.cs) | Compact **Settings → Updates** card displaying `OpenSense <version>`, live status (`Checking for updates…` / `Up to date.` / `OpenSense X.Y.Z is available` / error), `ProgressRing`, conditional **Update now** button, **Check now** button, and inline download `ProgressBar` (no daily auto-check toggle). |
| Yes/No Confirmation Prompt | [`src/OpenSense.App/MainWindow.xaml.cs`](../src/OpenSense.App/MainWindow.xaml.cs) | Wires `updates.ConfirmUpdate = ConfirmUpdateAsync`, showing a unified two-button `ContentDialog` (**Update now** vs. **Stay on `<current>`**, plus a **What's new** release-notes link) whether invoked from Dashboard or Settings. |
| Toast Click Routing | [`src/OpenSense.App/Services/ToastService.cs`](../src/OpenSense.App/Services/ToastService.cs) | Clicking the Windows update toast brings OpenSense to the foreground and navigates straight to `dashboard`. |
| Maintenance CLI Entry | [`src/OpenSense.App/Program.cs`](../src/OpenSense.App/Program.cs), [`LaunchOptions.cs`](../src/OpenSense.App/Startup/LaunchOptions.cs) | Handles `--apply-update <target> --wait <pid>` for portable swaps, logging to `%LOCALAPPDATA%\OpenSense\logs\update.log`. |
| Silent Installer Hooks | [`installer/OpenSense.nsi`](../installer/OpenSense.nsi) | Handles `/S`, `/Relaunch`, `--exit`, and `/Update` (keeps Windows notification registration across same-folder upgrades). |
| Unit Tests | [`tests/OpenSense.Core.Tests/UpdaterTests.cs`](../tests/OpenSense.Core.Tests/UpdaterTests.cs) | `UpdaterTests`, `PortableUpdateTests`, and `UpdateMonitorTests` (ETag `304`, decline persistence, next-release re-notification, `ForceCheckAsync` bypass, `FakeTimeProvider` loop). |

---

## 2. End-to-End Execution Flow

```mermaid
flowchart TD
    A["CI/CD publishes new GitHub Release (vX.Y.Z)"] -. "New ETag on /releases/latest" .-> B["Background Monitor\n(startup 5s · wake from sleep · every 15m)"]
    M["User clicks 'Check now' in Settings"] --> N["UpdateMonitor.ForceCheckAsync()\nUncached GET /releases/latest (ignores declined tag)"]
    B --> C["GitHubUpdater.CheckWithETagAsync(Kind, ETag)\nGET /releases/latest + If-None-Match"]
    C --> D{"HTTP Status"}
    D -- "304 Not Modified" --> Z["No-op (0 bytes, 0 rate-limit cost)"]
    D -- "200 OK (version > CurrentVersion\nAND tag != SkippedVersion)" --> E["UpdateMonitor raises UpdateAvailable"]
    N -- "Update found" --> E2["Clear matching SkippedVersion\nUpdate Available + Status"]
    N -- "Up to date" --> Z2["Status = 'Up to date.'"]
    N -- "Network / parse error" --> Z3["Status = 'Could not check for updates: ...'"]
    E --> F["Show 'Update available' card on Dashboard\n+ 'Update now' in Settings (+ Windows toast if hidden)"]
    E2 --> F
    F --> G["User clicks Dashboard card or Settings 'Update now'"]
    G --> H["MainWindow.ConfirmUpdateAsync\n'Do you want to update from A to B?'"]
    H -- "Yes: Update now" --> I["DownloadAsync -> %TEMP%\\OpenSense-update\\\nStream 80 KB + mandatory SHA-256 verify"]
    I -- "Installer" --> J1["StartSetup(/S /Relaunch, runas) -> App.Quit()\nNSIS upgrades in place & relaunches"]
    I -- "Portable" --> J2["Extract zip -> spawn staged OpenSense.exe\n--apply-update <AppDir> --wait <PID> -> App.Quit()\nPortableUpdate.CopyOver (backup + rollback) & relaunch"]
    H -- "No: Stay on current" --> K["Save SkippedVersion = tag\nClearLatest() -> Hide Dashboard card & clear Status\n(Notifies again on next CI/CD release or manual Check now)"]
    H -- "Esc / Dismiss" --> L["Close dialog only; keep notification visible"]
```

---

## 3. Memory & Architecture Savings (Removed Daily Checker)

- **Removed components:** `UpdateViewModel.cs`, daily `DispatcherQueueTimer`, `UpdateSettings.CheckAutomatically`, `UpdateSettings.LastCheck` (no periodic JSON disk writes on every check), global `MainWindow` update `InfoBar`, and the `Settings_AutoUpdate` toggle.
- **Unified service:** Both the background Dashboard notification and the Settings **Check now** button share one lightweight singleton `UpdateNotificationService` retaining only `_etag`, `_latest`, and a single `PeriodicTimer`; idle `304 Not Modified` responses allocate no JSON DOM or release objects.
- **Settings compatibility:** `UpdateSettings` keeps only `SkippedVersion`, and `ReleasedSettingsTests.Dropped` explicitly lists `"Updates.CheckAutomatically"` and `"Updates.LastCheck"` so legacy `settings.json` files from `0.2.0`–`0.3.10` load without errors.

---

## 4. Security & Operational Invariants

1. **Fail-Closed SHA-256 Verification:** `GitHubUpdater.DownloadAsync` refuses assets without a GitHub-published `sha256:` digest (`NoDigest`, falling back to `asset.ApiUrl` once) and immediately deletes any mismatched download (`DigestMismatch`) before executing anything.
2. **Least-Privilege Network Boundary:** Outbound GitHub HTTPS checks stay inside the interactive `OpenSense.App` process (`asInvoker` in installed mode) rather than `OpenSense.Service` (`LocalSystem`), while working identically in both Installed and Portable modes.
3. **Zero Double-UAC Prompt in Portable Mode:** Staged `OpenSense.exe --apply-update` is spawned with `UseShellExecute = false` to inherit the running portable app's admin token.
4. **Atomic Portable Rollback:** `PortableUpdate.CopyOver` backs up overwritten files to `%TEMP%\OpenSense-update\backup-yyyyMMdd-HHmmss`, restores them and deletes newly added files on any lock/IO error, preserves extra user files, and relaunches `target\OpenSense.exe` in its `finally` block.
5. **Same-Version Hotfix Caveat:** Because `CheckWithETagAsync` only reports releases with `version > CurrentVersion`, bump `<Version>` (3-part semver `X.Y.Z`) whenever you want deployed users to receive the Dashboard **Update available** notification.

---

## 5. Testing & Verification

```powershell
dotnet build tests\OpenSense.Core.Tests -c Release --no-restore --disable-build-servers
tests\OpenSense.Core.Tests\bin\Release\net10.0-windows10.0.19041.0\OpenSense.Core.Tests.exe
dotnet build src\OpenSense.App -c Release -p:Platform=x64 --no-restore --disable-build-servers
```
