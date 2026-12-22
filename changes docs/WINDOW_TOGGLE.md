# Window Toggle & Fullscreen Presentation

How OpenSense shows and hides its main window when you press the **NitroSense/PredatorSense key**, a **custom shortcut**, the **tray icon**, or launch a second copy—including appearing cleanly above fullscreen apps and picking the right monitor.

---

## 1. Quick Summary

| Situation | What happens |
|---|---|
| Normal desktop app | Opens on its current monitor without pinning `TopMost`. |
| Fullscreen / always-on-top app (F11 browser, video, borderless or exclusive game) | Pins `TopMost` while open (**Smart Auto-Release**) so it stays visible above the app. |
| Clicking back into the fullscreen app | Releases `TopMost` automatically (no focus theft), so OpenSense drops behind the app. |
| Pressing NitroSense key again while OpenSense is active or pinned | Hides to the tray (or minimizes if `CloseToTray` is off) and releases `TopMost`. |
| Dual monitor — OpenSense was **hidden/minimized** | Moves and centers OpenSense onto the monitor where the active app is running (clamped to fit). |
| Dual monitor — OpenSense is **already visible** on a side monitor | Leaves it where you put it. |

---

## 2. Step-by-Step Execution Workflow

```mermaid
flowchart TD
    A["Input arrives:\nNitroSenseKey (WM_INPUT) · OpenShortcut (WM_HOTKEY)\nTray click · Second app launch"] --> B{"Toggle or Show-only?"}

    B -- "Toggle (key / shortcut)" --> C["1. WindowTogglePolicy.Decide(...)"]
    C -- "HideToTray / Minimize" --> D["Release TopMost (if pinned)\nHide to tray or Minimize\n(App stays running to keep listening)"]
    C -- "Show" --> E
    B -- "Show-only (tray / relaunch)" --> E["2. App.ShowMainWindow()"]

    E --> F["3. Inspect active window & own placement\nFullscreenWindowHelper.InspectForeground()\nFullscreenWindowHelper.GetNormalPlacement()"]
    F --> G["4. Build plan: WindowTogglePolicy.PlanShow()\n• PinTopMost = fullscreen or non-shell TopMost\n• MoveToTargetMonitor = hidden/min AND different monitor"]
    G --> H["5. If minimized -> presenter.Restore()"]
    H --> I["6. If MoveToTargetMonitor -> MoveAndResize()\n(centered & clamped to target monitor work area)"]
    I --> J["7. Sync TopMost state (no premature show)\n• Pin -> OnPinnedShow() + SetTopMost(true)\n• Not needed & pinned -> ReleaseFullscreenPin()"]
    J --> K["8. AppWindow.Show() + Activate()"]
    K --> L["9. FullscreenWindowHelper.BringToForeground()\n(see Section 3 escalation ladder)"]
    L --> M["MainWindow is visible above the app"]

    M --> N{"User clicks back to\nthe fullscreen app"}
    N --> O["Window.Activated (Deactivated)"]
    O --> P{"TryReleaseOnDeactivated()\nActivated already seen OR > 350 ms grace?"}
    P -- "Yes" --> Q["SetTopMost(false) with SWP_NOACTIVATE\nDrops cleanly behind fullscreen app"]
    P -- "No (transient blip)" --> M
```

### Reading the flow in plain steps

1. **Catch the trigger** — `NitroSenseKey` (Raw Input `E0 75` or HID `81 FF`, deduplicated across both channels for `100 ms`) or `OpenShortcut` (`RegisterHotKey`) calls `App.RequestToggleMainWindow()`. Tray clicks and second-instance launches call `App.RequestShowMainWindow()` directly so they never accidentally hide the window.
2. **Decide `Show` vs. dismiss** — `WindowTogglePolicy.Decide()` dismisses only when the window is on screen, startup finished (`Shell.IsReady`), and OpenSense is either the foreground window or currently pinned `TopMost` over a fullscreen app. Otherwise it chooses `Show`.
3. **Inspect before showing** — Before touching OpenSense's visibility, `FullscreenWindowHelper.InspectForeground()` checks the *current* foreground window (`QUNS_RUNNING_D3D_FULL_SCREEN`, `WS_EX_TOPMOST`, or bounds covering the full monitor while ignoring system shell windows), and `GetNormalPlacement()` reads OpenSense's restored size/monitor via `GetWindowPlacement`.
4. **Plan** — `WindowTogglePolicy.PlanShow()` returns `PinTopMost`, `MoveToTargetMonitor`, and clamped centered `TargetBounds`.
5. **Restore** — If minimized, `presenter.Restore()` brings it out of the taskbar.
6. **Move (multi-monitor only)** — If `MoveToTargetMonitor` is true, `AppWindow.MoveAndResize()` centers it on the target monitor's work area.
7. **Set `TopMost` state** — `SetTopMost()` updates both `OverlappedPresenter.IsAlwaysOnTop` and Win32 `SetWindowPos(..., SWP_NOACTIVATE)` without prematurely showing the window. If a pinned window is summoned over a normal desktop app, the old pin is cleared here.
8. **Show & activate** — Calls `AppWindow.Show()` then `_window.Activate()`.
9. **Escalate foreground focus** — If Windows didn't hand focus to OpenSense yet, `BringToForeground()` walks the escalation ladder below.
10. **Auto-release later** — Once `MainWindow` loses focus (`WindowActivationState.Deactivated`) after activation (or after the `350 ms` startup grace), or whenever the window is hidden/minimized (`AppWindow.Changed`), `TopMost` is cleared with `SWP_NOACTIVATE`.

---

## 3. How `BringToForeground()` Escalates Focus

Background Raw Input (`RIDEV_INPUTSINK`) does not grant Windows foreground focus permission, and some fullscreen games block thread attachment. Rather than sending fake `Alt` keystrokes (`SendInput`), OpenSense escalates in order and stops as soon as `GetForegroundWindow() == hwnd`:

| Step | Win32 call | When it runs |
|---|---|---|
| 1 | Return immediately | `_window.Activate()` already gave OpenSense focus. |
| 2 | `BringWindowToTop` + `SetForegroundWindow` | Standard foreground attempt. |
| 3 | `AttachThreadInput` → `BringWindowToTop` + `SetForegroundWindow` + `SetActiveWindow` | Same-integrity apps (F11 browsers, borderless games) that ignored Step 2. Always detaches in `finally`. |
| 4 | Brief `HWND_TOPMOST` → `HWND_NOTOPMOST` + `SetForegroundWindow` | Normal desktop windows only (`!pinTopMost`), to lift above normal windows without staying pinned. |
| 5 | `SwitchToThisWindow(hwnd, true)` + `SetForegroundWindow` (+ re-apply `HWND_TOPMOST` if `pinTopMost`) | Last resort when focus is still blocked (including legacy DirectX Exclusive Fullscreen, where handing focus lets DXGI step out of exclusive mode). |

---

## 4. Two-Process Setup & Key Files

`OpenSense.Service.exe` runs in Session 0 (`LocalSystem`) for hardware access and cannot receive interactive keyboard input or manage desktop windows. All window/input logic lives in `OpenSense.App.exe`, which is why dismissing the window hides or minimizes it instead of quitting.

| File | Role |
|---|---|
| [`src/OpenSense.App/Services/NitroSenseKey.cs`](../src/OpenSense.App/Services/NitroSenseKey.cs) | Raw Input listener (`E0 75` + Acer vendor HID `81 FF`) on a hidden message-only window. |
| [`src/OpenSense.App/Services/NitroSenseKeyTracker.cs`](../src/OpenSense.App/Services/NitroSenseKeyTracker.cs) | Pure key-down edge detection, `100 ms` cross-channel debounce (`0` heap allocations per event), and retry backoff. |
| [`src/OpenSense.App/Services/OpenShortcut.cs`](../src/OpenSense.App/Services/OpenShortcut.cs) | Global `RegisterHotKey` (`MOD_NOREPEAT`) listener for the custom shortcut in Settings. |
| [`src/OpenSense.App/Services/WindowTogglePolicy.cs`](../src/OpenSense.App/Services/WindowTogglePolicy.cs) | Pure, WinUI-free policy: `WindowTogglePolicy` (`Decide`, `IsShellWindowClass`, `ClassifyForeground`, `CenterInWorkArea`, `PlanShow`) and `FullscreenPinTracker`. |
| [`src/OpenSense.App/Services/FullscreenWindowHelper.cs`](../src/OpenSense.App/Services/FullscreenWindowHelper.cs) | Focused Win32 interop (`InspectForeground`, `GetNormalPlacement`, `MoveAndResize`, `SetTopMost`, `BringToForeground`). API list lives in [`NativeMethods.txt`](../src/OpenSense.App/NativeMethods.txt). |
| [`src/OpenSense.App/App.xaml.cs`](../src/OpenSense.App/App.xaml.cs) | Wires triggers, `ShowMainWindow()`, `ToggleMainWindow()`, `OnWindowActivated`, `AppWindow.Changed`, and `WindowVisibilityChanged`. |
| [`src/OpenSense.App/MainWindow.xaml.cs`](../src/OpenSense.App/MainWindow.xaml.cs) | Provides `HideToTray()` (shared by `X` close button and key toggle). |

---

## 5. Important Rules & Known Limits

- **Ignored system windows (`IsShellWindowClass`):** `Progman`, `WorkerW`, `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, `NotifyIconOverflowWindow`, and `TopLevelWindowForOverflowXamlIsland` are never treated as fullscreen/topmost user apps (so opening OpenSense from the desktop or hidden `^` tray overflow won't falsely pin `TopMost`).
- **350 ms grace on pin release:** `FullscreenPinTracker` ignores stray `Deactivated` events before initial activation within `350 ms` of pinning. Once OpenSense activates, any click away releases `TopMost` immediately.
- **Minimized window placement:** `GetNormalPlacement()` reads `WINDOWPLACEMENT.rcNormalPosition` so minimized windows (live rect `-32000,-32000`) keep their true size and display. *(Caveat: Win32 stores `rcNormalPosition` in workspace coordinates, so monitor detection right at a screen edge with a top- or left-docked taskbar can differ by taskbar thickness.)*
- **Windows UIPI (admin) limit:** Works over normal apps, F11 browsers, borderless/DX12 games, and all windows in elevated **Portable mode**. In non-elevated **Installed mode** (`asInvoker`), Windows prevents placing OpenSense above an **Administrator `WS_EX_TOPMOST`** window or attaching to its thread.
- **Pinned dismissal:** Even if Windows refuses to hand keyboard focus to OpenSense, pressing the NitroSense key again still dismisses it because `Decide()` checks `isForeground || isPinnedTopMost`.
- **Animation pausing:** WinUI leaves `AppWindow.IsVisible == true` when minimized, so `App.IsWindowVisible` checks `isVisible && !isMinimized` to pause Win2D/Composition animations (`FanRotor`, `KeyboardPreview`) in both hidden and minimized states.
- **No accidental exit on toggle:** With `CloseToTray` off, toggling minimizes instead of quitting so the next keypress still opens OpenSense.

---

## 6. Testing

Pure logic in `WindowTogglePolicy.cs` and `NitroSenseKeyTracker.cs` is linked directly into `tests/OpenSense.Core.Tests` with zero WinUI/Win32 dependencies ([`NitroSenseKeyTests.cs`](../tests/OpenSense.Core.Tests/NitroSenseKeyTests.cs)).

```powershell
dotnet build tests\OpenSense.Core.Tests -c Release --no-restore --disable-build-servers
tests\OpenSense.Core.Tests\bin\Release\net10.0-windows10.0.19041.0\OpenSense.Core.Tests.exe
dotnet build src\OpenSense.App -c Release -p:Platform=x64 --no-restore --disable-build-servers
```
