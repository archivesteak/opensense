# NitroSense Key & Global Shortcut Window Toggle

Developer reference for how OpenSense toggles its main window when pressing the hardware NitroSense/PredatorSense key or the user-configured global shortcut (`OpenShortcut`).

Mainly in the commmit c0f754146c701d9b62d2efb7ad5232554e3a7280 (opensense key toggling adjustments)

---

## 1. Architecture Overview (Why Input Listening Lives in `OpenSense.App`)

OpenSense runs across two process boundaries:

| Process | Session / Privilege | Responsibilities |
|---|---|---|
| `OpenSense.Service.exe` | Session 0 (`LocalSystem`) | Owns WMI/EC/HID hardware (`OpenSenseEngine`) and serves RPC over the `"OpenSense"` named pipe. Cannot receive interactive desktop keyboard Raw Input (`WM_INPUT`) or control user-session windows. |
| `OpenSense.App.exe` | Interactive user session (`asInvoker`, or elevated in Portable mode) | Hosts the WinUI 3 `MainWindow`, `TrayService`, `NitroSenseKey` (Raw Input `RIDEV_INPUTSINK` on a hidden `MessageWindow`), and `OpenShortcut` (`RegisterHotKey`). |

Because both `NitroSenseKey` and `OpenShortcut` live inside `OpenSense.App.exe`, dismissing the window must keep `OpenSense.App.exe` running (hide to tray or minimize) rather than calling `App.Current.Quit()`, otherwise future keypresses would no longer be received.

---

## 2. Component Ownership

- [`src/OpenSense.App/Services/NitroSenseKey.cs`](../src/OpenSense.App/Services/NitroSenseKey.cs) — Win32 Raw Input listener (`RIDEV_INPUTSINK`) for extended keyboard scan code `E0 75` and Acer vendor HID collection `0x88:0x01` (`81 FF`). Raises `Pressed` on the UI thread.
- [`src/OpenSense.App/Services/NitroSenseKeyTracker.cs`](../src/OpenSense.App/Services/NitroSenseKeyTracker.cs) — WinUI/Win32-free state machine handling key-down edge detection, cross-channel (`E0 75` + HID `81 FF`) monotonic timestamp debouncing (`DefaultDebounceWindow = 100 ms`), and bounded registration retries.
- [`src/OpenSense.App/Services/OpenShortcut.cs`](../src/OpenSense.App/Services/OpenShortcut.cs) — Global Win32 hotkey (`RegisterHotKey` with `MOD_NOREPEAT`) for the user-chosen shortcut. Raises `Pressed` on the UI thread (automatically unregistered while recording a new shortcut in `SettingsViewModel.RecordShortcut()`).
- [`src/OpenSense.App/Services/WindowTogglePolicy.cs`](../src/OpenSense.App/Services/WindowTogglePolicy.cs) — WinUI/Win32-free pure decision policy deciding `Show`, `HideToTray`, or `Minimize`, plus on-screen visibility evaluation.
- [`src/OpenSense.App/App.xaml.cs`](../src/OpenSense.App/App.xaml.cs) — Wires `nitroSenseKey.Pressed` and `shortcut.Pressed` to `RequestToggleMainWindow()`, keeps `_instance.Activated` and `TrayService` on `ShowMainWindow()`, and pauses UI animations via `WindowVisibilityChanged` when hidden or minimized.
- [`src/OpenSense.App/MainWindow.xaml.cs`](../src/OpenSense.App/MainWindow.xaml.cs) — Exposes `HideToTray()` so both window close (`X`) and key toggle reuse the same hide + one-time `TrayHintShown` toast flow.

---

## 3. Execution Flow

```mermaid
flowchart TD
    A["User presses NitroSense key (WM_INPUT) or OpenShortcut (WM_HOTKEY)"] --> B{"Source"}
    B -- "NitroSenseKey" --> C["NitroSenseKeyTracker\n• Reject non-E0 75 / held repeat\n• 100 ms cross-channel dedupe (E0 75 + HID 81 FF)"]
    B -- "OpenShortcut" --> D["RegisterHotKey (MOD_NOREPEAT)"]
    C -- "Accepted" --> E["App.RequestToggleMainWindow()"]
    C -- "Ignored" --> Z["No-op"]
    D --> E
    E --> F{"_window ready?"}
    F -- "No" --> G["Set _showPending = true"]
    F -- "Yes" --> H["WindowTogglePolicy.Decide(\n  isVisible, isMinimized,\n  GetForegroundWindow() == hwnd,\n  Shell.IsReady, CloseToTray)"]
    H -- "Show" --> I["App.ShowMainWindow()\nRestore + Show + Activate + BringToForeground"]
    H -- "HideToTray" --> J["MainWindow.HideToTray()\nAppWindow.Hide() + one-time tray toast\nFocus returns to previous app"]
    H -- "Minimize" --> K["OverlappedPresenter.Minimize()\nFocus returns to previous app"]
```

---

## 4. Design Invariants & Edge Cases

1. **Misclick recovery vs. hardware duplicate dedupe (`100 ms` window):**
   - Some Acer firmware/drivers report a single NitroSense press over both keyboard `E0 75` and vendor HID `81 FF` within ~5–30 ms, or emit repeated HID packets.
   - `NitroSenseKeyTracker` shares a monotonic `TimeProvider.GetTimestamp()` cooldown (`DefaultDebounceWindow = 100 ms`) across both `HandleKeyboardInput` and `HandleHidReports`.
   - `100 ms` is long enough to swallow dual-channel hardware duplicates and switch bounce, while short enough that a deliberate fast double-tap (~150–250 ms) immediately dismisses an accidental press.
   - `ResetKeyState()` (called on session lock/unlock/resume) clears both `_keyDown` and debounce state.
2. **True foreground check (`GetForegroundWindow() == hwnd`):**
   - If OpenSense is open *behind* a game or browser, `AppWindow.IsVisible` is still `true`, so `WindowTogglePolicy.Decide` checks `isForeground` before dismissing. The first press brings OpenSense to the front; a second press while active dismisses it.
3. **Never terminates the listener on toggle:**
   - When `UiSettings.CloseToTray` is `true` (default), toggling hides to the notification area.
   - When `UiSettings.CloseToTray` is `false`, toggling calls `OverlappedPresenter.Minimize()` instead of `App.Current.Quit()` so the next keypress still reopens the app.
4. **Animation pausing while minimized:**
   - WinUI 3 keeps `AppWindow.IsVisible == true` when a window is minimized.
   - `App.IsWindowVisible` uses `WindowTogglePolicy.IsWindowVisibleOnScreen(isVisible, isMinimized)` and `AppWindow.Changed` checks both `DidVisibilityChange` and `DidPresenterChange`, ensuring `FanRotor` and `KeyboardPreview` pause Win2D/Composition animations while minimized as well as hidden.
5. **Show-only entry points remain show-only:**
   - Single-instance relaunch (`SingleInstance.Activated`) and `TrayService` left-click / "Open" menu continue calling `ShowMainWindow()` so they never unexpectedly hide the window.

---

## 5. Complexity & Memory Profile

- **Keyboard Raw Input (`HandleKeyboardInput`):** `O(1)` time. Non-matching keys exit before acquiring `_gate` or reading the clock.
- **HID Raw Input (`HandleHidReports`):** `O(k)` time, where `k = min(reportCount, payload.Length / reportSize)` (typically `k = 1`). Non-matching reports exit before locking.
- **Window toggle decision (`WindowTogglePolicy.Decide`):** `O(1)` time.
- **Per-event heap allocations:** `0 bytes` (`RAWINPUT` uses `stackalloc`, debounce uses stack primitives `long` / `TimeSpan`, no debounce timer).
- **Persistent memory overhead:** ~24–32 bytes added to the singleton `NitroSenseKeyTracker` instance (`TimeProvider` ref, `TimeSpan`, `long`, `bool`).

---

## 6. Testing & Extending

Pure logic lives in `NitroSenseKeyTracker.cs` and `WindowTogglePolicy.cs`, which are compiled directly into `tests/OpenSense.Core.Tests` without WinUI/Win32 dependencies.

- Tests: [`tests/OpenSense.Core.Tests/NitroSenseKeyTests.cs`](../tests/OpenSense.Core.Tests/NitroSenseKeyTests.cs)
- Run locally:
  ```powershell
  dotnet build tests\OpenSense.Core.Tests -c Release --no-restore --disable-build-servers
  tests\OpenSense.Core.Tests\bin\Release\net10.0-windows10.0.19041.0\OpenSense.Core.Tests.exe
  ```
- To customize foreground dismiss behavior in the future (e.g., an optional user preference), extend `WindowTogglePolicy.Decide` and pass the preference from `App.ToggleMainWindow()`.
