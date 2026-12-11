//! Regenerates `src/winui/bindings.rs`: the few Windows App SDK APIs windows-reactor doesn't wrap (the tray menu, app
//! notifications, the app-wide resources that carry right-to-left layout). Run it after changing the filters:
//! `cargo run -p opensense-app --example generate_bindings`, then build again.
//!
//! The metadata comes from the Windows App SDK NuGet packages (the versions the C# app was built with; the runtime the
//! app ships is newer and keeps every interface they name). Set `NUGET_PACKAGES` when the cache isn't `D:\NuGetPackages`.

use std::path::PathBuf;

const WINUI: &str = r"microsoft.windowsappsdk.winui\2.3.9\metadata";
const FOUNDATION: &str = r"microsoft.windowsappsdk.foundation\2.3.12\metadata";
const INTERACTIVE: &str = r"microsoft.windowsappsdk.interactiveexperiences\2.1.9\metadata\10.0.18362.0";

const FILTERS: &[&str] = &[
    // App-wide resources: the implicit styles that lay out right-to-left languages and name their language.
    "Microsoft.UI.Xaml.Application",
    "Microsoft.UI.Xaml.ResourceDictionary",
    "Microsoft.UI.Xaml.Markup.XamlReader",
    // The notification-area menu (a XAML menu in a window of its own, as H.NotifyIcon showed it).
    "Microsoft.UI.Xaml.Hosting.DesktopWindowXamlSource",
    "Microsoft.UI.Content.DesktopChildSiteBridge",
    "Microsoft.UI.Content.ContentSizePolicy",
    "Microsoft.UI.Xaml.UIElement",
    "Microsoft.UI.Xaml.FrameworkElement",
    "Microsoft.UI.Xaml.Controls.Panel",
    "Microsoft.UI.Xaml.Controls.UIElementCollection",
    "Microsoft.UI.Xaml.Controls.Grid",
    "Microsoft.UI.Xaml.Controls.MenuFlyout",
    "Microsoft.UI.Xaml.Controls.MenuFlyoutItem",
    "Microsoft.UI.Xaml.Controls.RadioMenuFlyoutItem",
    "Microsoft.UI.Xaml.Controls.MenuFlyoutSubItem",
    "Microsoft.UI.Xaml.Controls.MenuFlyoutSeparator",
    "Microsoft.UI.Xaml.Controls.Primitives.FlyoutShowOptions",
    "Microsoft.UI.Xaml.Controls.Primitives.FlyoutBase",
    "Microsoft.UI.Xaml.Style",
    // Windows App SDK app notifications (toasts), registered as the C# app registered them.
    "Microsoft.Windows.AppNotifications.AppNotificationManager",
    "Microsoft.Windows.AppNotifications.AppNotification",
    "Microsoft.Windows.AppNotifications.Builder.AppNotificationBuilder",
    // The language WinUI's own strings (NavigationView's Settings item, the colour picker) come in.
    "Microsoft.Windows.Globalization.ApplicationLanguages",
    // WinUI's own strings read from its .pri: the Settings item's name for the footer item that replaces it.
    "Microsoft.Windows.ApplicationModel.Resources.ResourceManager",
    "Microsoft.Windows.ApplicationModel.Resources.ResourceMap",
    "Microsoft.Windows.ApplicationModel.Resources.ResourceContext",
    "Microsoft.Windows.ApplicationModel.Resources.ResourceCandidate",
    // The drawn controls: Direct2D drawings on composition drawing surfaces, shown by sprite visuals (the fan rotor's
    // impeller spun by the compositor, as the C# app spun it).
    "Microsoft.UI.Composition.CompositionGraphicsDevice",
    "Microsoft.UI.Composition.CompositionDrawingSurface",
    "Microsoft.Graphics.DirectX.DirectXPixelFormat",
    "Microsoft.Graphics.DirectX.DirectXAlphaMode",
    "Microsoft.UI.Composition.Compositor",
    "Microsoft.UI.Composition.CompositionObject",
    "Microsoft.UI.Composition.Visual",
    "Microsoft.UI.Composition.SpriteVisual",
    "Microsoft.UI.Composition.CompositionBrush",
    "Microsoft.UI.Composition.CompositionSurfaceBrush",
    "Microsoft.UI.Composition.ICompositionSurface",
    "Microsoft.UI.Composition.CompositionAnimation",
    "Microsoft.UI.Composition.KeyFrameAnimation",
    "Microsoft.UI.Composition.ScalarKeyFrameAnimation",
    "Microsoft.UI.Composition.CompositionEasingFunction",
    "Microsoft.UI.Composition.CubicBezierEasingFunction",
    "Microsoft.UI.Composition.LinearEasingFunction",
    "Microsoft.UI.Composition.CompositionScopedBatch",
    "Microsoft.UI.Composition.CompositionBatchCompletedEventArgs",
    "Microsoft.UI.Composition.AnimationIterationBehavior",
    "Microsoft.UI.Composition.CompositionBatchTypes",
    "Microsoft.UI.Composition.CompositionStretch",
    // The keyboard preview plays the controller's effect frame by frame, as the C# one did.
    "Microsoft.UI.Xaml.Media.CompositionTarget",
    // Native GPU Compositor page transitions (ElementCompositionPreview on each page's visual).
    "Microsoft.UI.Xaml.DependencyProperty",
    "Microsoft.UI.Xaml.PropertyMetadata",
    "Microsoft.UI.Xaml.PropertyChangedCallback",
    "Microsoft.UI.Xaml.DependencyPropertyChangedEventArgs",
    "Microsoft.UI.Xaml.Setter",
    "Microsoft.UI.Xaml.SetterBaseCollection",
    "Microsoft.UI.Xaml.Media.VisualTreeHelper",
    "Microsoft.UI.Xaml.Hosting.ElementCompositionPreview",
    "Microsoft.UI.Xaml.Automation.AutomationProperties",
];

fn packages() -> PathBuf {
    std::env::var_os("NUGET_PACKAGES").map_or_else(|| PathBuf::from(r"D:\NuGetPackages"), PathBuf::from)
}

fn main() {
    let packages = packages();
    let mut inputs = Vec::new();
    for directory in [WINUI, FOUNDATION, INTERACTIVE] {
        let directory = packages.join(directory);
        for entry in std::fs::read_dir(&directory).unwrap_or_else(|e| panic!("{}: {e}", directory.display())) {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("winmd")) {
                inputs.push(path);
            }
        }
    }
    let output = concat!(env!("CARGO_MANIFEST_DIR"), "/src/winui/bindings.rs");
    let mut builder = windows_bindgen::builder();
    builder
        .inputs(inputs.iter().map(|p| p.to_string_lossy().into_owned()))
        .input_default()
        .full();
    for filter in FILTERS {
        builder.filter(filter);
    }
    let changed = builder.output(output).write();
    println!(
        "{}",
        if changed {
            "bindings.rs updated"
        } else {
            "bindings.rs was current"
        }
    );
}
