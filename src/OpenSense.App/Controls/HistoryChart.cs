using System.Globalization;
using System.Numerics;
using Microsoft.Graphics.Canvas;
using Microsoft.Graphics.Canvas.Brushes;
using Microsoft.Graphics.Canvas.Geometry;
using Microsoft.Graphics.Canvas.Text;
using Microsoft.Graphics.Canvas.UI.Xaml;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Input;
using OpenSense.App.Helpers;
using Windows.Foundation;
using Windows.System;
using Windows.UI;

namespace OpenSense.App.Controls;

/// <summary>
/// Thermal area sparkline (newest on the right) coloured smoothly by height along the
/// 35 °C (green) → 55 °C (yellow) → 75 °C (#FFB224 amber) → 92 °C (#FF4D4D red) scale,
/// with Y-axis reference ticks (90°, 60°, 30°), subtle dashed reference lines, and an
/// interactive pointer/keyboard numeric scrubber tooltip (no tempState text labels).
/// </summary>
public sealed partial class HistoryChart : CanvasElement
{
    private const int GradientSamples = 16;
    private const float AxisWidth = 30f;
    private static readonly double[] ReferenceTicksC = [90, 60, 30];
    private static readonly double[] ThresholdLinesC = [55, 75];

    private int? _scrubIndex;

    public HistoryChart()
    {
        IsTabStop = true;
        UseSystemFocusVisuals = true;
        KeyDown += OnKeyDown;
        LostFocus += (_, _) =>
        {
            if (_scrubIndex is not null)
            {
                _scrubIndex = null;
                Invalidate();
            }
        };
    }

    public static readonly DependencyProperty SeriesProperty = DependencyProperty.Register(
        nameof(Series), typeof(HistoryBuffer), typeof(HistoryChart), new PropertyMetadata(null, (d, _) => ((HistoryChart)d).OnSeriesUpdated()));

    public static readonly DependencyProperty SecondaryProperty = DependencyProperty.Register(
        nameof(Secondary), typeof(HistoryBuffer), typeof(HistoryChart), new PropertyMetadata(null, (d, _) => ((HistoryChart)d).Invalidate()));

    public static readonly DependencyProperty RevisionProperty = DependencyProperty.Register(
        nameof(Revision), typeof(int), typeof(HistoryChart), new PropertyMetadata(0, (d, _) => ((HistoryChart)d).OnSeriesUpdated()));

    public static readonly DependencyProperty UseFahrenheitProperty = DependencyProperty.Register(
        nameof(UseFahrenheit), typeof(bool), typeof(HistoryChart), new PropertyMetadata(false, (d, _) => ((HistoryChart)d).OnSeriesUpdated()));

    public HistoryBuffer? Series
    {
        get => (HistoryBuffer?)GetValue(SeriesProperty);
        set => SetValue(SeriesProperty, value);
    }

    /// <summary>Drawn as a thin line on a 0–100 scale (e.g. load %).</summary>
    public HistoryBuffer? Secondary
    {
        get => (HistoryBuffer?)GetValue(SecondaryProperty);
        set => SetValue(SecondaryProperty, value);
    }

    public int Revision
    {
        get => (int)GetValue(RevisionProperty);
        set => SetValue(RevisionProperty, value);
    }

    public bool UseFahrenheit
    {
        get => (bool)GetValue(UseFahrenheitProperty);
        set => SetValue(UseFahrenheitProperty, value);
    }

    public double Minimum { get; set; } = 25;

    public double Maximum { get; set; } = 100;

    protected override void AttachInput(CanvasControl canvas)
    {
        canvas.PointerMoved += OnPointerMoved;
        canvas.PointerExited += OnPointerExited;
    }

    private void OnSeriesUpdated()
    {
        if (Series is { Count: > 0 } series)
        {
            if (_scrubIndex is { } idx && idx >= series.Count)
                _scrubIndex = series.Count - 1;
            var latest = series[series.Count - 1];
            var range = series.Range();
            if (latest is { } cur && range is { } r)
            {
                var summary = string.Create(CultureInfo.CurrentCulture,
                    $"{Units.TemperatureWithUnit(cur, UseFahrenheit)}, {Units.TemperatureWithUnit(r.Min, UseFahrenheit)}–{Units.TemperatureWithUnit(r.Max, UseFahrenheit)}");
                AutomationProperties.SetName(this, summary);
            }
        }
        Invalidate();
    }

    private void OnPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (Series is not { Count: > 1 } series || ActualWidth <= AxisWidth + 4)
            return;
        var pt = e.GetCurrentPoint(Canvas).Position;
        var plotW = ActualWidth - AxisWidth;
        var relX = pt.X - AxisWidth;
        if (relX < 0 || relX > plotW)
        {
            if (_scrubIndex is not null)
            {
                _scrubIndex = null;
                Invalidate();
            }
            return;
        }
        var step = plotW / (series.Capacity - 1);
        var offset = (series.Capacity - series.Count) * step;
        var index = (int)Math.Round((relX - offset) / step);
        if (index < 0 || index >= series.Count)
        {
            if (_scrubIndex is not null)
            {
                _scrubIndex = null;
                Invalidate();
            }
            return;
        }
        if (_scrubIndex != index)
        {
            _scrubIndex = index;
            Invalidate();
        }
    }

    private void OnPointerExited(object sender, PointerRoutedEventArgs e)
    {
        if (_scrubIndex is not null)
        {
            _scrubIndex = null;
            Invalidate();
        }
    }

    private void OnKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (Series is not { Count: > 0 } series)
            return;
        switch (e.Key)
        {
            case VirtualKey.Left:
                _scrubIndex = _scrubIndex is { } l ? Math.Max(0, l - 1) : series.Count - 1;
                e.Handled = true;
                Invalidate();
                break;
            case VirtualKey.Right:
                _scrubIndex = _scrubIndex is { } r ? Math.Min(series.Count - 1, r + 1) : series.Count - 1;
                e.Handled = true;
                Invalidate();
                break;
            case VirtualKey.Escape:
                if (_scrubIndex is not null)
                {
                    _scrubIndex = null;
                    e.Handled = true;
                    Invalidate();
                }
                break;
        }
    }

    protected override void OnDraw(CanvasDrawingSession session, Size size)
    {
        var totalW = (float)size.Width;
        var h = (float)size.Height;
        var plotX = AxisWidth;
        var plotW = totalW - plotX;
        if (plotW < 8 || h < 8)
            return;

        // Left Y-axis numeric ticks (90°, 60°, 30° in °C, converted when °F is active)
        using var axisFormat = new CanvasTextFormat
        {
            FontFamily = "Segoe UI Variable Text",
            FontSize = 10f,
            HorizontalAlignment = CanvasHorizontalAlignment.Right,
            VerticalAlignment = CanvasVerticalAlignment.Center,
        };
        foreach (var tickC in ReferenceTicksC)
        {
            var y = YFor(tickC, h);
            session.DrawLine(plotX, y, totalW, y, GridLine, 1f);
            var label = string.Create(CultureInfo.CurrentCulture, $"{Units.ToDisplay(tickC, UseFahrenheit):0}°");
            session.DrawText(label, new Rect(0, y - 7, AxisWidth - 6, 14), TextSecondary, axisFormat);
        }

        // Subtle dashed horizontal threshold lines at 55 °C and 75 °C
        using (var dash = new CanvasStrokeStyle { DashStyle = CanvasDashStyle.Dash })
        {
            var refLineColor = IsLight ? Color.FromArgb(0x45, 0x52, 0x52, 0x5B) : Color.FromArgb(0x40, 0xA1, 0xA1, 0xAA);
            foreach (var refC in ThresholdLinesC)
            {
                var y = YFor(refC, h);
                session.DrawLine(plotX, y, totalW, y, refLineColor, 1f, dash);
            }
        }

        if (Secondary is { Count: > 1 } secondary)
        {
            using var line = Path(session, secondary, plotX, plotW, h, 0, 100, close: false);
            if (line is not null)
                session.DrawGeometry(line, TextTertiary, 1.1f);
        }

        if (Series is not { Count: > 1 } series)
            return;

        // Thermal vertical gradient fill (0.18 -> 0.01 opacity) and crisp 2px stroke following TemperatureScale.
        using (var area = Path(session, series, plotX, plotW, h, Minimum, Maximum, close: true))
        {
            if (area is not null)
            {
                using var fill = ThermalGradient(session, h, 0x2E, fade: true);
                session.FillGeometry(area, fill);
            }
        }

        using (var line = Path(session, series, plotX, plotW, h, Minimum, Maximum, close: false))
        {
            if (line is not null)
            {
                using var style = new CanvasStrokeStyle { LineJoin = CanvasLineJoin.Round, StartCap = CanvasCapStyle.Round, EndCap = CanvasCapStyle.Round };
                using var stroke = ThermalGradient(session, h, 0xFF, fade: false);
                session.DrawGeometry(line, stroke, 2f, style);
            }
        }

        // Interactive numeric-only scrubber tooltip (no tempState text)
        if (_scrubIndex is { } idx && idx >= 0 && idx < series.Count && series[idx] is { } sample)
            DrawScrubber(session, series, idx, sample, plotX, plotW, h);
    }

    private void DrawScrubber(CanvasDrawingSession session, HistoryBuffer series, int index, double celsius, float plotX, float plotW, float h)
    {
        var step = plotW / (series.Capacity - 1);
        var offset = (series.Capacity - series.Count) * step;
        var x = plotX + offset + index * step;
        var y = YFor(celsius, h);
        var color = TemperatureScale.ColorFor(celsius);

        var guideColor = IsLight ? Color.FromArgb(0x55, 0x18, 0x18, 0x1B) : Color.FromArgb(0x55, 0xEC, 0xEC, 0xEF);
        session.DrawLine(x, 2, x, h - 2, guideColor, 1f);
        session.FillCircle(x, y, 3.5f, color);
        session.DrawCircle(x, y, 3.5f, Surface, 1.25f);

        var text = Units.TemperatureWithUnit(celsius, UseFahrenheit);
        using var fmt = new CanvasTextFormat
        {
            FontFamily = "Segoe UI Variable Text",
            FontSize = 11f,
            FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
            VerticalAlignment = CanvasVerticalAlignment.Center,
            HorizontalAlignment = CanvasHorizontalAlignment.Left,
        };
        using var layout = new CanvasTextLayout(session, text, fmt, 120, 22);
        var tipW = (float)Math.Ceiling(layout.LayoutBounds.Width) + 18f;
        const float tipH = 22f;
        var tipX = x + 10f + tipW <= plotX + plotW ? x + 10f : Math.Max(plotX + 2f, x - 10f - tipW);
        var tipY = Math.Clamp(y - tipH / 2f, 2f, Math.Max(2f, h - tipH - 2f));

        var tipBg = IsLight ? Color.FromArgb(0xF2, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0xF5, 0x18, 0x18, 0x1C);
        var tipBorder = IsLight ? Color.FromArgb(0xFF, 0xD4, 0xD4, 0xD8) : Color.FromArgb(0xFF, 0x3A, 0x3A, 0x42);
        var rect = new Rect(tipX, tipY, tipW, tipH);
        session.FillRoundedRectangle(rect, 5, 5, tipBg);
        session.DrawRoundedRectangle(rect, 5, 5, tipBorder, 1f);
        session.FillRoundedRectangle(new Rect(tipX + 1, tipY + 3, 2.5f, tipH - 6), 1.5f, 1.5f, color);
        session.DrawTextLayout(layout, tipX + 9f, tipY + (tipH - (float)layout.LayoutBounds.Height) / 2f - (float)layout.LayoutBounds.Top, TextPrimary);
    }

    private float YFor(double celsius, float h) =>
        h - (float)Math.Clamp((celsius - Minimum) / (Maximum - Minimum), 0, 1) * (h - 6) - 3;

    /// <summary>
    /// Top-to-bottom brush mapped directly to TemperatureScale.ColorFor by Y coordinate
    /// (35 °C green → 55 °C yellow → 75 °C amber → 92 °C red).
    /// </summary>
    private CanvasLinearGradientBrush ThermalGradient(ICanvasResourceCreator creator, float h, byte alpha, bool fade)
    {
        var stops = new CanvasGradientStop[GradientSamples + 1];
        for (var i = 0; i <= GradientSamples; i++)
        {
            var position = i / (float)GradientSamples;
            var celsius = Maximum - position * (Maximum - Minimum);
            var color = TemperatureScale.ColorFor(celsius);
            var stopAlpha = fade ? (byte)Math.Max(2, alpha * (1f - position * 0.94f)) : alpha;
            stops[i] = new CanvasGradientStop
            {
                Position = position,
                Color = TemperatureScale.WithAlpha(color, stopAlpha),
            };
        }
        return new CanvasLinearGradientBrush(creator, stops) { StartPoint = new Vector2(0, 0), EndPoint = new Vector2(0, h) };
    }

    /// <summary>Builds the series path; gaps (nulls) break the line.</summary>
    private static CanvasGeometry? Path(ICanvasResourceCreator creator, HistoryBuffer buffer, float plotX, float plotW, float h, double min, double max, bool close)
    {
        using var builder = new CanvasPathBuilder(creator);
        var step = plotW / (buffer.Capacity - 1);
        var offset = (buffer.Capacity - buffer.Count) * step;
        var open = false;
        float firstX = 0, lastX = 0;
        var any = false;

        for (var i = 0; i < buffer.Count; i++)
        {
            if (buffer[i] is not { } value)
            {
                if (open)
                {
                    Close(builder, close, firstX, lastX, h);
                    open = false;
                }
                continue;
            }
            var x = plotX + offset + i * step;
            var y = h - (float)Math.Clamp((value - min) / (max - min), 0, 1) * (h - 6) - 3;
            if (!open)
            {
                builder.BeginFigure(close ? new Vector2(x, h) : new Vector2(x, y));
                if (close)
                    builder.AddLine(x, y);
                firstX = x;
                open = true;
            }
            else
            {
                builder.AddLine(x, y);
            }
            lastX = x;
            any = true;
        }
        if (open)
            Close(builder, close, firstX, lastX, h);

        return any ? CanvasGeometry.CreatePath(builder) : null;
    }

    private static void Close(CanvasPathBuilder builder, bool close, float firstX, float lastX, float h)
    {
        if (close)
        {
            builder.AddLine(lastX, h);
            builder.AddLine(firstX, h);
            builder.EndFigure(CanvasFigureLoop.Closed);
        }
        else
        {
            builder.EndFigure(CanvasFigureLoop.Open);
        }
    }
}
