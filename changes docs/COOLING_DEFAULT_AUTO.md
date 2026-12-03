# Cooling Mode Default to Auto (Dashboard & Fans Screens)

Developer reference explaining why the Cooling mode selector previously lost its **Auto** highlight on the Dashboard screen or switched unexpectedly to **Custom** when opening the Fans screen, and the exact fixes implemented to guarantee **Auto** as the default state on both screens.

---

## 1. Root Causes Identified

Two interacting WinUI 3 / CommunityToolkit `Segmented` behaviors caused Cooling to appear unselected or switch away from **Auto**:

1. **Asynchronous `Segmented.ItemsSource` reset to `-1` (Dashboard & Fans):**
   - Both `DashboardPage.xaml` and `FansPage.xaml` previously bound `Segmented.ItemsSource="{x:Bind vm:FanControlViewModel.ModeNames}"` alongside `SelectedIndex="{x:Bind Fans.ModeIndex, Mode=TwoWay}"`.
   - When `ShellViewModel.InitializeAsync()` ran `Fans.Attach()`, `Fans.ModeIndex` was initialized to `0` (`FanControlMode.Auto`) *before* the pages were loaded.
   - When `DashboardPage` or `FansPage` instantiated `Segmented` with `ItemsSource`, WinUI's `Selector` temporarily reset `SelectedIndex` to `-1` while generating item containers and pushed `-1` back into `Fans.ModeIndex` via `TwoWay` binding.
   - Because `FanControlViewModel.OnModeIndexChanged(-1)` only skipped `SchedulePush()` without restoring `ModeIndex`, `ModeIndex` remained `-1` (leaving no pill highlighted on Dashboard or Fans and producing an invalid `(FanControlMode)(-1)` enum value).
2. **`FansPage` template materialization hijacking `Auto` → `Custom`:**
   - The `ManualFans` cards on `FansPage.xaml` are always visible (`Visibility="{x:Bind Fans.HasFans}"`) so users can drag a slider directly without an extra click.
   - Each card contains a `Segmented` control bound `TwoWay` to `ManualFanViewModel.KindIndex` (`Fixed` / `Curve`).
   - Opening `FansPage` for the first time (after `Attach()` had already set `_loading = false`) materialized those templates, causing `KindIndex` to bounce (`-1` → `0`) and fire `PropertyChanged`.
   - `FanControlViewModel`'s handler treated any non-loading `KindIndex` / `Percent` notification as a user edit and immediately switched `ModeIndex` from `Auto` (`0`) to `Custom` (`2`), also persisting `Custom` to `%ProgramData%\OpenSense\settings.json`.

---

## 2. What Was Changed

| File | Changes Made |
|---|---|
| [`src/OpenSense.App/Services/FanModeSelectionPolicy.cs`](../src/OpenSense.App/Services/FanModeSelectionPolicy.cs) | Added a pure, WinUI-free policy defining `DefaultModeIndex = 0` (`FanControlMode.Auto`), `NormalizeMode` (falls back to `Auto` on undefined enum values), `CoerceModeIndex` / `CoerceKindIndex` (rejects transient `-1` or out-of-range UI indices), and `ShouldSwitchToCustom` (only returns `true` when values genuinely diverge from the last applied setting). |
| [`src/OpenSense.App/ViewModels/FanControlViewModel.cs`](../src/OpenSense.App/ViewModels/FanControlViewModel.cs) | • Initialized `ModeIndex` and `_lastValidModeIndex` to `FanModeSelectionPolicy.DefaultModeIndex` (`Auto`).<br>• Added `_restoringMode` guard in `OnModeIndexChanged` so transient `-1` writes from WinUI immediately restore the last valid mode (default `Auto`) without scheduling a spurious `Push()`.<br>• Resolved `Mode` safely from `_lastValidModeIndex` so it can never return an invalid `-1` enum.<br>• Added `AppliedPercent`, `AppliedUseCurve`, `MarkApplied()`, and `KindIndex` coercion to `ManualFanViewModel` so `FansPage` template realization never triggers an `Auto` → `Custom` flip.<br>• Added `AutoModeName`, `MaxModeName`, and `CustomModeName` static properties for explicit `SegmentedItem` bindings (keeping `ModeNames` for `TrayService`). |
| [`src/OpenSense.App/Views/DashboardPage.xaml`](../src/OpenSense.App/Views/DashboardPage.xaml), [`DashboardPage.xaml.cs`](../src/OpenSense.App/Views/DashboardPage.xaml.cs) | Replaced `ItemsSource="{x:Bind vm:FanControlViewModel.ModeNames}"` on `CoolingModeSegmented` with three static `<toolkit:SegmentedItem>` elements (`Auto`, `Max`, `Custom`) so item containers exist synchronously before `SelectedIndex` binds, plus a `Loaded` handler (`SyncCoolingModeSelection`) to keep the highlight synced across cached page navigations. |
| [`src/OpenSense.App/Views/FansPage.xaml`](../src/OpenSense.App/Views/FansPage.xaml), [`FansPage.xaml.cs`](../src/OpenSense.App/Views/FansPage.xaml.cs) | Applied the same explicit `<toolkit:SegmentedItem>` cooling control (`CoolingModeSegmented`) and `Loaded` selection sync so **Dashboard** and **Fans** always reflect the exact same **Auto** (or user-chosen) state. |
| [`tests/OpenSense.Core.Tests/FanModeSelectionTests.cs`](../tests/OpenSense.Core.Tests/FanModeSelectionTests.cs), [`OpenSense.Core.Tests.csproj`](../tests/OpenSense.Core.Tests/OpenSense.Core.Tests.csproj) | Linked `FanModeSelectionPolicy.cs` into the core test project and added unit tests covering default `Auto`, invalid enum normalization, `-1` index rejection, template-load non-hijacking, and genuine user edit switching. |

---

## 3. State Flow

```mermaid
flowchart TD
    A["App starts -> ControlProfile.Mode defaults to Auto (0)"] --> B["FanControlViewModel.Attach()\n• NormalizeMode(profile.Mode) -> 0 (Auto)\n• MarkApplied() snapshots each fan's Percent & UseCurve"]
    B --> C["DashboardPage / FansPage loads\n• Explicit SegmentedItem children ready synchronously\n• Loaded handler syncs SelectedIndex = Fans.ModeIndex (0 = Auto)"]
    C --> D{"UI emits transient SelectedIndex = -1?"}
    D -- "Yes" --> E["CoerceModeIndex restores _lastValidModeIndex (Auto)\nNo Push() scheduled"]
    D -- "No" --> F["Stays cleanly on Auto on both Dashboard & Fans"]

    C --> G["User opens FansPage -> ManualFans templates realize"]
    G --> H{"Did Percent or UseCurve diverge\nfrom AppliedPercent / AppliedUseCurve?"}
    H -- "No (template load or KindIndex -1 bounce)" --> I["Ignore: Cooling stays on Auto"]
    H -- "Yes (user dragged slider or switched Fixed/Curve)" --> J["Switch ModeIndex = Custom (2)\nPush() & MarkApplied()"]
```

---

## 4. Operational Note & Verification

- **Upgrading from `v0.3.9` / `v0.3.10`:** If a previous session had already written `"Mode": "Custom"` into `%ProgramData%\OpenSense\settings.json` due to the old `FansPage` bug, click **Auto** once (on Dashboard or Fans) and OpenSense will persist and stay cleanly on **Auto** across all future launches and tab switches. Fresh installs default directly to **Auto**.
- **Run unit tests and Release build:**
  ```powershell
  dotnet build tests\OpenSense.Core.Tests -c Release --no-restore --disable-build-servers
  tests\OpenSense.Core.Tests\bin\Release\net10.0-windows10.0.19041.0\OpenSense.Core.Tests.exe
  dotnet build src\OpenSense.App -c Release -p:Platform=x64 --no-restore --disable-build-servers
  ```
