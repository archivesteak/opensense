using Microsoft.Graphics.Canvas;
using Microsoft.Graphics.Canvas.UI.Xaml;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpenSense.App.Services;
using Windows.Foundation;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace OpenSense.App.Controls;

/// <summary>
/// Base for controls drawn with Win2D. Creates the CanvasControl while loaded and releases it on
/// unload (Win2D's documented requirement to avoid leaking device resources).
/// </summary>
public abstract partial class CanvasElement : UserControl
{
    // Windows' own colours; kept alive so its change event keeps firing.
    private static readonly UISettings UiSettings = new();

    private readonly Grid _root = new();
    private CanvasControl? _canvas;

    protected CanvasElement()
    {
        Content = _root;
        // Graphs, fans and the keyboard are pictures: right-to-left languages mustn't mirror them (or the text drawn on them).
        FlowDirection = FlowDirection.LeftToRight;
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
        ActualThemeChanged += (_, _) => Invalidate();
    }

    /// <summary>Put XAML overlays (text etc.) here; the canvas sits underneath.</summary>
    protected Grid Root => _root;

    protected CanvasControl? Canvas => _canvas;

    public void Invalidate() => _canvas?.Invalidate();

    protected abstract void OnDraw(CanvasDrawingSession session, Size size);

    /// <summary>Hook pointer input here; called each time a canvas is created.</summary>
    protected virtual void AttachInput(CanvasControl canvas)
    {
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        if (_canvas is not null)
            return;
        UiSettings.ColorValuesChanged += OnColorValuesChanged;
        AccentThemeService.Changed += OnAccentThemeChanged;
        _canvas = new CanvasControl { ClearColor = Colors.Transparent };
        _canvas.Draw += (s, args) => OnDraw(args.DrawingSession, s.Size);
        AttachInput(_canvas);
        _root.Children.Insert(0, _canvas);
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        if (_canvas is null)
            return;
        UiSettings.ColorValuesChanged -= OnColorValuesChanged;
        AccentThemeService.Changed -= OnAccentThemeChanged;
        _root.Children.Remove(_canvas);
        _canvas.RemoveFromVisualTree();
        _canvas = null;
    }

    // A new accent colour in Windows; the event comes on a background thread.
    private void OnColorValuesChanged(UISettings sender, object args) => DispatcherQueue.TryEnqueue(Invalidate);

    private void OnAccentThemeChanged() => DispatcherQueue.TryEnqueue(Invalidate);

    // Theme-aware colours matching Neutral Charcoal Dark tokens and Light fallback.
    protected bool IsLight => ActualTheme == ElementTheme.Light;

    protected Color TextPrimary => IsLight ? Color.FromArgb(0xFF, 0x18, 0x18, 0x1B) : Color.FromArgb(0xFF, 0xEC, 0xEC, 0xEF);

    protected Color TextSecondary => IsLight ? Color.FromArgb(0xFF, 0x52, 0x52, 0x5B) : Color.FromArgb(0xFF, 0xA1, 0xA1, 0xAA);

    protected Color TextTertiary => IsLight ? Color.FromArgb(0x99, 0x52, 0x52, 0x5B) : Color.FromArgb(0x80, 0xA1, 0xA1, 0xAA);

    protected Color Track => IsLight ? Color.FromArgb(0xFF, 0xE4, 0xE4, 0xE7) : Color.FromArgb(0xFF, 0x23, 0x23, 0x29);

    protected Color GridLine => IsLight ? Color.FromArgb(0xFF, 0xE4, 0xE4, 0xE7) : Color.FromArgb(0xFF, 0x27, 0x27, 0x2C);

    /// <summary>Active OpenSense accent preset colour (Mono adapts to charcoal ink on Light theme).</summary>
    protected Color Accent => IsLight && AccentThemeService.Current.Id == AccentThemes.DefaultId
        ? Color.FromArgb(0xFF, 0x18, 0x18, 0x1B)
        : AccentThemeService.CurrentAccentColor;

    protected Color Surface => IsLight ? Color.FromArgb(0xFF, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0xFF, 0x18, 0x18, 0x1C);
}
