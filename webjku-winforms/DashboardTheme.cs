using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;

namespace WebJku
{
    // A single palette shared by forms, cards, buttons, and tooltips.
    internal static class DashboardTheme
    {
        internal static readonly Color Canvas = Color.FromArgb(32, 39, 47);
        internal static readonly Color Surface = Color.FromArgb(41, 47, 55);
        internal static readonly Color Field = Color.FromArgb(54, 61, 70);
        internal static readonly Color Ink = Color.FromArgb(239, 243, 246);
        internal static readonly Color Muted = Color.FromArgb(182, 193, 204);
        internal static readonly Color Border = Color.FromArgb(76, 85, 95);
        internal static readonly Color Divider = Color.FromArgb(58, 67, 77);
        internal static readonly Color Accent = Color.FromArgb(98, 205, 238);
        internal static readonly Color AccentHover = Color.FromArgb(128, 217, 243);
        internal static readonly Color AccentPressed = Color.FromArgb(75, 171, 202);
        internal static readonly Color Tint = Color.FromArgb(48, 65, 76);
        internal static readonly Color Header = Color.FromArgb(21, 30, 38);
        internal static readonly Color HeaderBrand = Header;
        internal static readonly Color Sidebar = Color.FromArgb(21, 30, 38);
        internal static readonly Color SidebarActive = Color.FromArgb(43, 52, 62);
        internal static readonly Color SidebarInk = Ink;
        internal static readonly Color SidebarMuted = Muted;
        internal static readonly Color SidebarLine = Divider;
        internal static readonly Color AccentText = Color.FromArgb(20, 35, 44);
        internal static readonly Color AccentInk = Accent;
        internal static readonly Color Green = Color.FromArgb(139, 217, 170);
        internal static readonly Color Red = Color.FromArgb(241, 148, 148);
        internal static readonly Color Amber = Color.FromArgb(243, 206, 120);
        internal static readonly Color GridSurface = Color.FromArgb(38, 45, 52);
        internal static readonly Color GridHeader = Color.FromArgb(48, 57, 66);
        internal static readonly Color GridAlternate = Color.FromArgb(38, 45, 52);
        internal static readonly Color GridSelection = Color.FromArgb(48, 65, 76);
        internal static readonly Color ButtonHover = Color.FromArgb(65, 73, 83);

        internal static GraphicsPath RoundRect(Rectangle bounds, int radius)
        {
            var path = new GraphicsPath();
            if (bounds.Width <= 0 || bounds.Height <= 0) return path;
            var d = Math.Min(Math.Min(bounds.Width, bounds.Height), radius * 2);
            if (d < 2) { path.AddRectangle(bounds); return path; }
            path.AddArc(bounds.Left, bounds.Top, d, d, 180, 90);
            path.AddArc(bounds.Right - d, bounds.Top, d, d, 270, 90);
            path.AddArc(bounds.Right - d, bounds.Bottom - d, d, d, 0, 90);
            path.AddArc(bounds.Left, bounds.Bottom - d, d, d, 90, 90);
            path.CloseFigure();
            return path;
        }

        internal static void PaintRounded(Graphics graphics, Rectangle bounds, int radius, Color fill, Color border)
        {
            if (bounds.Width < 2 || bounds.Height < 2) return;
            var state = graphics.Save();
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var path = RoundRect(bounds, radius))
            using (var brush = new SolidBrush(fill))
            {
                graphics.FillPath(brush, path);
                if (border != Color.Empty)
                    using (var pen = new Pen(border)) graphics.DrawPath(pen, path);
            }
            graphics.Restore(state);
        }

        // Small monochrome line icons, independent of installed icon fonts.
        internal static void DrawIcon(Graphics graphics, int icon, Rectangle box, Color color)
        {
            var glyphs = new[] { "\uE8BD", "\uE8AB", "\uE7BA", "\uEA18", "\uE8A5", "\uE713" };
            if (icon >= 0 && icon < glyphs.Length)
            {
                using (var font = new Font("Segoe Fluent Icons", 16f, FontStyle.Regular, GraphicsUnit.Pixel))

                {
                    if (font.FontFamily.Name == "Segoe Fluent Icons")
                    {
                        TextRenderer.DrawText(graphics, glyphs[icon], font, box, color,
                            TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix);
                        return;
                    }
                }
            }
            var state = graphics.Save();
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            graphics.TranslateTransform(box.X, box.Y);
            graphics.ScaleTransform(box.Width / 20f, box.Height / 20f);
            using (var pen = new Pen(color, 1.5f) { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round })
            {
                switch (icon)
                {
                    case 0: // chat
                        graphics.DrawPolygon(pen, new[] { new PointF(2,3), new PointF(18,3), new PointF(18,14), new PointF(8,14), new PointF(4,18), new PointF(4,14), new PointF(2,14) });
                        graphics.DrawLine(pen, 6, 7, 14, 7);
                        graphics.DrawLine(pen, 6, 10, 11, 10);
                        break;
                    case 1: // connection
                        graphics.DrawLines(pen, new[] { new PointF(3,6), new PointF(16,6), new PointF(12,2) });
                        graphics.DrawLines(pen, new[] { new PointF(17,14), new PointF(4,14), new PointF(8,18) });
                        break;
                    case 2: // diagnostic
                        graphics.DrawPolygon(pen, new[] { new PointF(10,2), new PointF(19,17), new PointF(1,17) });
                        graphics.DrawLine(pen, 10, 7, 10, 11);
                        graphics.DrawLine(pen, 10, 14, 10, 14.2f);
                        break;
                    case 3: // access policy
                        graphics.DrawLines(pen, new[] { new PointF(10,2), new PointF(17,5), new PointF(17,11), new PointF(14,15), new PointF(10,18), new PointF(6,15), new PointF(3,11), new PointF(3,5), new PointF(10,2) });
                        graphics.DrawLines(pen, new[] { new PointF(6,10), new PointF(9,13), new PointF(14,7) });
                        break;
                    case 4: // document
                        graphics.DrawLines(pen, new[] { new PointF(4,2), new PointF(12,2), new PointF(16,6), new PointF(16,18), new PointF(4,18), new PointF(4,2) });
                        graphics.DrawLines(pen, new[] { new PointF(12,2), new PointF(12,6), new PointF(16,6) });
                        graphics.DrawLine(pen, 7, 10, 13, 10);
                        graphics.DrawLine(pen, 7, 14, 13, 14);
                        break;
                    case 5: // extensions / settings
                        graphics.DrawEllipse(pen, 6, 6, 8, 8);
                        graphics.DrawEllipse(pen, 2, 2, 16, 16);
                        for (int i = 0; i < 8; i++)
                        {
                            double angle = i * Math.PI / 4;
                            graphics.DrawLine(pen, (float)(10 + Math.Cos(angle) * 8), (float)(10 + Math.Sin(angle) * 8),
                                (float)(10 + Math.Cos(angle) * 10), (float)(10 + Math.Sin(angle) * 10));
                        }
                        break;
                }
            }
            graphics.Restore(state);
        }
    }

    internal class RoundedSurface : Panel
    {
        internal int CornerRadius { get; set; } = 4;
        internal Color StrokeColor { get; set; } = Color.Empty;

        internal RoundedSurface()
        {
            BackColor = DashboardTheme.Surface;
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint |
                ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }

        protected override void OnPaintBackground(PaintEventArgs args)
        {
            // Keep real child controls, not a composited screenshot. Only
            // the narrow outside corners use the parent's canvas color.
            args.Graphics.Clear(Parent == null ? DashboardTheme.Canvas : Parent.BackColor);
            DashboardTheme.PaintRounded(args.Graphics,
                new Rectangle(0, 0, Width - 1, Height - 1), CornerRadius, BackColor, StrokeColor);
        }
    }

    // Retain native Button click, mnemonic, focus, keyboard and accessibility
    // semantics while applying the same rounded appearance throughout the UI.
    internal sealed class DashboardButton : Button
    {
        internal bool Primary { get; set; }
        internal int NavigationIcon { get; set; } = -1;
        private bool _selected;
        private bool _hover;
        private bool _pressed;

        internal bool Selected
        {
            get { return _selected; }
            set
            {
                if (_selected == value) return;
                _selected = value;
                Invalidate();
            }
        }

        internal DashboardButton()
        {
            FlatStyle = FlatStyle.Flat;
            FlatAppearance.BorderSize = 0;
            UseVisualStyleBackColor = false;
            BackColor = DashboardTheme.Surface;
            ForeColor = DashboardTheme.Ink;
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint |
                ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }

        protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); _hover = true; Invalidate(); }
        protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); _hover = false; _pressed = false; Invalidate(); }
        protected override void OnMouseDown(MouseEventArgs e) { base.OnMouseDown(e); _pressed = e.Button == MouseButtons.Left; Invalidate(); }
        protected override void OnMouseUp(MouseEventArgs e) { base.OnMouseUp(e); _pressed = false; Invalidate(); }
        protected override void OnEnabledChanged(EventArgs e) { base.OnEnabledChanged(e); _pressed = false; Invalidate(); }
        protected override void OnGotFocus(EventArgs e) { base.OnGotFocus(e); Invalidate(); }
        protected override void OnLostFocus(EventArgs e) { base.OnLostFocus(e); _pressed = false; Invalidate(); }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (SystemInformation.HighContrast) { base.OnPaint(e); return; }
            bool navigation = NavigationIcon >= 0;
            bool strong = Primary;
            bool active = navigation && Selected;
            Color fill = navigation
                ? (active || _hover ? DashboardTheme.SidebarActive : DashboardTheme.Sidebar)
                : !Enabled ? DashboardTheme.Field
                : strong ? (_pressed ? DashboardTheme.AccentPressed : _hover ? DashboardTheme.AccentHover : DashboardTheme.Accent)
                : _pressed ? DashboardTheme.Tint : _hover ? DashboardTheme.ButtonHover : DashboardTheme.Field;
            Color ink = navigation ? (active ? Color.White : DashboardTheme.SidebarInk)
                : !Enabled ? DashboardTheme.Muted : strong ? DashboardTheme.AccentText : DashboardTheme.Ink;
            var outside = Parent == null ? DashboardTheme.Canvas : Parent.BackColor;
            e.Graphics.Clear(outside);
            DashboardTheme.PaintRounded(e.Graphics, new Rectangle(0, 0, Width - 1, Height - 1),
                4, fill, navigation || strong ? Color.Empty : DashboardTheme.Border);
            if (active)
                using (var brush = new SolidBrush(DashboardTheme.Accent))
                    DashboardTheme.PaintRounded(e.Graphics, new Rectangle(0, 7, 3, Math.Max(0, Height - 14)), 2, DashboardTheme.Accent, Color.Empty);
            var textBounds = new Rectangle(7, 0, Math.Max(0, Width - 14), Height);
            var flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine |
                TextFormatFlags.EndEllipsis | TextFormatFlags.NoPrefix;
            if (navigation)
            {
                var iconSize = Math.Min(18, Math.Max(12, Height - 12));
                DashboardTheme.DrawIcon(e.Graphics, NavigationIcon, new Rectangle(Math.Max(0, Width - iconSize - 12), (Height - iconSize) / 2, iconSize, iconSize), Color.FromArgb(172, 186, 198));
                textBounds = new Rectangle(19, 0, Math.Max(0, Width - iconSize - 37), Height);
                flags |= TextFormatFlags.Left;
            }
            else flags |= TextFormatFlags.HorizontalCenter;
            TextRenderer.DrawText(e.Graphics, Text, Font, textBounds, ink, flags);
            if (Focused && ShowFocusCues)
                ControlPaint.DrawFocusRectangle(e.Graphics, new Rectangle(4, 4, Math.Max(1, Width - 8), Math.Max(1, Height - 8)), ink, fill);
        }
    }
}
