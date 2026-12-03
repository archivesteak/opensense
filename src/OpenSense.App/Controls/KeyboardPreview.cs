using System.Diagnostics;
using Microsoft.Graphics.Canvas;
using Microsoft.Graphics.Canvas.Brushes;
using Microsoft.Graphics.Canvas.Geometry;
using Microsoft.Graphics.Canvas.UI.Xaml;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OpenSense.App.ViewModels;
using OpenSense.Core.Hardware;
using OpenSense.Core.Lighting;
using Windows.Foundation;
using Windows.System;
using Windows.UI;

namespace OpenSense.App.Controls;

/// <summary>
/// Interactive laptop keyboard preview drawn from the chosen layout in Deep Dark OLED keycap styling:
/// dark keycap fill (#141821) with brightness-scaled zone-coloured strokes and a blurred ambient under-glow.
/// EC keyboards play their hardware-accurate <see cref="KeyboardAnimation"/>; other zoned keyboards play a smooth
/// live effect preview matching the selected effect, speed, and direction. Clicking any zone selects it directly
/// and switches to Static colours if currently in Effect mode.
/// </summary>
public sealed partial class KeyboardPreview : CanvasElement
{
    /// <summary>The keypad starts here, in key units across the layout.</summary>
    private const double PadLeft = 15.25;

    private const double MainWidth = 15;

    /// <summary>Where four zones meet: at about 30 % and 65 % of the main block (NitroSense's and PredatorSense's drawings), then the keypad.</summary>
    private static readonly double[] FourZoneEdges = [4.5, 9.75, PadLeft];

    /// <summary>How wide, in keys, the light of two zones mixes.</summary>
    private const double Blend = 1;

    /// <summary>After a stall (a busy UI thread) the preview catches up by at most this many runs, then goes on from there.</summary>
    private const int MaxCatchUp = 100;

    /// <summary>The keyboard doesn't take up new settings at once; the preview waits as long before it does.</summary>
    private static readonly TimeSpan HardwareDelay = TimeSpan.FromMilliseconds(30);

    public static readonly DependencyProperty SourceProperty = DependencyProperty.Register(
        nameof(Source), typeof(LightingViewModel), typeof(KeyboardPreview), new PropertyMetadata(null, (d, _) => ((KeyboardPreview)d).Update()));

    public static readonly DependencyProperty RevisionProperty = DependencyProperty.Register(
        nameof(Revision), typeof(int), typeof(KeyboardPreview), new PropertyMetadata(0, (d, _) => ((KeyboardPreview)d).UpdateLater()));

    private readonly KeyboardAnimation _animation = new();
    private readonly Stopwatch _clock = new();
    private long _runsDone;
    private bool _loaded;
    private bool _ticking;
    private int _hoveredZone = -1;
    private RgbColor[] _drawn = [];

    /// <summary>When the last change is due on screen (a <see cref="Stopwatch"/> timestamp), while one waits.</summary>
    private long? _pendingAt;

    // The keys' shapes, kept while the size, layout and zone count stay the same.
    private readonly List<CanvasGeometry> _keyShapes = [];
    private CanvasGeometry? _shapes;
    private (Size Size, KeyboardLayout Layout, int Zones, CanvasDevice? Device) _shapesFor;
    private (double OriginX, double OriginY, double Unit, Rect Bounds, double[] Edges, int Zones) _hitGeometry;

    public KeyboardPreview()
    {
        IsTabStop = true;
        UseSystemFocusVisuals = true;
        KeyDown += OnKeyDown;
        Loaded += (_, _) =>
        {
            App.Current.WindowVisibilityChanged += UpdateTicking;
            _loaded = true;
            Update();
        };
        Unloaded += (_, _) =>
        {
            App.Current.WindowVisibilityChanged -= UpdateTicking;
            _loaded = false;
            _pendingAt = null;
            _hoveredZone = -1;
            UpdateTicking();
            // The canvas goes with its device; shapes are made again for the next one.
            _shapes?.Dispose();
            _shapes = null;
            foreach (var shape in _keyShapes)
                shape.Dispose();
            _keyShapes.Clear();
        };
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) => UpdateTicking());
    }

    protected override void AttachInput(CanvasControl canvas)
    {
        canvas.PointerPressed += OnPointerPressed;
        canvas.PointerMoved += OnPointerMoved;
        canvas.PointerExited += OnPointerExited;
    }

    private void OnPointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (Source is not { HasZones: true } vm)
            return;
        var zone = HitTestZone(e.GetCurrentPoint(Canvas).Position);
        if (zone >= 0)
            vm.SelectZoneFromPreview(zone);
    }

    private void OnPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        var zone = Source is { HasZones: true } ? HitTestZone(e.GetCurrentPoint(Canvas).Position) : -1;
        if (zone != _hoveredZone)
        {
            _hoveredZone = zone;
            Invalidate();
        }
    }

    private void OnPointerExited(object sender, PointerRoutedEventArgs e)
    {
        if (_hoveredZone != -1)
        {
            _hoveredZone = -1;
            Invalidate();
        }
    }

    private void OnKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (Source is not { HasZones: true } vm || vm.Zones.Count <= 1)
            return;
        var count = vm.Zones.Count;
        switch (e.Key)
        {
            case VirtualKey.Left:
                vm.SelectZoneFromPreview(vm.SelectedZoneIndex <= 0 ? count - 1 : vm.SelectedZoneIndex - 1);
                e.Handled = true;
                break;
            case VirtualKey.Right:
                vm.SelectZoneFromPreview(vm.SelectedZoneIndex < 0 ? 0 : (vm.SelectedZoneIndex + 1) % count);
                e.Handled = true;
                break;
            case VirtualKey.Enter:
            case VirtualKey.Space:
                vm.SelectZoneFromPreview(vm.SelectedZoneIndex < 0 ? 0 : vm.SelectedZoneIndex);
                e.Handled = true;
                break;
        }
    }

    private int HitTestZone(Point point)
    {
        if (_hitGeometry.Unit <= 0 || _hitGeometry.Zones <= 1)
            return -1;
        var keyX = (point.X - _hitGeometry.OriginX) / _hitGeometry.Unit;
        var keyY = (point.Y - _hitGeometry.OriginY) / _hitGeometry.Unit;
        if (keyX < _hitGeometry.Bounds.Left || keyX > _hitGeometry.Bounds.Right || keyY < _hitGeometry.Bounds.Top || keyY > _hitGeometry.Bounds.Bottom)
            return -1;
        var zone = 0;
        while (zone < _hitGeometry.Edges.Length && keyX >= _hitGeometry.Edges[zone])
            zone++;
        return zone;
    }

    public LightingViewModel? Source
    {
        get => (LightingViewModel?)GetValue(SourceProperty);
        set => SetValue(SourceProperty, value);
    }

    public int Revision
    {
        get => (int)GetValue(RevisionProperty);
        set => SetValue(RevisionProperty, value);
    }

    /// <summary>The light is the embedded controller's keyboard, whose effects the preview plays frame-for-frame.</summary>
    private bool EcAnimated => Source is { Device.Backend: LightingBackendKind.EcKeyboard, IsKeyboard: true };

    /// <summary>Non-EC zoned keyboard currently showing an effect with visible brightness: drive smooth procedural preview.</summary>
    private bool ProceduralAnimated => Source is { IsKeyboard: true, IsEffect: true } vm && !EcAnimated && vm.BrightnessFraction > 0;

    // Not while the window is hidden in the notification area or minimized: nobody sees the frames.
    private bool Shown => _loaded && Visibility == Visibility.Visible && App.Current.IsWindowVisible;

    /// <summary>
    /// A setting changed: shown after <see cref="HardwareDelay"/>, as the keyboard shows it. The wait is timed on the
    /// preview's own clock, to the millisecond (a dispatcher timer only fires every 15.6 ms or so).
    /// </summary>
    private void UpdateLater()
    {
        if (!Shown)
        {
            Update();
            return;
        }
        _pendingAt = Stopwatch.GetTimestamp() + HardwareDelay.Ticks * Stopwatch.Frequency / TimeSpan.TicksPerSecond;
        UpdateTicking();
    }

    /// <summary>
    /// Hands the settings to the controller's model, as the service sends them to the keyboard, and has the page's zone
    /// colours change with it.
    /// </summary>
    private void Update()
    {
        _pendingAt = null;
        Source?.ShowZones();
        if (EcAnimated && Source?.Current is { } lighting)
        {
            _animation.Show(lighting, Source.Zones.Count);
            // Static goes out on the controller's next run and then stays.
            if (_animation.Effect == KeyboardEffect.Static)
                _animation.Advance(1);
        }
        UpdateTicking();
        Invalidate();
    }

    private void UpdateTicking()
    {
        if (_pendingAt is not null && !Shown)
        {
            Update(); // nobody is watching: no need to wait
            return;
        }
        var tick = Shown && (_pendingAt is not null
            || (EcAnimated && _animation.Effect is not (null or KeyboardEffect.Static))
            || ProceduralAnimated);
        if (tick == _ticking)
            return;
        _ticking = tick;
        if (tick)
        {
            _clock.Restart();
            _runsDone = 0;
            CompositionTarget.Rendering += OnRendering;
        }
        else
        {
            CompositionTarget.Rendering -= OnRendering;
            _clock.Stop();
        }
    }

    /// <summary>
    /// Runs the controller's effect up to now, one run per <see cref="KeyboardAnimation.TickLength"/>, handing it a waiting
    /// change between the runs where it fell due; redraws when a new frame went out.
    /// </summary>
    private void OnRendering(object? sender, object e)
    {
        var now = Stopwatch.GetTimestamp();
        if (_pendingAt is { } at && now >= at)
        {
            RunUntil(_clock.Elapsed - Stopwatch.GetElapsedTime(at, now));
            Update();
        }
        RunUntil(_clock.Elapsed);
    }

    private void RunUntil(TimeSpan elapsed)
    {
        if (!_ticking)
            return;
        if (ProceduralAnimated)
        {
            Invalidate();
            return;
        }
        var due = elapsed.Ticks / KeyboardAnimation.TickLength.Ticks;
        var runs = due - _runsDone;
        if (runs <= 0)
            return;
        _runsDone = due;
        // While only a change is waited for, a still light has nothing to run.
        if (!EcAnimated || _animation.Effect is null or KeyboardEffect.Static)
            return;
        _animation.Advance((int)Math.Min(runs, MaxCatchUp));
        if (!_animation.Zones.SequenceEqual(_drawn))
            Invalidate();
    }

    protected override void OnDraw(CanvasDrawingSession session, Size size)
    {
        if (Source is not { } vm)
            return;
        var zones = Math.Clamp(vm.Zones.Count, 1, KeyboardAnimation.ZoneCount);
        // Four zones have the keypad as the fourth; fewer zones are a keyboard without one.
        var layout = KeyboardLayouts.Get(vm.Layout);
        var keys = zones == 4 ? layout.Keys : [.. layout.Keys.Where(k => k.Bounds.Left < PadLeft)];
        if (keys.Count == 0)
            return;
        var bounds = keys.Select(k => k.Bounds).Aggregate((a, b) =>
        {
            a.Union(b);
            return a;
        });

        // Reserve subtle breathing margin inside the inset well so ambient glow and zone outlines never clip.
        const double pad = 8;
        var drawW = Math.Max(1, size.Width - pad * 2);
        var drawH = Math.Max(1, size.Height - pad * 2);
        var unit = Math.Min(drawW / bounds.Width, drawH / bounds.Height);
        var originX = (size.Width - bounds.Width * unit) / 2 - bounds.Left * unit;
        var originY = (size.Height - bounds.Height * unit) / 2 - bounds.Top * unit;
        var shapes = KeyShapes(session, keys, (size, vm.Layout, zones, session.Device), originX, originY, unit);
        var edges = zones == 4 ? FourZoneEdges : [.. Enumerable.Range(1, zones - 1).Select(i => i * MainWidth / zones)];
        _hitGeometry = (originX, originY, unit, bounds, edges, zones);

        var isOff = vm.BrightnessFraction <= 0;
        var keyFill = IsLight
            ? (isOff ? Color.FromArgb(0xFF, 0xE4, 0xE4, 0xE7) : Color.FromArgb(0xFF, 0xFA, 0xFA, 0xFB))
            : Color.FromArgb(0xFF, 0x18, 0x18, 0x1C);
        var neutralStroke = IsLight
            ? Color.FromArgb(0xFF, 0xC8, 0xC8, 0xD0)
            : Color.FromArgb(0xFF, 0x2A, 0x2A, 0x32);
        const float strokeWidth = 1.2f;

        // Flat Charcoal Dark keycaps (#18181C fill, crisp 1.2px zone-coloured stroke; zero blurred glow).
        session.FillGeometry(shapes, keyFill);
        session.DrawGeometry(shapes, neutralStroke, strokeWidth);

        if (!isOff)
        {
            using var light = LightBrush(session, vm, zones, edges, bounds, originX, unit, _clock.Elapsed.TotalSeconds);
            session.DrawGeometry(shapes, light, strokeWidth);
        }

        // Subtle hover affordance on clickable multi-zone keyboards.
        if (vm.HasZones && _hoveredZone is >= 0 and var hovered && hovered < zones
            && !(vm.IsStatic && hovered == vm.SelectedZoneIndex))
        {
            var hoverRect = ZoneRect(hovered, bounds, edges, originX, originY, unit);
            var hoverStroke = IsLight ? Color.FromArgb(0xFF, 0xA1, 0xA1, 0xAA) : Color.FromArgb(0xFF, 0x3A, 0x3A, 0x42);
            session.DrawRoundedRectangle(hoverRect, 6, 6, hoverStroke, 1f);
        }

        // Dashed accent outline around the active selected zone in static multi-zone mode.
        if (vm.IsStatic && vm.HasZones && vm.SelectedZoneIndex is >= 0 and var selected && selected < zones)
        {
            var rect = ZoneRect(selected, bounds, edges, originX, originY, unit);
            using var dashStyle = new CanvasStrokeStyle { DashStyle = CanvasDashStyle.Dash, LineJoin = CanvasLineJoin.Round };
            session.DrawRoundedRectangle(rect, 6, 6, Accent, 1.5f, dashStyle);
        }
    }

    private static Rect ZoneRect(int zone, Rect bounds, double[] edges, double originX, double originY, double unit)
    {
        var leftUnits = zone == 0 ? bounds.Left : edges[zone - 1];
        var rightUnits = zone == edges.Length ? bounds.Right : edges[zone];
        return new Rect(
            originX + leftUnits * unit - 3,
            originY + bounds.Top * unit - 3,
            Math.Max(4, (rightUnits - leftUnits) * unit + 6),
            Math.Max(4, bounds.Height * unit + 6));
    }

    /// <summary>All the keys' outlines as one shape, placed in the control.</summary>
    private CanvasGeometry KeyShapes(CanvasDrawingSession session, IReadOnlyList<LayoutKey> keys,
        (Size, KeyboardLayout, int, CanvasDevice?) key, double originX, double originY, double unit)
    {
        if (_shapes is not null && _shapesFor == key)
            return _shapes;
        _shapes?.Dispose();
        foreach (var shape in _keyShapes)
            shape.Dispose();
        _keyShapes.Clear();

        var inset = unit * 0.08;
        var radius = (float)(unit * 0.14);
        foreach (var r in keys.SelectMany(k => k.Rects))
        {
            _keyShapes.Add(CanvasGeometry.CreateRoundedRectangle(session,
                (float)(originX + r.X * unit + inset), (float)(originY + r.Y * unit + inset),
                (float)Math.Max(0, r.Width * unit - inset * 2), (float)Math.Max(0, r.Height * unit - inset * 2), radius, radius));
        }
        _shapes = CanvasGeometry.CreateGroup(session, [.. _keyShapes]);
        _shapesFor = key;
        return _shapes;
    }

    /// <summary>
    /// The keyboard's light across its width: each zone's colour, mixing with the next over <see cref="Blend"/> keys
    /// around their edge.
    /// </summary>
    private CanvasLinearGradientBrush LightBrush(CanvasDrawingSession session, LightingViewModel vm, int zones, double[] edges, Rect bounds,
        double originX, double unit, double elapsedSeconds)
    {
        CanvasGradientStop[] stops;
        if (!EcAnimated && !vm.IsStatic && vm.BrightnessFraction > 0)
        {
            stops = ProceduralEffectStops(vm, zones, edges, bounds, elapsedSeconds);
        }
        else
        {
            var colors = EcAnimated ? SentColors(zones) : StaticColors(vm, zones);
            stops = ZoneStops(colors, edges, bounds);
        }
        return new CanvasLinearGradientBrush(session, stops)
        {
            StartPoint = new((float)(originX + bounds.Left * unit), 0),
            EndPoint = new((float)(originX + bounds.Right * unit), 0),
        };
    }

    private static CanvasGradientStop[] ZoneStops(Color[] colors, double[] edges, Rect bounds)
    {
        CanvasGradientStop Stop(double units, Color color) => new() { Position = (float)Math.Clamp((units - bounds.Left) / bounds.Width, 0, 1), Color = color };
        List<CanvasGradientStop> list = [Stop(bounds.Left, colors[0])];
        for (var i = 0; i < edges.Length; i++)
        {
            list.Add(Stop(edges[i] - Blend / 2, colors[i]));
            list.Add(Stop(edges[i] + Blend / 2, colors[i + 1]));
        }
        list.Add(Stop(bounds.Right, colors[^1]));
        return [.. list];
    }

    /// <summary>Live procedural animation stops for non-EC keyboards showing firmware effects (Breathing, Wave, Zoom, Shifting, etc.).</summary>
    private static CanvasGradientStop[] ProceduralEffectStops(LightingViewModel vm, int zones, double[] edges, Rect bounds, double t)
    {
        var speedScale = 0.35 + Math.Clamp((vm.Speed - vm.SpeedMinimum) / Math.Max(1, vm.SpeedMaximum - vm.SpeedMinimum), 0, 1) * 1.65;
        var phase = t * speedScale;
        var baseAlpha = Intensity(vm);
        var dir = vm.ActiveDirection == LightingDirection.Left ? -1.0 : 1.0;
        var rainbow = !vm.EffectUsesColor || !vm.EffectColorChosen;

        switch (vm.Effect)
        {
            case LightingEffect.Wave:
            case LightingEffect.Rainbow:
            case LightingEffect.Swiping:
            case LightingEffect.RowWave:
            case LightingEffect.LightShow:
                return [.. Enumerable.Range(0, 7).Select(i =>
                {
                    var pos = i / 6.0;
                    var hue = Wrap01(pos - dir * phase * 0.45);
                    var color = rainbow
                        ? LightingColors.Hue(hue)
                        : ScaleColor(vm.EffectColor, 0.35 + 0.65 * (0.5 + 0.5 * Math.Sin((pos * 2 * Math.PI) - dir * phase * 3.2)));
                    return new CanvasGradientStop { Position = (float)pos, Color = WithAlpha(color, baseAlpha) };
                })];

            case LightingEffect.Breathing:
            case LightingEffect.Heartbeat:
            {
                var wave = 0.15 + 0.85 * (0.5 + 0.5 * Math.Sin(phase * 2.4));
                var c = rainbow ? LightingColors.Hue(Wrap01(phase * 0.12)) : vm.EffectColor;
                var alpha = (byte)(baseAlpha * wave);
                return ZoneStops([.. Enumerable.Repeat(WithAlpha(c, alpha), zones)], edges, bounds);
            }

            case LightingEffect.Zoom:
            {
                var c = rainbow ? LightingColors.Hue(Wrap01(phase * 0.18)) : vm.EffectColor;
                var colors = new Color[zones];
                for (var i = 0; i < zones; i++)
                {
                    var centerDist = Math.Abs((i + 0.5) / zones - 0.5) * 2.0; // 0 at center, 1 at edges
                    var pulse = 0.25 + 0.75 * (0.5 + 0.5 * Math.Sin(phase * 3.0 - centerDist * Math.PI));
                    colors[i] = WithAlpha(c, (byte)(baseAlpha * pulse));
                }
                return ZoneStops(colors, edges, bounds);
            }

            case LightingEffect.Shifting:
            case LightingEffect.Meteor:
            case LightingEffect.Racing:
            case LightingEffect.PingPong:
            {
                var colors = new Color[zones];
                for (var i = 0; i < zones; i++)
                {
                    var frac = (double)i / Math.Max(1, zones);
                    if (rainbow)
                    {
                        colors[i] = WithAlpha(LightingColors.Hue(Wrap01(frac - dir * phase * 0.35)), baseAlpha);
                    }
                    else
                    {
                        var head = Wrap01(dir > 0 ? phase * 0.55 : 1.0 - phase * 0.55);
                        var dist = Math.Min(Math.Abs(frac - head), 1.0 - Math.Abs(frac - head));
                        var glow = Math.Max(0.18, 1.0 - dist * 2.4);
                        colors[i] = WithAlpha(vm.EffectColor, (byte)(baseAlpha * glow));
                    }
                }
                return ZoneStops(colors, edges, bounds);
            }

            default:
            {
                var c = rainbow ? LightingColors.Hue(Wrap01(phase * 0.2)) : vm.EffectColor;
                var pulse = 0.45 + 0.55 * (0.5 + 0.5 * Math.Sin(phase * 2.2));
                return ZoneStops([.. Enumerable.Repeat(WithAlpha(c, (byte)(baseAlpha * pulse)), zones)], edges, bounds);
            }
        }
    }

    private static double Wrap01(double v) => v - Math.Floor(v);

    private static Color ScaleColor(Color c, double factor) =>
        Color.FromArgb(255,
            (byte)Math.Clamp(c.R * factor, 0, 255),
            (byte)Math.Clamp(c.G * factor, 0, 255),
            (byte)Math.Clamp(c.B * factor, 0, 255));

    /// <summary>
    /// The zones as the controller last sent them. A byte is the share of full light (255): the colour at full strength,
    /// that opaque over the unlit key; black is an unlit key.
    /// </summary>
    private Color[] SentColors(int zones)
    {
        _drawn = [.. _animation.Zones];
        return [.. _drawn.Take(zones).Select(c =>
        {
            var peak = Math.Max(c.R, Math.Max(c.G, c.B));
            return peak == 0
                ? Colors.Transparent
                : Color.FromArgb((byte)peak, (byte)(c.R * 255 / peak), (byte)(c.G * 255 / peak), (byte)(c.B * 255 / peak));
        })];
    }

    /// <summary>Static zone colours scaled by brightness.</summary>
    private static Color[] StaticColors(LightingViewModel vm, int zones)
    {
        if (vm.BrightnessFraction <= 0)
            return [.. Enumerable.Repeat(Colors.Transparent, zones)];
        var alpha = Intensity(vm);
        return [.. Enumerable.Range(0, zones).Select(i => i < vm.Zones.Count && vm.Zones[i].On ? WithAlpha(vm.Zones[i].Color, alpha) : Colors.Transparent)];
    }

    /// <summary>Scales stroke/glow alpha cleanly with brightness while keeping 25% visibly legible.</summary>
    private static byte Intensity(LightingViewModel vm) => (byte)(255 * (0.30 + 0.70 * vm.BrightnessFraction));

    private static Color WithAlpha(Color color, byte alpha) => Color.FromArgb(alpha, color.R, color.G, color.B);
}
