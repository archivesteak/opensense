# Lighting Screen (Keyboard Backlight) Minimalist Charcoal Redesign

Developer reference for the compact, flat, interactive 4-zone **Lighting** screen in `OpenSense.App` (`v0.4.0`), preserving 100% of hardware backends (EC, USB, Kyd100, Darfon, per-key RGB, light bars, and logos) with zero ambient glow and full keyboard accessibility.

---

## 1. Architecture & Component Ownership

| File | Responsibility |
|---|---|
| [`src/OpenSense.App/Views/LightingPage.xaml`](../src/OpenSense.App/Views/LightingPage.xaml) | Compact vertical layout (`MaxWidth="1000"`, `Spacing="16"`): Page Header → Interactive Preview Card (with bottom Brightness `Segmented` bar) → Full-width Mode Switcher → Single Contextual Control Card (`Static colours` / `Effect` / `Per key`), including `28 × 28` swatches and `36 × 36` `-` / `+` effect speed steppers. |
| [`src/OpenSense.App/Views/LightingPage.xaml.cs`](../src/OpenSense.App/Views/LightingPage.xaml.cs) | Binds live `AppAccentBrush` / `AppAccentContrastBrush` resources to active zone pills (neutral `#111114` / `#A1A1AA` / `#27272C` inactive pills), routes shared swatch clicks (`static` / `effect` / `keys`) to `LightingViewModel`, and syncs the multi-device `SelectorBar`. |
| [`src/OpenSense.App/ViewModels/LightingViewModel.cs`](../src/OpenSense.App/ViewModels/LightingViewModel.cs) | Owns the 10 quick swatches, unified `SelectedZoneIndex` (`0..Zones.Count-1` or `-1` for `All zones`), `ActiveStaticColor`, `SelectZoneFromPreview()`, `ApplyStaticColorCommand`, `StepSpeedDownCommand` / `StepSpeedUpCommand`, `EnsureVisibleBrightness()` (Smart Brightness Wake), and dynamic header/pill strings. |
| [`src/OpenSense.App/Controls/KeyboardPreview.cs`](../src/OpenSense.App/Controls/KeyboardPreview.cs) | Win2D flat interactive keyboard preview: crisp `#18181C` keycaps with brightness-scaled zone-coloured strokes (`#2A2A32` when `Off`, zero `GaussianBlurEffect` glow), hover & dashed focus outlines, click-to-select from any mode, keyboard zone navigation (`Left` / `Right` / `Enter` / `Space`), hardware-exact `KeyboardAnimation` for EC keyboards, and live procedural effect preview for non-EC zoned keyboards. |
| [`src/OpenSense.App/Strings/*/Resources.resw`](../src/OpenSense.App/Strings/en-US/Resources.resw) | 36 locale files including `Lighting_AllZonesPill`, `Lighting_Keyboard4Zone`, `Lighting_ZoneSelectHint`, and `Lighting_EffectSummary`. |

---

## 2. Visual Hierarchy & Layout Structure

```text
Lighting (22px SemiBold)
├─ [SelectorBar: DeviceBar — shown only when HasSeveralDevices]
├─ Card 1: Interactive 4-Zone Keyboard Preview Card (#18181C, 1px #27272C, radius 10px)
│   ├─ Header Row: PreviewTitle ("4-Zone RGB Keyboard") + ZoneSelectHint | [Apply to all] + ActiveSummary Pill
│   ├─ Inset Well (#111114, radius 8px, 1px #27272C): KeyboardPreview / LightBarPreview / LogoPreview / PerKeyKeyboard
│   └─ Bottom Brightness Bar: Sun Icon + Full-width Segmented (Off | 25% | 50% | 75% | 100%, tabular numerals)
├─ Mode Switcher: Full-width Segmented (Static colours | Effect [| Per key])
└─ Card 2: Single Contextual Control Card (shown when HasControlCard)
    ├─ [Static colours]
    │   ├─ Zone Selector Row: [Zone 1 •] [Zone 2 •] [Zone 3 •] [Zone 4 •] [All zones]  |  [SelectedZoneOn ToggleSwitch]
    │   ├─ 1px Hairline Divider (#27272C)
    │   └─ Colour Row: "Colour"  |  10 Circular Swatches (28×28)  |  Active Colour Pill (● #RRGGBB -> Ring/RGB/Hex ColorPicker Flyout)
    ├─ [Effect]
    │   ├─ Effect Row: "Effect" + dynamic EffectDescription  |  Effect ComboBox
    │   ├─ [Speed Row — when EffectUsesSpeed]: 1px Divider + "Speed" / tabular numeric readout + [-] Slider [+]
    │   ├─ [Direction Row — when EffectUsesDirection]: 1px Divider + "Direction" | Segmented
    │   └─ [Effect Colour Row — when EffectUsesColor]: 1px Divider + "Effect colour" [+ Random CheckBox] | 10 Swatches + "+" Picker
    └─ [Per key — when HasPerKey]
        └─ Per-key hint + selection presets (WASD, Arrows, F1–F12, Numbers, All, Clear) + 10 Swatches + "+" Picker + Turn off + Layout
```

---

## 3. Win2D Flat Keyboard Preview Rendering & Accessibility

`KeyboardPreview.OnDraw` renders three crisp flat layers inside the `#111114` inset well (with `GaussianBlurEffect` ambient glow intentionally removed):

1. **Flat Keycap Body & Neutral Base Stroke:**
   - Dark charcoal keycap fill `#18181C` with a neutral `#2A2A32` base stroke so switched-off zones remain crisp without visual haze.
2. **Lit Keycap Interior Tint & Zone-Coloured Stroke (`BrightnessFraction > 0`):**
   - Draws a restrained interior tint (`14%` alpha) over lit keycaps followed by a crisp `1.2 px` stroke (`DrawGeometry`) coloured by the zone brush whose alpha scales via `0.30 + 0.70 * BrightnessFraction`.
3. **Interactive Hover, Focus & Keyboard Navigation:**
   - `IsTabStop = true`: pressing `Left` / `Right` cycles zones on multi-zone keyboards; `Enter` / `Space` selects the focused zone cleanly via `ZoneClicked`.
   - Clicking or selecting any zone in Effect mode automatically switches back to **Static colours** (`SelectZoneFromPreview`) with a dashed accent focus ring.

### Live Effect Preview Modes

| Backend Kind | Animation Engine | Pause Behavior |
|---|---|---|
| `LightingBackendKind.EcKeyboard` | Hardware-exact `KeyboardAnimation` (`10 ms` tick, `30 ms` `HardwareDelay`) matching EC firmware frames. | Pauses `CompositionTarget.Rendering` whenever `!Shown` (hidden to tray, minimized, or page unloaded). |
| Non-EC zoned keyboards (USB / Kyd100 / Darfon) | Smooth procedural preview (`ProceduralEffectStops`) driven by elapsed time, `Speed`, `ActiveDirection`, and `Effect`. | Pauses immediately when `!Shown`, in Static mode, or when `BrightnessFraction <= 0`. |

---

## 4. Key UX Invariants & Verification

1. **Default Multi-Zone Selection:** On first load of a multi-zone keyboard, `SelectedZoneIndex` starts at `0` (`Zone 1`); single-zone lights use `-1`.
2. **Smart Brightness Wake Never Blocks Manual `Off`:** `EnsureVisibleBrightness()` runs only on active user colour/effect actions when `!_loading`.
3. **Live Accent Synchronization:** `LightingPage.PillBackground` / `PillForeground` / `PillBorder` return the shared mutable `Brush` instances from `Application.Current.Resources`, so changing Accent presets in Settings repaints cached Lighting pills immediately.
4. **Verification commands:**
   ```powershell
   dotnet build src\OpenSense.App -c Release -p:Platform=x64 --no-restore --disable-build-servers
   dotnet build tests\OpenSense.Core.Tests -c Release --no-restore --disable-build-servers
   tests\OpenSense.Core.Tests\bin\Release\net10.0-windows10.0.19041.0\OpenSense.Core.Tests.exe
   ```
