using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;

namespace WebJku
{
    // A single palette shared by forms, cards, buttons, and tooltips.
    internal static class DashboardTheme
    {
        internal static readonly Color Canvas = Color.FromArgb(240, 240, 240);
        internal static readonly Color Surface = Color.White;
        internal static readonly Color Field = Color.FromArgb(240, 240, 240);
        internal static readonly Color Inbox = Color.FromArgb(248, 248, 248);
        internal static readonly Color Ink = Color.FromArgb(55, 59, 64);
        internal static readonly Color Muted = Color.FromArgb(112, 118, 123);
        internal static readonly Color Border = Color.FromArgb(216, 218, 220);
        internal static readonly Color Divider = Color.FromArgb(228, 229, 230);
        internal static readonly Color Header = Color.FromArgb(69, 200, 219);
        internal static readonly Color HeaderBrand = Color.FromArgb(62, 180, 197);
        internal static readonly Color Sidebar = Color.FromArgb(39, 42, 50);
        internal static readonly Color SidebarActive = Color.FromArgb(28, 32, 40);
        internal static readonly Color SidebarInk = Color.FromArgb(228, 235, 240);
        internal static readonly Color SidebarMuted = Color.FromArgb(157, 171, 182);
        internal static readonly Color Accent = Color.FromArgb(8, 119, 135);
        internal static readonly Color AccentHover = Color.FromArgb(6, 103, 118);
        internal static readonly Color AccentPressed = Color.FromArgb(5, 88, 101);
        internal static readonly Color Tint = Color.FromArgb(222, 244, 246);
        internal static readonly Color ListSelection = Color.FromArgb(69, 200, 219);
        internal static readonly Color Green = Color.FromArgb(32, 128, 88);
        internal static readonly Color Red = Color.FromArgb(174, 58, 66);
        internal static readonly Color Amber = Color.FromArgb(156, 103, 29);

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
                    case 5: // server connection
                        graphics.DrawRectangle(pen, 2, 3, 16, 6);
                        graphics.DrawRectangle(pen, 2, 11, 16, 6);
                        graphics.DrawLine(pen, 5, 6, 6, 6);
                        graphics.DrawLine(pen, 5, 14, 6, 14);
                        graphics.DrawLine(pen, 11, 6, 15, 6);
                        graphics.DrawLine(pen, 11, 14, 15, 14);
                        break;
                }
            }
            graphics.Restore(state);
        }
    }

    internal class RoundedSurface : Panel
    {
        internal int CornerRadius { get; set; } = 0;
        internal Color StrokeColor { get; set; } = DashboardTheme.Border;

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
        internal bool NavigationTile { get; set; }
        internal bool Quiet { get; set; }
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
            bool navAction = navigation && Primary;
            Color fill = navAction ? (_hover ? DashboardTheme.HeaderBrand : DashboardTheme.Header)
                : navigation ? (active || _hover ? DashboardTheme.SidebarActive : DashboardTheme.Sidebar)
                : !Enabled ? DashboardTheme.Field
                : strong ? (_pressed ? DashboardTheme.AccentPressed : _hover ? DashboardTheme.AccentHover : DashboardTheme.Accent)
                : _pressed ? DashboardTheme.Tint : _hover ? DashboardTheme.Tint :
                    Quiet && Parent != null ? Parent.BackColor : DashboardTheme.Surface;
            Color ink = navAction ? DashboardTheme.SidebarActive :
                navigation ? (active ? Color.White : DashboardTheme.SidebarInk)
                : !Enabled ? DashboardTheme.Muted : strong ? Color.White : DashboardTheme.Ink;
            e.Graphics.Clear(Parent == null ? DashboardTheme.Canvas : Parent.BackColor);
            DashboardTheme.PaintRounded(e.Graphics, new Rectangle(0, 0, Width - 1, Height - 1),
                navAction ? 2 : 0, fill, navigation || strong || Quiet ? Color.Empty : DashboardTheme.Border);
            var textBounds = new Rectangle(7, 0, Math.Max(0, Width - 14), Height);
            var flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine |
                TextFormatFlags.EndEllipsis | TextFormatFlags.NoPrefix;
            if (navigation && NavigationTile)
            {
                const int iconSize = 21;
                DashboardTheme.DrawIcon(e.Graphics, NavigationIcon,
                    new Rectangle((Width - iconSize) / 2, Math.Max(4, Height / 2 - 25), iconSize, iconSize),
                    active ? Color.White : DashboardTheme.SidebarMuted);
                textBounds = new Rectangle(7, Height / 2 + 1, Math.Max(0, Width - 14), Math.Max(1, Height / 2 - 7));
                flags |= TextFormatFlags.HorizontalCenter;
            }
            else if (navigation && !navAction)
            {
                const int iconSize = 13;
                DashboardTheme.DrawIcon(e.Graphics, NavigationIcon, new Rectangle(16, (Height - iconSize) / 2, iconSize, iconSize),
                    active ? Color.White : DashboardTheme.SidebarMuted);
                textBounds = new Rectangle(37, 0, Math.Max(0, Width - 48), Height);
                flags |= TextFormatFlags.Left;
            }
            else flags |= TextFormatFlags.HorizontalCenter;
            if (active && !navAction)
                using (var brush = new SolidBrush(DashboardTheme.Inbox))
                    e.Graphics.FillPolygon(brush, new[] { new Point(Width, Height / 2 - 7),
                        new Point(Width - 7, Height / 2), new Point(Width, Height / 2 + 7) });
            TextRenderer.DrawText(e.Graphics, Text, Font, textBounds, ink, flags);
            if (Focused && ShowFocusCues)
                ControlPaint.DrawFocusRectangle(e.Graphics, new Rectangle(4, 4, Math.Max(1, Width - 8), Math.Max(1, Height - 8)), ink, fill);
        }
    }
}
