# OpenSense Minimalist Neutral Charcoal Dark UI Design System

Developer reference for the WinUI 3 + Win2D **Minimalist Neutral Charcoal Dark** interface introduced in `v0.4.0`.

---

## 1. Design Philosophy & Visual Tokens

OpenSense `v0.4.0` refines the interface into a crisp, zero-glow **Minimalist Neutral Charcoal Dark** design system tailored for long-session hardware control and telemetry monitoring—eliminating navy/slate tints, card gradients, ambient glow effects, and redundant thermal-state labels.

### Surface & Border Hierarchy ([`src/OpenSense.App/Themes/Theme.xaml`](../src/OpenSense.App/Themes/Theme.xaml))

| Token | Default (Charcoal Dark) | Light Fallback | Usage |
|---|---|---|---|
| `ObsidianCanvasBrush` | `#121215` | `#F5F7FA` | Root application window canvas & main content pane |
| `ObsidianSidebarBrush` | `#0E0E11` | `#ECEFF4` | Left NavigationView pane (216 px) and custom TitleBar |
| `ObsidianCardBrush` / `ObsidianCardSolidBrush` | `#18181C` *(flat, no gradient)* | `#FFFFFF` | Bento telemetry cards, grouped settings containers |
| `ObsidianHoverBrush` | `#232329` | `#E5EAF2` | Hover surfaces, segmented tracks, slider tracks, stepper buttons, status badges |
| `ObsidianCardInnerBrush` | `#111114` | `#F1F4F8` | Inset chart wells, rotor rings, keyboard preview well |
| `ObsidianBorderBrush` | `#27272C` (1 px hairline) | `#16000000` | 1 px card borders and internal hairline dividers |
| `ObsidianBorderStrongBrush` | `#3A3A42` | `#2E000000` | Focused / hover interactive borders |
| `ObsidianTextPrimaryBrush` | `#ECECEF` | `#11141C` | Primary headings, hero metrics |
| `ObsidianTextSecondaryBrush` | `#A1A1AA` | `#5A6376` | Card subtitles, unit labels, section headers, secondary metadata |

### Corner Radii & Layout Metrics

- `PageMaxWidth`: `1000`
- Cards (`CardStyle`, `GroupedCardStyle`, sidebar hardware card): `CornerRadius="10"`
- Inset wells (`InsetContainerStyle`) & `Segmented` controls: `CornerRadius="8"`
- Status pills (`StatusPillStyle`) & `36 × 36` `-`/`+` slider steppers (`StepperButtonStyle`): `CornerRadius="7"`
- Compact category tags (`AccentTagStyle`) & hardware badges: `CornerRadius="6"`

### 4-Stop Thermal Gradient (`HistoryChart`)

`HistoryChart` preserves OpenSense's four-stop temperature color scale (`TemperatureScale.Stops` in [`src/OpenSense.App/Helpers/Formatting.cs`](../src/OpenSense.App/Helpers/Formatting.cs)), smoothly interpolated vertically along the thermal sparkline and area fill:

| Threshold | Token | Hex | Color |
|---|---|---|---|
| `<= 35 °C` | `ThermalCoolBrush` | `#4ADE80` | Green |
| `55 °C` | `ThermalYellowBrush` | `#FACC15` | Yellow |
| `75 °C` | `ThermalWarmBrush` | `#FFB224` | Amber |
| `>= 92 °C` | `ThermalHotBrush` | `#FF4D4D` | Red |

- **Zero `tempState` UI clutter:** Hero CPU/GPU cards and chart scrubber tooltips display only crisp numeric telemetry (no `Cool` / `Warm` / `Hot` / `Stable` / `Mid` / `High` text badges or status dots).

### Typography & Tabular Numerals

- Primary font stack: `Inter, Segoe UI Variable, Segoe UI` (`AppFontFamily` / `AppDisplayFontFamily`).
- All dynamic numeric telemetry (`HeroTempStyle` 44 px SemiBold, `FanRpmHeroStyle` 32 px SemiBold, `FanRpmCompactStyle` 24 px SemiBold, `BigNumberStyle` 36 px, `TileValueStyle` 32 px) enables `Typography.NumeralAlignment="Tabular"` (`tnum`) so rapidly updating values never shift horizontally.
- Branding stays strictly **`OpenSense`** across the titlebar, sidebar, and About page (no marketing suffixes such as `PRO`, `BETA`, or `ULTRA`).

---

## 2. Live Accent Theme Engine (5 Calibrated Presets)

Users can switch among 5 calibrated accent presets live in **Settings → Appearance → Accent colour** without restarting the app.

### Component Ownership

- [`src/OpenSense.Core/Settings/Settings.cs`](../src/OpenSense.Core/Settings/Settings.cs) — Stores `UiSettings.AccentTheme` (default `"monochrome"`) in per-user `%APPDATA%\OpenSense\settings.json`.
- [`src/OpenSense.App/Services/AccentTheme.cs`](../src/OpenSense.App/Services/AccentTheme.cs) — WinUI-free preset registry (`AccentThemes.All`, `Resolve`, `IndexOf`) shared directly with `OpenSense.Core.Tests`.
- [`src/OpenSense.App/Services/AccentThemeService.cs`](../src/OpenSense.App/Services/AccentThemeService.cs) — Mutates shared `SolidColorBrush.Color` and `Color` resource keys in `Application.Current.Resources` in-place and fires `AccentThemeService.Changed`.
- [`src/OpenSense.App/Controls/CanvasElement.cs`](../src/OpenSense.App/Controls/CanvasElement.cs) — Subscribes to `AccentThemeService.Changed` while loaded so Win2D controls (`HistoryChart`, `FanRotor`, `FanCurveEditor`, `KeyboardPreview`) re-render immediately.

### Preset Palette

| Id | Display Name | Primary Accent | Accent Hover | Accent Soft | Accent Glow | Accent Contrast |
|---|---|---|---|---|---|---|
| `monochrome` *(default)* | `Mono` | `#ECECEF` | `#FFFFFF` | `rgba(236, 236, 239, 0.12)` | `rgba(236, 236, 239, 0.24)` | `#121215` |
| `crimson` | `Crimson` | `#F87171` | `#FCA5A5` | `rgba(248, 113, 113, 0.14)` | `rgba(248, 113, 113, 0.28)` | `#121215` |
| `cyan` | `Cyan` | `#38BDF8` | `#7DD3FC` | `rgba(56, 189, 248, 0.14)` | `rgba(56, 189, 248, 0.28)` | `#121215` |
| `emerald` | `Emerald` | `#34D399` | `#6EE7B7` | `rgba(52, 211, 153, 0.14)` | `rgba(52, 211, 153, 0.28)` | `#121215` |
| `violet` | `Violet` | `#A78BFA` | `#C4B5FD` | `rgba(167, 139, 250, 0.16)` | `rgba(167, 139, 250, 0.30)` | `#121215` |

---

## 3. Shell & Five-View Layout Architecture

- **Shell ([`MainWindow.xaml`](../src/OpenSense.App/MainWindow.xaml) / [`MainWindow.xaml.cs`](../src/OpenSense.App/MainWindow.xaml.cs)):**
  - Charcoal canvas (`#121215`) and `#0E0E11` titlebar/sidebar (`OpenPaneLength="216"`, collapses below `1024 px`).
  - Bottom `PaneFooter` **Hardware Status Card** (`CornerRadius="10"`, `#18181C` + `1 px` `#27272C` border) showing `Shell.LaptopModel` and `Monitor.PowerSummaryText`.
- **Dashboard ([`DashboardPage.xaml`](../src/OpenSense.App/Views/DashboardPage.xaml)):**
  - Optional top **Update available** notification card (shown only when `UpdateNotificationService.HasUpdate` is true).
  - **Row 1 — Thermal Hero Cards (CPU & GPU):** Flat `#18181C` cards with `44 px` tabular temperature, load & hardware subtitle, and a `#111114` inset `HistoryChart` with 4-stop thermal gradient, Y-axis reference ticks (`90°`, `60°`, `30°`), dashed `55 °C`/`75 °C` lines, and pointer/keyboard scrubbing.
  - **Row 2 — Compact Horizontal Fan Cards:** 2-column grid with `40 × 40` inset spinning `FanRotor`, `24 px` tabular RPM, and fan behavior subtitle.
  - **Row 3 — Quick Controls:** Synchronized Cooling (`Auto` / `Max` / `Custom` explicit `SegmentedItem`s + `CoolBoost` + DustDefender) and Performance cards.
- **Fans ([`FansPage.xaml`](../src/OpenSense.App/Views/FansPage.xaml)):**
  - 2-column radial fan gauge cards (`32 px` tabular RPM, `96 × 96` inset `FanRotor`, `6 px` capacity pill).
  - Direct-manipulation custom targets with `36 × 36` `-` / `+` stepper buttons (`±10%`) flanking each slider, plus grouped firmware settings card.
- **Lighting ([`LightingPage.xaml`](../src/OpenSense.App/Views/LightingPage.xaml), [`KeyboardPreview.cs`](../src/OpenSense.App/Controls/KeyboardPreview.cs), [`LIGHTING_UI_REDESIGN.md`](./LIGHTING_UI_REDESIGN.md)):**
  - Flat `#18181C` keycaps inside `#111114` inset well (zero `GaussianBlurEffect` ambient glow), keyboard zone navigation (`Left`/`Right`/`Enter`/`Space`), `28 × 28` swatches, and `36 × 36` `-` / `+` effect speed steppers.
- **System & Settings ([`SystemPage.xaml`](../src/OpenSense.App/Views/SystemPage.xaml), [`SettingsPage.xaml`](../src/OpenSense.App/Views/SettingsPage.xaml)):**
  - Grouped flat Charcoal cards separated by `1 px` `#27272C` hairline dividers; Settings includes the 5-preset Accent picker, flat Laptop status badge, and compact **Updates** card (`Check now` + conditional `Update now`).

---

## 4. Localization & Verification

- All 36 locale folders under `src/OpenSense.App/Strings/*/Resources.resw` maintain strict key, placeholder, and newline parity with `en-US/Resources.resw` (`LocalizationTests`).
- `vi-VN/Resources.resw` uses native Vietnamese engineering vocabulary, consistent *kiểu mới* tone placement, and UTF-8 NFC (`NormalizationForm.FormC`).
- Unit tests covering tokens and settings: [`tests/OpenSense.Core.Tests/AccentThemeTests.cs`](../tests/OpenSense.Core.Tests/AccentThemeTests.cs) and [`tests/OpenSense.Core.Tests/LocalizationTests.cs`](../tests/OpenSense.Core.Tests/LocalizationTests.cs).
